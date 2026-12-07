//! Reusable `vael:tasks` `QuickJS` host module (`task`, `job`, `getInput`, `setOutput`,
//! `getOutput`) and JS task/job definition parsers shared across Vaelhearth, `Vaelflow`,
//! and other `VaelJS` hosts.

#![forbid(unsafe_code)]

mod exec_ctx;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use indexmap::IndexMap;
use rquickjs::function::This;
use rquickjs::{Ctx, Function, Object, Persistent, Result, Value};
use vaelhearth_core::{
    Diagnostic, FORMAT_VERSION, JobDefinition, Project, ScheduleSpec, SourceSpan, StepDefinition,
    StrategyConfig, TaskAction, TaskDefinition, TaskHooks, TaskParameter, TaskParameterType,
};

/// Canonical module specifier for `vael:tasks`.
pub const SPECIFIER: &str = "vael:tasks";

/// Named exports exposed by `vael:tasks`.
pub const EXPORTS: &[&str] = &[
    "task",
    "job",
    "getInput",
    "setOutput",
    "getOutput",
    "exportEnv",
    "addPath",
    "addMask",
    "state",
];

/// Persistent `QuickJS` function root registry keyed by task name, step ID, or hook key.
pub type HandlerMap = Rc<RefCell<BTreeMap<String, Persistent<rquickjs::Function<'static>>>>>;

/// Callback invoked when a script registers a sensitive value mask (`addMask`).
pub type MaskCallback = Rc<dyn Fn(String)>;

/// Host bridge implemented by stateful project runners for DSC desired-state tracking.
#[allow(clippy::missing_errors_doc)]
pub trait StateHostBridge: Send + Sync {
    /// Reads one persisted key under `scope`.
    fn get(
        &self,
        scope: &str,
        key: &str,
    ) -> std::result::Result<Option<serde_json::Value>, Diagnostic>;

    /// Sets one key under `scope`.
    fn set(
        &self,
        scope: &str,
        key: &str,
        value: serde_json::Value,
    ) -> std::result::Result<(), Diagnostic>;

    /// Deletes one key under `scope`, returning whether it existed.
    fn delete(&self, scope: &str, key: &str) -> std::result::Result<bool, Diagnostic>;

    /// Returns all entries recorded under `scope`.
    fn get_all(
        &self,
        scope: &str,
    ) -> std::result::Result<BTreeMap<String, serde_json::Value>, Diagnostic>;

    /// Replaces all entries under `scope`.
    fn replace_all(
        &self,
        scope: &str,
        entries: BTreeMap<String, serde_json::Value>,
    ) -> std::result::Result<(), Diagnostic>;

    /// Clears all entries under `scope`.
    fn clear(&self, scope: &str) -> std::result::Result<(), Diagnostic>;

    /// Lists all recorded scope names (e.g. `default/task` or `default/job/task`).
    fn list_scopes(&self) -> std::result::Result<Vec<String>, Diagnostic>;
}

/// Shared state required by [`build_tasks_object`], [`parse_task_object`], and
/// [`parse_job_object`].
pub struct TasksModuleContext {
    pub evaluated_project: Rc<RefCell<Option<Project>>>,
    pub task_handlers: HandlerMap,
    pub step_handlers: HandlerMap,
    pub hook_handlers: HandlerMap,
    pub inputs: BTreeMap<String, String>,
    pub outputs: Rc<RefCell<BTreeMap<String, String>>>,
    pub exported_env: Rc<RefCell<IndexMap<String, String>>>,
    pub added_paths: Rc<RefCell<Vec<String>>>,
    pub add_mask: Option<MaskCallback>,
    pub state_bridge: Option<Arc<dyn StateHostBridge>>,
    pub state_scope: String,
    pub all_outputs: BTreeMap<String, BTreeMap<String, String>>,
}

/// Execution and identity metadata passed into JS `run(ctx)` and lifecycle hooks via `TaskContext`.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, Default)]
pub struct TaskContextMeta {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub description: Option<String>,
    pub help: Option<String>,
    pub needs: Vec<String>,
    pub uses: String,
    pub context: String,
    pub cwd: PathBuf,
    pub project_root: PathBuf,
    pub args: Vec<String>,
    pub force: bool,
    pub timeout: Option<u64>,
    pub allow_failure: bool,
    pub stateful: bool,
    pub state_scope: String,
    pub matrix: BTreeMap<String, String>,
    pub outcomes: BTreeMap<String, String>,
    pub has_failure: bool,
}

/// Bindings used to construct a `TaskContext` (`ctx`) JS object.
pub struct TaskContextBindings<'a> {
    pub meta: &'a TaskContextMeta,
    pub env: &'a Rc<RefCell<IndexMap<String, String>>>,
    pub exported_env: &'a Rc<RefCell<IndexMap<String, String>>>,
    pub added_paths: &'a Rc<RefCell<Vec<String>>>,
    pub add_mask: Option<MaskCallback>,
    pub state_bridge: Option<Arc<dyn StateHostBridge>>,
    pub inputs: &'a BTreeMap<String, String>,
    pub outputs: &'a Rc<RefCell<BTreeMap<String, String>>>,
    pub all_outputs: &'a BTreeMap<String, BTreeMap<String, String>>,
}

/// Builds the `TaskContext` (`ctx`) object passed to JS `run(ctx)` and lifecycle hooks.
///
/// # Errors
///
/// Returns a `QuickJS` error if constructing properties or function bindings fails.
pub fn build_task_context_object<'js>(
    ctx: &Ctx<'js>,
    bindings: &TaskContextBindings<'_>,
) -> Result<Object<'js>> {
    let meta = bindings.meta;
    let obj = Object::new(ctx.clone())?;
    assign_meta_fields(&obj, meta)?;
    let meta_obj = Object::new(ctx.clone())?;
    assign_meta_fields(&meta_obj, meta)?;
    obj.set("meta", meta_obj)?;
    obj.set("args", meta.args.clone())?;
    obj.set("env", build_env_context_object(ctx, bindings.env)?)?;
    obj.set("success", !meta.has_failure)?;
    obj.set("failure", meta.has_failure)?;
    obj.set("matrix", build_str_map_object(ctx, meta.matrix.iter())?)?;
    obj.set("outcomes", build_str_map_object(ctx, meta.outcomes.iter())?)?;
    obj.set("inputs", build_str_map_object(ctx, bindings.inputs.iter())?)?;
    let active_scope = if meta.state_scope.is_empty() {
        format!("{}/{}", meta.context, meta.name)
    } else {
        meta.state_scope.clone()
    };
    obj.set(
        "state",
        build_state_handle_object(ctx, active_scope, bindings.state_bridge.as_ref())?,
    )?;

    let outputs_obj = Object::new(ctx.clone())?;
    for (task_name, map) in bindings.all_outputs {
        outputs_obj.set(task_name.as_str(), build_str_map_object(ctx, map.iter())?)?;
    }
    obj.set("outputs", outputs_obj)?;

    attach_context_methods(ctx, &obj, bindings)?;
    let default_cwd = if meta.cwd.as_os_str().is_empty() {
        meta.project_root.as_path()
    } else {
        meta.cwd.as_path()
    };
    exec_ctx::attach_context_exec_methods(ctx, &obj, default_cwd, bindings.env)?;
    Ok(obj)
}

