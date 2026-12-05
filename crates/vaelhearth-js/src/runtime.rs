//! `QuickJS` runtime execution, module resolution/loading, TypeScript stripping,
//! and config/task/step invocation.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use indexmap::IndexMap;
use rquickjs::loader::{ImportAttributes, Loader, Resolver};
use rquickjs::module::Declared;
use rquickjs::{
    Array, CatchResultExt, Context, Ctx, Error, Function, Module, Object, Result, Value,
};
use url::Url;
use vaelhearth_core::{DEFAULT_CONTEXT, Diagnostic, DiagnosticCategory, FORMAT_VERSION, Project};
use vaelhearth_policy::{CapabilityPolicy, SecretRedactor};
use vaeljs_module_policy::{ModuleFormat, is_path_specifier, module_format};

use crate::builtins::{find_builtin, install_builtins};
use crate::host::{
    HostContext, HostRegistry, INTERNAL_MODULES_KEY, InventoryHostBridge, ProjectScheduleInfo,
    StreamSink, ToolHostBridge, VaultHostBridge, build_esm_wrapper,
};
use crate::modules::register_default_modules;

/// Options controlling one embedded `VaelJS` evaluation or script execution.
#[derive(Clone, Default)]
pub struct VaelJsOptions {
    pub project_root: PathBuf,
    pub active_context: String,
    pub env: IndexMap<String, String>,
    pub inputs: BTreeMap<String, String>,
    pub all_outputs: BTreeMap<String, BTreeMap<String, String>>,
    pub redactor: SecretRedactor,
    pub policy: CapabilityPolicy,
    pub stdout: Option<StreamSink>,
    pub stderr: Option<StreamSink>,
    pub tool_bridge: Option<Arc<dyn ToolHostBridge>>,
    pub vault_bridge: Option<Arc<dyn VaultHostBridge>>,
    pub inventory_bridge: Option<Arc<dyn InventoryHostBridge>>,
    pub schedules: Vec<ProjectScheduleInfo>,
}

impl VaelJsOptions {
    /// Creates options rooted at `project_root` in the default context.
    #[must_use]
    pub fn new(project_root: impl Into<PathBuf>) -> Self {
        Self {
            project_root: project_root.into(),
            active_context: DEFAULT_CONTEXT.to_owned(),
            ..Self::default()
        }
    }
}

/// Output of evaluating a `.vaelenv.ts` / `vaelenv.ts` configuration file.
#[derive(Clone, Debug)]
pub struct EvaluatedTsConfig {
    pub project: Project,
    pub loaded_files: BTreeSet<PathBuf>,
}

/// Output of executing a JS task handler or inline `use: vaeljs` script.
#[derive(Clone, Debug, Default)]
pub struct JsRunOutput {
    pub outputs: BTreeMap<String, String>,
    pub env: IndexMap<String, String>,
    pub loaded_files: BTreeSet<PathBuf>,
}

struct VaelResolver {
    registry: Rc<HostRegistry>,
}

impl VaelResolver {
    fn resolve_vael_specifier(&self, name: &str) -> Option<String> {
        let (scheme, rest) = name.split_once(':')?;
        if !scheme.eq_ignore_ascii_case("vael") {
            return None;
        }
        let canonical = format!("vael:{rest}");
        if find_builtin(&canonical).is_some() || self.registry.find(&canonical).is_some() {
            return Some(canonical);
        }
        None
    }
}

impl Resolver for VaelResolver {
    fn resolve<'js>(
        &mut self,
        _ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> Result<String> {
        if let Some(canonical) = self.resolve_vael_specifier(name) {
            return Ok(canonical);
        }
        if let Some((scheme, _)) = name.split_once(':') {
            if scheme.eq_ignore_ascii_case("vael") {
                return Err(Error::new_resolving_message(
                    base,
                    name,
                    format!("built-in `{name}` is not registered in Vaelhearth"),
                ));
            }
            if scheme.eq_ignore_ascii_case("node") {
                return Err(Error::new_resolving_message(
                    base,
                    name,
                    "node:* compatibility modules are disabled; use vael:* modules instead",
                ));
            }
            if scheme.eq_ignore_ascii_case("file") {
                let url = Url::parse(name)
                    .map_err(|e| Error::new_resolving_message(base, name, e.to_string()))?;
                let path = url.to_file_path().map_err(|()| {
                    Error::new_resolving_message(base, name, "invalid file: URL path")
                })?;
                let canon = std::fs::canonicalize(&path).map_err(|e| {
                    Error::new_resolving_message(base, name, format!("cannot resolve {name}: {e}"))
                })?;
                return Ok(canon.to_string_lossy().into_owned());
            }
            return Err(Error::new_resolving_message(
                base,
                name,
                format!(
                    "unsupported import scheme in `{name}`; only vael:* and local files are supported"
                ),
            ));
        }

        if !is_path_specifier(name) {
            return Err(Error::new_resolving_message(
                base,
                name,
                "bare module specifiers are not enabled; use a vael:* module or a relative/absolute path",
            ));
        }

        let base_dir = Path::new(base).parent().unwrap_or_else(|| Path::new("."));
        let candidate = if Path::new(name).is_absolute() {
            PathBuf::from(name)
        } else {
            base_dir.join(name)
        };
        let canon = std::fs::canonicalize(&candidate).map_err(|e| {
            Error::new_resolving_message(
                base,
                name,
                format!("cannot resolve local module {}: {e}", candidate.display()),
            )
        })?;
        Ok(canon.to_string_lossy().into_owned())
    }
}

