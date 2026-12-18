//! Host module abstraction, shared context state, and bridge traits for
//! `vael:tools` and `vael:vaults`.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use indexmap::IndexMap;
use rquickjs::{Ctx, Object, Persistent};
use serde::{Deserialize, Serialize};
pub use vael_mod_ospm::{
    OspmHostBridge, OspmManagerInfo, OspmOpOptions, OspmOpResult, OspmPackageInfo, ToolHostBridge,
    ToolInstallRequest, ToolStatusInfo,
};
pub use vael_mod_tasks::StateHostBridge;
pub use vael_mod_vaults::VaultHostBridge;
use vaelhearth_core::{Diagnostic, Project};
use vaelhearth_policy::{CapabilityPolicy, SecretRedactor};
use vaeljs_std::ssh::SshState;

/// Resolved host record exposed by `InventoryHostBridge`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct InventoryHostInfo {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: Option<String>,
    pub private_key: Option<String>,
    pub passphrase: Option<String>,
    pub known_hosts: Option<String>,
    pub host_key: Option<String>,
    pub agent: bool,
    pub groups: Vec<String>,
    pub tags: Vec<String>,
    pub vars: IndexMap<String, String>,
}

/// Host bridge implemented by `apps/vhearth` (M5) and injected into `vael:inventory`.
#[allow(clippy::missing_errors_doc)]
pub trait InventoryHostBridge: Send + Sync {
    /// Lists inventory hosts, optionally filtered by group or `@tag`.
    fn hosts(&self, selector: Option<&str>) -> Result<Vec<InventoryHostInfo>, Diagnostic>;

    /// Looks up one host definition (including resolved auth/trust credentials).
    fn host(&self, name: &str) -> Result<InventoryHostInfo, Diagnostic>;

    /// Lists inventory group memberships.
    fn groups(&self) -> Result<BTreeMap<String, Vec<String>>, Diagnostic>;

    /// Authorizes SSH connection to `name` via `TrustStore`.
    fn authorize_ssh(&self, name: &str) -> Result<(), Diagnostic>;
}

/// Schedule metadata surfaced via `vael:cron.schedules()`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProjectScheduleInfo {
    pub name: String,
    pub kind: String,
    pub cron: String,
    pub timezone: Option<String>,
    pub enabled: bool,
}

/// Capturable stream sink for `QuickJS` `console` and `vael:fmt`.
pub type StreamSink = Arc<Mutex<dyn Write + Send>>;

/// Mutable context shared between Rust host modules during one JS runtime execution.
pub struct HostContext {
    pub project_root: PathBuf,
    pub active_context: String,
    pub env: Rc<RefCell<IndexMap<String, String>>>,
    pub exported_env: Rc<RefCell<IndexMap<String, String>>>,
    pub added_paths: Rc<RefCell<Vec<String>>>,
    pub inputs: BTreeMap<String, String>,
    pub outputs: Rc<RefCell<BTreeMap<String, String>>>,
    pub all_outputs: BTreeMap<String, BTreeMap<String, String>>,
    pub redactor: SecretRedactor,
    pub policy: CapabilityPolicy,
    pub stdout: Option<StreamSink>,
    pub stderr: Option<StreamSink>,
    pub tool_bridge: Option<Arc<dyn ToolHostBridge>>,
    pub ospm_bridge: Option<Arc<dyn OspmHostBridge>>,
    pub state_bridge: Option<Arc<dyn StateHostBridge>>,
    pub state_scope: String,
    pub vault_bridge: Option<Arc<dyn VaultHostBridge>>,
    pub inventory_bridge: Option<Arc<dyn InventoryHostBridge>>,
    pub schedules: Vec<ProjectScheduleInfo>,
    pub ssh_state: Rc<RefCell<SshState>>,
    pub loaded_files: Rc<RefCell<BTreeSet<PathBuf>>>,
    /// Set when the inert portable `vael:env` shim is resolved/loaded
    /// during the current evaluation (including transitively via a
    /// helper module). Tracking provenance, never value shape.
    pub portable_env_loaded: Rc<RefCell<bool>>,
    /// Set when a legacy registering API (`vael:hearth`
    /// `defineConfig`/`defineEnv`) is invoked during evaluation.
    /// Registration through `vael:tasks`/`vael:tools` is also visible
    /// via `evaluated_project` becoming `Some`; see
    /// [`Self::has_legacy_registration`].
    pub legacy_registration_seen: Rc<RefCell<bool>>,
    pub evaluated_project: Rc<RefCell<Option<Project>>>,
    pub registered_task_handlers:
        Rc<RefCell<BTreeMap<String, Persistent<rquickjs::Function<'static>>>>>,
    pub registered_step_handlers:
        Rc<RefCell<BTreeMap<String, Persistent<rquickjs::Function<'static>>>>>,
    pub registered_hook_handlers: vael_mod_tasks::HandlerMap,
    pub target_handler_name: Option<String>,
    pub timers: Rc<RefCell<crate::timers::TimerQueue>>,
    pub reactor: Rc<crate::reactor::AsyncReactor>,
    pub db_state: Rc<RefCell<crate::builtin_db::DbState>>,
}