fn state_bridge_err(ctx: &Ctx<'_>, diag: &Diagnostic) -> rquickjs::Error {
    rquickjs::Exception::throw_message(ctx, &format!("[{}] {}", diag.code, diag.message))
}

fn require_state_bridge<'a>(
    ctx: &Ctx<'_>,
    bridge: Option<&'a Arc<dyn StateHostBridge>>,
) -> Result<&'a Arc<dyn StateHostBridge>> {
    bridge.ok_or_else(|| {
        rquickjs::Exception::throw_message(ctx, "task state store is unavailable in this context")
    })
}

fn json_to_js_value<'js>(ctx: &Ctx<'js>, val: &serde_json::Value) -> Result<Value<'js>> {
    let encoded = serde_json::to_string(val)
        .map_err(|e| rquickjs::Exception::throw_message(ctx, &e.to_string()))?;
    ctx.json_parse(encoded)
}

fn js_value_to_json<'js>(ctx: &Ctx<'js>, val: Value<'js>) -> Result<Option<serde_json::Value>> {
    if val.is_undefined() {
        return Ok(None);
    }
    let Some(s) = ctx.json_stringify(val)? else {
        return Ok(None);
    };
    let text = s.to_string()?;
    let parsed = serde_json::from_str(&text)
        .map_err(|e| rquickjs::Exception::throw_message(ctx, &e.to_string()))?;
    Ok(Some(parsed))
}

fn js_obj_to_json_map<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
) -> Result<BTreeMap<String, serde_json::Value>> {
    let mut map = BTreeMap::new();
    for prop in obj.props::<String, Value<'js>>() {
        let (k, v) = prop?;
        if let Some(parsed) = js_value_to_json(ctx, v)? {
            map.insert(k, parsed);
        }
    }
    Ok(map)
}

/// Builds a scoped JS `StateHandle` (`get`, `set`, `has`, `delete`, `all`, `save`, `merge`, `clear`, `scopes`, `forScope`).
///
/// # Errors
///
/// Returns a `QuickJS` error if constructing properties or methods fails.
pub fn build_state_handle_object<'js>(
    ctx: &Ctx<'js>,
    scope: String,
    bridge: Option<&Arc<dyn StateHostBridge>>,
) -> Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    obj.set("scope", scope.as_str())?;

    let b_get = bridge.cloned();
    let s_get = scope.clone();
    obj.set(
        "get",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, key: String| -> Result<Value<'js>> {
                let b = require_state_bridge(&ctx, b_get.as_ref())?;
                let found = b
                    .get(&s_get, &key)
                    .map_err(|d| state_bridge_err(&ctx, &d))?;
                match found {
                    Some(v) => json_to_js_value(&ctx, &v),
                    None => Ok(Value::new_undefined(ctx)),
                }
            },
        )?,
    )?;

    let b_set = bridge.cloned();
    let s_set = scope.clone();
    obj.set(
        "set",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, key: String, val: Value<'js>| -> Result<()> {
                let b = require_state_bridge(&ctx, b_set.as_ref())?;
                match js_value_to_json(&ctx, val)? {
                    Some(v) => b
                        .set(&s_set, &key, v)
                        .map_err(|d| state_bridge_err(&ctx, &d)),
                    None => b
                        .delete(&s_set, &key)
                        .map(|_| ())
                        .map_err(|d| state_bridge_err(&ctx, &d)),
                }
            },
        )?,
    )?;

    let b_has = bridge.cloned();
    let s_has = scope.clone();
    obj.set(
        "has",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, key: String| -> Result<bool> {
                let b = require_state_bridge(&ctx, b_has.as_ref())?;
                Ok(b.get(&s_has, &key)
                    .map_err(|d| state_bridge_err(&ctx, &d))?
                    .is_some())
            },
        )?,
    )?;

    let b_del = bridge.cloned();
    let s_del = scope.clone();
    obj.set(
        "delete",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, key: String| -> Result<bool> {
                let b = require_state_bridge(&ctx, b_del.as_ref())?;
                b.delete(&s_del, &key)
                    .map_err(|d| state_bridge_err(&ctx, &d))
            },
        )?,
    )?;

    let b_all = bridge.cloned();
    let s_all = scope.clone();
    obj.set(
        "all",
        Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Object<'js>> {
            let b = require_state_bridge(&ctx, b_all.as_ref())?;
            let entries = b.get_all(&s_all).map_err(|d| state_bridge_err(&ctx, &d))?;
            let out = Object::new(ctx.clone())?;
            for (k, v) in &entries {
                out.set(k.as_str(), json_to_js_value(&ctx, v)?)?;
            }
            Ok(out)
        })?,
    )?;

    attach_state_bulk_methods(ctx, &obj, scope, bridge)?;
    Ok(obj)
}

