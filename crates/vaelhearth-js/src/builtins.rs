//! Built-in `vael:*` standard library modules shared with `VaelJS` (`vaeljs-builtins`
//! and `vaeljs-std`) — strictly `vael:*`-only with zero `node:*`, `npm:`, or remote URLs.

use std::cell::RefCell;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use rquickjs::function::Opt;
use rquickjs::{Array, Ctx, Exception, Function, Object, Result, TypedArray, Value};
use vaelhearth_policy::Capability;
use vaeljs_std::exec::{CommandSpec, exec_sync, run_sync, which, which_all};
use vaeljs_std::fs::{
    AtomicWriteOptions, CopyOptions, MkdirOptions, ReadOptions, RemoveOptions, WriteOptions,
    copy_file, exists, lstat, mkdir, read_dir, read_file, read_text_file, realpath, remove, rename,
    stat, write_file, write_file_atomic, write_text_file,
};
use vaeljs_std::ssh::{
    AuthConfig, ConnectOptions, HostTrust, MAX_SFTP_DIR_ENTRIES, SftpTransferOptions, Zeroizing,
};
use vaeljs_std::template::{TemplateOptions, escape_html, render};

use crate::host::{HostContext, throw_js_error};

/// Descriptor for a built-in `vael:*` module installed by Vaelhearth.
pub struct BuiltinEntry {
    pub specifier: &'static str,
    pub exports: &'static [&'static str],
}

/// Canonical list of `vael:*` standard library modules built into `vaelhearth-js`.
pub const BUILTINS: &[BuiltinEntry] = &[
    BuiltinEntry {
        specifier: vaeljs_builtins::ansi::SPECIFIER,
        exports: vaeljs_builtins::ansi::EXPORTS,
    },
    BuiltinEntry {
        specifier: vaeljs_builtins::assert::SPECIFIER,
        exports: vaeljs_builtins::assert::EXPORTS,
    },
    BuiltinEntry {
        specifier: vaeljs_builtins::chars::SPECIFIER,
        exports: vaeljs_builtins::chars::EXPORTS,
    },
    BuiltinEntry {
        specifier: vaeljs_builtins::concurrency::SPECIFIER,
        exports: vaeljs_builtins::concurrency::EXPORTS,
    },
    BuiltinEntry {
        specifier: vaeljs_builtins::console::SPECIFIER,
        exports: vaeljs_builtins::console::EXPORTS,
    },
    BuiltinEntry {
        specifier: vaeljs_builtins::error::SPECIFIER,
        exports: vaeljs_builtins::error::EXPORTS,
    },
    BuiltinEntry {
        specifier: vaeljs_builtins::fmt::SPECIFIER,
        exports: vaeljs_builtins::fmt::EXPORTS,
    },
    BuiltinEntry {
        specifier: vaeljs_builtins::fmt::PRINTF_SPECIFIER,
        exports: vaeljs_builtins::fmt::PRINTF_EXPORTS,
    },
    BuiltinEntry {
        specifier: vaeljs_builtins::fmt::INSPECT_SPECIFIER,
        exports: vaeljs_builtins::fmt::INSPECT_EXPORTS,
    },
    BuiltinEntry {
        specifier: vaeljs_builtins::fmt::STRIP_ANSI_CODE_SPECIFIER,
        exports: vaeljs_builtins::fmt::STRIP_ANSI_CODE_EXPORTS,
    },
    BuiltinEntry {
        specifier: vaeljs_builtins::fmt::BYTES_SPECIFIER,
        exports: vaeljs_builtins::fmt::BYTES_EXPORTS,
    },
    BuiltinEntry {
        specifier: vaeljs_builtins::fmt::DURATION_SPECIFIER,
        exports: vaeljs_builtins::fmt::DURATION_EXPORTS,
    },
    BuiltinEntry {
        specifier: vaeljs_builtins::path::SPECIFIER,
        exports: vaeljs_builtins::path::EXPORTS,
    },
    BuiltinEntry {
        specifier: vaeljs_builtins::resilience::SPECIFIER,
        exports: vaeljs_builtins::resilience::EXPORTS,
    },
    BuiltinEntry {
        specifier: vaeljs_builtins::resilience::HTTP_SPECIFIER,
        exports: vaeljs_builtins::resilience::HTTP_EXPORTS,
    },
    BuiltinEntry {
        specifier: vaeljs_builtins::results::SPECIFIER,
        exports: vaeljs_builtins::results::EXPORTS,
    },
    BuiltinEntry {
        specifier: vaeljs_builtins::slices::SPECIFIER,
        exports: vaeljs_builtins::slices::EXPORTS,
    },
    BuiltinEntry {
        specifier: vaeljs_builtins::strings::SPECIFIER,
        exports: vaeljs_builtins::strings::EXPORTS,
    },
    BuiltinEntry {
        specifier: "vael:os",
        exports: &["platform", "arch", "release"],
    },
    BuiltinEntry {
        specifier: "vael:os/dirs",
        exports: &[
            "homeDir",
            "configDir",
            "dataDir",
            "cacheDir",
            "stateDir",
            "tempDir",
        ],
    },
    BuiltinEntry {
        specifier: vaeljs_builtins::uuid::SPECIFIER,
        exports: &["v4", "v7"],
    },
    BuiltinEntry {
        specifier: vaeljs_builtins::uuid::V4_SPECIFIER,
        exports: &["generate", "v4"],
    },
    BuiltinEntry {
        specifier: vaeljs_builtins::uuid::V7_SPECIFIER,
        exports: &["generate", "v7"],
    },
    BuiltinEntry {
        specifier: vaeljs_std::fs::SPECIFIER,
        exports: vaeljs_std::fs::EXPORTS,
    },
    BuiltinEntry {
        specifier: vaeljs_std::exec::SPECIFIER,
        exports: &[
            "execSync",
            "runSync",
            "shellSync",
            "whichSync",
            "whichAllSync",
        ],
    },
    BuiltinEntry {
        specifier: "vael:template",
        exports: &["render", "escapeHtml"],
    },
    BuiltinEntry {
        specifier: vaeljs_std::ssh::SPECIFIER,
        exports: &["connectSync", "client"],
    },
    BuiltinEntry {
        specifier: "vael:crypto",
        exports: crate::builtin_crypto::CRYPTO_EXPORTS,
    },
    BuiltinEntry {
        specifier: vaeljs_std::archive::SPECIFIER,
        exports: crate::builtin_archive::ARCHIVE_EXPORTS,
    },
    BuiltinEntry {
        specifier: vaeljs_std::fetch::MODULE_SPECIFIER,
        exports: crate::builtin_fetch::FETCH_EXPORTS,
    },
    BuiltinEntry {
        specifier: vaeljs_builtins::db::SPECIFIER,
        exports: vaeljs_builtins::db::EXPORTS,
    },
    BuiltinEntry {
        specifier: vaeljs_builtins::db::MIGRATE_SPECIFIER,
        exports: vaeljs_builtins::db::MIGRATE_EXPORTS,
    },
];

