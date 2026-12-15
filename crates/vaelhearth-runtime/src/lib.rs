//! Project loading, environment/dotenv resolution, task & job execution,
//! inspection, and validation for Vaelhearth.

#![forbid(unsafe_code)]

pub mod commands;
pub mod env_resolver;
pub mod executor;
pub mod inspect;
pub mod module_policy;
pub mod project_loader;
pub mod remote;
pub mod state;

pub use module_policy::{JsModulePolicyOverrides, resolve_js_module_policy};
pub use state::ProjectStateStore;

pub use env_resolver::{
    ResolvedEnvEntry, ResolvedEnvironment, SecretResolverFn, current_platform, resolve_environment,
    resolve_environment_with_managed_env,
};
pub use executor::{
    ExecutionOptions, JobRunReport, StepRunResult, TaskCancellation, TaskRunReport, TaskRunResult,
    execute_ad_hoc, execute_job_plan, execute_task_plan,
};
pub use inspect::{
    InspectionEnvEntry, InspectionReport, InspectionTask, ValidationReport, inspect_project,
    validate_project,
};
pub use project_loader::{
    LoadedProject, clear_eval_cache, eval_cache_dir, eval_cache_status, load_project,
    load_project_with_policy,
};
pub use remote::{
    RemoteInspectEntry, RemoteReceipt, clear_remotes, fetch_remote, inspect_remotes,
    remote_cache_dir, remote_entry_dir, validate_commit_pin,
};