struct VaelLoader {
    registry: Rc<HostRegistry>,
    loaded_files: Rc<RefCell<BTreeSet<PathBuf>>>,
}

impl Loader for VaelLoader {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> Result<Module<'js, Declared>> {
        if let Some(builtin) = find_builtin(name) {
            let source = build_esm_wrapper(builtin.specifier, builtin.exports);
            return Module::declare(ctx.clone(), name, source);
        }
        if let Some(host_mod) = self.registry.find(name) {
            let source = build_esm_wrapper(host_mod.specifier(), host_mod.exports());
            return Module::declare(ctx.clone(), name, source);
        }

        let path = Path::new(name);
        let format =
            module_format(path).map_err(|reason| Error::new_loading_message(name, reason))?;
        let raw = std::fs::read_to_string(path)
            .map_err(|e| Error::new_loading_message(name, format!("failed to read {name}: {e}")))?;

        if let Ok(canon) = std::fs::canonicalize(path) {
            self.loaded_files.borrow_mut().insert(canon);
        } else {
            self.loaded_files.borrow_mut().insert(path.to_path_buf());
        }

        let js_source = match format {
            ModuleFormat::JavaScript => raw,
            ModuleFormat::TypeScript => {
                let file_url = Url::from_file_path(path).unwrap_or_else(|()| {
                    Url::parse("file:///module.ts").expect("valid fallback url")
                });
                vaeljs_module_policy::typescript::strip(&file_url, raw)
                    .map_err(|reason| Error::new_loading_message(name, reason))?
            }
        };

        let module = Module::declare(ctx.clone(), name, js_source)?;
        if let Ok(url) = Url::from_file_path(path) {
            let meta = module.meta()?;
            meta.set("url", url.as_str())?;
        }
        Ok(module)
    }
}

fn prepare_entry_js(path: &Path, raw: String) -> std::result::Result<String, Diagnostic> {
    let format = module_format(path)
        .map_err(|reason| Diagnostic::new(DiagnosticCategory::Validation, "VH601", reason))?;
    match format {
        ModuleFormat::JavaScript => Ok(raw),
        ModuleFormat::TypeScript => {
            let abs = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
            let file_url = Url::from_file_path(&abs)
                .unwrap_or_else(|()| Url::parse("file:///entry.ts").expect("valid fallback url"));
            vaeljs_module_policy::typescript::strip(&file_url, raw)
                .map_err(|reason| Diagnostic::new(DiagnosticCategory::Validation, "VH602", reason))
        }
    }
}

fn install_runtime_globals<'js>(
    ctx: &Ctx<'js>,
    host: &Rc<HostContext>,
    registry: &HostRegistry,
) -> Result<()> {
    let modules_map = Object::new(ctx.clone())?;
    install_builtins(ctx, &modules_map, host)?;
    for module in registry.modules() {
        let obj = module.build_object(ctx, host)?;
        modules_map.set(module.specifier(), obj)?;
    }

    ctx.globals()
        .set(INTERNAL_MODULES_KEY, modules_map.clone())?;

    // Build frozen `globalThis.Vael` introspection object.
    let mut specifiers: Vec<&str> = crate::builtins::BUILTINS
        .iter()
        .map(|b| b.specifier)
        .collect();
    for m in registry.modules() {
        if !specifiers.contains(&m.specifier()) {
            specifiers.push(m.specifier());
        }
    }
    specifiers.sort_unstable();

    let vael = Object::new(ctx.clone())?;
    vael.set("engine", "vael-lite")?;

    let list_specs: Vec<String> = specifiers.into_iter().map(str::to_owned).collect();
    vael.set(
        "getBuiltInModulesList",
        Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Array<'js>> {
            let arr = Array::new(ctx)?;
            for (i, spec) in list_specs.iter().enumerate() {
                arr.set(i, spec.as_str())?;
            }
            Ok(arr)
        })?,
    )?;

    vael.set(
        "getBuiltInModule",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, spec: String| -> Result<Value<'js>> {
                if let Ok(map) = ctx.globals().get::<_, Object<'js>>(INTERNAL_MODULES_KEY)
                    && let Ok(val) = map.get::<_, Value<'js>>(spec.as_str())
                {
                    return Ok(val);
                }
                Ok(Value::new_undefined(ctx))
            },
        )?,
    )?;

    ctx.globals().set("Vael", vael)?;
    Ok(())
}