/// Finds a built-in descriptor by canonical specifier.
#[must_use]
pub fn find_builtin(specifier: &str) -> Option<&'static BuiltinEntry> {
    BUILTINS.iter().find(|entry| entry.specifier == specifier)
}

/// Converts a JS `Uint8Array` or byte array to `Vec<u8>` safely (`#![forbid(unsafe_code)]`).
fn js_value_to_bytes<'js>(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Vec<u8>> {
    if let Some(s) = value.as_string() {
        return Ok(s.to_string()?.into_bytes());
    }
    let to_arr: Function<'js> = ctx.eval("Array.from")?;
    let nums: Vec<u8> = to_arr.call((value,))?;
    Ok(nums)
}

/// Installs all built-in `vael:*` module objects into `modules_map` and sets up `globalThis.console`.
///
/// # Errors
///
/// Returns a `QuickJS` error if evaluating shared factories or binding globals fails.
#[allow(clippy::too_many_lines)]
pub fn install_builtins<'js>(
    ctx: &Ctx<'js>,
    modules_map: &Object<'js>,
    host: &Rc<HostContext>,
) -> Result<()> {
    // Console
    let console_obj = Object::new(ctx.clone())?;
    ctx.globals().set("console", console_obj.clone())?;
    {
        let installer: Function<'js> = ctx.eval(vaeljs_builtins::console::INSTALLER_SOURCE)?;
        let cfg = Object::new(ctx.clone())?;
        let stdout = host.stdout.clone();
        let stderr = host.stderr.clone();
        let redactor = host.redactor.clone();
        let outputs_ref = Rc::clone(&host.outputs);
        let env_export_ref = Rc::clone(&host.exported_env);
        let paths_ref = Rc::clone(&host.added_paths);
        let state_bridge_ref = host.state_bridge.clone();
        let state_scope_ref = host.state_scope.clone();
        cfg.set(
            "print",
            Function::new(
                ctx.clone(),
                move |_ctx: Ctx<'js>, text: Opt<String>, is_err: Opt<bool>| -> Result<()> {
                    if let Some(raw) = text.0 {
                        let err_stream = is_err.0.unwrap_or(false);
                        if err_stream {
                            let scrubbed = redactor.redact_text(&raw);
                            write_stream(stdout.as_ref(), stderr.as_ref(), &scrubbed, true);
                            return Ok(());
                        }
                        let mut forward = String::new();
                        for chunk in raw.split_inclusive('\n') {
                            if let Some(cmd) =
                                vaelhearth_core::commands::parse_workflow_command(chunk)
                            {
                                match cmd {
                                    vaelhearth_core::WorkflowCommand::AddMask(s) => {
                                        redactor.register(s);
                                    }
                                    vaelhearth_core::WorkflowCommand::AddPath(p) => {
                                        paths_ref.borrow_mut().push(p);
                                    }
                                    vaelhearth_core::WorkflowCommand::SetOutput { name, value } => {
                                        outputs_ref.borrow_mut().insert(name, value);
                                    }
                                    vaelhearth_core::WorkflowCommand::SetEnv { name, value } => {
                                        env_export_ref.borrow_mut().insert(name, value);
                                    }
                                    vaelhearth_core::WorkflowCommand::SetState { name, value } => {
                                        if let Some(sb) = &state_bridge_ref {
                                            let _ = sb.set(
                                                &state_scope_ref,
                                                &name,
                                                serde_json::Value::String(value),
                                            );
                                        }
                                    }
                                }
                            } else {
                                forward.push_str(chunk);
                            }
                        }
                        if !forward.is_empty() {
                            let scrubbed = redactor.redact_text(&forward);
                            write_stream(stdout.as_ref(), stderr.as_ref(), &scrubbed, false);
                        }
                    }
                    Ok(())
                },
            )?,
        )?;
        cfg.set("target", console_obj.clone())?;
        let _: Value<'js> = installer.call((cfg,))?;
    }
    modules_map.set(vaeljs_builtins::console::SPECIFIER, console_obj)?;

    // ANSI
    {
        let installer: Function<'js> = ctx.eval(vaeljs_builtins::ansi::INSTALLER_SOURCE)?;
        let cfg = Object::new(ctx.clone())?;
        let env_ref = Rc::clone(&host.env);
        cfg.set(
            "getEnv",
            Function::new(ctx.clone(), move |key: String| -> Option<String> {
                env_ref.borrow().get(&key).cloned()
            })?,
        )?;
        let is_tty = host.stdout.is_none() && std::io::IsTerminal::is_terminal(&std::io::stdout());
        cfg.set(
            "isStdoutTty",
            Function::new(ctx.clone(), move || -> bool { is_tty })?,
        )?;
        let obj: Object<'js> = installer.call((cfg,))?;
        modules_map.set(vaeljs_builtins::ansi::SPECIFIER, obj)?;
    }

    // Assert
    {
        let factory: Function<'js> = ctx.eval(vaeljs_builtins::assert::FACTORY_SOURCE)?;
        let cfg = Object::new(ctx.clone())?;
        cfg.set(
            "isNativePromise",
            Function::new(ctx.clone(), |val: Value<'_>| -> bool {
                val.as_promise().is_some()
            })?,
        )?;
        cfg.set(
            "observePromise",
            Function::new(ctx.clone(), |ctx: Ctx<'js>, _p: Value<'js>| -> Value<'js> {
                Value::new_undefined(ctx)
            })?,
        )?;
        let obj: Object<'js> = factory.call((cfg,))?;
        modules_map.set(vaeljs_builtins::assert::SPECIFIER, obj)?;
    }

    // Fmt (+ subpaths)
    {
        let factory: Function<'js> = ctx.eval(vaeljs_builtins::fmt::INSTALLER_SOURCE)?;
        let cfg = Object::new(ctx.clone())?;
        let stdout = host.stdout.clone();
        let redactor = host.redactor.clone();
        cfg.set(
            "writeStdout",
            Function::new(ctx.clone(), move |text: String| {
                let scrubbed = redactor.redact_text(&text);
                write_stream(stdout.as_ref(), None, &scrubbed, false);
            })?,
        )?;
        let env_ref = Rc::clone(&host.env);
        cfg.set(
            "getEnv",
            Function::new(ctx.clone(), move |key: String| -> Option<String> {
                env_ref.borrow().get(&key).cloned()
            })?,
        )?;
        let map: Object<'js> = factory.call((cfg,))?;
        for spec in [
            vaeljs_builtins::fmt::SPECIFIER,
            vaeljs_builtins::fmt::PRINTF_SPECIFIER,
            vaeljs_builtins::fmt::INSPECT_SPECIFIER,
            vaeljs_builtins::fmt::STRIP_ANSI_CODE_SPECIFIER,
            vaeljs_builtins::fmt::BYTES_SPECIFIER,
            vaeljs_builtins::fmt::DURATION_SPECIFIER,
        ] {
            let sub: Object<'js> = map.get(spec)?;
            modules_map.set(spec, sub)?;
        }
    }

    // Path
    {
        let factory: Function<'js> = ctx.eval(vaeljs_builtins::path::FACTORY_SOURCE)?;
        let cfg = Object::new(ctx.clone())?;
        cfg.set("isWindows", cfg!(windows))?;
        let root = host.project_root.clone();
        cfg.set(
            "readCwd",
            Function::new(ctx.clone(), move || -> Option<String> {
                Some(root.to_string_lossy().into_owned())
            })?,
        )?;
        let obj: Object<'js> = factory.call((cfg,))?;
        modules_map.set(vaeljs_builtins::path::SPECIFIER, obj)?;
    }

    // OS + OS/dirs
    modules_map.set("vael:os", build_os_object(ctx)?)?;
    modules_map.set("vael:os/dirs", build_os_dirs_object(ctx)?)?;

    // UUID
    let (uuid_obj, uuid_v4, uuid_v7) = build_uuid_objects(ctx)?;
    modules_map.set(vaeljs_builtins::uuid::SPECIFIER, uuid_obj)?;
    modules_map.set(vaeljs_builtins::uuid::V4_SPECIFIER, uuid_v4)?;
    modules_map.set(vaeljs_builtins::uuid::V7_SPECIFIER, uuid_v7)?;

    // FS, Exec, Template, SSH, Crypto, Archive, Fetch
    modules_map.set(vaeljs_std::fs::SPECIFIER, build_fs_object(ctx, host)?)?;
    modules_map.set(vaeljs_std::exec::SPECIFIER, build_exec_object(ctx, host)?)?;
    modules_map.set("vael:template", build_template_object(ctx)?)?;
    modules_map.set(vaeljs_std::ssh::SPECIFIER, build_ssh_object(ctx, host)?)?;
    modules_map.set(
        "vael:crypto",
        crate::builtin_crypto::build_crypto_object(ctx)?,
    )?;
    modules_map.set(
        vaeljs_std::archive::SPECIFIER,
        crate::builtin_archive::build_archive_object(ctx, host)?,
    )?;
    modules_map.set(
        vaeljs_std::fetch::MODULE_SPECIFIER,
        crate::builtin_fetch::build_fetch_object(ctx, host)?,
    )?;

    // Error, Results, Concurrency, Resilience (+ http)
    let error_obj = build_error_object(ctx)?;
    let results_obj = build_results_object(ctx, &error_obj)?;
    let concurrency_obj = build_concurrency_object(ctx, &error_obj, &results_obj, &host.timers)?;
    let (resilience_obj, resilience_http_obj) =
        build_resilience_objects(ctx, &error_obj, &results_obj, &concurrency_obj)?;
    modules_map.set(vaeljs_builtins::error::SPECIFIER, error_obj)?;
    modules_map.set(vaeljs_builtins::results::SPECIFIER, results_obj)?;
    modules_map.set(vaeljs_builtins::concurrency::SPECIFIER, concurrency_obj)?;
    modules_map.set(vaeljs_builtins::resilience::SPECIFIER, resilience_obj)?;
    modules_map.set(
        vaeljs_builtins::resilience::HTTP_SPECIFIER,
        resilience_http_obj,
    )?;

    // Chars, Slices, Strings
    let chars_obj = build_chars_object(ctx)?;
    let slices_obj = build_slices_object(ctx, &chars_obj)?;
    modules_map.set(vaeljs_builtins::chars::SPECIFIER, chars_obj)?;
    modules_map.set(vaeljs_builtins::slices::SPECIFIER, slices_obj)?;
    modules_map.set(
        vaeljs_builtins::strings::SPECIFIER,
        build_strings_object(ctx)?,
    )?;

    // Database (vael:db, vael:db/migrate)
    let (db_obj, db_migrate_obj) = crate::builtin_db::install_db_modules(ctx, host)?;
    modules_map.set(vaeljs_builtins::db::SPECIFIER, db_obj)?;
    modules_map.set(vaeljs_builtins::db::MIGRATE_SPECIFIER, db_migrate_obj)?;

    Ok(())
}

