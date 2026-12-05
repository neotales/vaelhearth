//! Embedded `VaelJS` `QuickJS` runtime and custom `vael:*` host modules for Vaelhearth.
//!
//! Exposes a strictly `vael:*`-only module surface (no `node:*`, `npm:`, or
//! unpinned remote URL loading) with erasable TypeScript stripping via
//! `vaeljs-module-policy` and extensible `HostModule` registration.

#![forbid(unsafe_code)]

pub mod builtins;
pub mod host;
pub mod modules;
pub mod runtime;

pub use host::{
    HostContext, HostModule, HostRegistry, InventoryHostBridge, InventoryHostInfo,
    ProjectScheduleInfo, ToolHostBridge, ToolInstallRequest, ToolStatusInfo, VaultHostBridge,
};
pub use runtime::{
    EvaluatedTsConfig, JsRunOutput, VaelJsOptions, eval_config_file, run_inline_script,
    run_ts_step_handler, run_ts_task_handler,
};