fn run_with_runtime<F>(
    options: VaelJsOptions,
    f: F,
) -> std::result::Result<(Rc<HostContext>, JsRunOutput), Diagnostic>
where
    F: for<'js> FnOnce(&Ctx<'js>, &Rc<HostContext>) -> std::result::Result<(), Diagnostic>,
{
    let mut registry = HostRegistry::new();
    register_default_modules(&mut registry);
    let registry = Rc::new(registry);

    let loaded_files = Rc::new(RefCell::new(BTreeSet::new()));
    let host = Rc::new(HostContext {
        project_root: options.project_root,
        active_context: if options.active_context.is_empty() {
            DEFAULT_CONTEXT.to_owned()
        } else {
            options.active_context
        },
        env: Rc::new(RefCell::new(options.env)),
        inputs: options.inputs,
        outputs: Rc::new(RefCell::new(BTreeMap::new())),
        all_outputs: options.all_outputs,
        redactor: options.redactor,
        policy: options.policy,
        stdout: options.stdout,
        stderr: options.stderr,
        tool_bridge: options.tool_bridge,
        vault_bridge: options.vault_bridge,
        inventory_bridge: options.inventory_bridge,
        schedules: options.schedules,
        ssh_state: Rc::new(RefCell::new(vaeljs_std::ssh::SshState::new())),
        loaded_files: Rc::clone(&loaded_files),
        evaluated_project: Rc::new(RefCell::new(None)),
        registered_task_handlers: Rc::new(RefCell::new(BTreeMap::new())),
        registered_step_handlers: Rc::new(RefCell::new(BTreeMap::new())),
        target_handler_name: None,
    });

    let rt = rquickjs::Runtime::new().map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Runtime,
            "VH600",
            format!("failed to initialize QuickJS runtime: {e}"),
        )
    })?;
    rt.set_loader(
        VaelResolver {
            registry: Rc::clone(&registry),
        },
        VaelLoader {
            registry: Rc::clone(&registry),
            loaded_files: Rc::clone(&loaded_files),
        },
    );

    let ctx = Context::full(&rt).map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Runtime,
            "VH600",
            format!("failed to initialize QuickJS context: {e}"),
        )
    })?;

    ctx.with(|ctx| -> std::result::Result<(), Diagnostic> {
        let res: std::result::Result<(), Diagnostic> = (|| {
            install_runtime_globals(&ctx, &host, &registry)
                .catch(&ctx)
                .map_err(|e| {
                    Diagnostic::new(
                        DiagnosticCategory::Runtime,
                        "VH600",
                        format!("failed to install VaelJS globals: {e}"),
                    )
                })?;
            f(&ctx, &host)?;
            ctx.drain_jobs().map_err(|e| {
                Diagnostic::new(
                    DiagnosticCategory::Runtime,
                    "VH608",
                    format!("unhandled JS job error: {e}"),
                )
            })?;
            Ok(())
        })();
        // Clear persistent roots before dropping runtime, even when `f` returns an error.
        host.registered_task_handlers.borrow_mut().clear();
        host.registered_step_handlers.borrow_mut().clear();
        res
    })?;

    let out = JsRunOutput {
        outputs: host.outputs.borrow().clone(),
        env: host.env.borrow().clone(),
        loaded_files: loaded_files.borrow().clone(),
    };
    Ok((host, out))
}