impl HostContext {
    /// Records that the portable `vael:env` shim was loaded in this evaluation.
    pub fn mark_portable_env_loaded(&self) {
        *self.portable_env_loaded.borrow_mut() = true;
    }

    /// Records that a legacy registering API was invoked in this evaluation.
    pub fn mark_legacy_registration(&self) {
        *self.legacy_registration_seen.borrow_mut() = true;
    }

    /// Whether the portable `vael:env` shim was loaded in this evaluation.
    #[must_use]
    pub fn is_portable_env_loaded(&self) -> bool {
        *self.portable_env_loaded.borrow()
    }

    /// Whether any legacy registration happened in this evaluation:
    /// either the explicit `vael:hearth` flag, or another legacy door
    /// (`vael:tasks` `task`/`job`, `vael:tools` require-on-tools) that
    /// already populated `evaluated_project`.
    #[must_use]
    pub fn has_legacy_registration(&self) -> bool {
        *self.legacy_registration_seen.borrow() || self.evaluated_project.borrow().is_some()
    }
}

/// Trait implemented by custom `vael:*` host modules embedded into Vaelhearth's JS runtime.
pub trait HostModule: Send + Sync {
    /// Canonical `vael:*` specifier (e.g. `"vael:hearth"`).
    fn specifier(&self) -> &str;

    /// Exported symbol names for ESM wrapper generation.
    fn exports(&self) -> &[&str];

    /// Builds the frozen JS export object for this module.
    ///
    /// # Errors
    ///
    /// Returns a `QuickJS` error if property or function installation fails.
    fn build_object<'js>(
        &self,
        ctx: &Ctx<'js>,
        host: &Rc<HostContext>,
    ) -> rquickjs::Result<Object<'js>>;
}

/// Registry of built-in and custom `HostModule`s exposed to the JS runtime.
#[derive(Default)]
pub struct HostRegistry {
    modules: Vec<Arc<dyn HostModule>>,
}

impl HostRegistry {
    /// Creates an empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a host module (replacing any existing module with the same specifier).
    pub fn register(&mut self, module: Arc<dyn HostModule>) {
        let spec = module.specifier().to_owned();
        self.modules.retain(|m| m.specifier() != spec);
        self.modules.push(module);
    }

    /// Returns all registered modules in registration order.
    #[must_use]
    pub fn modules(&self) -> &[Arc<dyn HostModule>] {
        &self.modules
    }

    /// Finds a module by canonical specifier.
    #[must_use]
    pub fn find(&self, specifier: &str) -> Option<&Arc<dyn HostModule>> {
        self.modules.iter().find(|m| m.specifier() == specifier)
    }
}

/// Global property key used internally to wire ESM wrappers to native objects.
pub(crate) const INTERNAL_MODULES_KEY: &str = "__vaelhearth_modules__";

/// Generates an ESM module wrapper string re-exporting named symbols and default export.
#[must_use]
pub fn build_esm_wrapper(specifier: &str, exports: &[&str]) -> String {
    use std::fmt::Write as _;
    let mut code = format!(
        "const mod = globalThis.{INTERNAL_MODULES_KEY}[{spec}];\nexport default mod;\n",
        spec = serde_json::to_string(specifier).unwrap_or_else(|_| format!("{specifier:?}"))
    );
    for name in exports {
        if *name == "default" {
            continue;
        }
        let _ = writeln!(code, "export const {name} = mod.{name};");
    }
    code
}

/// Helper to throw a JS Error with a `.code` property.
pub(crate) fn throw_js_error<'js>(ctx: &Ctx<'js>, code: &str, message: &str) -> rquickjs::Error {
    let formatted = if message.contains(code) {
        message.to_owned()
    } else {
        format!("[{code}] {message}")
    };
    let escaped_msg = serde_json::to_string(&formatted).unwrap_or_else(|_| "\"error\"".to_owned());
    let escaped_code = serde_json::to_string(code).unwrap_or_else(|_| "\"VH_JS_ERROR\"".to_owned());
    let script = format!(
        "(() => {{ const e = new Error({escaped_msg}); e.code = {escaped_code}; return e; }})()"
    );
    if let Ok(err_val) = ctx.eval::<rquickjs::Value<'js>, _>(script) {
        return ctx.throw(err_val);
    }
    rquickjs::Exception::throw_message(ctx, message)
}
