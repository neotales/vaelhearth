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
use crate::external_modules::{ExternalModuleState, JsModulePolicy, NODE_DISABLED_REASON};
use crate::host::{
    HostContext, HostRegistry, INTERNAL_MODULES_KEY, InventoryHostBridge, OspmHostBridge,
    ProjectScheduleInfo, StateHostBridge, StreamSink, ToolHostBridge, VaultHostBridge,
    build_esm_wrapper,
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
    pub ospm_bridge: Option<Arc<dyn OspmHostBridge>>,
    pub state_bridge: Option<Arc<dyn StateHostBridge>>,
    pub vault_bridge: Option<Arc<dyn VaultHostBridge>>,
    pub inventory_bridge: Option<Arc<dyn InventoryHostBridge>>,
    pub schedules: Vec<ProjectScheduleInfo>,
    pub task_meta: Option<vael_mod_tasks::TaskContextMeta>,
    pub module_policy: JsModulePolicy,
    pub remote_transport: Option<Arc<dyn vaeljs_remote::RemoteTransport>>,
    pub tokio_handle: Option<tokio::runtime::Handle>,
}

impl std::fmt::Debug for VaelJsOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaelJsOptions")
            .field("project_root", &self.project_root)
            .field("active_context", &self.active_context)
            .field("module_policy", &self.module_policy)
            .finish_non_exhaustive()
    }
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
    pub loaded_external_modules: BTreeSet<String>,
}

/// Output of executing a JS task handler or inline `use: vaeljs` script.
#[derive(Clone, Debug, Default)]
pub struct JsRunOutput {
    pub outputs: BTreeMap<String, String>,
    pub env: IndexMap<String, String>,
    pub exported_env: IndexMap<String, String>,
    pub added_paths: Vec<String>,
    pub loaded_files: BTreeSet<PathBuf>,
    pub loaded_external_modules: BTreeSet<String>,
}

struct VaelResolver {
    registry: Rc<HostRegistry>,
    external: Rc<ExternalModuleState>,
    portable_env_loaded: Rc<RefCell<bool>>,
}

impl VaelResolver {
    fn resolve_vael_specifier(&self, name: &str) -> Option<String> {
        let (scheme, rest) = name.split_once(':')?;
        if !scheme.eq_ignore_ascii_case("vael") {
            return None;
        }
        let canonical = format!("vael:{rest}");
        // Portable `vael:env` is served from the shared inert shim,
        // never aliased to the legacy registering `vael:hearth` module.
        // Resolving it records provenance for the whole evaluation
        // graph, including transitive helper-module imports.
        if canonical == vaelenv::MODULE_SPECIFIER {
            *self.portable_env_loaded.borrow_mut() = true;
            return Some(canonical);
        }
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
        match self.external.try_resolve(base, name) {
            Ok(Some(resolved)) => return Ok(resolved),
            Ok(None) => {}
            Err(reason) => return Err(Error::new_resolving_message(base, name, reason)),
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
                    NODE_DISABLED_REASON,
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
                    "unsupported import scheme in `{name}`; supported schemes are vael:*, local files, and opt-in gh:/github:/npm:"
                ),
            ));
        }

        if !is_path_specifier(name) {
            let msg = if self.external.is_allow_npm() {
                format!(
                    "bare specifier `{name}` is not declared in project package.json dependencies"
                )
            } else {
                "bare module specifiers are not enabled; use a vael:* module, relative/absolute path, or opt-in npm:/gh: (--allow-npm / --allow-github)".to_owned()
            };
            return Err(Error::new_resolving_message(base, name, msg));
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
    external: Rc<ExternalModuleState>,
    portable_env_loaded: Rc<RefCell<bool>>,
}

impl Loader for VaelLoader {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> Result<Module<'js, Declared>> {
        // Serve the shared inert `vael:env` shim verbatim (identity
        // helpers, frozen default; no registration or globals) and
        // record that the portable door was loaded in this evaluation.
        if name == vaelenv::MODULE_SPECIFIER {
            *self.portable_env_loaded.borrow_mut() = true;
            return Module::declare(ctx.clone(), name, vaelenv::MODULE_JS);
        }
        if let Some(builtin) = find_builtin(name) {
            let source = build_esm_wrapper(builtin.specifier, builtin.exports);
            return Module::declare(ctx.clone(), name, source);
        }
        if let Some(host_mod) = self.registry.find(name) {
            let source = build_esm_wrapper(host_mod.specifier(), host_mod.exports());
            return Module::declare(ctx.clone(), name, source);
        }
        match self.external.try_load(name) {
            Ok(Some(js_source)) => {
                let module = Module::declare(ctx.clone(), name, js_source)?;
                if let Ok(meta) = module.meta() {
                    let _ = meta.set("url", name);
                }
                return Ok(module);
            }
            Ok(None) => {}
            Err(reason) => return Err(Error::new_loading_message(name, reason)),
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

fn build_host_context(
    options: VaelJsOptions,
    loaded_files: &Rc<RefCell<BTreeSet<PathBuf>>>,
    portable_env_loaded: &Rc<RefCell<bool>>,
) -> Rc<HostContext> {
    let active_context = if options.active_context.is_empty() {
        DEFAULT_CONTEXT.to_owned()
    } else {
        options.active_context
    };
    let state_scope = options
        .task_meta
        .as_ref()
        .filter(|m| !m.state_scope.is_empty())
        .map_or_else(
            || {
                options.task_meta.as_ref().map_or_else(
                    || active_context.clone(),
                    |m| format!("{active_context}/{}", m.name),
                )
            },
            |m| m.state_scope.clone(),
        );
    Rc::new(HostContext {
        project_root: options.project_root,
        active_context,
        env: Rc::new(RefCell::new(options.env)),
        exported_env: Rc::new(RefCell::new(IndexMap::new())),
        added_paths: Rc::new(RefCell::new(Vec::new())),
        inputs: options.inputs,
        outputs: Rc::new(RefCell::new(BTreeMap::new())),
        all_outputs: options.all_outputs,
        redactor: options.redactor,
        policy: options.policy,
        stdout: options.stdout,
        stderr: options.stderr,
        tool_bridge: options.tool_bridge,
        ospm_bridge: options.ospm_bridge,
        state_bridge: options.state_bridge,
        state_scope,
        vault_bridge: options.vault_bridge,
        inventory_bridge: options.inventory_bridge,
        schedules: options.schedules,
        ssh_state: Rc::new(RefCell::new(vaeljs_std::ssh::SshState::new())),
        loaded_files: Rc::clone(loaded_files),
        portable_env_loaded: Rc::clone(portable_env_loaded),
        legacy_registration_seen: Rc::new(RefCell::new(false)),
        evaluated_project: Rc::new(RefCell::new(None)),
        registered_task_handlers: Rc::new(RefCell::new(BTreeMap::new())),
        registered_step_handlers: Rc::new(RefCell::new(BTreeMap::new())),
        registered_hook_handlers: Rc::new(RefCell::new(BTreeMap::new())),
        target_handler_name: None,
        timers: Rc::new(RefCell::new(crate::timers::TimerQueue::new())),
        reactor: Rc::new(crate::reactor::AsyncReactor::new(options.tokio_handle)),
        db_state: Rc::new(RefCell::new(crate::builtin_db::DbState::new())),
    })
}

const MAX_TIMER_TICKS: usize = 100_000;

fn pump_one_due_timer(
    ctx: &Ctx<'_>,
    timers: &Rc<RefCell<crate::timers::TimerQueue>>,
    label: &str,
) -> std::result::Result<bool, Diagnostic> {
    if timers
        .borrow_mut()
        .next_deadline()
        .is_none_or(|d| d > std::time::Instant::now())
    {
        return Ok(false);
    }
    if let Some(callback) = timers.borrow_mut().pop_next_due(std::time::Instant::now()) {
        let func = callback.restore(ctx).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Runtime,
                "VH608",
                format!("failed to restore JS timer callback in {label}: {e}"),
            )
        })?;
        let _: Value<'_> = func.call(()).catch(ctx).map_err(|caught| {
            Diagnostic::new(
                DiagnosticCategory::Runtime,
                "VH608",
                format!("uncaught error in JS timer callback in {label}: {caught}"),
            )
        })?;
    }
    Ok(true)
}

