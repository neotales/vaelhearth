//! Subprocess helpers attached to `TaskContext` (`ctx.cmd`, `ctx.run`, `ctx.runSync`,
//! `ctx.output`, `ctx.outputSync`, and `ctx.spawn`).
//!
//! Commands created or run through `TaskContext` automatically inherit `ctx.cwd` as their
//! default working directory (relative paths resolve against `ctx.cwd`) and read live
//! `ctx.env` bindings (including local `ctx.env.set(...)` mutations).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use indexmap::IndexMap;
use rquickjs::function::{Rest, This};
use rquickjs::{Array, Ctx, Function, Object, Result, TypedArray, Value};
use vaeljs_std::exec::{
    self, CommandOutput, CommandSpec, CommandStatus, DEFAULT_MAX_OUTPUT_BYTES, ExecError,
    ExecErrorCode, Signal, SpawnedChild, StdioMode,
};

#[derive(Clone, Debug)]
enum CmdEnvOp {
    Set(String, String),
    Remove(String),
}

#[derive(Clone, Debug)]
struct CmdState {
    program: String,
    args: Vec<String>,
    cwd: Option<String>,
    clear_env: bool,
    env_ops: Vec<CmdEnvOp>,
    stdin: Option<StdioMode>,
    stdout: Option<StdioMode>,
    stderr: Option<StdioMode>,
    timeout_ms: Option<u64>,
    kill_signal: Option<Signal>,
    kill_grace_ms: Option<u64>,
    max_output_bytes: Option<usize>,
}

impl CmdState {
    fn new(program: String, args: Vec<String>) -> Self {
        Self {
            program,
            args,
            cwd: None,
            clear_env: false,
            env_ops: Vec::new(),
            stdin: None,
            stdout: None,
            stderr: None,
            timeout_ms: None,
            kill_signal: None,
            kill_grace_ms: None,
            max_output_bytes: None,
        }
    }
}

#[derive(Clone)]
struct CmdRegistry {
    next_id: Rc<Cell<u64>>,
    entries: Rc<RefCell<HashMap<u64, Rc<RefCell<CmdState>>>>>,
    id_prop: String,
}

impl CmdRegistry {
    fn new() -> Self {
        Self {
            next_id: Rc::new(Cell::new(1)),
            entries: Rc::new(RefCell::new(HashMap::new())),
            id_prop: "__vaelTaskCmdId__".to_owned(),
        }
    }

    fn insert(&self, state: CmdState) -> (u64, Rc<RefCell<CmdState>>) {
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        let rc = Rc::new(RefCell::new(state));
        self.entries.borrow_mut().insert(id, Rc::clone(&rc));
        (id, rc)
    }

    fn lookup(&self, obj: &Object<'_>) -> Option<Rc<RefCell<CmdState>>> {
        let raw_id: Option<f64> = obj.get(&self.id_prop).ok().flatten();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let id = raw_id.and_then(|n| {
            if n.is_finite() && (1.0..=9_007_199_254_740_991.0).contains(&n) {
                Some(n as u64)
            } else {
                None
            }
        })?;
        self.entries.borrow().get(&id).cloned()
    }
}

#[derive(Clone)]
struct ExecEnvContext {
    default_cwd: PathBuf,
    live_env: Rc<RefCell<IndexMap<String, String>>>,
    registry: CmdRegistry,
}

fn throw_code_error(
    ctx: &Ctx<'_>,
    code: &str,
    message: &str,
    exit_code: Option<i32>,
) -> rquickjs::Error {
    if let Ok(factory) = ctx.eval::<Function<'_>, _>(
        "(msg, code, exitCode) => { const e = new Error(msg); e.code = code; if (exitCode !== undefined && exitCode !== null) e.exitCode = exitCode; return e; }",
    ) {
        let exit_val: Option<i32> = exit_code;
        if let Ok(err_val) = factory.call::<_, Value<'_>>((message, code, exit_val)) {
            return ctx.throw(err_val);
        }
    }
    rquickjs::Exception::throw_message(ctx, message)
}

fn map_exec_err(ctx: &Ctx<'_>, err: &ExecError) -> rquickjs::Error {
    throw_code_error(ctx, err.code().as_str(), &err.to_string(), None)
}

fn throw_invalid_arg(ctx: &Ctx<'_>, msg: &str) -> rquickjs::Error {
    throw_code_error(ctx, ExecErrorCode::InvalidArgument.as_str(), msg, None)
}

fn wrap_async<'js>(ctx: &Ctx<'js>, sync_fn: Function<'js>) -> Result<Value<'js>> {
    let wrapper: Function<'js> =
        ctx.eval("(fn) => async function(...args) { return fn(...args); }")?;
    wrapper.call((sync_fn,))
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn parse_nonneg_u64(ctx: &Ctx<'_>, val: &Value<'_>, label: &str) -> Result<u64> {
    let Some(num) = val.as_number() else {
        return Err(throw_invalid_arg(
            ctx,
            &format!("{label} must be a non-negative integer"),
        ));
    };
    if !num.is_finite() || num < 0.0 || num.fract() != 0.0 || num > 9_007_199_254_740_991.0 {
        return Err(throw_invalid_arg(
            ctx,
            &format!("{label} must be a non-negative finite integer"),
        ));
    }
    Ok(num as u64)
}

fn parse_usize(ctx: &Ctx<'_>, val: &Value<'_>, label: &str) -> Result<usize> {
    let raw = parse_nonneg_u64(ctx, val, label)?;
    usize::try_from(raw).map_err(|_| throw_invalid_arg(ctx, &format!("{label} is out of range")))
}

fn extract_uint8_bytes<'js>(ctx: &Ctx<'js>, val: &Value<'js>, label: &str) -> Result<Vec<u8>> {
    let to_arr: Function<'js> = ctx.eval("Array.from")?;
    let bytes: Vec<u8> = to_arr.call((val.clone(),))?;
    if TypedArray::<u8>::from_value(val.clone()).is_err() {
        return Err(throw_invalid_arg(
            ctx,
            &format!("{label} must be a Uint8Array"),
        ));
    }
    Ok(bytes)
}

fn parse_stdio_mode<'js>(ctx: &Ctx<'js>, val: &Value<'js>, allow_bytes: bool) -> Result<StdioMode> {
    if let Some(js_str) = val.as_string() {
        let s = js_str.to_string()?;
        return match s.as_str() {
            "inherit" => Ok(StdioMode::Inherit),
            "piped" => Ok(StdioMode::Piped),
            "null" => Ok(StdioMode::Null),
            _ if allow_bytes => Ok(StdioMode::Bytes(s.into_bytes())),
            _ => Err(throw_invalid_arg(
                ctx,
                "stdio mode must be 'inherit', 'piped', or 'null'",
            )),
        };
    }
    if allow_bytes && TypedArray::<u8>::from_value(val.clone()).is_ok() {
        return Ok(StdioMode::Bytes(extract_uint8_bytes(ctx, val, "stdin")?));
    }
    Err(throw_invalid_arg(
        ctx,
        if allow_bytes {
            "stdin must be 'inherit', 'piped', 'null', string, or Uint8Array"
        } else {
            "stdio mode must be 'inherit', 'piped', or 'null'"
        },
    ))
}