fn write_stream(
    stdout: Option<&crate::host::StreamSink>,
    stderr: Option<&crate::host::StreamSink>,
    text: &str,
    is_error: bool,
) {
    if is_error {
        if let Some(sink) = stderr {
            let mut w = sink
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = w.write_all(text.as_bytes());
            let _ = w.flush();
        } else {
            eprint!("{text}");
            let _ = std::io::stderr().flush();
        }
    } else if let Some(sink) = stdout {
        let mut w = sink
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = w.write_all(text.as_bytes());
        let _ = w.flush();
    } else {
        print!("{text}");
        let _ = std::io::stdout().flush();
    }
}

fn build_os_object<'js>(ctx: &Ctx<'js>) -> Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    obj.set("platform", vaeljs_builtins::os::platform())?;
    obj.set("arch", vaeljs_builtins::os::arch())?;
    obj.set(
        "release",
        Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Object<'js>> {
            let rel = vaeljs_std::os::release();
            let out = Object::new(ctx)?;
            out.set("platform", vaeljs_builtins::os::platform())?;
            out.set("name", rel.name)?;
            out.set("id", rel.id)?;
            out.set("version", rel.version)?;
            Ok(out)
        })?,
    )?;
    Ok(obj)
}

fn build_os_dirs_object<'js>(ctx: &Ctx<'js>) -> Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    let path_str =
        |opt: Option<PathBuf>| -> Option<String> { opt.map(|p| p.to_string_lossy().into_owned()) };
    obj.set(
        "homeDir",
        Function::new(ctx.clone(), move || path_str(vaeljs_std::os::home_dir()))?,
    )?;
    obj.set(
        "configDir",
        Function::new(ctx.clone(), move || path_str(vaeljs_std::os::config_dir()))?,
    )?;
    obj.set(
        "dataDir",
        Function::new(ctx.clone(), move || path_str(vaeljs_std::os::data_dir()))?,
    )?;
    obj.set(
        "cacheDir",
        Function::new(ctx.clone(), move || path_str(vaeljs_std::os::cache_dir()))?,
    )?;
    obj.set(
        "stateDir",
        Function::new(ctx.clone(), move || path_str(vaeljs_std::os::state_dir()))?,
    )?;
    obj.set(
        "tempDir",
        Function::new(ctx.clone(), || {
            vaeljs_std::os::temp_dir().to_string_lossy().into_owned()
        })?,
    )?;
    Ok(obj)
}