fn drive_promise<'js, T: rquickjs::FromJs<'js>>(
    ctx: &Ctx<'js>,
    timers: &Rc<RefCell<crate::timers::TimerQueue>>,
    reactor: &crate::reactor::AsyncReactor,
    promise: &rquickjs::Promise<'js>,
    label: &str,
) -> std::result::Result<T, Diagnostic> {
    let mut ticks = 0usize;
    loop {
        ctx.drain_jobs().map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Runtime,
                "VH608",
                format!("unhandled JS job error in {label}: {e}"),
            )
        })?;
        if let Some(res) = promise.result::<T>() {
            return res.catch(ctx).map_err(|caught| {
                Diagnostic::new(
                    DiagnosticCategory::Runtime,
                    "VH607",
                    format!("JS handler {label:?} rejected: {caught}"),
                )
            });
        }
        if reactor.drain_ready(ctx)? > 0 {
            continue;
        }
        if pump_one_due_timer(ctx, timers, label)? {
            continue;
        }
        let next_timer = timers.borrow_mut().next_deadline();
        if reactor.has_pending() {
            reactor.wait_until(next_timer);
        } else if let Some(deadline) = next_timer {
            let now = std::time::Instant::now();
            if deadline > now {
                std::thread::sleep(deadline.saturating_duration_since(now));
            }
        } else {
            return promise.finish::<T>().catch(ctx).map_err(|caught| {
                Diagnostic::new(
                    DiagnosticCategory::Runtime,
                    "VH607",
                    format!("JS handler {label:?} rejected: {caught}"),
                )
            });
        }
        ticks += 1;
        if ticks >= MAX_TIMER_TICKS {
            return Err(Diagnostic::new(
                DiagnosticCategory::Runtime,
                "VH608",
                format!("JS event loop exceeded {MAX_TIMER_TICKS} ticks in {label}"),
            ));
        }
    }
}

fn drain_jobs_and_timers(
    ctx: &Ctx<'_>,
    timers: &Rc<RefCell<crate::timers::TimerQueue>>,
    reactor: &crate::reactor::AsyncReactor,
) -> std::result::Result<(), Diagnostic> {
    let mut ticks = 0usize;
    loop {
        ctx.drain_jobs().map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Runtime,
                "VH608",
                format!("unhandled JS job error: {e}"),
            )
        })?;
        let settled = reactor.drain_ready(ctx)?;
        ctx.drain_jobs().map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Runtime,
                "VH608",
                format!("unhandled JS job error: {e}"),
            )
        })?;
        while pump_one_due_timer(ctx, timers, "runtime")? {
            ctx.drain_jobs().map_err(|e| {
                Diagnostic::new(
                    DiagnosticCategory::Runtime,
                    "VH608",
                    format!("unhandled JS job error: {e}"),
                )
            })?;
        }
        let has_timers = timers.borrow().has_active_refed();
        let has_reactor = reactor.has_pending();
        if !has_timers && !has_reactor && settled == 0 {
            return Ok(());
        }
        let next_timer = timers.borrow_mut().next_deadline();
        if has_reactor {
            reactor.wait_until(next_timer);
        } else if let Some(deadline) = next_timer {
            let now = std::time::Instant::now();
            if deadline > now {
                std::thread::sleep(deadline.saturating_duration_since(now));
            }
        }
        ticks += 1;
        if ticks >= MAX_TIMER_TICKS {
            return Err(Diagnostic::new(
                DiagnosticCategory::Runtime,
                "VH608",
                format!("JS event loop exceeded {MAX_TIMER_TICKS} ticks"),
            ));
        }
    }
}

fn run_with_runtime<F>(
    mut options: VaelJsOptions,
    f: F,
) -> std::result::Result<(Rc<HostContext>, JsRunOutput), Diagnostic>
where
    F: for<'js> FnOnce(&Ctx<'js>, &Rc<HostContext>) -> std::result::Result<(), Diagnostic>,
{
    let mut registry = HostRegistry::new();
    register_default_modules(&mut registry);
    let registry = Rc::new(registry);

    let module_policy = std::mem::take(&mut options.module_policy);
    let remote_transport = options.remote_transport.take();
    let project_root = options.project_root.clone();
    let loaded_files = Rc::new(RefCell::new(BTreeSet::new()));
    let loaded_external_modules = Rc::new(RefCell::new(BTreeSet::new()));
    let portable_env_loaded = Rc::new(RefCell::new(false));
    let external = Rc::new(ExternalModuleState::new(
        module_policy,
        project_root,
        remote_transport,
        Rc::clone(&loaded_external_modules),
    ));
    let host = build_host_context(options, &loaded_files, &portable_env_loaded);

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
            external: Rc::clone(&external),
            portable_env_loaded: Rc::clone(&portable_env_loaded),
        },
        VaelLoader {
            registry: Rc::clone(&registry),
            loaded_files: Rc::clone(&loaded_files),
            external,
            portable_env_loaded,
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
            drain_jobs_and_timers(&ctx, &host.timers, &host.reactor)?;
            Ok(())
        })();
        // Clear persistent roots before dropping runtime, even when `f` returns an error.
        host.registered_task_handlers.borrow_mut().clear();
        host.registered_step_handlers.borrow_mut().clear();
        host.registered_hook_handlers.borrow_mut().clear();
        host.timers.borrow_mut().clear();
        host.db_state.borrow_mut().clear();
        host.reactor.clear();
        res
    })?;

    let out = JsRunOutput {
        outputs: host.outputs.borrow().clone(),
        env: host.env.borrow().clone(),
        exported_env: host.exported_env.borrow().clone(),
        added_paths: host.added_paths.borrow().clone(),
        loaded_files: loaded_files.borrow().clone(),
        loaded_external_modules: loaded_external_modules.borrow().clone(),
    };
    Ok((host, out))
}

fn evaluate_module_source<'js>(
    ctx: &Ctx<'js>,
    host: &HostContext,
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
    let _: Value<'js> = drive_promise(ctx, &host.timers, &host.reactor, &promise, module_name)?;
    let ns = eval_mod.namespace().catch(ctx).map_err(|caught| {
        Diagnostic::new(
            DiagnosticCategory::Runtime,
            "VH603",
            format!("JS namespace error in {module_name}: {caught}"),
        )
    })?;
    Ok(ns.as_value().clone())
}

/// Single ingestion point for a config module's default export.
///
/// Provenance is tracked during evaluation, never inferred from the
/// exported value (the portable `vael:env` helpers are the identity
/// function, so a value they touched is indistinguishable from a
/// hand-built one):
///
/// - `portable_loaded`: the inert `vael:env` shim was resolved/loaded
///   anywhere in the evaluation graph for this file.
/// - `legacy_registered`: a legacy registering API ran (`vael:hearth`
///   `defineConfig`/`defineEnv`, or another legacy door such as
///   `vael:tasks` that already populated the evaluated project).
/// - `default_present`: the namespace has a `default` binding
///   (presence, not truthiness).
///
/// Mixed sources (all three) are rejected naming the two sources and
/// never any values, based on binding presence before any conversion
/// of the default value.
///
/// Non-portable evaluations keep the exact pre-adapter behaviour,
/// which differs by call site and is preserved deliberately:
///
/// - Config loading: legacy registration is the sole ingestion and an
///   object default is ignored when anything registered; a default
///   that does not convert to an object (`null`, `undefined`, numbers,
///   …) is silently ignored, as before.
/// - Handler/step/hook re-evaluation (`evaluate_entry_module`): an
///   object default is ingested unconditionally, even after legacy
///   registration — this is the established re-evaluation semantics
///   by which a default's task/step/hook handlers replace the
///   registered ones at invocation time. Non-object defaults are
///   likewise ignored.
///
/// Portable-only evaluations (shim loaded, nothing legacy registered)
/// are the new door: the default must be a config object and is
/// ingested exactly once.
#[derive(Clone, Copy)]
enum DefaultIngestion {
    Config,
    Handler,
}

fn ingest_default_object<'js>(
    ctx: &Ctx<'js>,
    host: &HostContext,
    def_obj: &Object<'js>,
    source: &str,
    category: DiagnosticCategory,
) -> std::result::Result<(), Diagnostic> {
    crate::modules::hearth::ingest_project_object(ctx, host, def_obj)
        .catch(ctx)
        .map_err(|caught| {
            Diagnostic::new(
                category,
                "VH604",
                format!("invalid default export in {source}: {caught}"),
            )
        })
}