fn evaluate_module_source<'js>(
    ctx: &Ctx<'js>,
    module_name: &str,
    js_source: &str,
) -> std::result::Result<Value<'js>, Diagnostic> {
    let module = Module::declare(ctx.clone(), module_name, js_source)
        .catch(ctx)
        .map_err(|caught| {
            Diagnostic::new(
                DiagnosticCategory::Runtime,
                "VH603",
                format!("JS module compile error in {module_name}: {caught}"),
            )
        })?;
    let (eval_mod, promise) = module.eval().catch(ctx).map_err(|caught| {
        Diagnostic::new(
            DiagnosticCategory::Runtime,
            "VH603",
            format!("JS module evaluation error in {module_name}: {caught}"),
        )
    })?;
    let _: Value<'js> = promise.finish().catch(ctx).map_err(|caught| {
        Diagnostic::new(
            DiagnosticCategory::Runtime,
            "VH603",
            format!("JS module async error in {module_name}: {caught}"),
        )
    })?;
    let ns = eval_mod.namespace().catch(ctx).map_err(|caught| {
        Diagnostic::new(
            DiagnosticCategory::Runtime,
            "VH603",
            format!("JS namespace error in {module_name}: {caught}"),
        )
    })?;
    Ok(ns.as_value().clone())
}

/// Evaluates a `.vaelenv.ts` / `vaelenv.ts` / `.js` entry point and extracts the declarative `Project`.
///
/// # Errors
///
/// Returns diagnostics on I/O, TypeScript stripping, module evaluation, or invalid export shape.
pub fn eval_config_file(
    entry_path: &Path,
    options: VaelJsOptions,
) -> std::result::Result<EvaluatedTsConfig, Diagnostic> {
    let canonical = std::fs::canonicalize(entry_path).map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH105",
            format!("failed to locate {}: {e}", entry_path.display()),
        )
    })?;
    let raw = std::fs::read_to_string(&canonical).map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH105",
            format!("failed to read {}: {e}", canonical.display()),
        )
    })?;
    let js_source = prepare_entry_js(&canonical, raw)?;
    let module_name = canonical.to_string_lossy().into_owned();

    let (host, out) = run_with_runtime(options, |ctx, host| {
        let ns_val = evaluate_module_source(ctx, &module_name, &js_source)?;
        if let Some(ns_obj) = ns_val.as_object()
            && let Ok(Some(def)) = ns_obj.get::<_, Option<Object<'_>>>("default")
            && host.evaluated_project.borrow().is_none()
        {
            crate::modules::hearth::ingest_project_object(ctx, host, &def)
                .catch(ctx)
                .map_err(|caught| {
                    Diagnostic::new(
                        DiagnosticCategory::Validation,
                        "VH604",
                        format!(
                            "invalid default export in {}: {caught}",
                            canonical.display()
                        ),
                    )
                })?;
        }
        Ok(())
    })?;

    let mut project = host.evaluated_project.borrow().clone().unwrap_or(Project {
        format_version: FORMAT_VERSION,
        ..Project::default()
    });
    project.source = vaelhearth_core::SourceSpan::new(canonical.display().to_string(), 1, 1);

    let mut loaded_files = out.loaded_files;
    loaded_files.insert(canonical);
    Ok(EvaluatedTsConfig {
        project,
        loaded_files,
    })
}

/// Runs an inline `use: vaeljs` script block (TypeScript or JavaScript).
///
/// # Errors
///
/// Returns runtime or validation diagnostics on compilation or execution failure.
pub fn run_inline_script(
    script_name: &str,
    source: &str,
    base_dir: &Path,
    options: VaelJsOptions,
) -> std::result::Result<JsRunOutput, Diagnostic> {
    let synthetic = base_dir.join(format!("{script_name}.ts"));
    let js_source = prepare_entry_js(&synthetic, source.to_owned())?;
    let module_name = synthetic.to_string_lossy().into_owned();

    let (_host, out) = run_with_runtime(options, |ctx, _host| {
        let _ = evaluate_module_source(ctx, &module_name, &js_source)?;
        Ok(())
    })?;
    Ok(out)
}

/// Invokes a JS `run()` task handler registered inside a `.vaelenv.ts` file.
///
/// # Errors
///
/// Returns runtime diagnostics if evaluating the file or invoking the handler fails.
pub fn run_ts_task_handler(
    entry_path: &Path,
    task_name: &str,
    options: VaelJsOptions,
) -> std::result::Result<JsRunOutput, Diagnostic> {
    run_registered_handler(entry_path, task_name, true, options)
}

/// Invokes a JS `run()` step handler registered inside a `.vaelenv.ts` job step.
///
/// # Errors
///
/// Returns runtime diagnostics if evaluating the file or invoking the handler fails.
pub fn run_ts_step_handler(
    entry_path: &Path,
    step_key: &str,
    options: VaelJsOptions,
) -> std::result::Result<JsRunOutput, Diagnostic> {
    run_registered_handler(entry_path, step_key, false, options)
}