fn attach_state_bulk_methods<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    scope: String,
    bridge: Option<&Arc<dyn StateHostBridge>>,
) -> Result<()> {
    let b_save = bridge.cloned();
    let s_save = scope.clone();
    obj.set(
        "save",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, entries: Object<'js>| -> Result<()> {
                let b = require_state_bridge(&ctx, b_save.as_ref())?;
                let map = js_obj_to_json_map(&ctx, &entries)?;
                b.replace_all(&s_save, map)
                    .map_err(|d| state_bridge_err(&ctx, &d))
            },
        )?,
    )?;

    let b_merge = bridge.cloned();
    let s_merge = scope.clone();
    obj.set(
        "merge",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, entries: Object<'js>| -> Result<()> {
                let b = require_state_bridge(&ctx, b_merge.as_ref())?;
                let map = js_obj_to_json_map(&ctx, &entries)?;
                for (k, v) in map {
                    b.set(&s_merge, &k, v)
                        .map_err(|d| state_bridge_err(&ctx, &d))?;
                }
                Ok(())
            },
        )?,
    )?;

    let b_clr = bridge.cloned();
    let s_clr = scope;
    obj.set(
        "clear",
        Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<()> {
            let b = require_state_bridge(&ctx, b_clr.as_ref())?;
            b.clear(&s_clr).map_err(|d| state_bridge_err(&ctx, &d))
        })?,
    )?;

    let b_scopes = bridge.cloned();
    obj.set(
        "scopes",
        Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Vec<String>> {
            let b = require_state_bridge(&ctx, b_scopes.as_ref())?;
            b.list_scopes().map_err(|d| state_bridge_err(&ctx, &d))
        })?,
    )?;

    let b_for = bridge.cloned();
    obj.set(
        "forScope",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, custom_scope: String| -> Result<Object<'js>> {
                build_state_handle_object(&ctx, custom_scope, b_for.as_ref())
            },
        )?,
    )?;
    Ok(())
}

fn build_str_map_object<'js, 'a>(
    ctx: &Ctx<'js>,
    entries: impl Iterator<Item = (&'a String, &'a String)>,
) -> Result<Object<'js>> {
    let map_obj = Object::new(ctx.clone())?;
    for (k, v) in entries {
        map_obj.set(k.as_str(), v.as_str())?;
    }
    Ok(map_obj)
}

fn attach_context_methods<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    bindings: &TaskContextBindings<'_>,
) -> Result<()> {
    let inputs_get = bindings.inputs.clone();
    obj.set(
        "getInput",
        Function::new(ctx.clone(), move |name: String| -> Option<String> {
            inputs_get.get(&name).cloned()
        })?,
    )?;

    let outputs_set = Rc::clone(bindings.outputs);
    obj.set(
        "setOutput",
        Function::new(ctx.clone(), move |name: String, value: String| {
            outputs_set.borrow_mut().insert(name, value);
        })?,
    )?;

    let all_outputs_get = bindings.all_outputs.clone();
    obj.set(
        "getOutput",
        Function::new(
            ctx.clone(),
            move |task_name: String, key: String| -> Option<String> {
                all_outputs_get
                    .get(&task_name)
                    .and_then(|map| map.get(&key))
                    .cloned()
            },
        )?,
    )?;

    let env_export = Rc::clone(bindings.exported_env);
    obj.set(
        "exportEnv",
        Function::new(ctx.clone(), move |key: String, value: String| {
            env_export.borrow_mut().insert(key, value);
        })?,
    )?;

    let paths_add = Rc::clone(bindings.added_paths);
    obj.set(
        "addPath",
        Function::new(ctx.clone(), move |dir: String| {
            if !dir.trim().is_empty() {
                paths_add.borrow_mut().push(dir);
            }
        })?,
    )?;

    let mask_cb = bindings.add_mask.clone();
    obj.set(
        "addMask",
        Function::new(ctx.clone(), move |secret: String| {
            if let Some(cb) = &mask_cb {
                cb(secret);
            }
        })?,
    )?;
    Ok(())
}

fn assign_meta_fields(target: &Object<'_>, meta: &TaskContextMeta) -> Result<()> {
    target.set("id", meta.id.as_str())?;
    target.set("name", meta.name.as_str())?;
    target.set("kind", meta.kind.as_str())?;
    target.set("description", meta.description.as_deref())?;
    target.set("desc", meta.description.as_deref())?;
    target.set("help", meta.help.as_deref())?;
    target.set("needs", meta.needs.clone())?;
    target.set("uses", meta.uses.as_str())?;
    target.set("context", meta.context.as_str())?;
    target.set("cwd", meta.cwd.to_string_lossy().as_ref())?;
    target.set("projectRoot", meta.project_root.to_string_lossy().as_ref())?;
    target.set("force", meta.force)?;
    target.set("timeout", meta.timeout)?;
    target.set("allowFailure", meta.allow_failure)?;
    target.set("stateful", meta.stateful)?;
    target.set("stateScope", meta.state_scope.as_str())?;
    Ok(())
}

fn build_env_context_object<'js>(
    ctx: &Ctx<'js>,
    env: &Rc<RefCell<IndexMap<String, String>>>,
) -> Result<Object<'js>> {
    let env_obj = Object::new(ctx.clone())?;
    for (k, v) in env.borrow().iter() {
        env_obj.set(k.as_str(), v.as_str())?;
    }

    let proto = Object::new(ctx.clone())?;
    let env_get = Rc::clone(env);
    proto.set(
        "get",
        Function::new(ctx.clone(), move |key: String| -> Option<String> {
            env_get.borrow().get(&key).cloned()
        })?,
    )?;
    let env_set = Rc::clone(env);
    proto.set(
        "set",
        Function::new(
            ctx.clone(),
            move |this: This<Object<'_>>, key: String, value: String| {
                let _ = this.0.set(key.as_str(), value.as_str());
                env_set.borrow_mut().insert(key, value);
            },
        )?,
    )?;
    let env_has = Rc::clone(env);
    proto.set(
        "has",
        Function::new(ctx.clone(), move |key: String| -> bool {
            env_has.borrow().contains_key(&key)
        })?,
    )?;
    let env_all = Rc::clone(env);
    proto.set(
        "all",
        Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Object<'js>> {
            let out = Object::new(ctx)?;
            for (k, v) in env_all.borrow().iter() {
                out.set(k.as_str(), v.as_str())?;
            }
            Ok(out)
        })?,
    )?;
    env_obj.set_prototype(Some(&proto))?;
    Ok(env_obj)
}