fn ingest_default_export<'js>(
    ctx: &Ctx<'js>,
    host: &HostContext,
    ns_val: &Value<'js>,
    source: &str,
    kind: DefaultIngestion,
) -> std::result::Result<(), Diagnostic> {
    let Some(ns_obj) = ns_val.as_object() else {
        return Ok(());
    };
    if !ns_obj.contains_key("default").unwrap_or(false) {
        return Ok(());
    }
    // Snapshot after evaluation settled (`evaluate_module_source`
    // drains the top-level promise) and before this ingestion, so a
    // portable default cannot pollute its own provenance bits.
    let portable_loaded = host.is_portable_env_loaded();
    let legacy_registered = host.has_legacy_registration();
    if portable_loaded && legacy_registered {
        return Err(Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH604",
            format!(
                "mixed configuration sources in {source}: evaluation loaded the portable `vael:env` module and also invoked legacy registration (`vael:hearth` defineConfig/defineEnv or another legacy registering API) while exporting a default; remove one source (mixed sources are rejected, never merged or silently discarded)"
            ),
        ));
    }
    let category = match kind {
        DefaultIngestion::Config => DiagnosticCategory::Validation,
        DefaultIngestion::Handler => DiagnosticCategory::Runtime,
    };
    if !portable_loaded {
        // Pre-adapter conversion semantics: only `Option<Object>`
        // successes are ingested; anything else is ignored, never an
        // error, in both call sites.
        let legacy_default: Option<Object<'js>> = ns_obj
            .get::<_, Option<Object<'js>>>("default")
            .ok()
            .flatten();
        return match kind {
            DefaultIngestion::Config => {
                if legacy_registered {
                    Ok(())
                } else if let Some(def_obj) = legacy_default {
                    ingest_default_object(ctx, host, &def_obj, source, category)
                } else {
                    Ok(())
                }
            }
            DefaultIngestion::Handler => {
                if let Some(def_obj) = legacy_default {
                    ingest_default_object(ctx, host, &def_obj, source, category)
                } else {
                    Ok(())
                }
            }
        };
    }
    // Portable-only: presence was established above, so a non-object
    // default is a hard error on the new door (no legacy file could
    // have relied on ignoring it through this door).
    let def_val: Value<'js> = ns_obj.get("default").map_err(|caught| {
        Diagnostic::new(
            category,
            "VH604",
            format!("invalid default export in {source}: {caught}"),
        )
    })?;
    let Some(def_obj) = def_val.as_object().cloned() else {
        return Err(Diagnostic::new(
            category,
            "VH604",
            format!("invalid default export in {source}: default export must be a config object"),
        ));
    };
    ingest_default_object(ctx, host, &def_obj, source, category)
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
        let ns_val = evaluate_module_source(ctx, host, &module_name, &js_source)?;
        ingest_default_export(
            ctx,
            host,
            &ns_val,
            &canonical.display().to_string(),
            DefaultIngestion::Config,
        )?;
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
        loaded_external_modules: out.loaded_external_modules,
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

    let (_host, out) = run_with_runtime(options, |ctx, host| {
        let _ = evaluate_module_source(ctx, host, &module_name, &js_source)?;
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

fn read_and_prepare_entry(
    entry_path: &Path,
) -> std::result::Result<(PathBuf, String, String), Diagnostic> {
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
    Ok((canonical, module_name, js_source))
}

fn evaluate_entry_module(
    ctx: &Ctx<'_>,
    host: &HostContext,
    module_name: &str,
    js_source: &str,
) -> std::result::Result<(), Diagnostic> {
    let ns_val = evaluate_module_source(ctx, host, module_name, js_source)?;
    // Handler re-evaluation has its own pre-adapter semantics (see
    // `ingest_default_export`): non-portable object defaults ingest
    // unconditionally so default handlers replace registered ones,
    // portable-only defaults ingest once, and genuinely mixed files
    // are still rejected here.
    ingest_default_export(ctx, host, &ns_val, module_name, DefaultIngestion::Handler)?;
    Ok(())
}

fn build_ctx_object<'js>(
    ctx: &Ctx<'js>,
    host: &HostContext,
    task_meta: Option<&vael_mod_tasks::TaskContextMeta>,
    key: &str,
    is_task: bool,
) -> std::result::Result<Object<'js>, Diagnostic> {
    let effective_meta = task_meta
        .cloned()
        .unwrap_or_else(|| synthesize_task_context_meta(host, key, is_task));
    let redactor = host.redactor.clone();
    let bindings = vael_mod_tasks::TaskContextBindings {
        meta: &effective_meta,
        env: &host.env,
        exported_env: &host.exported_env,
        added_paths: &host.added_paths,
        add_mask: Some(Rc::new(move |s| redactor.register(s))),
        state_bridge: host.state_bridge.clone(),
        inputs: &host.inputs,
        outputs: &host.outputs,
        all_outputs: &host.all_outputs,
    };
    vael_mod_tasks::build_task_context_object(ctx, &bindings).map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Runtime,
            "VH606",
            format!("failed to construct TaskContext for {key:?}: {e}"),
        )
    })
}

fn call_and_resolve<'js>(
    ctx: &Ctx<'js>,
    host: &HostContext,
    func: &Function<'js>,
    arg: Object<'js>,
    label: &str,
) -> std::result::Result<Value<'js>, Diagnostic> {
    let raw_ret: Value<'_> = func.call((arg,)).catch(ctx).map_err(|caught| {
        Diagnostic::new(
            DiagnosticCategory::Runtime,
            "VH607",
            format!("JS handler {label:?} threw an error: {caught}"),
        )
    })?;
    if let Some(promise) = raw_ret.as_promise() {
        drive_promise(ctx, &host.timers, &host.reactor, promise, label)
    } else {
        Ok(raw_ret)
    }
}

fn run_registered_handler(
    entry_path: &Path,
    key: &str,
    is_task: bool,
    options: VaelJsOptions,
) -> std::result::Result<JsRunOutput, Diagnostic> {
    let (canonical, module_name, js_source) = read_and_prepare_entry(entry_path)?;
    let task_meta = options.task_meta.clone();
    let (_host, out) = run_with_runtime(options, |ctx, host| {
        evaluate_entry_module(ctx, host, &module_name, &js_source)?;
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
        let task_ctx = build_ctx_object(ctx, host, task_meta.as_ref(), key, is_task)?;
        let resolved = call_and_resolve(ctx, host, &func, task_ctx, key)?;
        handle_js_handler_return(ctx, host, key, &resolved)?;
        Ok(())
    })?;
    Ok(out)
}

/// Evaluates a JS lifecycle predicate hook (`if` or `force`) returning `bool` or `Promise<bool>`.
///
/// # Errors
///
/// Returns runtime diagnostics if restoring/executing the hook fails or returns a non-boolean.
pub fn eval_ts_bool_hook(
    entry_path: &Path,
    hook_key: &str,
    check_recovery_only_if_failed: bool,
    options: VaelJsOptions,
) -> std::result::Result<bool, Diagnostic> {
    let (canonical, module_name, js_source) = read_and_prepare_entry(entry_path)?;
    let task_meta = options.task_meta.clone();
    let result = Rc::new(RefCell::new(false));
    let result_slot = Rc::clone(&result);

    let _ = run_with_runtime(options, |ctx, host| {
        evaluate_entry_module(ctx, host, &module_name, &js_source)?;
        let Some(persistent_fn) = host
            .registered_hook_handlers
            .borrow()
            .get(hook_key)
            .cloned()
        else {
            return Err(Diagnostic::new(
                DiagnosticCategory::NotFound,
                "VH404",
                format!(
                    "JS hook {hook_key:?} was not registered in {}",
                    canonical.display()
                ),
            ));
        };
        let func = persistent_fn.restore(ctx).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Runtime,
                "VH606",
                format!("failed to restore JS hook {hook_key:?}: {e}"),
            )
        })?;
        if check_recovery_only_if_failed {
            let to_str: Function<'_> = ctx.eval("Function.prototype.toString").map_err(|e| {
                Diagnostic::new(DiagnosticCategory::Runtime, "VH606", e.to_string())
            })?;
            let fn_src: String = to_str
                .call((rquickjs::function::This(func.clone()),))
                .unwrap_or_default();
            let mentions_recovery = fn_src.contains("failure")
                || fn_src.contains("always")
                || fn_src.contains("outcomes")
                || fn_src.contains("success");
            if !mentions_recovery {
                *result_slot.borrow_mut() = false;
                return Ok(());
            }
        }
        let task_ctx = build_ctx_object(ctx, host, task_meta.as_ref(), hook_key, true)?;
        let resolved = call_and_resolve(ctx, host, &func, task_ctx, hook_key)?;
        if resolved.is_error() {
            let formatted = format_js_error_object(resolved.as_object());
            return Err(Diagnostic::new(
                DiagnosticCategory::Runtime,
                "VH607",
                format!("JS hook {hook_key:?} returned an error: {formatted}"),
            ));
        }
        let Some(flag) = resolved.as_bool() else {
            return Err(Diagnostic::new(
                DiagnosticCategory::Runtime,
                "VH607",
                format!("JS hook {hook_key:?} must return boolean or Promise<boolean>"),
            ));
        };
        *result_slot.borrow_mut() = flag;
        Ok(())
    })?;

    let value = *result.borrow();
    Ok(value)
}