fn build_uuid_objects<'js>(ctx: &Ctx<'js>) -> Result<(Object<'js>, Object<'js>, Object<'js>)> {
    let v4_fn = Function::new(ctx.clone(), |ctx: Ctx<'js>| -> Result<String> {
        vaeljs_builtins::uuid::v4().map_err(|e| throw_js_error(&ctx, "VAEL_UUID", &e.to_string()))
    })?;
    let v7_fn = Function::new(ctx.clone(), |ctx: Ctx<'js>| -> Result<String> {
        vaeljs_builtins::uuid::v7().map_err(|e| throw_js_error(&ctx, "VAEL_UUID", &e.to_string()))
    })?;

    let main_obj = Object::new(ctx.clone())?;
    main_obj.set("v4", v4_fn.clone())?;
    main_obj.set("v7", v7_fn.clone())?;

    let v4_obj = Object::new(ctx.clone())?;
    v4_obj.set("generate", v4_fn.clone())?;
    v4_obj.set("v4", v4_fn)?;

    let v7_obj = Object::new(ctx.clone())?;
    v7_obj.set("generate", v7_fn.clone())?;
    v7_obj.set("v7", v7_fn)?;

    Ok((main_obj, v4_obj, v7_obj))
}

fn resolve_path(root: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        root.join(p)
    }
}

#[allow(clippy::too_many_lines)]
fn build_fs_object<'js>(ctx: &Ctx<'js>, host: &Rc<HostContext>) -> Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;

    let root = host.project_root.clone();
    obj.set(
        "readFile",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, path: String| -> Result<TypedArray<'js, u8>> {
                let full = resolve_path(&root, &path);
                let bytes = read_file(&full, ReadOptions::default())
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))?;
                TypedArray::new(ctx, bytes)
            },
        )?,
    )?;

    let root = host.project_root.clone();
    obj.set(
        "readTextFile",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, path: String| -> Result<String> {
                let full = resolve_path(&root, &path);
                read_text_file(&full, ReadOptions::default())
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))
            },
        )?,
    )?;

    let root = host.project_root.clone();
    obj.set(
        "writeFile",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, path: String, data: Value<'js>| -> Result<()> {
                let full = resolve_path(&root, &path);
                let bytes = js_value_to_bytes(&ctx, data)?;
                write_file(&full, &bytes, WriteOptions::default())
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))
            },
        )?,
    )?;

    let root = host.project_root.clone();
    obj.set(
        "writeTextFile",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, path: String, content: String| -> Result<()> {
                let full = resolve_path(&root, &path);
                write_text_file(&full, &content, WriteOptions::default())
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))
            },
        )?,
    )?;

    let root = host.project_root.clone();
    obj.set(
        "writeFileAtomic",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, path: String, content: Value<'js>| -> Result<()> {
                let full = resolve_path(&root, &path);
                let bytes = js_value_to_bytes(&ctx, content)?;
                write_file_atomic(&full, &bytes, AtomicWriteOptions::default())
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))
            },
        )?,
    )?;

    let root = host.project_root.clone();
    obj.set(
        "exists",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, path: String| -> Result<bool> {
                let full = resolve_path(&root, &path);
                exists(&full).map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))
            },
        )?,
    )?;

    let root = host.project_root.clone();
    obj.set(
        "stat",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, path: String| -> Result<Object<'js>> {
                let full = resolve_path(&root, &path);
                let info = stat(&full)
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))?;
                file_info_to_js(&ctx, &info)
            },
        )?,
    )?;

    let root = host.project_root.clone();
    obj.set(
        "lstat",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, path: String| -> Result<Object<'js>> {
                let full = resolve_path(&root, &path);
                let info = lstat(&full)
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))?;
                file_info_to_js(&ctx, &info)
            },
        )?,
    )?;

    let root = host.project_root.clone();
    obj.set(
        "readDir",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, path: String| -> Result<Array<'js>> {
                let full = resolve_path(&root, &path);
                let entries = read_dir(&full)
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))?;
                let arr = Array::new(ctx.clone())?;
                for (idx, entry) in entries.into_iter().enumerate() {
                    let item = Object::new(ctx.clone())?;
                    item.set("name", entry.name)?;
                    item.set("isFile", entry.is_file)?;
                    item.set("isDirectory", entry.is_directory)?;
                    item.set("isSymlink", entry.is_symlink)?;
                    arr.set(idx, item)?;
                }
                Ok(arr)
            },
        )?,
    )?;

    let root = host.project_root.clone();
    obj.set(
        "mkdir",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, path: String, opts: Opt<Object<'js>>| -> Result<()> {
                let full = resolve_path(&root, &path);
                let recursive = opts
                    .0
                    .and_then(|o| o.get::<_, bool>("recursive").ok())
                    .unwrap_or(false);
                mkdir(&full, MkdirOptions { recursive })
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))
            },
        )?,
    )?;

    let root = host.project_root.clone();
    obj.set(
        "remove",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, path: String, opts: Opt<Object<'js>>| -> Result<()> {
                let full = resolve_path(&root, &path);
                let recursive = opts
                    .0
                    .and_then(|o| o.get::<_, bool>("recursive").ok())
                    .unwrap_or(false);
                remove(&full, RemoveOptions { recursive })
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))
            },
        )?,
    )?;

    let root = host.project_root.clone();
    obj.set(
        "rename",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, from: String, to: String| -> Result<()> {
                rename(resolve_path(&root, &from), resolve_path(&root, &to))
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))
            },
        )?,
    )?;

    let root = host.project_root.clone();
    obj.set(
        "copyFile",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, from: String, to: String| -> Result<()> {
                copy_file(
                    resolve_path(&root, &from),
                    resolve_path(&root, &to),
                    CopyOptions::default(),
                )
                .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))
            },
        )?,
    )?;

    let root = host.project_root.clone();
    obj.set(
        "realpath",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, path: String| -> Result<String> {
                let resolved = realpath(resolve_path(&root, &path))
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))?;
                Ok(resolved.to_string_lossy().into_owned())
            },
        )?,
    )?;

    Ok(obj)
}

#[allow(clippy::cast_precision_loss)]
fn file_info_to_js<'js>(ctx: &Ctx<'js>, info: &vaeljs_std::fs::FileInfo) -> Result<Object<'js>> {
    let out = Object::new(ctx.clone())?;
    out.set("size", info.size as f64)?;
    out.set("isFile", info.is_file)?;
    out.set("isDirectory", info.is_directory)?;
    out.set("isSymlink", info.is_symlink)?;
    Ok(out)
}