/// Builds the frozen JS export object for `vael:tasks`.
///
/// # Errors
///
/// Returns a `QuickJS` error if constructing properties or function bindings fails.
pub fn build_tasks_object<'js>(ctx: &Ctx<'js>, state: &TasksModuleContext) -> Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;

    let proj_task = Rc::clone(&state.evaluated_project);
    let task_handlers = Rc::clone(&state.task_handlers);
    let hook_handlers_task = Rc::clone(&state.hook_handlers);
    obj.set(
        "task",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, name: String, def: Object<'js>| -> Result<()> {
                let parsed =
                    parse_task_object(&ctx, &task_handlers, &hook_handlers_task, &name, &def)?;
                let mut guard = proj_task.borrow_mut();
                let project = guard.get_or_insert_with(|| Project {
                    format_version: FORMAT_VERSION,
                    ..Project::default()
                });
                project.tasks.insert(name, parsed);
                Ok(())
            },
        )?,
    )?;

    let proj_job = Rc::clone(&state.evaluated_project);
    let step_handlers = Rc::clone(&state.step_handlers);
    let hook_handlers_job = Rc::clone(&state.hook_handlers);
    obj.set(
        "job",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, name: String, def: Object<'js>| -> Result<()> {
                let parsed =
                    parse_job_object(&ctx, &step_handlers, &hook_handlers_job, &name, &def)?;
                let mut guard = proj_job.borrow_mut();
                let project = guard.get_or_insert_with(|| Project {
                    format_version: FORMAT_VERSION,
                    ..Project::default()
                });
                project.jobs.insert(name, parsed);
                Ok(())
            },
        )?,
    )?;

    attach_tasks_io_and_state(ctx, &obj, state)?;

    Ok(obj)
}

fn attach_tasks_io_and_state<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    state: &TasksModuleContext,
) -> Result<()> {
    let inputs = state.inputs.clone();
    obj.set(
        "getInput",
        Function::new(ctx.clone(), move |name: String| -> Option<String> {
            inputs.get(&name).cloned()
        })?,
    )?;

    let outputs_set = Rc::clone(&state.outputs);
    obj.set(
        "setOutput",
        Function::new(ctx.clone(), move |name: String, value: String| {
            outputs_set.borrow_mut().insert(name, value);
        })?,
    )?;

    let all_outputs = state.all_outputs.clone();
    obj.set(
        "getOutput",
        Function::new(
            ctx.clone(),
            move |task_name: String, key: String| -> Option<String> {
                all_outputs
                    .get(&task_name)
                    .and_then(|map| map.get(&key))
                    .cloned()
            },
        )?,
    )?;

    let env_export = Rc::clone(&state.exported_env);
    obj.set(
        "exportEnv",
        Function::new(ctx.clone(), move |key: String, value: String| {
            env_export.borrow_mut().insert(key, value);
        })?,
    )?;

    let paths_add = Rc::clone(&state.added_paths);
    obj.set(
        "addPath",
        Function::new(ctx.clone(), move |dir: String| {
            if !dir.trim().is_empty() {
                paths_add.borrow_mut().push(dir);
            }
        })?,
    )?;

    let mask_cb = state.add_mask.clone();
    obj.set(
        "addMask",
        Function::new(ctx.clone(), move |secret: String| {
            if let Some(cb) = &mask_cb {
                cb(secret);
            }
        })?,
    )?;

    let mod_scope = if state.state_scope.is_empty() {
        "default".to_owned()
    } else {
        state.state_scope.clone()
    };
    obj.set(
        "state",
        build_state_handle_object(ctx, mod_scope, state.state_bridge.as_ref())?,
    )?;

    Ok(())
}

/// Parses a JS task definition object and stores inline JS `run()` and lifecycle hook callbacks.
///
/// # Errors
///
/// Returns a `QuickJS` error if property extraction fails.
pub fn parse_task_object<'js>(
    ctx: &Ctx<'js>,
    task_handlers: &HandlerMap,
    hook_handlers: &HandlerMap,
    name: &str,
    task_obj: &Object<'js>,
) -> Result<TaskDefinition> {
    let uses = task_obj
        .get::<_, Option<String>>("use")
        .unwrap_or(None)
        .or_else(|| task_obj.get::<_, Option<String>>("uses").unwrap_or(None));
    let run_val: Option<Value<'js>> = task_obj.get("run").unwrap_or(None);

    let mut js_handler = false;
    let mut run_str = None;
    if let Some(val) = run_val {
        if let Some(func) = val.as_function() {
            js_handler = true;
            let saved = Persistent::save(ctx, func.clone());
            task_handlers.borrow_mut().insert(name.to_owned(), saved);
        } else if let Some(s) = val.as_string() {
            run_str = Some(s.to_string()?);
        }
    }

    let env = read_string_map(task_obj.get("env").unwrap_or(None));
    let with = read_string_map(task_obj.get("with").unwrap_or(None));
    let action =
        if uses.is_some() || run_str.is_some() || js_handler || !env.is_empty() || !with.is_empty()
        {
            Some(TaskAction {
                uses: if js_handler {
                    Some("vaeljs".to_owned())
                } else {
                    uses
                },
                run: run_str,
                args: task_obj.get("args").unwrap_or_default(),
                cwd: task_obj.get("cwd").unwrap_or(None),
                env,
                dotenv: Vec::new(),
                with,
                js_handler,
            })
        } else {
            None
        };

    let before: Vec<String> = task_obj.get("before").unwrap_or_default();
    let after: Vec<String> = task_obj.get("after").unwrap_or_default();
    let description = task_obj
        .get::<_, Option<String>>("desc")
        .unwrap_or(None)
        .or_else(|| task_obj.get("description").unwrap_or(None));
    let parameters = parse_task_inputs(task_obj);

    let (if_condition, js_if_hook) = parse_js_condition_field(
        ctx,
        hook_handlers,
        &format!("task:{name}:if"),
        task_obj,
        "if",
    )?;
    let (force, js_force_hook) = parse_js_condition_field(
        ctx,
        hook_handlers,
        &format!("task:{name}:force"),
        task_obj,
        "force",
    )?;
    let (timeout, js_timeout_hook) = parse_js_timeout_field(
        ctx,
        hook_handlers,
        &format!("task:{name}:timeout"),
        task_obj,
    )?;

    Ok(TaskDefinition {
        id: task_obj.get("id").unwrap_or(None),
        name: task_obj.get("name").unwrap_or(None),
        description,
        help: task_obj.get("help").unwrap_or(None),
        action,
        needs: task_obj.get("needs").unwrap_or_default(),
        hooks: TaskHooks { before, after },
        extends: task_obj.get("extends").unwrap_or(None),
        template: task_obj.get("template").unwrap_or(false),
        stateful: task_obj
            .get::<_, Option<bool>>("state")
            .unwrap_or(None)
            .or_else(|| task_obj.get("stateful").unwrap_or(None))
            .unwrap_or(false),
        parameters,
        outputs: IndexMap::new(),
        if_condition,
        force,
        timeout,
        js_if_hook,
        js_force_hook,
        js_timeout_hook,
        strategy: parse_js_strategy(task_obj),
        allow_failure: task_obj
            .get::<_, Option<bool>>("allowFailure")
            .unwrap_or(None)
            .or_else(|| task_obj.get("allow_failure").unwrap_or(None))
            .unwrap_or(false),
        schedule: parse_js_schedule(task_obj),
        capabilities: task_obj.get("capabilities").unwrap_or_default(),
        source: SourceSpan::new("vaelenv.ts", 1, 1),
    })
}