fn parse_bytes_input<'js>(ctx: &Ctx<'js>, val: &Value<'js>, label: &str) -> Result<Vec<u8>> {
    if let Some(js_str) = val.as_string() {
        return Ok(js_str.to_string()?.into_bytes());
    }
    if TypedArray::<u8>::from_value(val.clone()).is_ok() {
        return extract_uint8_bytes(ctx, val, label);
    }
    Err(throw_invalid_arg(
        ctx,
        &format!("{label} must be a string or Uint8Array"),
    ))
}

fn parse_string_array(ctx: &Ctx<'_>, val: &Value<'_>, label: &str) -> Result<Vec<String>> {
    let Some(arr) = val.as_array() else {
        return Err(throw_invalid_arg(ctx, &format!("{label} must be an array")));
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr.iter::<Value<'_>>() {
        let item = item?;
        let Some(s) = item.as_string() else {
            return Err(throw_invalid_arg(
                ctx,
                &format!("{label} entries must be strings"),
            ));
        };
        out.push(s.to_string()?);
    }
    Ok(out)
}

fn apply_options<'js>(ctx: &Ctx<'js>, state: &mut CmdState, opts: &Object<'js>) -> Result<()> {
    apply_env_and_cwd_options(ctx, state, opts)?;
    apply_stdio_and_limit_options(ctx, state, opts)
}

fn apply_env_and_cwd_options(ctx: &Ctx<'_>, state: &mut CmdState, opts: &Object<'_>) -> Result<()> {
    if let Some(cwd_val) = get_defined_prop(opts, "cwd")? {
        let Some(s) = cwd_val.as_string() else {
            return Err(throw_invalid_arg(ctx, "options.cwd must be a string"));
        };
        state.cwd = Some(s.to_string()?);
    }
    if let Some(clear_val) = get_defined_prop(opts, "clearEnv")? {
        let Some(flag) = clear_val.as_bool() else {
            return Err(throw_invalid_arg(ctx, "options.clearEnv must be a boolean"));
        };
        if flag {
            state.clear_env = true;
            state.env_ops.clear();
        }
    }
    if let Some(rem_val) = get_defined_prop(opts, "envRemove")? {
        for key in parse_string_array(ctx, &rem_val, "options.envRemove")? {
            state.env_ops.push(CmdEnvOp::Remove(key));
        }
    }
    if let Some(env_val) = get_defined_prop(opts, "env")? {
        let Some(env_obj) = env_val.as_object() else {
            return Err(throw_invalid_arg(ctx, "options.env must be an object"));
        };
        for prop in env_obj.props::<String, Value<'_>>() {
            let (k, v) = prop?;
            if v.is_undefined() || v.is_null() {
                continue;
            }
            let Some(vs) = v.as_string() else {
                return Err(throw_invalid_arg(
                    ctx,
                    &format!("options.env['{k}'] must be a string"),
                ));
            };
            state.env_ops.push(CmdEnvOp::Set(k, vs.to_string()?));
        }
    }
    Ok(())
}

fn apply_stdio_and_limit_options<'js>(
    ctx: &Ctx<'js>,
    state: &mut CmdState,
    opts: &Object<'js>,
) -> Result<()> {
    if let Some(val) = get_defined_prop(opts, "stdin")? {
        state.stdin = Some(parse_stdio_mode(ctx, &val, true)?);
    }
    if let Some(val) = get_defined_prop(opts, "stdout")? {
        state.stdout = Some(parse_stdio_mode(ctx, &val, false)?);
    }
    if let Some(val) = get_defined_prop(opts, "stderr")? {
        state.stderr = Some(parse_stdio_mode(ctx, &val, false)?);
    }
    if let Some(val) = get_defined_prop(opts, "timeoutMs")? {
        state.timeout_ms = Some(parse_nonneg_u64(ctx, &val, "options.timeoutMs")?);
    } else if let Some(val) = get_defined_prop(opts, "timeout")? {
        state.timeout_ms = Some(parse_nonneg_u64(ctx, &val, "options.timeout")?);
    }
    if let Some(val) = get_defined_prop(opts, "killSignal")? {
        let Some(s) = val.as_string() else {
            return Err(throw_invalid_arg(
                ctx,
                "options.killSignal must be a string",
            ));
        };
        let sig = Signal::parse(&s.to_string()?).map_err(|e| map_exec_err(ctx, &e))?;
        state.kill_signal = Some(sig);
    }
    if let Some(val) = get_defined_prop(opts, "killGraceMs")? {
        state.kill_grace_ms = Some(parse_nonneg_u64(ctx, &val, "options.killGraceMs")?);
    }
    if let Some(val) = get_defined_prop(opts, "maxOutputBytes")? {
        state.max_output_bytes = Some(parse_usize(ctx, &val, "options.maxOutputBytes")?);
    }
    Ok(())
}

fn get_defined_prop<'js>(obj: &Object<'js>, key: &str) -> Result<Option<Value<'js>>> {
    let val: Value<'js> = obj.get(key)?;
    if val.is_undefined() || val.is_null() {
        Ok(None)
    } else {
        Ok(Some(val))
    }
}

fn parse_cmd_invocation<'js>(
    ctx: &Ctx<'js>,
    registry: &CmdRegistry,
    args: &[Value<'js>],
) -> Result<CmdState> {
    let Some(first) = args.first() else {
        return Err(throw_invalid_arg(
            ctx,
            "expected command program, argv array, or TaskCommand",
        ));
    };

    if let Some(obj) = first.as_object()
        && !first.is_array()
    {
        let existing = registry.lookup(obj).ok_or_else(|| {
            throw_invalid_arg(
                ctx,
                "first argument must be a program string, string[] argv, or TaskCommand",
            )
        })?;
        let mut cloned = existing.borrow().clone();
        if let Some(second) = args.get(1)
            && !second.is_undefined()
            && !second.is_null()
        {
            let opts = second
                .as_object()
                .filter(|_| !second.is_array())
                .ok_or_else(|| throw_invalid_arg(ctx, "command options must be an object"))?;
            apply_options(ctx, &mut cloned, opts)?;
        }
        return Ok(cloned);
    }

    if first.is_array() {
        let cmd_argv = parse_string_array(ctx, first, "argv")?;
        let Some((program, rest)) = cmd_argv.split_first() else {
            return Err(throw_invalid_arg(ctx, "argv must not be empty"));
        };
        let mut state = CmdState::new(program.clone(), rest.to_vec());
        if let Some(second) = args.get(1)
            && !second.is_undefined()
            && !second.is_null()
        {
            let opts = second
                .as_object()
                .filter(|_| !second.is_array())
                .ok_or_else(|| throw_invalid_arg(ctx, "command options must be an object"))?;
            apply_options(ctx, &mut state, opts)?;
        }
        return Ok(state);
    }

    let Some(prog_str) = first.as_string() else {
        return Err(throw_invalid_arg(
            ctx,
            "first argument must be a program string, string[] argv, or TaskCommand",
        ));
    };
    let program = prog_str.to_string()?;
    parse_program_and_rest(ctx, program, &args[1..])
}

