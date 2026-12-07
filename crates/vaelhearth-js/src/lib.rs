//! Embedded `VaelJS` `QuickJS` runtime and custom `vael:*` host modules for Vaelhearth.
//!
//! Exposes a strictly `vael:*`-only module surface (no `node:*`, `npm:`, or
//! unpinned remote URL loading) with erasable TypeScript stripping via
//! `vaeljs-module-policy` and extensible `HostModule` registration.

#![forbid(unsafe_code)]

pub(crate) mod builtin_archive;
pub(crate) mod builtin_crypto;
pub(crate) mod builtin_db;
pub(crate) mod builtin_fetch;
pub mod builtins;
pub mod dts;
pub(crate) mod external_modules;
pub mod host;
pub mod modules;
pub(crate) mod reactor;
pub mod runtime;
pub(crate) mod timers;

pub use external_modules::JsModulePolicy;
pub use host::{
    HostContext, HostModule, HostRegistry, InventoryHostBridge, InventoryHostInfo, OspmHostBridge,
    OspmManagerInfo, OspmOpOptions, OspmOpResult, OspmPackageInfo, ProjectScheduleInfo,
    StateHostBridge, ToolHostBridge, ToolInstallRequest, ToolStatusInfo, VaultHostBridge,
};
pub use runtime::{
    EvaluatedTsConfig, JsRunOutput, VaelJsOptions, eval_config_file, eval_ts_bool_hook,
    eval_ts_timeout_hook, run_inline_script, run_ts_step_handler, run_ts_task_handler,
};
pub use vael_mod_tasks::TaskContextMeta;