fn build_exec_object<'js>(ctx: &Ctx<'js>, host: &Rc<HostContext>) -> Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;

    let env_ref = Rc::clone(&host.env);
    let root = host.project_root.clone();
    obj.set(
        "execSync",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  argv: Vec<String>,
                  opts: Opt<Object<'js>>|
                  -> Result<Object<'js>> {
                let spec = build_command_spec(&ctx, &argv, opts.0, &root, &env_ref.borrow())?;
                let output = exec_sync(&spec)
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))?;
                build_exec_output_object(
                    &ctx,
                    output.code,
                    output.success,
                    output.stdout,
                    output.stderr,
                )
            },
        )?,
    )?;

    let env_ref = Rc::clone(&host.env);
    let root = host.project_root.clone();
    obj.set(
        "shellSync",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, script: String, opts: Opt<Object<'js>>| -> Result<Object<'js>> {
                let opts_obj = opts.0;
                let cwd = opts_obj
                    .as_ref()
                    .and_then(|o| o.get::<_, Option<String>>("cwd").ok())
                    .flatten()
                    .map_or_else(|| root.clone(), |s| resolve_path(&root, &s));
                let runner = build_portable_runner(&cwd, &env_ref.borrow(), opts_obj.as_ref());
                let out = if runner.is_script_file(&script) {
                    runner.output_file(resolve_path(&cwd, script.trim()))
                } else {
                    runner.output(&script)
                }
                .map_err(|e| throw_js_error(&ctx, "VAEL_EXEC_SCRIPT", &e.to_string()))?;
                let code = out.code;
                build_exec_output_object(&ctx, code, code == 0, out.stdout, out.stderr)
            },
        )?,
    )?;

    let env_ref = Rc::clone(&host.env);
    let root = host.project_root.clone();
    obj.set(
        "runSync",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  argv: Vec<String>,
                  opts: Opt<Object<'js>>|
                  -> Result<Object<'js>> {
                let spec = build_command_spec(&ctx, &argv, opts.0, &root, &env_ref.borrow())?;
                let status = run_sync(&spec)
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))?;
                let res = Object::new(ctx)?;
                res.set("code", status.code)?;
                res.set("success", status.success)?;
                Ok(res)
            },
        )?,
    )?;

    let env_ref = Rc::clone(&host.env);
    obj.set(
        "whichSync",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, name: String| -> Result<Option<String>> {
                let path_env = env_ref.borrow().get("PATH").cloned();
                let found = which(&name, path_env.as_deref().map(std::ffi::OsStr::new))
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))?;
                Ok(found.map(|p| p.to_string_lossy().into_owned()))
            },
        )?,
    )?;

    let env_ref = Rc::clone(&host.env);
    obj.set(
        "whichAllSync",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, name: String| -> Result<Vec<String>> {
                let path_env = env_ref.borrow().get("PATH").cloned();
                let found = which_all(&name, path_env.as_deref().map(std::ffi::OsStr::new))
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))?;
                Ok(found
                    .into_iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect())
            },
        )?,
    )?;

    Ok(obj)
}

fn build_command_spec<'js>(
    ctx: &Ctx<'js>,
    argv: &[String],
    opts: Option<Object<'js>>,
    default_cwd: &Path,
    default_env: &indexmap::IndexMap<String, String>,
) -> Result<CommandSpec> {
    let Some(program) = argv.first() else {
        return Err(throw_js_error(
            ctx,
            "VAEL_EXEC_INVALID_ARGUMENT",
            "command argv must not be empty",
        ));
    };
    let cwd = opts
        .as_ref()
        .and_then(|o| o.get::<_, Option<String>>("cwd").ok())
        .flatten()
        .map_or_else(
            || default_cwd.to_path_buf(),
            |s| resolve_path(default_cwd, &s),
        );
    let mut spec = CommandSpec::new(program)
        .map_err(|e| throw_js_error(ctx, e.code().as_str(), &e.to_string()))?
        .args(&argv[1..])
        .map_err(|e| throw_js_error(ctx, e.code().as_str(), &e.to_string()))?
        .cwd(cwd)
        .map_err(|e| throw_js_error(ctx, e.code().as_str(), &e.to_string()))?
        .env_clear();
    for (k, v) in default_env {
        spec = spec
            .env(k, v)
            .map_err(|e| throw_js_error(ctx, e.code().as_str(), &e.to_string()))?;
    }
    if let Some(o) = opts
        && let Ok(extra_env) = o.get::<_, Object<'_>>("env")
    {
        for (k, v) in extra_env.props::<String, String>().flatten() {
            spec = spec
                .env(k, v)
                .map_err(|e| throw_js_error(ctx, e.code().as_str(), &e.to_string()))?;
        }
    }
    Ok(spec)
}

fn build_exec_output_object<'js>(
    ctx: &Ctx<'js>,
    code: i32,
    success: bool,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
) -> Result<Object<'js>> {
    let stdout_text = String::from_utf8_lossy(&stdout).into_owned();
    let stderr_text = String::from_utf8_lossy(&stderr).into_owned();
    let res = Object::new(ctx.clone())?;
    res.set("code", code)?;
    res.set("success", success)?;
    res.set("stdout", TypedArray::new(ctx.clone(), stdout)?)?;
    res.set("stderr", TypedArray::new(ctx.clone(), stderr)?)?;
    res.set(
        "text",
        Function::new(ctx.clone(), move || stdout_text.clone())?,
    )?;
    res.set(
        "stderrText",
        Function::new(ctx.clone(), move || stderr_text.clone())?,
    )?;
    Ok(res)
}

fn build_portable_runner(
    cwd: &Path,
    default_env: &indexmap::IndexMap<String, String>,
    opts: Option<&Object<'_>>,
) -> neotales_exec_script::Runner {
    let fail_fast = opts
        .and_then(|o| o.get::<_, Option<bool>>("failFast").ok())
        .flatten()
        .unwrap_or(true);
    let mut runner = neotales_exec_script::Runner::new()
        .current_dir(cwd)
        .env_clear()
        .envs(default_env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .fail_fast(fail_fast);
    if let Some(o) = opts {
        if let Ok(extra_env) = o.get::<_, Object<'_>>("env") {
            for (k, v) in extra_env.props::<String, String>().flatten() {
                runner = runner.env(k, v);
            }
        }
        if let Ok(extra_args) = o.get::<_, Vec<String>>("args") {
            runner = runner.args(extra_args);
        }
    }
    runner
}

fn build_template_object<'js>(ctx: &Ctx<'js>) -> Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    obj.set(
        "render",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, tmpl: String, data: Opt<Value<'js>>| -> Result<String> {
                let json_val = if let Some(val) = data.0 {
                    let json_str: String = ctx
                        .json_stringify(val)?
                        .map(|s| s.to_string())
                        .transpose()?
                        .unwrap_or_else(|| "{}".to_owned());
                    serde_json::from_str::<serde_json::Value>(&json_str)
                        .unwrap_or_else(|_| serde_json::Value::Object(serde_json::Map::default()))
                } else {
                    serde_json::Value::Object(serde_json::Map::default())
                };
                render(&tmpl, &json_val, &TemplateOptions::default())
                    .map_err(|e| throw_js_error(&ctx, "VAEL_TEMPLATE", &e.to_string()))
            },
        )?,
    )?;
    obj.set(
        "escapeHtml",
        Function::new(ctx.clone(), |input: String| escape_html(&input))?,
    )?;
    Ok(obj)
}