/// Evaluates a JS `timeout` hook returning `number | null | undefined | Promise<number | ...>`.
///
/// # Errors
///
/// Returns runtime diagnostics if executing the hook fails or returns an invalid timeout value.
pub fn eval_ts_timeout_hook(
    entry_path: &Path,
    hook_key: &str,
    options: VaelJsOptions,
) -> std::result::Result<Option<u64>, Diagnostic> {
    let (canonical, module_name, js_source) = read_and_prepare_entry(entry_path)?;
    let task_meta = options.task_meta.clone();
    let result = Rc::new(RefCell::new(None));
    let result_slot = Rc::clone(&result);

    let _ = run_with_runtime(options, |ctx, host| {
        evaluate_entry_module(ctx, host, &module_name, &js_source)?;
        let Some(persistent_fn) = host
            .registered_hook_handlers
            .borrow()
            .get(hook_key)
            .cloned()
        else {
            return Err(Diagnostic::new(
                DiagnosticCategory::NotFound,
                "VH404",
                format!(
                    "JS hook {hook_key:?} was not registered in {}",
                    canonical.display()
                ),
            ));
        };
        let func = persistent_fn.restore(ctx).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Runtime,
                "VH606",
                format!("failed to restore JS hook {hook_key:?}: {e}"),
            )
        })?;
        let task_ctx = build_ctx_object(ctx, host, task_meta.as_ref(), hook_key, true)?;
        let resolved = call_and_resolve(ctx, host, &func, task_ctx, hook_key)?;
        if resolved.is_error() {
            let formatted = format_js_error_object(resolved.as_object());
            return Err(Diagnostic::new(
                DiagnosticCategory::Runtime,
                "VH607",
                format!("JS hook {hook_key:?} returned an error: {formatted}"),
            ));
        }
        if resolved.is_undefined() || resolved.is_null() {
            *result_slot.borrow_mut() = None;
            return Ok(());
        }
        let secs = if let Some(n) = resolved.as_int()
            && let Ok(u) = u64::try_from(n)
        {
            u
        } else if let Some(f) = resolved.as_float()
            && f.is_finite()
            && f >= 0.0
        {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let u = f.round() as u64;
            u
        } else {
            return Err(Diagnostic::new(
                DiagnosticCategory::Runtime,
                "VH607",
                format!(
                    "JS timeout hook {hook_key:?} must return a non-negative number, null, or undefined"
                ),
            ));
        };
        *result_slot.borrow_mut() = Some(secs);
        Ok(())
    })?;

    let value = *result.borrow();
    Ok(value)
}

fn format_js_error_object(obj: Option<&Object<'_>>) -> String {
    let Some(obj) = obj else {
        return "Error".to_owned();
    };
    let name = obj
        .get::<_, Option<String>>("name")
        .ok()
        .flatten()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Error".to_owned());
    let tag = obj
        .get::<_, Option<String>>("_tag")
        .ok()
        .flatten()
        .filter(|s| !s.is_empty());
    let message = obj
        .get::<_, Option<String>>("message")
        .ok()
        .flatten()
        .unwrap_or_default();
    let code = obj
        .get::<_, Option<String>>("code")
        .ok()
        .flatten()
        .filter(|s| !s.is_empty());

    let display_name = if let Some(tag) = tag.filter(|t| t != &name) {
        format!("{name}({tag})")
    } else {
        name
    };
    let head = if message.is_empty() {
        display_name
    } else {
        format!("{display_name}: {message}")
    };
    if let Some(code) = code
        && !message.starts_with(&format!("[{code}]"))
    {
        format!("[{code}] {head}")
    } else {
        head
    }
}

fn format_js_failure_value<'js>(ctx: &Ctx<'js>, err_val: &Value<'js>) -> String {
    if err_val.is_error() || err_val.is_object() {
        return format_js_error_object(err_val.as_object());
    }
    if let Some(s) = err_val.as_string()
        && let Ok(txt) = s.to_string()
    {
        return txt;
    }
    ctx.json_stringify(err_val.clone())
        .ok()
        .flatten()
        .and_then(|s| s.to_string().ok())
        .unwrap_or_else(|| "Result fail".to_owned())
}

fn check_result_return<'js>(
    ctx: &Ctx<'js>,
    ret: &Value<'js>,
) -> std::result::Result<Option<Value<'js>>, Diagnostic> {
    let Ok(mods) = ctx.globals().get::<_, Object<'js>>(INTERNAL_MODULES_KEY) else {
        return Ok(None);
    };
    let Ok(results_mod) = mods.get::<_, Object<'js>>(vaeljs_builtins::results::SPECIFIER) else {
        return Ok(None);
    };
    let Ok(is_result) = results_mod.get::<_, Function<'js>>("isResult") else {
        return Ok(None);
    };
    if !is_result.call::<_, bool>((ret.clone(),)).unwrap_or(false) {
        return Ok(None);
    }
    let Some(ret_obj) = ret.as_object() else {
        return Ok(None);
    };
    let is_fail = results_mod
        .get::<_, Function<'js>>("isFail")
        .ok()
        .and_then(|f| f.call::<_, bool>((ret.clone(),)).ok())
        .unwrap_or(false);
    if is_fail {
        let err_val: Value<'js> = ret_obj
            .get("error")
            .unwrap_or_else(|_| Value::new_undefined(ctx.clone()));
        return Err(Diagnostic::new(
            DiagnosticCategory::Runtime,
            "VH607",
            format!(
                "JS handler returned failed Result: {}",
                format_js_failure_value(ctx, &err_val)
            ),
        ));
    }
    let inner: Value<'js> = ret_obj
        .get("value")
        .unwrap_or_else(|_| Value::new_undefined(ctx.clone()));
    Ok(Some(inner))
}

fn handle_js_handler_return<'js>(
    ctx: &Ctx<'js>,
    host: &HostContext,
    key: &str,
    ret: &Value<'js>,
) -> std::result::Result<(), Diagnostic> {
    if let Some(inner) = check_result_return(ctx, ret).map_err(|d| {
        Diagnostic::new(
            d.category,
            d.code,
            format!("JS handler {key:?} failed: {}", d.message),
        )
    })? {
        return handle_js_handler_return(ctx, host, key, &inner);
    }
    if ret.is_undefined() || ret.is_null() {
        return Ok(());
    }
    if ret.is_error() {
        let formatted = format_js_error_object(ret.as_object());
        return Err(Diagnostic::new(
            DiagnosticCategory::Runtime,
            "VH607",
            format!("JS handler {key:?} returned an error: {formatted}"),
        ));
    }
    if ret.is_object()
        && !ret.is_array()
        && !ret.is_function()
        && let Some(obj) = ret.as_object()
    {
        let mut out_guard = host.outputs.borrow_mut();
        for prop in obj.props::<String, Value<'js>>() {
            let (k, v) = prop.map_err(|e| {
                Diagnostic::new(
                    DiagnosticCategory::Runtime,
                    "VH607",
                    format!("JS handler {key:?} returned invalid output key/value: {e}"),
                )
            })?;
            if v.is_undefined() {
                continue;
            }
            let rendered = if let Some(s) = v.as_string() {
                s.to_string().map_err(|e| {
                    Diagnostic::new(
                        DiagnosticCategory::Runtime,
                        "VH607",
                        format!("JS handler {key:?} failed to read output string {k:?}: {e}"),
                    )
                })?
            } else if let Some(b) = v.as_bool() {
                b.to_string()
            } else if let Some(n) = v.as_int() {
                n.to_string()
            } else if let Some(f) = v.as_float() {
                f.to_string()
            } else {
                ctx.json_stringify(v)
                    .map_err(|e| {
                        Diagnostic::new(
                            DiagnosticCategory::Runtime,
                            "VH607",
                            format!("JS handler {key:?} failed to stringify output {k:?}: {e}"),
                        )
                    })?
                    .map(|s| s.to_string())
                    .transpose()
                    .map_err(|e| {
                        Diagnostic::new(
                            DiagnosticCategory::Runtime,
                            "VH607",
                            format!("JS handler {key:?} failed to read output JSON {k:?}: {e}"),
                        )
                    })?
                    .unwrap_or_else(|| "null".to_owned())
            };
            out_guard.insert(k, rendered);
        }
        return Ok(());
    }

    Err(Diagnostic::new(
        DiagnosticCategory::Runtime,
        "VH607",
        format!(
            "JS handler {key:?} returned an unsupported value; expected void, Error, an outputs object, a vael:results Result, or a Promise resolving to one"
        ),
    ))
}