fn parse_program_and_rest<'js>(
    ctx: &Ctx<'js>,
    program: String,
    rest: &[Value<'js>],
) -> Result<CmdState> {
    let Some(second) = rest.first() else {
        return Ok(CmdState::new(program, Vec::new()));
    };
    if second.is_undefined() || second.is_null() {
        let mut state = CmdState::new(program, Vec::new());
        if let Some(third) = rest.get(1)
            && !third.is_undefined()
            && !third.is_null()
        {
            let opts = third
                .as_object()
                .filter(|_| !third.is_array())
                .ok_or_else(|| throw_invalid_arg(ctx, "command options must be an object"))?;
            apply_options(ctx, &mut state, opts)?;
        }
        return Ok(state);
    }
    if second.is_array() {
        let cmd_args = parse_string_array(ctx, second, "args")?;
        let mut state = CmdState::new(program, cmd_args);
        if let Some(third) = rest.get(1)
            && !third.is_undefined()
            && !third.is_null()
        {
            let opts = third
                .as_object()
                .filter(|_| !third.is_array())
                .ok_or_else(|| throw_invalid_arg(ctx, "command options must be an object"))?;
            apply_options(ctx, &mut state, opts)?;
        }
        return Ok(state);
    }
    if let Some(opts) = second.as_object() {
        let mut state = CmdState::new(program, Vec::new());
        apply_options(ctx, &mut state, opts)?;
        return Ok(state);
    }
    Err(throw_invalid_arg(
        ctx,
        "second argument must be string[] args or command options object",
    ))
}

fn build_command_spec(
    state: &CmdState,
    default_cwd: &Path,
    live_env: &Rc<RefCell<IndexMap<String, String>>>,
) -> std::result::Result<CommandSpec, ExecError> {
    let mut spec = CommandSpec::new(state.program.clone())?;
    spec = spec.args(state.args.clone())?;

    if let Some(ref raw_cwd) = state.cwd {
        if raw_cwd.is_empty() {
            spec = spec.cwd(PathBuf::new())?;
        } else {
            let p = PathBuf::from(raw_cwd);
            let resolved = if p.is_absolute() || default_cwd.as_os_str().is_empty() {
                p
            } else {
                default_cwd.join(p)
            };
            spec = spec.cwd(resolved)?;
        }
    } else if !default_cwd.as_os_str().is_empty() {
        spec = spec.cwd(default_cwd.to_path_buf())?;
    }

    spec = spec.env_clear();
    if !state.clear_env {
        let borrowed = live_env.borrow();
        for (k, v) in borrowed.iter() {
            spec = spec.env(k.as_str(), v.as_str())?;
        }
    }
    for op in &state.env_ops {
        spec = match op {
            CmdEnvOp::Set(k, v) => spec.env(k.as_str(), v.as_str())?,
            CmdEnvOp::Remove(k) => spec.env_remove(k.as_str())?,
        };
    }

    if let Some(ref mode) = state.stdin {
        spec = spec.stdin(mode.clone());
    }
    if let Some(ref mode) = state.stdout {
        spec = spec.stdout(mode.clone())?;
    }
    if let Some(ref mode) = state.stderr {
        spec = spec.stderr(mode.clone())?;
    }
    if let Some(ms) = state.timeout_ms {
        spec = spec.timeout(Duration::from_millis(ms))?;
    }
    if let Some(sig) = state.kill_signal {
        spec = spec.kill_signal(sig);
    }
    if let Some(ms) = state.kill_grace_ms {
        spec = spec.kill_grace(Duration::from_millis(ms))?;
    }
    if let Some(limit) = state.max_output_bytes {
        spec = spec.max_output_bytes(limit)?;
    }

    Ok(spec)
}

fn build_status_object<'js>(ctx: &Ctx<'js>, status: &CommandStatus) -> Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    obj.set("code", status.code)?;
    obj.set("signal", status.signal.clone())?;
    obj.set("success", status.success)?;
    obj.set("timedOut", status.timed_out)?;
    Ok(obj)
}

fn build_output_object<'js>(ctx: &Ctx<'js>, out: CommandOutput) -> Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    let stdout_text = out.text();
    let stderr_text = out.error_text();
    let stdout_lines = out.lines();
    let stderr_lines = out.error_lines();
    let code = out.code;
    let timed_out = out.timed_out;
    let has_stderr = !out.stderr.is_empty();

    obj.set("code", out.code)?;
    obj.set("signal", out.signal)?;
    obj.set("success", out.success)?;
    obj.set("timedOut", out.timed_out)?;
    obj.set("truncated", out.truncated)?;
    obj.set("stdout", TypedArray::new(ctx.clone(), out.stdout)?)?;
    obj.set("stderr", TypedArray::new(ctx.clone(), out.stderr)?)?;

    attach_output_methods(
        ctx,
        &obj,
        stdout_text,
        stderr_text,
        stdout_lines,
        stderr_lines,
        code,
        timed_out,
        has_stderr,
    )?;
    Ok(obj)
}