fn run_registered_handler(
    entry_path: &Path,
    key: &str,
    is_task: bool,
    options: VaelJsOptions,
) -> std::result::Result<JsRunOutput, Diagnostic> {
    let canonical = std::fs::canonicalize(entry_path).map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Runtime,
            "VH605",
            format!("failed to locate {}: {e}", entry_path.display()),
        )
    })?;
    let raw = std::fs::read_to_string(&canonical).map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Runtime,
            "VH605",
            format!("failed to read {}: {e}", canonical.display()),
        )
    })?;
    let js_source = prepare_entry_js(&canonical, raw)?;
    let module_name = canonical.to_string_lossy().into_owned();

    let (_host, out) = run_with_runtime(options, |ctx, host| {
        let ns_val = evaluate_module_source(ctx, &module_name, &js_source)?;
        if let Some(ns_obj) = ns_val.as_object()
            && let Ok(Some(def)) = ns_obj.get::<_, Option<Object<'_>>>("default")
        {
            crate::modules::hearth::ingest_project_object(ctx, host, &def)
                .catch(ctx)
                .map_err(|caught| {
                    Diagnostic::new(
                        DiagnosticCategory::Runtime,
                        "VH604",
                        format!("invalid default export: {caught}"),
                    )
                })?;
        }

        let handler = if is_task {
            host.registered_task_handlers.borrow().get(key).cloned()
        } else {
            host.registered_step_handlers.borrow().get(key).cloned()
        };
        let Some(persistent_fn) = handler else {
            return Err(Diagnostic::new(
                DiagnosticCategory::NotFound,
                "VH404",
                format!(
                    "JS handler for {key:?} was not registered in {}",
                    canonical.display()
                ),
            ));
        };
        let func = persistent_fn.restore(ctx).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Runtime,
                "VH606",
                format!("failed to restore JS handler for {key:?}: {e}"),
            )
        })?;
        let _: Value<'_> = func.call(()).catch(ctx).map_err(|caught| {
            Diagnostic::new(
                DiagnosticCategory::Runtime,
                "VH607",
                format!("JS handler {key:?} threw an error: {caught}"),
            )
        })?;
        Ok(())
    })?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[derive(Default)]
    struct VecWriter(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for VecWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn evaluates_ts_config_and_runs_inline_script_with_vael_modules() {
        let dir = tempfile::tempdir().unwrap();
        let helper = dir.path().join("helper.ts");
        std::fs::write(&helper, "export const greeting: string = 'hello';\n").unwrap();

        let entry = dir.path().join(".vaelenv.ts");
        std::fs::write(
            &entry,
            r#"
import { defineEnv, env } from "vael:hearth";
import { task, setOutput } from "vael:tasks";
import { greeting } from "./helper.ts";

task("greet", {
  description: "Say hello",
  run() {
    setOutput("msg", `${greeting}:${env.get("APP_ENV")}`);
  },
});

export default defineEnv({
  env: { APP_ENV: "dev" },
});
"#,
        )
        .unwrap();

        let evaluated = eval_config_file(&entry, VaelJsOptions::new(dir.path())).unwrap();
        assert_eq!(evaluated.project.environment[0].key, "APP_ENV");
        assert!(evaluated.project.tasks.contains_key("greet"));
        assert!(
            evaluated
                .loaded_files
                .iter()
                .any(|p| p.ends_with("helper.ts"))
        );

        let mut opts = VaelJsOptions::new(dir.path());
        opts.env.insert("APP_ENV".into(), "dev".into());
        let out = run_ts_task_handler(&entry, "greet", opts).unwrap();
        assert_eq!(
            out.outputs.get("msg").map(String::as_str),
            Some("hello:dev")
        );
    }

    #[test]
    fn inline_script_exposes_ssh_template_and_rejects_node_builtins() {
        let dir = tempfile::tempdir().unwrap();
        let buf = Arc::new(Mutex::new(Vec::new()));
        let mut opts = VaelJsOptions::new(dir.path());
        opts.stdout = Some(Arc::new(Mutex::new(VecWriter(Arc::clone(&buf)))));

        run_inline_script(
            "mine",
            r#"
import { client, connectSync } from "vael:ssh";
import { render } from "vael:template";

if (typeof client !== "function" || typeof connectSync !== "function") {
  throw new Error("missing vael:ssh functions");
}
const rendered: string = render("hi {{ .name | upper }}", { name: "vael" });
console.log(rendered);
"#,
            dir.path(),
            opts.clone(),
        )
        .unwrap();

        let printed = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
        assert_eq!(printed.trim(), "hi VAEL");

        let err =
            run_inline_script("bad", "import fs from 'node:fs';", dir.path(), opts).unwrap_err();
        assert!(err.message.contains("node:*"));
    }
}
