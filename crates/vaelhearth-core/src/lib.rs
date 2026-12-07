//! Core domain types, diagnostics, provenance, planning, and closed predicate
//! evaluation for Vaelhearth.

#![forbid(unsafe_code)]

pub mod commands;
pub mod diagnostics;
pub mod model;
pub mod planner;
pub mod predicate;
pub mod schedule;

pub use commands::{
    CommandEffects, WorkflowCommand, interpolate_matrix, parse_env_file_contents,
    parse_path_file_contents, parse_workflow_command,
};
pub use diagnostics::{Diagnostic, DiagnosticCategory, SourceSpan};
pub use model::{
    DEFAULT_CONTEXT, DotenvImport, EntryFilter, EnvironmentEntry, FORMAT_VERSION, InventoryConfig,
    InventoryHost, JobDefinition, PathOperation, Project, RemoteModuleSpec, ScheduleSpec,
    StepDefinition, StrategyConfig, TaskAction, TaskDefinition, TaskHooks, TaskOutcome, TaskOutput,
    TaskOutputVisibility, TaskParameter, TaskParameterType, ToolDeclaration, ToolProvider,
    ToolScope, ToolTarget, VaultDeclaration, WorkspaceConfig, effective_job_parameters,
    input_to_env_var, input_to_kebab, normalize_and_validate_input, platform_os_aliases,
    tool_matches_os_list,
};
pub use planner::{
    PlannedJob, PlannedJobInstance, PlannedJobStep, PlannedTask, PlannedTaskNode, known_contexts,
    plan_job, plan_stateful_tasks, plan_task, resolve_task_definition,
};
pub use predicate::{PredicateContext, evaluate_predicate, predicate_mentions_always_or_failure};
pub use schedule::{
    CronExpr, ScheduleExportTarget, ScheduledRun, UtcDateTime, render_schedule_export,
};