#[allow(clippy::too_many_arguments)]
fn attach_output_methods<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    stdout_text: String,
    stderr_text: String,
    stdout_lines: Vec<String>,
    stderr_lines: Vec<String>,
    code: i32,
    timed_out: bool,
    has_stderr: bool,
) -> Result<()> {
    let t1 = stdout_text.clone();
    obj.set("text", Function::new(ctx.clone(), move || t1.clone())?)?;
    obj.set(
        "lines",
        Function::new(ctx.clone(), move || stdout_lines.clone())?,
    )?;
    let t_json = stdout_text;
    obj.set(
        "json",
        Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Value<'js>> {
            ctx.json_parse(t_json.as_str())
        })?,
    )?;

    let e1 = stderr_text.clone();
    let e2 = stderr_text.clone();
    obj.set("errorText", Function::new(ctx.clone(), move || e1.clone())?)?;
    obj.set(
        "stderrText",
        Function::new(ctx.clone(), move || e2.clone())?,
    )?;
    obj.set(
        "errorLines",
        Function::new(ctx.clone(), move || stderr_lines.clone())?,
    )?;
    let e_json = stderr_text;
    obj.set(
        "errorJson",
        Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Value<'js>> {
            ctx.json_parse(e_json.as_str())
        })?,
    )?;

    obj.set(
        "validate",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  this: This<Object<'js>>,
                  rest: Rest<Value<'js>>|
                  -> Result<Object<'js>> {
                if timed_out {
                    return Err(throw_code_error(
                        &ctx,
                        ExecErrorCode::Timeout.as_str(),
                        "command timed out",
                        Some(code),
                    ));
                }
                let ok_status = match rest.first() {
                    Some(val) if !val.is_undefined() && !val.is_null() => {
                        let Some(pred) = val.as_function() else {
                            return Err(throw_invalid_arg(
                                &ctx,
                                "validate predicate must be a function",
                            ));
                        };
                        let res: Value<'js> = pred.call((code,))?;
                        res.as_bool().unwrap_or(false)
                    }
                    _ => code == 0,
                };
                if !ok_status {
                    return Err(throw_code_error(
                        &ctx,
                        "VAEL_EXEC_NON_ZERO",
                        &format!("command failed with exit code {code}"),
                        Some(code),
                    ));
                }
                let fail_on_stderr = rest.get(1).and_then(Value::as_bool).unwrap_or(false);
                if fail_on_stderr && has_stderr {
                    return Err(throw_code_error(
                        &ctx,
                        "VAEL_EXEC_STDERR",
                        "command produced non-empty stderr",
                        Some(code),
                    ));
                }
                Ok(this.0)
            },
        )?,
    )?;
    Ok(())
}

fn require_child_mut<'a>(
    ctx: &Ctx<'_>,
    slot: &'a mut Option<SpawnedChild>,
) -> Result<&'a mut SpawnedChild> {
    slot.as_mut().ok_or_else(|| {
        throw_code_error(
            ctx,
            ExecErrorCode::Io.as_str(),
            "child process handle has already been consumed",
            None,
        )
    })
}

fn read_chunk_with<'js>(
    ctx: &Ctx<'js>,
    child_rc: &Rc<RefCell<Option<SpawnedChild>>>,
    max_bytes: usize,
    is_stdout: bool,
) -> Result<Option<TypedArray<'js, u8>>> {
    let mut borrowed = child_rc.borrow_mut();
    let child = require_child_mut(ctx, &mut borrowed)?;
    let bytes = if is_stdout {
        child.read_stdout(max_bytes)
    } else {
        child.read_stderr(max_bytes)
    }
    .map_err(|e| map_exec_err(ctx, &e))?;
    if bytes.is_empty() {
        return Ok(None);
    }
    Ok(Some(TypedArray::new(ctx.clone(), bytes)?))
}

fn build_child_process_object<'js>(ctx: &Ctx<'js>, child: SpawnedChild) -> Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    let pid = child.pid();
    let child_rc = Rc::new(RefCell::new(Some(child)));
    obj.set("pid", pid)?;

    attach_child_io_methods(ctx, &obj, &child_rc)?;
    attach_child_wait_methods(ctx, &obj, &child_rc)?;
    attach_child_dispose_methods(ctx, &obj, &child_rc)?;
    Ok(obj)
}

fn attach_child_io_methods<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    child_rc: &Rc<RefCell<Option<SpawnedChild>>>,
) -> Result<()> {
    let c_write = Rc::clone(child_rc);
    let write_sync = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, data: Value<'js>| -> Result<()> {
            let bytes = parse_bytes_input(&ctx, &data, "stdin data")?;
            let mut borrowed = c_write.borrow_mut();
            let child = require_child_mut(&ctx, &mut borrowed)?;
            child
                .write_stdin(&bytes)
                .map_err(|e| map_exec_err(&ctx, &e))
        },
    )?;
    obj.set("writeStdinSync", write_sync.clone())?;
    obj.set("writeStdin", wrap_async(ctx, write_sync)?)?;

    let c_close = Rc::clone(child_rc);
    obj.set(
        "closeStdin",
        Function::new(ctx.clone(), move || {
            if let Some(child) = c_close.borrow_mut().as_mut() {
                child.close_stdin();
            }
        })?,
    )?;

    let c_out = Rc::clone(child_rc);
    let read_out_sync = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, rest: Rest<Value<'js>>| -> Result<Value<'js>> {
            let max_bytes = match rest.first() {
                Some(v) if !v.is_undefined() && !v.is_null() => parse_usize(&ctx, v, "maxBytes")?,
                _ => 65_536,
            };
            match read_chunk_with(&ctx, &c_out, max_bytes, true)? {
                Some(arr) => Ok(arr.into_value()),
                None => Ok(Value::new_null(ctx.clone())),
            }
        },
    )?;
    obj.set("readStdoutSync", read_out_sync.clone())?;
    obj.set("readStdout", wrap_async(ctx, read_out_sync)?)?;

    let c_err = Rc::clone(child_rc);
    let read_err_sync = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, rest: Rest<Value<'js>>| -> Result<Value<'js>> {
            let max_bytes = match rest.first() {
                Some(v) if !v.is_undefined() && !v.is_null() => parse_usize(&ctx, v, "maxBytes")?,
                _ => 65_536,
            };
            match read_chunk_with(&ctx, &c_err, max_bytes, false)? {
                Some(arr) => Ok(arr.into_value()),
                None => Ok(Value::new_null(ctx.clone())),
            }
        },
    )?;
    obj.set("readStderrSync", read_err_sync.clone())?;
    obj.set("readStderr", wrap_async(ctx, read_err_sync)?)?;
    Ok(())
}