/// Parses a JS job definition object and stores inline JS step `run()` and lifecycle hook callbacks.
///
/// # Errors
///
/// Returns a `QuickJS` error if property extraction fails.
pub fn parse_job_object<'js>(
    ctx: &Ctx<'js>,
    step_handlers: &HandlerMap,
    hook_handlers: &HandlerMap,
    job_name: &str,
    job_obj: &Object<'js>,
) -> Result<JobDefinition> {
    let mut steps = Vec::new();
    if let Ok(Some(arr)) = job_obj.get::<_, Option<rquickjs::Array<'js>>>("steps") {
        for (idx, item) in arr.iter::<Value<'js>>().enumerate() {
            let item = item?;
            if let Some(task_name) = item.as_string() {
                steps.push(StepDefinition {
                    task: Some(task_name.to_string()?),
                    ..StepDefinition::default()
                });
            } else if let Some(s_obj) = item.as_object() {
                steps.push(parse_step_object(
                    ctx,
                    step_handlers,
                    hook_handlers,
                    job_name,
                    idx,
                    s_obj,
                )?);
            }
        }
    }

    let env = read_string_map(job_obj.get("env").unwrap_or(None));
    let description = job_obj
        .get::<_, Option<String>>("desc")
        .unwrap_or(None)
        .or_else(|| job_obj.get("description").unwrap_or(None));
    let (if_condition, js_if_hook) = parse_js_condition_field(
        ctx,
        hook_handlers,
        &format!("job:{job_name}:if"),
        job_obj,
        "if",
    )?;
    let (force, js_force_hook) = parse_js_condition_field(
        ctx,
        hook_handlers,
        &format!("job:{job_name}:force"),
        job_obj,
        "force",
    )?;
    let (timeout, js_timeout_hook) = parse_js_timeout_field(
        ctx,
        hook_handlers,
        &format!("job:{job_name}:timeout"),
        job_obj,
    )?;

    Ok(JobDefinition {
        id: job_obj.get("id").unwrap_or(None),
        name: job_obj.get("name").unwrap_or(None),
        description,
        help: job_obj.get("help").unwrap_or(None),
        parameters: parse_task_inputs(job_obj),
        needs: job_obj.get("needs").unwrap_or_default(),
        steps,
        env,
        dotenv: Vec::new(),
        if_condition,
        force,
        timeout,
        js_if_hook,
        js_force_hook,
        js_timeout_hook,
        strategy: parse_js_strategy(job_obj),
        cwd: job_obj.get("cwd").unwrap_or(None),
        schedule: parse_js_schedule(job_obj),
        source: SourceSpan::new("vaelenv.ts", 1, 1),
    })
}

/// Parses an optional `schedule` / `cron` property from a JS task or job object.
#[must_use]
pub fn parse_js_schedule<'js>(obj: &Object<'js>) -> Option<ScheduleSpec> {
    let val: Value<'js> = obj
        .get::<_, Option<Value<'js>>>("schedule")
        .unwrap_or(None)
        .or_else(|| obj.get::<_, Option<Value<'js>>>("cron").unwrap_or(None))?;
    if let Some(s) = val.as_string() {
        let cron = s.to_string().ok()?;
        return Some(ScheduleSpec {
            cron,
            timezone: None,
            enabled: true,
            args: Vec::new(),
            env: IndexMap::new(),
            source: SourceSpan::new("vaelenv.ts", 1, 1),
        });
    }
    let detail = val.as_object()?;
    let cron: String = detail.get("cron").ok()?;
    let env = read_string_map(detail.get("env").unwrap_or(None));
    Some(ScheduleSpec {
        cron,
        timezone: detail.get("timezone").unwrap_or(None),
        enabled: detail.get("enabled").unwrap_or(true),
        args: detail.get("args").unwrap_or_default(),
        env,
        source: SourceSpan::new("vaelenv.ts", 1, 1),
    })
}

fn parse_step_object<'js>(
    ctx: &Ctx<'js>,
    step_handlers: &HandlerMap,
    hook_handlers: &HandlerMap,
    job_name: &str,
    idx: usize,
    s_obj: &Object<'js>,
) -> Result<StepDefinition> {
    let step_id: Option<String> = s_obj.get("id").unwrap_or(None);
    let step_key = step_id
        .clone()
        .unwrap_or_else(|| format!("{job_name}:step:{}", idx + 1));
    let uses = s_obj
        .get::<_, Option<String>>("use")
        .unwrap_or(None)
        .or_else(|| s_obj.get::<_, Option<String>>("uses").unwrap_or(None));
    let run_val: Option<Value<'js>> = s_obj.get("run").unwrap_or(None);
    let mut js_handler = false;
    let mut run_str = None;
    if let Some(val) = run_val {
        if let Some(func) = val.as_function() {
            js_handler = true;
            let saved = Persistent::save(ctx, func.clone());
            step_handlers.borrow_mut().insert(step_key.clone(), saved);
        } else if let Some(s) = val.as_string() {
            run_str = Some(s.to_string()?);
        }
    }
    let (if_condition, js_if_hook) = parse_js_condition_field(
        ctx,
        hook_handlers,
        &format!("step:{step_key}:if"),
        s_obj,
        "if",
    )?;
    let (force, js_force_hook) = parse_js_condition_field(
        ctx,
        hook_handlers,
        &format!("step:{step_key}:force"),
        s_obj,
        "force",
    )?;
    let (timeout, js_timeout_hook) = parse_js_timeout_field(
        ctx,
        hook_handlers,
        &format!("step:{step_key}:timeout"),
        s_obj,
    )?;
    let env = read_string_map(s_obj.get("env").unwrap_or(None));
    Ok(StepDefinition {
        id: step_id,
        name: s_obj.get("name").unwrap_or(None),
        task: s_obj.get("task").unwrap_or(None),
        run: run_str,
        uses: if js_handler {
            Some("vaeljs".to_owned())
        } else {
            uses
        },
        env,
        cwd: s_obj.get("cwd").unwrap_or(None),
        if_condition,
        force,
        timeout,
        js_if_hook,
        js_force_hook,
        js_timeout_hook,
        allow_failure: s_obj
            .get::<_, Option<bool>>("allowFailure")
            .unwrap_or(None)
            .or_else(|| s_obj.get("allow_failure").unwrap_or(None))
            .unwrap_or(false),
        stateful: s_obj
            .get::<_, Option<bool>>("state")
            .unwrap_or(None)
            .or_else(|| s_obj.get("stateful").unwrap_or(None))
            .unwrap_or(false),
        js_handler,
    })
}