pub(crate) struct SshConnectParams {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub host_key: Option<Vec<u8>>,
    pub known_hosts: Option<String>,
    pub password: Option<String>,
    pub private_key: Option<String>,
    pub passphrase: Option<String>,
    pub agent: bool,
    pub agent_socket: Option<String>,
    pub connect_timeout_ms: Option<u64>,
    pub exec_timeout_ms: Option<u64>,
}

pub(crate) fn connect_ssh_raw<'js>(
    ctx: &Ctx<'js>,
    host: &Rc<HostContext>,
    params: SshConnectParams,
) -> Result<Object<'js>> {
    host.policy
        .require(Capability::SshConnect, &params.host)
        .map_err(|d| throw_js_error(ctx, &d.code, &d.message))?;

    let trust = HostTrust::from_parts(params.host_key.as_deref(), params.known_hosts.as_deref())
        .map_err(|e| throw_js_error(ctx, e.code().as_str(), &e.to_string()))?;

    let password = params.password.map(Zeroizing::new);
    let private_key = params.private_key.map(|s| Zeroizing::new(s.into_bytes()));
    let passphrase = params.passphrase.map(Zeroizing::new);
    let auth = AuthConfig::from_parts_with_agent_socket(
        password,
        private_key,
        params.agent,
        params.agent_socket,
        passphrase,
    )
    .map_err(|e| throw_js_error(ctx, e.code().as_str(), &e.to_string()))?;

    let mut conn_opts = ConnectOptions::new(params.host, params.port, params.username, auth, trust);
    if let Some(ms) = params.connect_timeout_ms {
        conn_opts = conn_opts.with_connect_timeout(Duration::from_millis(ms));
    }
    if let Some(ms) = params.exec_timeout_ms {
        conn_opts = conn_opts.with_exec_timeout(Duration::from_millis(ms));
    }

    let conn_id = host
        .ssh_state
        .borrow_mut()
        .connect(conn_opts)
        .map_err(|e| throw_js_error(ctx, e.code().as_str(), &e.to_string()))?;

    build_ssh_connection_object(ctx, conn_id, host)
}

fn build_ssh_object<'js>(ctx: &Ctx<'js>, host: &Rc<HostContext>) -> Result<Object<'js>> {
    let host_for_connect = Rc::clone(host);

    let connect_fn = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, opts: Object<'js>| -> Result<Object<'js>> {
            let host_name: String = opts.get("host").map_err(|_| {
                throw_js_error(&ctx, "VAEL_SSH_ARGUMENT", "ssh options require `host`")
            })?;
            let port: u16 = opts.get::<_, Option<u16>>("port")?.unwrap_or(22);
            let username: String = opts.get("username").map_err(|_| {
                throw_js_error(&ctx, "VAEL_SSH_ARGUMENT", "ssh options require `username`")
            })?;
            let host_key: Option<Vec<u8>> = opts
                .get::<_, Option<Value<'js>>>("hostKey")?
                .map(|v| js_value_to_bytes(&ctx, v))
                .transpose()?;
            let params = SshConnectParams {
                host: host_name,
                port,
                username,
                host_key,
                known_hosts: opts.get("knownHosts")?,
                password: opts.get("password")?,
                private_key: opts.get("privateKey")?,
                passphrase: opts.get("passphrase")?,
                agent: opts.get::<_, Option<bool>>("agent")?.unwrap_or(false),
                agent_socket: opts.get("agentSocket")?,
                connect_timeout_ms: opts.get("connectTimeoutMs")?,
                exec_timeout_ms: opts.get("execTimeoutMs")?,
            };
            connect_ssh_raw(&ctx, &host_for_connect, params)
        },
    )?;

    let obj = Object::new(ctx.clone())?;
    obj.set("connectSync", connect_fn.clone())?;
    obj.set("client", connect_fn)?;
    Ok(obj)
}

#[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
fn build_ssh_connection_object<'js>(
    ctx: &Ctx<'js>,
    conn_id: u32,
    host: &Rc<HostContext>,
) -> Result<Object<'js>> {
    let state = &host.ssh_state;
    let conn = Object::new(ctx.clone())?;

    let s = Rc::clone(state);
    let policy = host.policy.clone();
    conn.set(
        "execSync",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, cmd: String| -> Result<Object<'js>> {
                policy
                    .require(Capability::RemoteExec, "vael:ssh.execSync")
                    .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                let output = s
                    .borrow_mut()
                    .exec(conn_id, cmd.as_bytes())
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))?;
                let stdout_str = String::from_utf8_lossy(&output.stdout).into_owned();
                let out = Object::new(ctx.clone())?;
                out.set("status", output.status)?;
                out.set("stdout", TypedArray::new(ctx.clone(), output.stdout)?)?;
                out.set(
                    "stdoutText",
                    Function::new(ctx.clone(), move || stdout_str.clone())?,
                )?;
                out.set("stderrText", Function::new(ctx, String::new)?)?;
                Ok(out)
            },
        )?,
    )?;

    let s = Rc::clone(state);
    let close_fn = Function::new(ctx.clone(), move || -> bool {
        s.borrow_mut().close(conn_id)
    })?;
    conn.set("closeSync", close_fn.clone())?;

    let sftp = Object::new(ctx.clone())?;
    let s = Rc::clone(state);
    sftp.set(
        "statSync",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, remote_path: String| -> Result<Object<'js>> {
                let st = s
                    .borrow_mut()
                    .sftp_stat(conn_id, &remote_path)
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))?;
                let out = Object::new(ctx)?;
                out.set("size", st.size as f64)?;
                out.set("isFile", st.is_file)?;
                out.set("isDirectory", st.is_dir)?;
                Ok(out)
            },
        )?,
    )?;

    let s = Rc::clone(state);
    sftp.set(
        "readDirSync",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, remote_path: String| -> Result<Array<'js>> {
                let entries = s
                    .borrow_mut()
                    .sftp_read_dir(conn_id, &remote_path, Some(MAX_SFTP_DIR_ENTRIES))
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))?;
                let arr = Array::new(ctx.clone())?;
                for (idx, e) in entries.into_iter().enumerate() {
                    let item = Object::new(ctx.clone())?;
                    item.set("name", e.name)?;
                    item.set("isFile", e.stat.is_file)?;
                    item.set("isDirectory", e.stat.is_dir)?;
                    arr.set(idx, item)?;
                }
                Ok(arr)
            },
        )?,
    )?;

    let s = Rc::clone(state);
    sftp.set(
        "mkdirSync",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, remote_path: String| -> Result<()> {
                s.borrow_mut()
                    .sftp_mkdir(conn_id, &remote_path, None)
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))
            },
        )?,
    )?;

    let s = Rc::clone(state);
    sftp.set(
        "removeSync",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, remote_path: String| -> Result<()> {
                s.borrow_mut()
                    .sftp_remove(conn_id, &remote_path)
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))
            },
        )?,
    )?;

    let s = Rc::clone(state);
    let upload_root = host.project_root.clone();
    sftp.set(
        "uploadSync",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, local_path: String, remote_path: String| -> Result<()> {
                let resolved_local = resolve_path(&upload_root, &local_path);
                let _ = s
                    .borrow_mut()
                    .sftp_upload(
                        conn_id,
                        &resolved_local,
                        &remote_path,
                        &SftpTransferOptions::default(),
                    )
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))?;
                Ok(())
            },
        )?,
    )?;

    let s = Rc::clone(state);
    let download_root = host.project_root.clone();
    sftp.set(
        "downloadSync",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, remote_path: String, local_path: String| -> Result<()> {
                let resolved_local = resolve_path(&download_root, &local_path);
                let _ = s
                    .borrow_mut()
                    .sftp_download(
                        conn_id,
                        &remote_path,
                        &resolved_local,
                        &SftpTransferOptions::default(),
                    )
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))?;
                Ok(())
            },
        )?,
    )?;

    conn.set("sftp", sftp)?;

    let attach_dispose: Function<'js> = ctx.eval(
        "(function(c, closeFn) { if (typeof Symbol !== 'undefined' && Symbol.dispose) { c[Symbol.dispose] = closeFn; } })",
    )?;
    let _: Value<'js> = attach_dispose.call((conn.clone(), close_fn))?;

    Ok(conn)
}