fn attach_child_wait_methods<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    child_rc: &Rc<RefCell<Option<SpawnedChild>>>,
) -> Result<()> {
    let c_kill = Rc::clone(child_rc);
    obj.set(
        "kill",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, rest: Rest<Value<'js>>| -> Result<()> {
                let sig = match rest.first() {
                    Some(v) if !v.is_undefined() && !v.is_null() => {
                        let Some(s) = v.as_string() else {
                            return Err(throw_invalid_arg(&ctx, "signal must be a string"));
                        };
                        Signal::parse(&s.to_string()?).map_err(|e| map_exec_err(&ctx, &e))?
                    }
                    _ => Signal::SigTerm,
                };
                let mut borrowed = c_kill.borrow_mut();
                let child = require_child_mut(&ctx, &mut borrowed)?;
                child.kill(sig).map_err(|e| map_exec_err(&ctx, &e))
            },
        )?,
    )?;

    let c_try = Rc::clone(child_rc);
    obj.set(
        "tryWait",
        Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Value<'js>> {
            let mut borrowed = c_try.borrow_mut();
            let child = require_child_mut(&ctx, &mut borrowed)?;
            match child.try_wait().map_err(|e| map_exec_err(&ctx, &e))? {
                Some(st) => Ok(build_status_object(&ctx, &st)?.into_value()),
                None => Ok(Value::new_null(ctx.clone())),
            }
        })?,
    )?;

    let c_wait = Rc::clone(child_rc);
    let wait_sync = Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Object<'js>> {
        let mut borrowed = c_wait.borrow_mut();
        let child = require_child_mut(&ctx, &mut borrowed)?;
        let st = child.wait().map_err(|e| map_exec_err(&ctx, &e))?;
        build_status_object(&ctx, &st)
    })?;
    obj.set("waitSync", wait_sync.clone())?;
    obj.set("wait", wrap_async(ctx, wait_sync)?)?;

    let c_wwo = Rc::clone(child_rc);
    let wait_output_sync = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, rest: Rest<Value<'js>>| -> Result<Object<'js>> {
            let (max_bytes, timeout) = parse_wait_output_opts(&ctx, rest.0.first())?;
            let child = c_wwo.borrow_mut().take().ok_or_else(|| {
                throw_code_error(
                    &ctx,
                    ExecErrorCode::Io.as_str(),
                    "child process handle has already been consumed",
                    None,
                )
            })?;
            let out = child
                .wait_with_output(max_bytes, timeout)
                .map_err(|e| map_exec_err(&ctx, &e))?;
            build_output_object(&ctx, out)
        },
    )?;
    obj.set("waitWithOutputSync", wait_output_sync.clone())?;
    let wait_output_promise = wrap_async(ctx, wait_output_sync)?;
    obj.set("waitWithOutput", wait_output_promise.clone())?;
    obj.set("output", wait_output_promise)?;
    Ok(())
}

fn parse_wait_output_opts(
    ctx: &Ctx<'_>,
    opt: Option<&Value<'_>>,
) -> Result<(usize, Option<Duration>)> {
    let mut max_bytes = DEFAULT_MAX_OUTPUT_BYTES;
    let mut timeout = None;
    if let Some(val) = opt
        && !val.is_undefined()
        && !val.is_null()
    {
        let opts = val
            .as_object()
            .filter(|_| !val.is_array())
            .ok_or_else(|| throw_invalid_arg(ctx, "waitWithOutput options must be an object"))?;
        if let Some(mb_val) = get_defined_prop(opts, "maxOutputBytes")? {
            max_bytes = parse_usize(ctx, &mb_val, "maxOutputBytes")?;
        }
        if let Some(to_val) = get_defined_prop(opts, "timeoutMs")? {
            timeout = Some(Duration::from_millis(parse_nonneg_u64(
                ctx,
                &to_val,
                "timeoutMs",
            )?));
        }
    }
    Ok((max_bytes, timeout))
}

fn attach_child_dispose_methods<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    child_rc: &Rc<RefCell<Option<SpawnedChild>>>,
) -> Result<()> {
    let c_disp = Rc::clone(child_rc);
    let disp_fn = Function::new(ctx.clone(), move || {
        if let Some(mut child) = c_disp.borrow_mut().take()
            && matches!(child.try_wait(), Ok(None))
        {
            let _ = child.kill(Signal::SigTerm);
            let _ = child.wait();
        }
    })?;
    let disp_promise = wrap_async(ctx, disp_fn.clone())?;
    let attach: Function<'js> = ctx.eval(
        "(obj, syncFn, asyncFn) => { if (typeof Symbol !== 'undefined') { if (Symbol.dispose) obj[Symbol.dispose] = syncFn; if (Symbol.asyncDispose) obj[Symbol.asyncDispose] = asyncFn; } }",
    )?;
    attach.call::<_, ()>((obj.clone(), disp_fn, disp_promise))
}

fn run_sync_with<'js>(
    ctx: &Ctx<'js>,
    state: &CmdState,
    env_ctx: &ExecEnvContext,
) -> Result<Object<'js>> {
    let spec = build_command_spec(state, &env_ctx.default_cwd, &env_ctx.live_env)
        .map_err(|e| map_exec_err(ctx, &e))?;
    let status = exec::run_sync(&spec).map_err(|e| map_exec_err(ctx, &e))?;
    build_status_object(ctx, &status)
}

fn output_sync_with<'js>(
    ctx: &Ctx<'js>,
    state: &CmdState,
    env_ctx: &ExecEnvContext,
) -> Result<Object<'js>> {
    let spec = build_command_spec(state, &env_ctx.default_cwd, &env_ctx.live_env)
        .map_err(|e| map_exec_err(ctx, &e))?;
    let out = exec::exec_sync(&spec).map_err(|e| map_exec_err(ctx, &e))?;
    build_output_object(ctx, out)
}

fn spawn_with<'js>(
    ctx: &Ctx<'js>,
    state: &CmdState,
    env_ctx: &ExecEnvContext,
) -> Result<Object<'js>> {
    let spec = build_command_spec(state, &env_ctx.default_cwd, &env_ctx.live_env)
        .map_err(|e| map_exec_err(ctx, &e))?;
    let child = exec::spawn(&spec).map_err(|e| map_exec_err(ctx, &e))?;
    build_child_process_object(ctx, child)
}

fn build_command_object<'js>(
    ctx: &Ctx<'js>,
    state: CmdState,
    env_ctx: &ExecEnvContext,
) -> Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    let (id, state_rc) = env_ctx.registry.insert(state);
    #[allow(clippy::cast_precision_loss)]
    let define_id: Function<'js> = ctx.eval(
        "(obj, key, id) => Object.defineProperty(obj, key, { value: id, enumerable: false, configurable: false, writable: false })",
    )?;
    #[allow(clippy::cast_precision_loss)]
    define_id.call::<_, ()>((obj.clone(), env_ctx.registry.id_prop.as_str(), id as f64))?;

    attach_command_builder_methods(ctx, &obj, &state_rc)?;
    attach_command_exec_methods(ctx, &obj, &state_rc, env_ctx)?;
    Ok(obj)
}