fn parse_js_condition_field<'js>(
    ctx: &Ctx<'js>,
    hook_handlers: &HandlerMap,
    hook_key: &str,
    obj: &Object<'js>,
    field: &str,
) -> Result<(Option<String>, Option<String>)> {
    let Some(val) = obj.get::<_, Option<Value<'js>>>(field).ok().flatten() else {
        return Ok((None, None));
    };
    if val.is_undefined() || val.is_null() {
        return Ok((None, None));
    }
    if let Some(func) = val.as_function() {
        let saved = Persistent::save(ctx, func.clone());
        hook_handlers
            .borrow_mut()
            .insert(hook_key.to_owned(), saved);
        return Ok((None, Some(hook_key.to_owned())));
    }
    if let Some(s) = val.as_string() {
        return Ok((Some(s.to_string()?), None));
    }
    if let Some(b) = val.as_bool() {
        return Ok((Some(if b { "true" } else { "false" }.to_owned()), None));
    }
    Err(rquickjs::Exception::throw_type(
        ctx,
        &format!("`{field}` must be a string, boolean, or function"),
    ))
}

fn parse_js_timeout_field<'js>(
    ctx: &Ctx<'js>,
    hook_handlers: &HandlerMap,
    hook_key: &str,
    obj: &Object<'js>,
) -> Result<(Option<u64>, Option<String>)> {
    let Some(val) = obj.get::<_, Option<Value<'js>>>("timeout").ok().flatten() else {
        return Ok((None, None));
    };
    if val.is_undefined() || val.is_null() {
        return Ok((None, None));
    }
    if let Some(func) = val.as_function() {
        let saved = Persistent::save(ctx, func.clone());
        hook_handlers
            .borrow_mut()
            .insert(hook_key.to_owned(), saved);
        return Ok((None, Some(hook_key.to_owned())));
    }
    if let Some(n) = val.as_int()
        && let Ok(secs) = u64::try_from(n)
    {
        return Ok((Some(secs), None));
    }
    if let Some(f) = val.as_float()
        && f.is_finite()
        && f >= 0.0
    {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let secs = f.round() as u64;
        return Ok((Some(secs), None));
    }
    if let Some(s) = val.as_string() {
        let raw = s.to_string()?;
        if let Ok(secs) = raw.trim().parse::<u64>() {
            return Ok((Some(secs), None));
        }
    }
    Err(rquickjs::Exception::throw_type(
        ctx,
        "`timeout` must be a non-negative integer or function",
    ))
}

fn parse_js_strategy(obj: &Object<'_>) -> Option<StrategyConfig> {
    let strat_obj = obj.get::<_, Option<Object<'_>>>("strategy").ok().flatten();
    let shorthand = obj.get::<_, Option<Object<'_>>>("matrix").ok().flatten();
    if strat_obj.is_none() && shorthand.is_none() {
        return None;
    }
    let fail_fast = strat_obj
        .as_ref()
        .and_then(|s| {
            s.get::<_, Option<bool>>("failFast")
                .ok()
                .flatten()
                .or_else(|| s.get::<_, Option<bool>>("fail_fast").ok().flatten())
        })
        .unwrap_or(true);
    let max_parallel = strat_obj.as_ref().and_then(|s| {
        s.get::<_, Option<usize>>("maxParallel")
            .ok()
            .flatten()
            .or_else(|| s.get::<_, Option<usize>>("max_parallel").ok().flatten())
    });
    let matrix_obj = strat_obj
        .as_ref()
        .and_then(|s| s.get::<_, Option<Object<'_>>>("matrix").ok().flatten())
        .or(shorthand);

    let mut matrix = IndexMap::new();
    if let Some(m_obj) = matrix_obj {
        for (axis, val) in m_obj.props::<String, Value<'_>>().flatten() {
            if let Some(arr) = val.as_array() {
                let items: Vec<String> = arr
                    .iter::<Value<'_>>()
                    .flatten()
                    .filter_map(|v| js_scalar_to_string(&v))
                    .collect();
                matrix.insert(axis, items);
            }
        }
    }
    Some(StrategyConfig {
        matrix,
        fail_fast,
        max_parallel,
    })
}

fn read_string_map(obj: Option<Object<'_>>) -> IndexMap<String, String> {
    let mut map = IndexMap::new();
    if let Some(obj) = obj {
        for (k, v) in obj.props::<String, String>().flatten() {
            map.insert(k, v);
        }
    }
    map
}

fn parse_task_inputs(task_obj: &Object<'_>) -> Vec<TaskParameter> {
    let mut out = Vec::new();
    if let Ok(Some(arr)) = task_obj.get::<_, Option<rquickjs::Array<'_>>>("parameters") {
        for obj in arr.iter::<Object<'_>>().flatten() {
            if let Some(param) = parse_param_object(None, &obj) {
                push_unique_param(&mut out, param);
            }
        }
    }
    let Some(inputs_val) = task_obj
        .get::<_, Option<Value<'_>>>("inputs")
        .ok()
        .flatten()
    else {
        return out;
    };
    if let Some(arr) = inputs_val.as_array() {
        for obj in arr.iter::<Object<'_>>().flatten() {
            if let Some(param) = parse_param_object(None, &obj) {
                push_unique_param(&mut out, param);
            }
        }
    } else if let Some(map_obj) = inputs_val.as_object() {
        for (key, val) in map_obj.props::<String, Value<'_>>().flatten() {
            let param = if let Some(detail) = val.as_object()
                && !val.is_array()
                && !val.is_function()
            {
                parse_param_object(Some(key), detail)
            } else {
                js_scalar_to_string(&val).map(|default_val| {
                    let kind = if val.is_bool() {
                        TaskParameterType::Bool
                    } else if val.is_int() {
                        TaskParameterType::Int
                    } else {
                        TaskParameterType::String
                    };
                    TaskParameter {
                        name: key,
                        kind,
                        required: false,
                        default: Some(default_val),
                        description: None,
                        ..TaskParameter::default()
                    }
                })
            };
            if let Some(p) = param {
                push_unique_param(&mut out, p);
            }
        }
    }
    out
}