fn build_error_object<'js>(ctx: &Ctx<'js>) -> Result<Object<'js>> {
    let factory: Function<'js> = ctx.eval(vaeljs_builtins::error::INSTALLER_SOURCE)?;
    factory.call(())
}

fn build_results_object<'js>(ctx: &Ctx<'js>, error: &Object<'js>) -> Result<Object<'js>> {
    let factory: Function<'js> = ctx.eval(vaeljs_builtins::results::INSTALLER_SOURCE)?;
    let cfg = Object::new(ctx.clone())?;
    cfg.set("error", error.clone())?;
    cfg.set(
        "isNativePromise",
        Function::new(ctx.clone(), |val: Value<'_>| -> bool {
            val.as_promise().is_some()
        })?,
    )?;
    factory.call((cfg,))
}

fn build_concurrency_object<'js>(
    ctx: &Ctx<'js>,
    error: &Object<'js>,
    results: &Object<'js>,
    timers: &Rc<RefCell<crate::timers::TimerQueue>>,
) -> Result<Object<'js>> {
    let factory: Function<'js> = ctx.eval(vaeljs_builtins::concurrency::INSTALLER_SOURCE)?;
    let cfg = Object::new(ctx.clone())?;
    cfg.set("error", error.clone())?;
    cfg.set("results", results.clone())?;
    cfg.set(
        "isNativePromise",
        Function::new(ctx.clone(), |val: Value<'_>| -> bool {
            val.as_promise().is_some()
        })?,
    )?;

    let sched_timers = Rc::clone(timers);
    cfg.set(
        "createTimer",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  delay_ms: Opt<Value<'js>>,
                  callback: Opt<Value<'js>>,
                  unref: Opt<Value<'js>>|
                  -> Result<f64> {
                let delay_ms = delay_ms
                    .0
                    .and_then(|v| v.as_number().filter(|_| v.is_number()))
                    .ok_or_else(|| Exception::throw_type(&ctx, "timer delay must be a number"))?;
                let Some(callback) = callback.0.and_then(Value::into_function) else {
                    return Err(Exception::throw_type(
                        &ctx,
                        "timer callback must be a function",
                    ));
                };
                let unref = unref.0.and_then(|v| v.as_bool()).unwrap_or(false);
                sched_timers
                    .borrow_mut()
                    .schedule(&ctx, delay_ms, callback, unref)
            },
        )?,
    )?;

    let cancel_timers = Rc::clone(timers);
    cfg.set(
        "cancelTimer",
        Function::new(ctx.clone(), move |id: Opt<Value<'js>>| -> bool {
            match id.0.and_then(|v| v.as_number().filter(|_| v.is_number())) {
                Some(num) => cancel_timers.borrow_mut().cancel(num),
                None => false,
            }
        })?,
    )?;

    factory.call((cfg,))
}

fn build_resilience_objects<'js>(
    ctx: &Ctx<'js>,
    error: &Object<'js>,
    results: &Object<'js>,
    concurrency: &Object<'js>,
) -> Result<(Object<'js>, Object<'js>)> {
    let factory: Function<'js> = ctx.eval(vaeljs_builtins::resilience::INSTALLER_SOURCE)?;
    let cfg = Object::new(ctx.clone())?;
    cfg.set("error", error.clone())?;
    cfg.set("results", results.clone())?;
    cfg.set("concurrency", concurrency.clone())?;
    let origin = Instant::now();
    cfg.set(
        "nowMs",
        Function::new(ctx.clone(), move || -> f64 {
            origin.elapsed().as_secs_f64() * 1000.0
        })?,
    )?;
    let bundle: Object<'js> = factory.call((cfg,))?;
    Ok((
        bundle.get(vaeljs_builtins::resilience::SPECIFIER)?,
        bundle.get(vaeljs_builtins::resilience::HTTP_SPECIFIER)?,
    ))
}

fn char_pred_num(value: &Opt<Value<'_>>, pred: fn(f64) -> bool) -> bool {
    value
        .0
        .as_ref()
        .and_then(Value::as_number)
        .is_some_and(pred)
}

fn char_case_map<'js>(
    ctx: &Ctx<'js>,
    value: &Opt<Value<'js>>,
    map: fn(f64) -> Option<u32>,
) -> Result<u32> {
    let Some(number) = value.0.as_ref().and_then(Value::as_number) else {
        return Err(Exception::throw_type(
            ctx,
            vaeljs_builtins::chars::NON_NUMBER_MESSAGE,
        ));
    };
    map(number)
        .ok_or_else(|| Exception::throw_range(ctx, vaeljs_builtins::chars::NON_SCALAR_MESSAGE))
}