fn attach_command_builder_methods<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    state_rc: &Rc<RefCell<CmdState>>,
) -> Result<()> {
    let s_arg = Rc::clone(state_rc);
    obj.set(
        "arg",
        Function::new(ctx.clone(), move |this: This<Object<'js>>, val: String| {
            s_arg.borrow_mut().args.push(val);
            this.0
        })?,
    )?;

    let s_args = Rc::clone(state_rc);
    obj.set(
        "args",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  this: This<Object<'js>>,
                  vals: Value<'js>|
                  -> Result<Object<'js>> {
                let items = parse_string_array(&ctx, &vals, "args")?;
                s_args.borrow_mut().args.extend(items);
                Ok(this.0)
            },
        )?,
    )?;

    let s_cwd = Rc::clone(state_rc);
    obj.set(
        "cwd",
        Function::new(ctx.clone(), move |this: This<Object<'js>>, path: String| {
            s_cwd.borrow_mut().cwd = Some(path);
            this.0
        })?,
    )?;

    let s_env = Rc::clone(state_rc);
    obj.set(
        "env",
        Function::new(
            ctx.clone(),
            move |this: This<Object<'js>>, key: String, val: String| {
                s_env.borrow_mut().env_ops.push(CmdEnvOp::Set(key, val));
                this.0
            },
        )?,
    )?;

    let s_envs = Rc::clone(state_rc);
    obj.set(
        "envs",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  this: This<Object<'js>>,
                  entries: Object<'js>|
                  -> Result<Object<'js>> {
                let mut st = s_envs.borrow_mut();
                for prop in entries.props::<String, Value<'js>>() {
                    let (k, v) = prop?;
                    if v.is_undefined() || v.is_null() {
                        continue;
                    }
                    let Some(vs) = v.as_string() else {
                        return Err(throw_invalid_arg(
                            &ctx,
                            &format!("envs['{k}'] must be a string"),
                        ));
                    };
                    st.env_ops.push(CmdEnvOp::Set(k, vs.to_string()?));
                }
                Ok(this.0)
            },
        )?,
    )?;

    let s_rm = Rc::clone(state_rc);
    obj.set(
        "envRemove",
        Function::new(ctx.clone(), move |this: This<Object<'js>>, key: String| {
            s_rm.borrow_mut().env_ops.push(CmdEnvOp::Remove(key));
            this.0
        })?,
    )?;

    let s_clr = Rc::clone(state_rc);
    obj.set(
        "envClear",
        Function::new(ctx.clone(), move |this: This<Object<'js>>| {
            let mut st = s_clr.borrow_mut();
            st.clear_env = true;
            st.env_ops.clear();
            this.0
        })?,
    )?;

    attach_command_io_limit_methods(ctx, obj, state_rc)
}

fn attach_command_io_limit_methods<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    state_rc: &Rc<RefCell<CmdState>>,
) -> Result<()> {
    let s_in = Rc::clone(state_rc);
    obj.set(
        "stdin",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, this: This<Object<'js>>, val: Value<'js>| -> Result<Object<'js>> {
                s_in.borrow_mut().stdin = Some(parse_stdio_mode(&ctx, &val, true)?);
                Ok(this.0)
            },
        )?,
    )?;

    let s_out = Rc::clone(state_rc);
    obj.set(
        "stdout",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, this: This<Object<'js>>, val: Value<'js>| -> Result<Object<'js>> {
                s_out.borrow_mut().stdout = Some(parse_stdio_mode(&ctx, &val, false)?);
                Ok(this.0)
            },
        )?,
    )?;

    let s_err = Rc::clone(state_rc);
    obj.set(
        "stderr",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, this: This<Object<'js>>, val: Value<'js>| -> Result<Object<'js>> {
                s_err.borrow_mut().stderr = Some(parse_stdio_mode(&ctx, &val, false)?);
                Ok(this.0)
            },
        )?,
    )?;

    let s_to = Rc::clone(state_rc);
    obj.set(
        "timeout",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, this: This<Object<'js>>, val: Value<'js>| -> Result<Object<'js>> {
                s_to.borrow_mut().timeout_ms = Some(parse_nonneg_u64(&ctx, &val, "timeout")?);
                Ok(this.0)
            },
        )?,
    )?;

    let state_sig = Rc::clone(state_rc);
    obj.set(
        "killSignal",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, this: This<Object<'js>>, name: String| -> Result<Object<'js>> {
                let sig = Signal::parse(&name).map_err(|e| map_exec_err(&ctx, &e))?;
                state_sig.borrow_mut().kill_signal = Some(sig);
                Ok(this.0)
            },
        )?,
    )?;

    let state_grace = Rc::clone(state_rc);
    obj.set(
        "killGrace",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, this: This<Object<'js>>, val: Value<'js>| -> Result<Object<'js>> {
                state_grace.borrow_mut().kill_grace_ms =
                    Some(parse_nonneg_u64(&ctx, &val, "killGrace")?);
                Ok(this.0)
            },
        )?,
    )?;

    let s_max = Rc::clone(state_rc);
    obj.set(
        "maxOutputBytes",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, this: This<Object<'js>>, val: Value<'js>| -> Result<Object<'js>> {
                s_max.borrow_mut().max_output_bytes =
                    Some(parse_usize(&ctx, &val, "maxOutputBytes")?);
                Ok(this.0)
            },
        )?,
    )?;

    let s_args = Rc::clone(state_rc);
    obj.set(
        "toArgs",
        Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Array<'js>> {
            let st = s_args.borrow();
            let arr = Array::new(ctx.clone())?;
            arr.set(0, st.program.as_str())?;
            for (idx, a) in st.args.iter().enumerate() {
                arr.set(idx + 1, a.as_str())?;
            }
            Ok(arr)
        })?,
    )?;
    Ok(())
}

fn attach_command_exec_methods<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    state_rc: &Rc<RefCell<CmdState>>,
    env_ctx: &ExecEnvContext,
) -> Result<()> {
    let st_run = Rc::clone(state_rc);
    let ctx_run = env_ctx.clone();
    let run_sync_fn = Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Object<'js>> {
        let state = st_run.borrow().clone();
        run_sync_with(&ctx, &state, &ctx_run)
    })?;
    obj.set("runSync", run_sync_fn.clone())?;
    obj.set("run", wrap_async(ctx, run_sync_fn)?)?;

    let st_out = Rc::clone(state_rc);
    let ctx_out = env_ctx.clone();
    let out_sync_fn = Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Object<'js>> {
        let state = st_out.borrow().clone();
        output_sync_with(&ctx, &state, &ctx_out)
    })?;
    obj.set("outputSync", out_sync_fn.clone())?;
    obj.set("execSync", out_sync_fn.clone())?;
    let out_async = wrap_async(ctx, out_sync_fn)?;
    obj.set("output", out_async.clone())?;
    obj.set("exec", out_async)?;

    let st_spawn = Rc::clone(state_rc);
    let ctx_spawn = env_ctx.clone();
    obj.set(
        "spawn",
        Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Object<'js>> {
            let state = st_spawn.borrow().clone();
            spawn_with(&ctx, &state, &ctx_spawn)
        })?,
    )?;
    Ok(())
}