fn parse_param_object(explicit_name: Option<String>, obj: &Object<'_>) -> Option<TaskParameter> {
    let name = explicit_name.or_else(|| obj.get("name").ok())?;
    let kind_str: Option<String> = obj.get("type").unwrap_or(None);
    let kind = match kind_str.as_deref() {
        Some("bool" | "boolean") => TaskParameterType::Bool,
        Some("int" | "integer") => TaskParameterType::Int,
        _ => TaskParameterType::String,
    };
    let default = obj
        .get::<_, Option<Value<'_>>>("default")
        .ok()
        .flatten()
        .and_then(|v| js_scalar_to_string(&v));
    let description = obj
        .get::<_, Option<String>>("desc")
        .unwrap_or(None)
        .or_else(|| obj.get("description").unwrap_or(None));
    let long = obj
        .get::<_, Option<String>>("long")
        .unwrap_or(None)
        .map(|l| l.trim_start_matches('-').to_owned())
        .filter(|l| !l.is_empty());
    let short = obj
        .get::<_, Option<String>>("short")
        .unwrap_or(None)
        .and_then(|s| s.trim().trim_start_matches('-').chars().next());
    let position = obj.get::<_, Option<usize>>("position").unwrap_or(None);
    let repeatable = obj
        .get::<_, Option<bool>>("repeatable")
        .unwrap_or(None)
        .unwrap_or(false);
    let selection = obj
        .get::<_, Option<rquickjs::Array<'_>>>("selection")
        .ok()
        .flatten()
        .or_else(|| {
            obj.get::<_, Option<rquickjs::Array<'_>>>("choices")
                .ok()
                .flatten()
        })
        .map_or_default(|arr| {
            arr.iter::<Value<'_>>()
                .flatten()
                .filter_map(|v| js_scalar_to_string(&v))
                .collect()
        });
    Some(TaskParameter {
        name,
        kind,
        required: obj.get("required").unwrap_or(false),
        default,
        description,
        long,
        short,
        position,
        repeatable,
        selection,
    })
}

fn js_scalar_to_string(val: &Value<'_>) -> Option<String> {
    if let Some(s) = val.as_string() {
        s.to_string().ok()
    } else if let Some(b) = val.as_bool() {
        Some(b.to_string())
    } else if let Some(n) = val.as_int() {
        Some(n.to_string())
    } else {
        val.as_float().map(|f| f.to_string())
    }
}

fn push_unique_param(params: &mut Vec<TaskParameter>, param: TaskParameter) {
    if params.iter().all(|p| p.name != param.name) {
        params.push(param);
    }
}

#[cfg(test)]
mod tests {
    use rquickjs::{Context, Runtime};

    use super::*;

    use std::sync::Mutex;

    #[derive(Default)]
    struct MockStateBridge {
        scopes: Mutex<BTreeMap<String, BTreeMap<String, serde_json::Value>>>,
    }

    impl StateHostBridge for MockStateBridge {
        fn get(
            &self,
            scope: &str,
            key: &str,
        ) -> std::result::Result<Option<serde_json::Value>, Diagnostic> {
            Ok(self
                .scopes
                .lock()
                .unwrap()
                .get(scope)
                .and_then(|m| m.get(key))
                .cloned())
        }

        fn set(
            &self,
            scope: &str,
            key: &str,
            value: serde_json::Value,
        ) -> std::result::Result<(), Diagnostic> {
            self.scopes
                .lock()
                .unwrap()
                .entry(scope.to_owned())
                .or_default()
                .insert(key.to_owned(), value);
            Ok(())
        }

        fn delete(&self, scope: &str, key: &str) -> std::result::Result<bool, Diagnostic> {
            Ok(self
                .scopes
                .lock()
                .unwrap()
                .get_mut(scope)
                .and_then(|m| m.remove(key))
                .is_some())
        }

        fn get_all(
            &self,
            scope: &str,
        ) -> std::result::Result<BTreeMap<String, serde_json::Value>, Diagnostic> {
            Ok(self
                .scopes
                .lock()
                .unwrap()
                .get(scope)
                .cloned()
                .unwrap_or_default())
        }

        fn replace_all(
            &self,
            scope: &str,
            entries: BTreeMap<String, serde_json::Value>,
        ) -> std::result::Result<(), Diagnostic> {
            self.scopes
                .lock()
                .unwrap()
                .insert(scope.to_owned(), entries);
            Ok(())
        }

        fn clear(&self, scope: &str) -> std::result::Result<(), Diagnostic> {
            self.scopes.lock().unwrap().remove(scope);
            Ok(())
        }

        fn list_scopes(&self) -> std::result::Result<Vec<String>, Diagnostic> {
            Ok(self.scopes.lock().unwrap().keys().cloned().collect())
        }
    }