fn synthesize_task_context_meta(
    host: &HostContext,
    key: &str,
    is_task: bool,
) -> vael_mod_tasks::TaskContextMeta {
    let project_ref = host.evaluated_project.borrow();
    if is_task
        && let Some(project) = project_ref.as_ref()
        && let Some(task) = project.tasks.get(key)
    {
        return vael_mod_tasks::TaskContextMeta {
            id: task.id.clone().unwrap_or_else(|| key.to_owned()),
            name: task.name.clone().unwrap_or_else(|| key.to_owned()),
            kind: "task".to_owned(),
            description: task.description.clone(),
            help: task.help.clone(),
            needs: task.needs.clone(),
            uses: task
                .action
                .as_ref()
                .and_then(|a| a.uses.clone())
                .unwrap_or_else(|| "vaeljs".to_owned()),
            context: host.active_context.clone(),
            cwd: host.project_root.clone(),
            project_root: host.project_root.clone(),
            args: task.action.as_ref().map_or_default(|a| a.args.clone()),
            force: false,
            timeout: task.timeout,
            allow_failure: task.allow_failure,
            stateful: task.stateful,
            state_scope: format!("{}/{key}", host.active_context),
            matrix: BTreeMap::new(),
            outcomes: BTreeMap::new(),
            has_failure: false,
        };
    }
    if !is_task && let Some(project) = project_ref.as_ref() {
        for (job_key, job) in &project.jobs {
            for (idx, step) in job.steps.iter().enumerate() {
                let sid = step
                    .id
                    .clone()
                    .unwrap_or_else(|| format!("{job_key}:step:{}", idx + 1));
                if sid == key {
                    return vael_mod_tasks::TaskContextMeta {
                        id: sid.clone(),
                        name: step.name.clone().unwrap_or(sid.clone()),
                        kind: "step".to_owned(),
                        description: None,
                        help: None,
                        needs: Vec::new(),
                        uses: step.uses.clone().unwrap_or_else(|| "vaeljs".to_owned()),
                        context: host.active_context.clone(),
                        cwd: host.project_root.clone(),
                        project_root: host.project_root.clone(),
                        args: Vec::new(),
                        force: false,
                        timeout: step.timeout,
                        allow_failure: step.allow_failure,
                        stateful: step.stateful,
                        state_scope: format!("{}/{job_key}/{sid}", host.active_context),
                        matrix: BTreeMap::new(),
                        outcomes: BTreeMap::new(),
                        has_failure: false,
                    };
                }
            }
        }
    }
    vael_mod_tasks::TaskContextMeta {
        id: key.to_owned(),
        name: key.to_owned(),
        kind: if is_task { "task" } else { "step" }.to_owned(),
        uses: "vaeljs".to_owned(),
        context: host.active_context.clone(),
        cwd: host.project_root.clone(),
        project_root: host.project_root.clone(),
        state_scope: format!("{}/{key}", host.active_context),
        ..vael_mod_tasks::TaskContextMeta::default()
    }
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
import { defineConfig, defineEnv, env } from "vael:hearth";
import { task, setOutput } from "vael:tasks";
import { greeting } from "./helper.ts";

task("greet", {
  description: "Say hello",
  run() {
    setOutput("msg", `${greeting}:${env.get("APP_ENV")}`);
  },
});

defineEnv({
  env: { ALIAS_OK: "yes" },
});

export default defineConfig({
  env: { APP_ENV: "dev" },
});
"#,
        )
        .unwrap();

        let evaluated = eval_config_file(&entry, VaelJsOptions::new(dir.path())).unwrap();
        assert!(
            evaluated
                .project
                .environment
                .iter()
                .any(|e| e.key == "APP_ENV" && e.value == "dev")
        );
        assert!(
            evaluated
                .project
                .environment
                .iter()
                .any(|e| e.key == "ALIAS_OK" && e.value == "yes")
        );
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

    #[test]
    fn handler_return_supports_void_error_object_and_promises() {
        let dir = tempfile::tempdir().unwrap();
        let entry = dir.path().join("vaelenv.ts");
        std::fs::write(
            &entry,
            r#"
import { task } from "vael:tasks";

task("void_ok", { run() {} });
task("obj_ok", { run() { return { value: "test", count: 42, ok: true, nested: { a: 1 } }; } });
task("err_ret", { run() { return new Error("sync-err"); } });
task("p_void_ok", { async run() {} });
task("p_obj_ok", { async run() { return { asyncVal: "done" }; } });
task("p_err_ret", { async run() { return new Error("async-err"); } });
task("p_reject", { async run() { throw new Error("async-reject"); } });
task("bad_num", { run() { return 123 as unknown as undefined; } });
task("bad_p_arr", { async run() { return [1, 2] as unknown as undefined; } });
"#,
        )
        .unwrap();

        assert!(run_ts_task_handler(&entry, "void_ok", VaelJsOptions::new(dir.path())).is_ok());
        assert!(run_ts_task_handler(&entry, "p_void_ok", VaelJsOptions::new(dir.path())).is_ok());

        let obj_out =
            run_ts_task_handler(&entry, "obj_ok", VaelJsOptions::new(dir.path())).unwrap();
        assert_eq!(
            obj_out.outputs.get("value").map(String::as_str),
            Some("test")
        );
        assert_eq!(obj_out.outputs.get("count").map(String::as_str), Some("42"));
        assert_eq!(obj_out.outputs.get("ok").map(String::as_str), Some("true"));
        assert_eq!(
            obj_out.outputs.get("nested").map(String::as_str),
            Some("{\"a\":1}")
        );

        let p_obj_out =
            run_ts_task_handler(&entry, "p_obj_ok", VaelJsOptions::new(dir.path())).unwrap();
        assert_eq!(
            p_obj_out.outputs.get("asyncVal").map(String::as_str),
            Some("done")
        );

        let e1 =
            run_ts_task_handler(&entry, "err_ret", VaelJsOptions::new(dir.path())).unwrap_err();
        assert_eq!(e1.code, "VH607");
        assert!(e1.message.contains("sync-err"), "{e1:?}");

        let e2 =
            run_ts_task_handler(&entry, "p_err_ret", VaelJsOptions::new(dir.path())).unwrap_err();
        assert_eq!(e2.code, "VH607");
        assert!(e2.message.contains("async-err"), "{e2:?}");

        let e3 =
            run_ts_task_handler(&entry, "p_reject", VaelJsOptions::new(dir.path())).unwrap_err();
        assert_eq!(e3.code, "VH607");
        assert!(e3.message.contains("async-reject"), "{e3:?}");

        let e4 =
            run_ts_task_handler(&entry, "bad_num", VaelJsOptions::new(dir.path())).unwrap_err();
        assert_eq!(e4.code, "VH607");

        let e5 =
            run_ts_task_handler(&entry, "bad_p_arr", VaelJsOptions::new(dir.path())).unwrap_err();
        assert_eq!(e5.code, "VH607");
    }

    #[test]
    fn handler_receives_task_context_with_outputs_env_cwd_and_meta() {
        let dir = tempfile::tempdir().unwrap();
        let entry = dir.path().join("vaelenv.ts");
        std::fs::write(
            &entry,
            r#"
import { task } from "vael:tasks";

task("worker", {
  description: "Worker description",
  needs: ["prev"],
  run(ctx) {
    return {
      summary: [
        ctx.name,
        ctx.description,
        ctx.meta.needs.join(","),
        ctx.cwd,
        ctx.env.FOO,
        ctx.env.get("FOO"),
        ctx.outputs.prev.val,
        ctx.inputs.target,
      ].join("|"),
    };
  },
});
"#,
        )
        .unwrap();

        let mut opts = VaelJsOptions::new(dir.path().join("sub"));
        opts.env.insert("FOO".into(), "env-ok".into());
        opts.inputs.insert("target".into(), "linux".into());
        opts.all_outputs.insert(
            "prev".into(),
            BTreeMap::from([("val".into(), "from-prev".into())]),
        );

        let out = run_ts_task_handler(&entry, "worker", opts).unwrap();
        let expected_cwd = dir.path().join("sub").to_string_lossy().into_owned();
        assert_eq!(
            out.outputs.get("summary").map(String::as_str),
            Some(
                format!(
                    "worker|Worker description|prev|{expected_cwd}|env-ok|env-ok|from-prev|linux"
                )
                .as_str()
            )
        );
    }

    #[test]
    fn evaluates_js_lifecycle_hooks_and_workflow_command_logging() {
        let dir = tempfile::tempdir().unwrap();
        let entry = dir.path().join("vaelenv.ts");
        std::fs::write(
            &entry,
            r#"
import { task } from "vael:tasks";

task("guarded", {
  async if(ctx) {
    return ctx.env.RUN === "yes" && ctx.matrix.os === "linux";
  },
  force(ctx) {
    return ctx.inputs.override === "1";
  },
  async timeout() {
    return 15;
  },
  run(ctx) {
    ctx.exportEnv("SHARED", "v1");
    ctx.addPath("/opt/v1/bin");
    console.log("::add-mask::super-secret");
    console.log("::set-output name=logOut::from-log");
    console.log("::set-env name=LOG_ENV::from-env-cmd");
    console.log("visible super-secret line");
  },
});
"#,
        )
        .unwrap();

        let mut opts = VaelJsOptions::new(dir.path());
        opts.env.insert("RUN".into(), "yes".into());
        opts.inputs.insert("override".into(), "1".into());
        opts.task_meta = Some(vael_mod_tasks::TaskContextMeta {
            id: "guarded".into(),
            name: "guarded".into(),
            kind: "task".into(),
            matrix: BTreeMap::from([("os".into(), "linux".into())]),
            ..vael_mod_tasks::TaskContextMeta::default()
        });

        assert!(eval_ts_bool_hook(&entry, "task:guarded:if", false, opts.clone()).unwrap());
        assert!(eval_ts_bool_hook(&entry, "task:guarded:force", false, opts.clone()).unwrap());
        assert_eq!(
            eval_ts_timeout_hook(&entry, "task:guarded:timeout", opts.clone()).unwrap(),
            Some(15)
        );

        let buf = Arc::new(Mutex::new(Vec::new()));
        opts.stdout = Some(Arc::new(Mutex::new(VecWriter(Arc::clone(&buf)))));
        let out = run_ts_task_handler(&entry, "guarded", opts).unwrap();
        assert_eq!(
            out.outputs.get("logOut").map(String::as_str),
            Some("from-log")
        );
        assert_eq!(
            out.exported_env.get("SHARED").map(String::as_str),
            Some("v1")
        );
        assert_eq!(
            out.exported_env.get("LOG_ENV").map(String::as_str),
            Some("from-env-cmd")
        );
        assert_eq!(out.added_paths, vec!["/opt/v1/bin".to_owned()]);
        let stdout_txt = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
        assert!(!stdout_txt.contains("super-secret"), "{stdout_txt}");
        assert!(
            stdout_txt.contains("visible [REDACTED] line"),
            "{stdout_txt}"
        );
    }

    #[test]
    fn vaeljs_alpha5_modules_error_results_concurrency_resilience_and_text() {
        let dir = tempfile::tempdir().unwrap();
        let script = r#"
import { VaelError, TaggedError, matchError } from "vael:error";
import { ok, fail, tryCatchSync, match as matchResult } from "vael:results";
import { hasTimers, sleep, timeout, Mutex } from "vael:concurrency";
import { retry, retrySync, CircuitBreaker, Delay, outcomeToResult } from "vael:resilience";
import { retryStatus } from "vael:resilience/http";
import { isLetter, toUpper } from "vael:chars";
import { slice, charSlice } from "vael:slices";
import { equalFold, indexOfFold, trim } from "vael:strings";
import { setOutput } from "vael:tasks";
import * as assertMod from "vael:assert";

const builtins = globalThis.Vael.getBuiltInModulesList();
for (const expected of [
  "vael:error",
  "vael:results",
  "vael:concurrency",
  "vael:resilience",
  "vael:resilience/http",
  "vael:chars",
  "vael:slices",
  "vael:strings",
]) {
  assertMod.ok(builtins.includes(expected), `missing builtin: ${expected}`);
}

const DbError = TaggedError("DbError");
const taggedErr = new DbError({ message: "conn lost" });
const baseErr = new VaelError("boom", { code: "E_BOOM" });
assertMod.strictEquals(baseErr.code, "E_BOOM");
const errMatched = matchError(taggedErr, {
  DbError: (e) => `db:${e.message}`,
  _: () => "other",
});
assertMod.strictEquals(errMatched, "db:conn lost");

const r1 = ok(42);
const r2 = fail(new VaelError("bad", { code: "E_BAD" }));
const r3 = tryCatchSync(() => 7);
const m1 = matchResult(r1, { ok: (v) => v + 1, fail: () => -1 });
const m2 = matchResult(r2, { ok: () => "ok", fail: (e) => e.code });
assertMod.strictEquals(m1, 43);
assertMod.strictEquals(m2, "E_BAD");
assertMod.strictEquals(r3.value, 7);

assertMod.strictEquals(hasTimers, true);
await sleep(5);
const timed = await timeout(async () => "fast", 250);
assertMod.strictEquals(timed, "fast");

const mutex = new Mutex();
const guarded = await mutex.withLock(async () => "locked-ok");
assertMod.strictEquals(guarded, "locked-ok");

let syncAttempts = 0;
const syncRes = retrySync(
  () => {
    syncAttempts += 1;
    if (syncAttempts < 2) return fail(new VaelError("transient"));
    return ok("sync-ok");
  },
  { maxAttempts: 3, delay: Delay.fixed(0) },
);
assertMod.strictEquals(syncRes.value, "sync-ok");

let asyncAttempts = 0;
const asyncRes = await retry(
  async () => {
    asyncAttempts += 1;
    if (asyncAttempts < 2) return fail(new VaelError("retry-me"));
    return ok("async-ok");
  },
  { maxAttempts: 3, delay: Delay.fixed(5) },
);
assertMod.strictEquals(asyncRes.value, "async-ok");

const breaker = new CircuitBreaker({ threshold: 2, breakForMs: 500 });
const cbOutcome = await breaker.execute(async () => ok("cb-ok"));
const cbVal = outcomeToResult(cbOutcome).value;
assertMod.strictEquals(cbVal, "cb-ok");
assertMod.strictEquals(retryStatus(503), true);
assertMod.strictEquals(retryStatus(400), false);

assertMod.strictEquals(isLetter("A".codePointAt(0)), true);
assertMod.strictEquals(toUpper("a".codePointAt(0)), "A".codePointAt(0));
assertMod.strictEquals(slice([1, 2, 3]).slice(1).length, 2);
assertMod.strictEquals(charSlice(new Uint32Array([97, 98])).toUpper().toString(), "AB");
assertMod.strictEquals(equalFold("Vael", "VAEL"), true);
assertMod.strictEquals(indexOfFold("hello VAEL", "vael"), 6);
assertMod.strictEquals(trim("  ok  "), "ok");

setOutput("verified", `${asyncRes.value}:${guarded}:${cbVal}`);
"#;

        let out = run_inline_script(
            "alpha5_test",
            script,
            dir.path(),
            VaelJsOptions::new(dir.path()),
        )
        .unwrap();
        assert_eq!(
            out.outputs.get("verified").map(String::as_str),
            Some("async-ok:locked-ok:cb-ok")
        );
    }

    #[test]
    fn handler_return_supports_vael_results_ok_and_fail() {
        let dir = tempfile::tempdir().unwrap();
        let entry = dir.path().join(".vaelenv.ts");
        std::fs::write(
            &entry,
            r#"
import { TaggedError, VaelError } from "vael:error";
import { ok, fail } from "vael:results";
import { retry, Delay } from "vael:resilience";
import { task } from "vael:tasks";

const DeployError = TaggedError("DeployError");

task("deploy_sync_ok", {
  run() {
    return ok({ deployed: "yes", count: 2 });
  },
});

task("deploy_void_ok", {
  run() {
    return ok(undefined);
  },
});

task("deploy_async_retry_ok", {
  async run() {
    let n = 0;
    return retry(
      async () => {
        n += 1;
        if (n < 2) return fail(new VaelError("flaky"));
        return ok({ release: "v2" });
      },
      { maxAttempts: 2, delay: Delay.fixed(5) },
    );
  },
});

task("deploy_fail_code", {
  run() {
    return fail(new VaelError("boom", { code: "E_BOOM" }));
  },
});

task("deploy_fail_tagged", {
  async run() {
    return fail(new DeployError({ message: "cluster down" }));
  },
});
"#,
        )
        .unwrap();

        let out1 =
            run_ts_task_handler(&entry, "deploy_sync_ok", VaelJsOptions::new(dir.path())).unwrap();
        assert_eq!(
            out1.outputs.get("deployed").map(String::as_str),
            Some("yes")
        );
        assert_eq!(out1.outputs.get("count").map(String::as_str), Some("2"));

        let out2 =
            run_ts_task_handler(&entry, "deploy_void_ok", VaelJsOptions::new(dir.path())).unwrap();
        assert!(out2.outputs.is_empty());

        let out3 = run_ts_task_handler(
            &entry,
            "deploy_async_retry_ok",
            VaelJsOptions::new(dir.path()),
        )
        .unwrap();
        assert_eq!(out3.outputs.get("release").map(String::as_str), Some("v2"));

        let e1 = run_ts_task_handler(&entry, "deploy_fail_code", VaelJsOptions::new(dir.path()))
            .unwrap_err();
        assert_eq!(e1.code, "VH607");
        assert!(e1.message.contains("E_BOOM"), "{e1:?}");
        assert!(e1.message.contains("boom"), "{e1:?}");

        let e2 = run_ts_task_handler(&entry, "deploy_fail_tagged", VaelJsOptions::new(dir.path()))
            .unwrap_err();
        assert_eq!(e2.code, "VH607");
        assert!(e2.message.contains("DeployError"), "{e2:?}");
        assert!(e2.message.contains("cluster down"), "{e2:?}");
    }

    #[test]
    fn crypto_module_works_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let out = run_inline_script(
            "crypto.ts",
            r#"
import {
  generateEnvelopeKey, randomBytes, encrypt, decrypt,
  createEncryptor, createDecryptor, createHash, createHmac,
  pbkdf2, bcryptHash, bcryptVerify, shamirSplit, shamirCombine,
  blake3, blake3Keyed, blake3DeriveKey, blake2b, blake2s,
} from "vael:crypto";
import { setOutput } from "vael:tasks";

function toBytes(s: string): Uint8Array {
  return Uint8Array.from(Array.from(s, (c) => c.charCodeAt(0)));
}
function fromBytes(b: Uint8Array): string {
  return Array.from(b, (v) => String.fromCharCode(v)).join("");
}

const key = generateEnvelopeKey();
if (key.byteLength !== 32 || randomBytes(12).byteLength !== 12) throw new Error("bad len");
const aad = new Uint8Array([1, 2, 3]);
const env = encrypt(key, toBytes("secret-payload"), aad);
if (fromBytes(decrypt(key, env, aad)) !== "secret-payload") throw new Error("decrypt mismatch");

let authErr = "";
try { decrypt(key, env, new Uint8Array([9])); } catch (e) { authErr = e.code; }
if (authErr !== "VAEL_CRYPTO_AUTH") throw new Error("expected VAEL_CRYPTO_AUTH: " + authErr);

const iv = randomBytes(12);
const enc = createEncryptor("aes-256-gcm", key, iv);
enc.setAAD(aad);
enc.update("hello-gcm");
const ct = enc.final();
const tag = enc.getAuthTag();
enc.close();

const dcr = createDecryptor("aes-256-gcm", key, iv);
dcr.setAAD(aad);
dcr.setAuthTag(tag);
dcr.update(ct);
if (fromBytes(dcr.final()) !== "hello-gcm") throw new Error("cipher gcm mismatch");
dcr.close();

const sha = createHash("sha256").update("abc").digest("hex");
if (sha !== "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad") throw new Error("bad sha");
if (createHmac("sha256", "k").update("msg").digest("hex").length !== 64) throw new Error("bad hmac");
if (pbkdf2("sha256", "pw", "salt", 10, 32).byteLength !== 32) throw new Error("bad pbkdf2");
const bhash = bcryptHash("vael", 4);
if (!bcryptVerify("vael", bhash) || bcryptVerify("nope", bhash)) throw new Error("bcrypt mismatch");
const shares = shamirSplit(new Uint8Array([9, 8, 7, 6]), 2, 3);
const rec = shamirCombine([shares[0], shares[2]], 2);
if (rec[0] !== 9 || rec[3] !== 6) throw new Error("shamir mismatch");
if (blake3("abc").byteLength !== 32 || blake3Keyed(key, "abc").byteLength !== 32) throw new Error("blake3");
if (blake3DeriveKey("ctx", "mat").byteLength !== 32 || blake2b("abc", { outputLength: 32 }).byteLength !== 32 || blake2s("abc").byteLength !== 32) throw new Error("blake2");
setOutput("status", "crypto-ok");
"#,
            dir.path(),
            VaelJsOptions::new(dir.path()),
        )
        .unwrap();
        assert_eq!(
            out.outputs.get("status").map(String::as_str),
            Some("crypto-ok")
        );
    }

    #[test]
    fn archive_module_works_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        let out = run_inline_script(
            "archive.ts",
            r#"
import {
  ArchiveError, detectFormat, packBytesSync, unpackBytesSync,
  createSync, listSync, readEntrySync, extractSync,
} from "vael:archive";
import { writeTextFile, readTextFile } from "vael:fs";
import { setOutput } from "vael:tasks";

function fromBytes(b: Uint8Array): string {
  return Array.from(b, (v) => String.fromCharCode(v)).join("");
}

const packed = packBytesSync([{ path: "pkg/hi.txt", data: "hi archive" }], { format: "tar.gz" });
if (detectFormat(packed) !== "tar.gz" || detectFormat("bundle.zip") !== "zip") throw new Error("format");
const unpacked = unpackBytesSync(packed);
if (unpacked.length !== 1 || fromBytes(unpacked[0].data) !== "hi archive") throw new Error("unpack");

writeTextFile("src.txt", "disk-entry");
const created = createSync("out.zip", [{ path: "src.txt", archivePath: "sub/src.txt" }]);
if (created.entriesWritten !== 1 || listSync("out.zip")[0].path !== "sub/src.txt") throw new Error("zip");
if (fromBytes(readEntrySync("out.zip", "sub/src.txt")) !== "disk-entry") throw new Error("readEntry");
const ext = extractSync("out.zip", "extracted");
if (ext.filesExtracted !== 1 || readTextFile("extracted/sub/src.txt") !== "disk-entry") throw new Error("extract");

let archErr = "";
try { unpackBytesSync(new Uint8Array([1, 2, 3]), { format: "zip" }); } catch (e) { archErr = (e instanceof ArchiveError) + ":" + e.code; }
if (!archErr.startsWith("true:VAEL_ARCHIVE_")) throw new Error("bad ArchiveError: " + archErr);
setOutput("status", "archive-ok");
"#,
            dir.path(),
            VaelJsOptions::new(dir.path()),
        )
        .unwrap();
        assert_eq!(
            out.outputs.get("status").map(String::as_str),
            Some("archive-ok")
        );
    }

    #[test]
    fn fetch_module_enforces_ssrf_capability_and_works_on_loopback() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let body = br#"{"hello":"fetch"}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                stream.write_all(resp.as_bytes()).unwrap();
                stream.write_all(body).unwrap();
                stream.flush().unwrap();
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let script = format!(
            r#"
import {{ FetchError, fetchSync, downloadSync }} from "vael:fetch";
import {{ readTextFile }} from "vael:fs";
import {{ setOutput }} from "vael:tasks";

const url = "http://{addr}/data.json";
let blocked = "";
try {{
  fetchSync(url);
}} catch (e) {{
  blocked = (e instanceof FetchError) + ":" + e.code;
}}
if (blocked !== "true:VAEL_FETCH_SSRF_BLOCKED") {{
  throw new Error("expected SSRF block, got " + blocked);
}}

const res = fetchSync(url, {{ allowPrivateIps: true }});
if (!res.ok || res.status !== 200 || res.header("content-type") !== "application/json") {{
  throw new Error("bad fetch response");
}}
const parsed = res.json();
if (parsed.hello !== "fetch") throw new Error("bad json payload");

let progressSeen = false;
const dl = downloadSync(url, "dl.json", {{
  allowPrivateIps: true,
  overwrite: true,
  onProgress: (p) => {{ if (p.bytesWritten > 0) progressSeen = true; }},
}});
if (!progressSeen || dl.bytesWritten !== 17 || readTextFile("dl.json") !== '{{"hello":"fetch"}}') {{
  throw new Error("bad download result");
}}
setOutput("status", "fetch-ok");
"#
        );

        let out = run_inline_script(
            "fetch-test.ts",
            &script,
            dir.path(),
            VaelJsOptions::new(dir.path()),
        )
        .unwrap();
        assert_eq!(
            out.outputs.get("status").map(String::as_str),
            Some("fetch-ok")
        );
        handle.join().unwrap();

        let mut strict_opts = VaelJsOptions::new(dir.path());
        strict_opts.policy = CapabilityPolicy::Enforce(BTreeSet::default());
        let restricted = run_inline_script(
            "fetch-denied.ts",
            &format!(r#"import {{ fetchSync }} from "vael:fetch"; fetchSync("http://{addr}/x", {{ allowPrivateIps: true }});"#),
            dir.path(),
            strict_opts,
        )
        .unwrap_err();
        assert!(restricted.message.contains("VH501"), "{restricted:?}");
    }

    #[test]
    fn vael_db_sqlite_queries_ast_and_transactions_work() {
        let dir = tempfile::tempdir().unwrap();
        let out = run_inline_script(
            "db-sqlite.ts",
            r#"
import { DbError, col, openSqlite, select, table } from "vael:db";
import { setOutput } from "vael:tasks";

const db = await openSqlite(":memory:");
await db.execute("CREATE TABLE items (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL, qty INTEGER NOT NULL)");
const ins = await db.execute("INSERT INTO items (name, qty) VALUES (?, ?)", ["wrench", 3]);
if (ins.rowsAffected !== 1) throw new Error("expected 1 inserted row");

await db.insertInto("items").values([{ name: "bolt", qty: 10 }, { name: "nut", qty: 20 }]).execute();
const rows = await db.from("items").select("name", "qty").where(col("qty"), ">=", 10).orderBy("qty", "desc").all();
if (rows.length !== 2 || rows[0].name !== "nut" || rows[1].name !== "bolt") {
  throw new Error("unexpected query rows: " + JSON.stringify(rows));
}

await db.update("items").set({ qty: 15 }).where("name", "bolt").execute();
const unboundRows = await db.run(select(table("items")).select("qty").where("name", "bolt"));
const bolt = await db.from("items").select("qty").where("name", "bolt").first();
if (!bolt || bolt.qty !== 15 || unboundRows.length !== 1 || unboundRows[0].qty !== 15) {
  throw new Error("expected updated qty 15");
}

await db.sql`UPDATE items SET qty = qty + ${1} WHERE name = ${"bolt"}`.execute();
const afterSql = await db.queryOne("SELECT qty FROM items WHERE name = @name", { name: "bolt" });
if (!afterSql || afterSql.qty !== 16) throw new Error("expected qty 16");

await db.transaction(async (tx) => {
  await tx.execute("INSERT INTO items (name, qty) VALUES (?, ?)", ["washer", 5]);
  await tx
    .savepoint("sp1", async (sp) => {
      await sp.execute("INSERT INTO items (name, qty) VALUES (?, ?)", ["pin", 1]);
      throw new Error("rollback savepoint");
    })
    .catch(() => {});
});

const countAfterTx = await db.queryOne("SELECT COUNT(*) AS n FROM items");
if (!countAfterTx || countAfterTx.n !== 4) {
  throw new Error("expected 4 items after tx, got " + JSON.stringify(countAfterTx));
}

await db.deleteFrom("items").where("name", "washer").execute();
await db.close();

let closedCode = "";
try {
  await db.query("SELECT 1");
} catch (e) {
  if (e instanceof DbError) closedCode = e.code;
}
if (closedCode !== "CLOSED") throw new Error("expected CLOSED, got " + closedCode);
setOutput("status", "db-ok");
"#,
            dir.path(),
            VaelJsOptions::new(dir.path()),
        )
        .unwrap();
        assert_eq!(out.outputs.get("status").map(String::as_str), Some("db-ok"));
    }

    #[test]
    fn vael_db_migrate_lifecycle_works() {
        let dir = tempfile::tempdir().unwrap();
        let mig_dir = dir.path().join("migrations");
        std::fs::create_dir_all(&mig_dir).unwrap();
        std::fs::write(
            mig_dir.join("0001_init.up.sql"),
            "CREATE TABLE widgets (id INTEGER PRIMARY KEY, label TEXT NOT NULL);\n",
        )
        .unwrap();
        std::fs::write(mig_dir.join("0001_init.down.sql"), "DROP TABLE widgets;\n").unwrap();

        let db_path = dir.path().join("app.db");
        let script = format!(
            r#"
import {{ openSqlite }} from "vael:db";
import {{ down, loadMigrations, plan, status, up, verify }} from "vael:db/migrate";
import {{ setOutput }} from "vael:tasks";

const loaded = await loadMigrations("migrations");
if (loaded.length !== 1 || loaded[0].version !== 1) throw new Error("bad loaded migrations");

const target = {{ driver: "sqlite", database: {db_str} }};
const before = await status(target, loaded);
if (before.currentVersion !== null || before.pending.length !== 1) throw new Error("bad before status");

const upPlan = await plan(target, loaded, {{ direction: "up" }});
if (upPlan.steps.length !== 1) throw new Error("expected 1 plan step");

const applied = await up(target, loaded);
if (applied.currentVersion !== 1 || applied.appliedCount !== 1) throw new Error("bad up result");

const verified = await verify(loaded, target);
if (!verified.valid || verified.appliedCount !== 1) throw new Error("verify failed");

const db = await openSqlite({db_str});
await db.execute("INSERT INTO widgets (id, label) VALUES (?, ?)", [1, "alpha"]);
const row = await db.queryOne("SELECT label FROM widgets WHERE id = ?", [1]);
if (!row || row.label !== "alpha") throw new Error("missing row");
await db.close();

const rolledBack = await down(target, loaded, {{ step: 1 }});
if (rolledBack.currentVersion !== null) throw new Error("expected rollback to null");
setOutput("status", "migrate-ok");
"#,
            db_str = serde_json::to_string(&db_path.display().to_string()).unwrap(),
        );

        let out = run_inline_script(
            "migrate.ts",
            &script,
            dir.path(),
            VaelJsOptions::new(dir.path()),
        )
        .unwrap();
        assert_eq!(
            out.outputs.get("status").map(String::as_str),
            Some("migrate-ok")
        );
    }

    #[test]
    fn vael_db_interleaves_with_concurrency_timers() {
        let dir = tempfile::tempdir().unwrap();
        let out = run_inline_script(
            "db-timers.ts",
            r#"
import { sleep } from "vael:concurrency";
import { openSqlite } from "vael:db";
import { setOutput } from "vael:tasks";

const db = await openSqlite(":memory:");
const [_, row] = await Promise.all([
  sleep(10),
  db.queryOne("SELECT 42 AS answer"),
]);
await db.close();
if (!row || row.answer !== 42) throw new Error("bad concurrent answer");
setOutput("answer", String(row.answer));
"#,
            dir.path(),
            VaelJsOptions::new(dir.path()),
        )
        .unwrap();
        assert_eq!(out.outputs.get("answer").map(String::as_str), Some("42"));
    }

    #[test]
    fn vael_db_enforces_capability_policy() {
        let dir = tempfile::tempdir().unwrap();
        let mut strict_opts = VaelJsOptions::new(dir.path());
        strict_opts.policy = CapabilityPolicy::Enforce(BTreeSet::default());

        let mem_out = run_inline_script(
            "db-mem-strict.ts",
            r#"
import { openSqlite } from "vael:db";
import { setOutput } from "vael:tasks";
const db = await openSqlite(":memory:");
const row = await db.queryOne("SELECT 7 AS v");
await db.close();
setOutput("v", String(row.v));
"#,
            dir.path(),
            strict_opts.clone(),
        )
        .unwrap();
        assert_eq!(mem_out.outputs.get("v").map(String::as_str), Some("7"));

        let file_err = run_inline_script(
            "db-file-denied.ts",
            r#"import { openSqlite } from "vael:db"; await openSqlite("local.db");"#,
            dir.path(),
            strict_opts.clone(),
        )
        .unwrap_err();
        assert!(file_err.message.contains("VH501"), "{file_err:?}");

        let pg_err = run_inline_script(
            "db-pg-denied.ts",
            r#"import { open } from "vael:db"; await open({ driver: "postgres", host: "127.0.0.1", port: 5432, database: "x", user: "u" });"#,
            dir.path(),
            strict_opts,
        )
        .unwrap_err();
        assert!(pg_err.message.contains("VH501"), "{pg_err:?}");
    }
}