fn build_chars_object<'js>(ctx: &Ctx<'js>) -> Result<Object<'js>> {
    use vaeljs_builtins::chars as logic;

    type CharPred = (&'static str, fn(f64) -> bool);

    let obj = Object::new(ctx.clone())?;
    let preds: &[CharPred] = &[
        ("isChar", logic::is_char),
        ("isAscii", logic::is_ascii),
        ("isLatin1", logic::is_latin1),
        ("isControl", logic::is_control),
        ("isDigit", logic::is_digit),
        ("isLetter", logic::is_letter),
        ("isLetterOrDigit", logic::is_letter_or_digit),
        ("isLower", logic::is_lower),
        ("isUpper", logic::is_upper),
        ("isPunc", logic::is_punc),
        ("isSpace", logic::is_space),
        ("isSymbol", logic::is_symbol),
    ];
    for &(name, pred) in preds {
        obj.set(
            name,
            Function::new(ctx.clone(), move |v: Opt<Value<'_>>| {
                char_pred_num(&v, pred)
            })?,
        )?;
    }
    obj.set(
        "toLower",
        Function::new(ctx.clone(), |ctx: Ctx<'js>, v: Opt<Value<'js>>| {
            char_case_map(&ctx, &v, logic::to_lower_number)
        })?,
    )?;
    obj.set(
        "toUpper",
        Function::new(ctx.clone(), |ctx: Ctx<'js>, v: Opt<Value<'js>>| {
            char_case_map(&ctx, &v, logic::to_upper_number)
        })?,
    )?;
    Ok(obj)
}

fn build_slices_object<'js>(ctx: &Ctx<'js>, chars: &Object<'js>) -> Result<Object<'js>> {
    let factory: Function<'js> = ctx.eval(vaeljs_builtins::slices::FACTORY_SOURCE)?;
    let cfg = Object::new(ctx.clone())?;
    let to_upper: Value<'js> = chars.get("toUpper")?;
    let to_lower: Value<'js> = chars.get("toLower")?;
    cfg.set("toUpper", to_upper)?;
    cfg.set("toLower", to_lower)?;
    factory.call((cfg,))
}

fn require_utf16_arg<'js>(
    ctx: &Ctx<'js>,
    val: &Opt<Value<'js>>,
    message: &str,
) -> Result<Vec<u16>> {
    let Some(v) = val.0.as_ref() else {
        return Err(Exception::throw_type(ctx, message));
    };
    let Some(js_str) = v.as_string() else {
        return Err(Exception::throw_type(ctx, message));
    };
    Ok(js_str.to_string()?.encode_utf16().collect())
}

fn optional_utf16_arg<'js>(
    ctx: &Ctx<'js>,
    val: &Opt<Value<'js>>,
    message: &str,
) -> Result<Option<Vec<u16>>> {
    let Some(v) = val.0.as_ref() else {
        return Ok(None);
    };
    if v.is_undefined() {
        return Ok(None);
    }
    require_utf16_arg(ctx, val, message).map(Some)
}

fn optional_from_index<'js>(ctx: &Ctx<'js>, val: &Opt<Value<'js>>) -> Result<Option<f64>> {
    let Some(v) = val.0.as_ref() else {
        return Ok(None);
    };
    if v.is_undefined() {
        return Ok(None);
    }
    if !v.is_number() {
        return Err(Exception::throw_type(
            ctx,
            vaeljs_builtins::strings::FROM_INDEX_NOT_NUMBER,
        ));
    }
    v.as_number()
        .map(Some)
        .ok_or_else(|| Exception::throw_type(ctx, vaeljs_builtins::strings::FROM_INDEX_NOT_NUMBER))
}

#[allow(clippy::cast_precision_loss)]
fn utf16_index_to_js(index: Option<usize>) -> f64 {
    index.map_or(-1.0, |i| i as f64)
}

fn build_strings_object<'js>(ctx: &Ctx<'js>) -> Result<Object<'js>> {
    use vaeljs_builtins::strings as logic;

    let obj = Object::new(ctx.clone())?;
    obj.set(
        "equalFold",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, a: Opt<Value<'js>>, b: Opt<Value<'js>>| -> Result<bool> {
                let text = require_utf16_arg(&ctx, &a, logic::TEXT_MESSAGE)?;
                let other = require_utf16_arg(&ctx, &b, logic::OTHER_MESSAGE)?;
                Ok(logic::equal_fold(&text, &other))
            },
        )?,
    )?;
    obj.set(
        "startsWithFold",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, a: Opt<Value<'js>>, b: Opt<Value<'js>>| -> Result<bool> {
                let text = require_utf16_arg(&ctx, &a, logic::TEXT_MESSAGE)?;
                let prefix = require_utf16_arg(&ctx, &b, logic::PREFIX_MESSAGE)?;
                Ok(logic::starts_with_fold(&text, &prefix))
            },
        )?,
    )?;
    obj.set(
        "endsWithFold",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, a: Opt<Value<'js>>, b: Opt<Value<'js>>| -> Result<bool> {
                let text = require_utf16_arg(&ctx, &a, logic::TEXT_MESSAGE)?;
                let suffix = require_utf16_arg(&ctx, &b, logic::SUFFIX_MESSAGE)?;
                Ok(logic::ends_with_fold(&text, &suffix))
            },
        )?,
    )?;
    obj.set(
        "indexOfFold",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>,
             a: Opt<Value<'js>>,
             b: Opt<Value<'js>>,
             from: Opt<Value<'js>>|
             -> Result<f64> {
                let text = require_utf16_arg(&ctx, &a, logic::TEXT_MESSAGE)?;
                let search = require_utf16_arg(&ctx, &b, logic::SEARCH_MESSAGE)?;
                let from_idx = optional_from_index(&ctx, &from)?;
                logic::index_of_fold(&text, &search, from_idx)
                    .map(utf16_index_to_js)
                    .map_err(|e| Exception::throw_range(&ctx, e.message()))
            },
        )?,
    )?;
    obj.set(
        "lastIndexOfFold",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>,
             a: Opt<Value<'js>>,
             b: Opt<Value<'js>>,
             from: Opt<Value<'js>>|
             -> Result<f64> {
                let text = require_utf16_arg(&ctx, &a, logic::TEXT_MESSAGE)?;
                let search = require_utf16_arg(&ctx, &b, logic::SEARCH_MESSAGE)?;
                let from_idx = optional_from_index(&ctx, &from)?;
                logic::last_index_of_fold(&text, &search, from_idx)
                    .map(utf16_index_to_js)
                    .map_err(|e| Exception::throw_range(&ctx, e.message()))
            },
        )?,
    )?;
    for (name, trimmer) in [
        (
            "trim",
            logic::trim as fn(&[u16], Option<&[u16]>) -> Vec<u16>,
        ),
        ("trimStart", logic::trim_start),
        ("trimEnd", logic::trim_end),
    ] {
        obj.set(
            name,
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>,
                      a: Opt<Value<'js>>,
                      chars: Opt<Value<'js>>|
                      -> Result<String> {
                    let text = require_utf16_arg(&ctx, &a, logic::TEXT_MESSAGE)?;
                    let chars = optional_utf16_arg(&ctx, &chars, logic::CHARS_MESSAGE)?;
                    Ok(String::from_utf16_lossy(&trimmer(&text, chars.as_deref())))
                },
            )?,
        )?;
    }
    Ok(obj)
}