    #[test]
    fn tasks_module_registers_tasks_jobs_inputs_and_outputs() {
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();

        let masks = Rc::new(RefCell::new(Vec::<String>::new()));
        let masks_cb = Rc::clone(&masks);
        let state_bridge: Arc<dyn StateHostBridge> = Arc::new(MockStateBridge::default());
        let state = TasksModuleContext {
            evaluated_project: Rc::new(RefCell::new(None)),
            task_handlers: Rc::new(RefCell::new(BTreeMap::new())),
            step_handlers: Rc::new(RefCell::new(BTreeMap::new())),
            hook_handlers: Rc::new(RefCell::new(BTreeMap::new())),
            inputs: BTreeMap::from([("env".to_owned(), "staging".to_owned())]),
            outputs: Rc::new(RefCell::new(BTreeMap::new())),
            exported_env: Rc::new(RefCell::new(IndexMap::new())),
            added_paths: Rc::new(RefCell::new(Vec::new())),
            add_mask: Some(Rc::new(move |s| masks_cb.borrow_mut().push(s))),
            state_bridge: Some(Arc::clone(&state_bridge)),
            state_scope: "default/mod".to_owned(),
            all_outputs: BTreeMap::from([(
                "prep".to_owned(),
                BTreeMap::from([("tag".to_owned(), "v1".to_owned())]),
            )]),
        };

        ctx.with(|ctx| {
            let mod_obj = build_tasks_object(&ctx, &state).unwrap();
            ctx.globals().set("tasks", mod_obj).unwrap();
            ctx.eval::<(), _>(
                r#"
tasks.task("build", {
  state: true,
  needs: ["prep"],
  if: (ctx) => ctx.inputs.env === "staging",
  force: "env.CI == 'true'",
  timeout: () => 45,
  strategy: { failFast: false, maxParallel: 2, matrix: { os: ["linux", "macos"] } },
  run() {},
});
tasks.job("deploy", {
  if: () => true,
  steps: [
    "build",
    { id: "verify_step", if: "always", timeout: 12, run() {} },
  ],
});
const gotIn = tasks.getInput("env");
const gotOut = tasks.getOutput("prep", "tag");
tasks.setOutput("result", `${gotIn}:${gotOut}`);
tasks.exportEnv("EXPORTED", "1");
tasks.addPath("/opt/tool/bin");
tasks.addMask("s3cr3t");
tasks.state.set("installed", true);
"#,
            )
            .unwrap();

            // Clear persistent QuickJS roots while context is active.
            state.task_handlers.borrow_mut().clear();
            state.step_handlers.borrow_mut().clear();
            state.hook_handlers.borrow_mut().clear();
        });

        let proj = state.evaluated_project.borrow();
        let proj = proj.as_ref().unwrap();
        let build = &proj.tasks["build"];
        assert!(build.stateful);
        assert_eq!(build.js_if_hook.as_deref(), Some("task:build:if"));
        assert_eq!(build.force.as_deref(), Some("env.CI == 'true'"));
        assert_eq!(build.js_timeout_hook.as_deref(), Some("task:build:timeout"));
        assert_eq!(build.strategy.as_ref().unwrap().max_parallel, Some(2));
        assert_eq!(
            proj.jobs["deploy"].js_if_hook.as_deref(),
            Some("job:deploy:if")
        );
        assert_eq!(
            proj.jobs["deploy"].steps[1].if_condition.as_deref(),
            Some("always")
        );
        assert_eq!(proj.jobs["deploy"].steps[1].timeout, Some(12));
        assert_eq!(
            state
                .exported_env
                .borrow()
                .get("EXPORTED")
                .map(String::as_str),
            Some("1")
        );
        assert_eq!(
            *state.added_paths.borrow(),
            vec!["/opt/tool/bin".to_owned()]
        );
        assert_eq!(*masks.borrow(), vec!["s3cr3t".to_owned()]);
        assert_eq!(
            state.outputs.borrow().get("result").map(String::as_str),
            Some("staging:v1")
        );
    }

    #[test]
    fn build_task_context_exposes_meta_env_inputs_and_outputs() {
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();

        let env = Rc::new(RefCell::new(IndexMap::from([(
            "FOO".to_owned(),
            "bar".to_owned(),
        )])));
        let exported_env = Rc::new(RefCell::new(IndexMap::new()));
        let added_paths = Rc::new(RefCell::new(Vec::new()));
        let inputs = BTreeMap::from([("env".to_owned(), "prod".to_owned())]);
        let outputs = Rc::new(RefCell::new(BTreeMap::new()));
        let all_outputs = BTreeMap::from([(
            "prep".to_owned(),
            BTreeMap::from([("tag".to_owned(), "v1".to_owned())]),
        )]);
        let meta = TaskContextMeta {
            id: "build_id".to_owned(),
            name: "build".to_owned(),
            kind: "task".to_owned(),
            description: Some("Build app".to_owned()),
            help: Some("Runs build".to_owned()),
            needs: vec!["prep".to_owned()],
            uses: "vaeljs".to_owned(),
            context: "default".to_owned(),
            cwd: PathBuf::from("/work/sub"),
            project_root: PathBuf::from("/work"),
            args: vec!["--flag".to_owned()],
            force: true,
            timeout: Some(30),
            allow_failure: false,
            stateful: true,
            state_scope: "default/job1/build".to_owned(),
            matrix: BTreeMap::from([("os".to_owned(), "linux".to_owned())]),
            outcomes: BTreeMap::from([("prep".to_owned(), "succeeded".to_owned())]),
            has_failure: false,
        };

        let state_bridge: Arc<dyn StateHostBridge> = Arc::new(MockStateBridge::default());
        ctx.with(|ctx| {
            let bindings = TaskContextBindings {
                meta: &meta,
                env: &env,
                exported_env: &exported_env,
                added_paths: &added_paths,
                add_mask: None,
                state_bridge: Some(Arc::clone(&state_bridge)),
                inputs: &inputs,
                outputs: &outputs,
                all_outputs: &all_outputs,
            };
            let task_ctx = build_task_context_object(&ctx, &bindings).unwrap();
            ctx.globals().set("taskCtx", task_ctx).unwrap();
            let got: String = ctx
                .eval(
                    r#"
taskCtx.env.set("BAR", "baz");
taskCtx.exportEnv("DOWNSTREAM", "yes");
taskCtx.addPath("/opt/bin");
taskCtx.setOutput("done", "yes");
taskCtx.state.save({ ver: 1, pkgs: ["a", "b"] });
taskCtx.state.merge({ ok: true });
taskCtx.state.forScope("default/other").set("x", 99);
[
  taskCtx.name,
  taskCtx.meta.description,
  taskCtx.cwd,
  taskCtx.env.FOO,
  taskCtx.env.get("FOO"),
  taskCtx.env.BAR,
  Object.keys(taskCtx.env).sort().join(","),
  taskCtx.inputs.env,
  taskCtx.outputs.prep.tag,
  taskCtx.matrix.os,
  taskCtx.outcomes.prep,
  String(taskCtx.success),
  taskCtx.state.scope,
  String(taskCtx.state.get("ver")),
  String(taskCtx.state.has("ok")),
  String(taskCtx.state.forScope("default/other").get("x")),
  taskCtx.args.join(","),
].join("|")
"#,
                )
                .unwrap();
            assert_eq!(
                got,
                "build|Build app|/work/sub|bar|bar|baz|BAR,FOO|prod|v1|linux|succeeded|true|default/job1/build|1|true|99|--flag"
            );
        });
        assert_eq!(env.borrow().get("BAR").map(String::as_str), Some("baz"));
        assert!(!exported_env.borrow().contains_key("BAR"));
        assert_eq!(
            exported_env.borrow().get("DOWNSTREAM").map(String::as_str),
            Some("yes")
        );
        assert_eq!(*added_paths.borrow(), vec!["/opt/bin".to_owned()]);
        assert_eq!(
            outputs.borrow().get("done").map(String::as_str),
            Some("yes")
        );
    }
}