/// Attaches `cmd`, `run`, `runSync`, `output`, `outputSync`, and `spawn` onto `TaskContext`.
///
/// # Errors
///
/// Returns a `QuickJS` error if constructing any method binding fails.
pub fn attach_context_exec_methods<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    default_cwd: &Path,
    live_env: &Rc<RefCell<IndexMap<String, String>>>,
) -> Result<()> {
    let env_ctx = ExecEnvContext {
        default_cwd: default_cwd.to_path_buf(),
        live_env: Rc::clone(live_env),
        registry: CmdRegistry::new(),
    };

    let ctx_cmd = env_ctx.clone();
    obj.set(
        "cmd",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> Result<Object<'js>> {
                let state = parse_cmd_invocation(&ctx, &ctx_cmd.registry, &args.0)?;
                build_command_object(&ctx, state, &ctx_cmd)
            },
        )?,
    )?;

    let ctx_run = env_ctx.clone();
    let run_sync_fn = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> Result<Object<'js>> {
            let state = parse_cmd_invocation(&ctx, &ctx_run.registry, &args.0)?;
            run_sync_with(&ctx, &state, &ctx_run)
        },
    )?;
    obj.set("runSync", run_sync_fn.clone())?;
    obj.set("run", wrap_async(ctx, run_sync_fn)?)?;

    let ctx_out = env_ctx.clone();
    let output_sync_fn = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> Result<Object<'js>> {
            let state = parse_cmd_invocation(&ctx, &ctx_out.registry, &args.0)?;
            output_sync_with(&ctx, &state, &ctx_out)
        },
    )?;
    obj.set("outputSync", output_sync_fn.clone())?;
    obj.set("output", wrap_async(ctx, output_sync_fn)?)?;

    let ctx_spawn = env_ctx;
    obj.set(
        "spawn",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, args: Rest<Value<'js>>| -> Result<Object<'js>> {
                let state = parse_cmd_invocation(&ctx, &ctx_spawn.registry, &args.0)?;
                spawn_with(&ctx, &state, &ctx_spawn)
            },
        )?,
    )?;

    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{TaskContextBindings, TaskContextMeta, build_task_context_object};
    use std::collections::BTreeMap;

    fn run_js_with_task_ctx(cwd: &Path, script: &str) -> String {
        let rt = rquickjs::Runtime::new().unwrap();
        let ctx = rquickjs::Context::full(&rt).unwrap();

        let mut env_map = IndexMap::new();
        if let Ok(path) = std::env::var("PATH") {
            env_map.insert("PATH".to_owned(), path);
        }
        env_map.insert("TASK_VAR".to_owned(), "from_task".to_owned());
        env_map.insert("REMOVABLE".to_owned(), "to_remove".to_owned());

        let env = Rc::new(RefCell::new(env_map));
        let exported_env = Rc::new(RefCell::new(IndexMap::new()));
        let added_paths = Rc::new(RefCell::new(Vec::new()));
        let inputs = BTreeMap::new();
        let outputs = Rc::new(RefCell::new(BTreeMap::new()));
        let all_outputs = BTreeMap::new();
        let meta = TaskContextMeta {
            id: "exec_test".to_owned(),
            name: "exec_test".to_owned(),
            kind: "task".to_owned(),
            cwd: cwd.to_path_buf(),
            project_root: cwd.to_path_buf(),
            ..TaskContextMeta::default()
        };

        ctx.with(|ctx| {
            let bindings = TaskContextBindings {
                meta: &meta,
                env: &env,
                exported_env: &exported_env,
                added_paths: &added_paths,
                add_mask: None,
                state_bridge: None,
                inputs: &inputs,
                outputs: &outputs,
                all_outputs: &all_outputs,
            };
            let task_ctx = build_task_context_object(&ctx, &bindings).unwrap();
            ctx.globals().set("ctx", task_ctx).unwrap();
            let wrapped = format!(
                "globalThis.__done = false; globalThis.__err = null; globalThis.__res = ''; \
                 (async () => {{ {script} }})().then(v => {{ globalThis.__res = String(v ?? ''); globalThis.__done = true; }}, e => {{ globalThis.__err = e; globalThis.__done = true; }});"
            );
            ctx.eval::<(), _>(wrapped.as_str()).unwrap();
            ctx.drain_jobs().unwrap();
            let done: bool = ctx.eval("globalThis.__done").unwrap();
            assert!(done, "async JS script did not finish");
            let err_msg: Option<String> = ctx
                .eval("globalThis.__err ? String(globalThis.__err) + ' [' + (globalThis.__err.code || '') + ']' : null")
                .unwrap();
            if let Some(msg) = err_msg {
                panic!("JS threw error: {msg}");
            }
            ctx.eval("globalThis.__res").unwrap()
        })
    }

    #[cfg(unix)]
    #[test]
    fn ctx_output_and_run_inherit_cwd_and_live_env() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        let sub = work.join("sub");
        std::fs::create_dir_all(&sub).unwrap();

        let res = run_js_with_task_ctx(
            &work,
            r#"
            ctx.env.set("DYNAMIC_VAR", "42");
            const out1 = ctx.outputSync("/bin/sh", ["-c", "printf '%s|%s|%s' \"$(pwd)\" \"$TASK_VAR\" \"$DYNAMIC_VAR\""]).validate();
            const out2 = (await ctx.output(["/bin/sh", "-c", "printf '%s|%s' \"$TASK_VAR\" \"$DYNAMIC_VAR\""])).validate();
            const st1 = ctx.runSync("/bin/sh", ["-c", "test -d sub"], { stdout: "null", stderr: "null" });
            const st2 = await ctx.run("/bin/sh", ["-c", "exit 7"], { stdout: "null", stderr: "null" });
            return [out1.text(), out2.text(), String(st1.success), String(st2.code), String(st2.success)].join("::");
            "#,
        );
        let canon_work = std::fs::canonicalize(&work).unwrap();
        let expected = format!(
            "{}|from_task|42::from_task|42::true::7::false",
            canon_work.display()
        );
        assert_eq!(res, expected);
    }

    #[cfg(unix)]
    #[test]
    fn ctx_cmd_fluent_builder_env_controls_and_relative_cwd() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        let sub = work.join("sub");
        std::fs::create_dir_all(&sub).unwrap();

        let res = run_js_with_task_ctx(
            &work,
            r#"
            const built = ctx
              .cmd("/bin/sh")
              .arg("-c")
              .args(["printf '%s|%s|%s|%s' \"$(pwd)\" \"$TASK_VAR\" \"$OVERRIDE\" \"${REMOVABLE:-unset}\""])
              .cwd("sub")
              .env("OVERRIDE", "yes")
              .envRemove("REMOVABLE");
            const outSync = built.outputSync().validate();
            const outAsync = (await ctx.output(built)).validate();
            const cleared = ctx
              .cmd("/bin/sh", ["-c", "printf '%s' \"${TASK_VAR:-cleared}\""])
              .envClear()
              .outputSync();
            return [built.toArgs()[0], built.toArgs().length, outSync.text(), outAsync.text(), cleared.text()].join("::");
            "#,
        );
        let canon_sub = std::fs::canonicalize(&sub).unwrap();
        let expected = format!(
            "/bin/sh::3::{}|from_task|yes|unset::{}|from_task|yes|unset::cleared",
            canon_sub.display(),
            canon_sub.display()
        );
        assert_eq!(res, expected);
    }

    #[cfg(unix)]
    #[test]
    fn ctx_spawn_and_output_validate_errors() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path();

        let res = run_js_with_task_ctx(
            work,
            r#"
            const child = ctx.spawn("/bin/cat", { stdin: "piped", stdout: "piped" });
            const hasPid = child.pid > 0;
            await child.writeStdin("hello-spawn\n");
            child.closeStdin();
            const out = (await child.waitWithOutput()).validate();

            let nonZeroCode = "";
            let nonZeroExit = -1;
            try {
              ctx.outputSync("/bin/sh", ["-c", "echo boom >&2; exit 3"]).validate();
            } catch (e) {
              nonZeroCode = e.code;
              nonZeroExit = e.exitCode;
            }

            let notFoundCode = "";
            try {
              await ctx.run("/definitely/missing/vael_cmd_123");
            } catch (e) {
              notFoundCode = e.code;
            }

            const okPred = ctx.outputSync("/bin/sh", ["-c", "exit 2"]).validate(c => c === 2).code;
            return [String(hasPid), out.text().trim(), nonZeroCode, String(nonZeroExit), notFoundCode, String(okPred)].join("|");
            "#,
        );
        assert_eq!(
            res,
            "true|hello-spawn|VAEL_EXEC_NON_ZERO|3|VAEL_EXEC_NOT_FOUND|2"
        );
    }

    #[cfg(windows)]
    #[test]
    fn ctx_output_and_run_inherit_cwd_and_live_env_windows() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        let sub = work.join("sub");
        std::fs::create_dir_all(&sub).unwrap();

        let res = run_js_with_task_ctx(
            &work,
            r#"
            ctx.env.set("DYNAMIC_VAR", "42");
            const out1 = ctx.outputSync("cmd", ["/C", "echo %CD%^|%TASK_VAR%^|%DYNAMIC_VAR%"]).validate();
            const out2 = (await ctx.output(["cmd", "/C", "echo %TASK_VAR%^|%DYNAMIC_VAR%"])).validate();
            const st1 = ctx.runSync("cmd", ["/C", "if exist sub exit 0 else exit 1"], { stdout: "null", stderr: "null" });
            const st2 = await ctx.run("cmd", ["/C", "exit 7"], { stdout: "null", stderr: "null" });
            return [out1.text().trim(), out2.text().trim(), String(st1.success), String(st2.code), String(st2.success)].join("::");
            "#,
        );
        let parts: Vec<&str> = res.split("::").collect();
        assert_eq!(parts.len(), 5, "unexpected result format: {res}");
        let (got_cwd, got_tail) = parts[0].split_once('|').unwrap();
        assert_eq!(
            std::fs::canonicalize(Path::new(got_cwd)).unwrap(),
            std::fs::canonicalize(&work).unwrap()
        );
        assert_eq!(got_tail, "from_task|42");
        assert_eq!(parts[1..], ["from_task|42", "true", "7", "false"]);
    }

    #[cfg(windows)]
    #[test]
    fn ctx_cmd_fluent_builder_env_controls_and_relative_cwd_windows() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        let sub = work.join("sub");
        std::fs::create_dir_all(&sub).unwrap();

        let res = run_js_with_task_ctx(
            &work,
            r#"
            const built = ctx
              .cmd("cmd")
              .arg("/C")
              .args(["echo %CD%^|%TASK_VAR%^|%OVERRIDE%^|%REMOVABLE%"])
              .cwd("sub")
              .env("OVERRIDE", "yes")
              .envRemove("REMOVABLE");
            const outSync = built.outputSync().validate();
            const outAsync = (await ctx.output(built)).validate();
            return [built.toArgs()[0], String(built.toArgs().length), outSync.text().trim(), outAsync.text().trim()].join("::");
            "#,
        );
        let parts: Vec<&str> = res.split("::").collect();
        assert_eq!(parts.len(), 4, "unexpected result format: {res}");
        assert_eq!(parts[0], "cmd");
        assert_eq!(parts[1], "3");
        let expected_sub = std::fs::canonicalize(&sub).unwrap();
        for rendered in &parts[2..] {
            let (got_cwd, got_tail) = rendered.split_once('|').unwrap();
            assert_eq!(
                std::fs::canonicalize(Path::new(got_cwd)).unwrap(),
                expected_sub
            );
            assert_eq!(got_tail, "from_task|yes|%REMOVABLE%");
        }
    }

    #[cfg(windows)]
    #[test]
    fn ctx_spawn_and_output_validate_errors_windows() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path();

        let res = run_js_with_task_ctx(
            work,
            r#"
            const child = ctx.spawn("cmd", ["/C", "findstr", "^"], { stdin: "piped", stdout: "piped" });
            const hasPid = child.pid > 0;
            await child.writeStdin("hello-spawn\r\n");
            child.closeStdin();
            const out = (await child.waitWithOutput()).validate();

            let nonZeroCode = "";
            let nonZeroExit = -1;
            try {
              ctx.outputSync("cmd", ["/C", "echo boom 1>&2 & exit /b 3"]).validate();
            } catch (e) {
              nonZeroCode = e.code;
              nonZeroExit = e.exitCode;
            }

            let notFoundCode = "";
            try {
              await ctx.run("definitely_missing_vael_cmd_123.exe");
            } catch (e) {
              notFoundCode = e.code;
            }

            const okPred = ctx.outputSync("cmd", ["/C", "exit /b 2"]).validate(c => c === 2).code;
            return [String(hasPid), out.text().trim(), nonZeroCode, String(nonZeroExit), notFoundCode, String(okPred)].join("|");
            "#,
        );
        assert_eq!(
            res,
            "true|hello-spawn|VAEL_EXEC_NON_ZERO|3|VAEL_EXEC_NOT_FOUND|2"
        );
    }
}
