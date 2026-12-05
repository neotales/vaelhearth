//! Core domain types, diagnostics, provenance, planning, and closed predicate
//! evaluation for Vaelhearth.

#![forbid(unsafe_code)]

pub mod diagnostics;
pub mod model;
pub mod planner;
pub mod predicate;

pub use diagnostics::{Diagnostic, DiagnosticCategory, SourceSpan};
pub use model::{
    DEFAULT_CONTEXT, DotenvImport, EntryFilter, EnvironmentEntry, FORMAT_VERSION, JobDefinition,
    PathOperation, Project, StepDefinition, TaskAction, TaskDefinition, TaskHooks, TaskOutcome,
    TaskOutput, TaskOutputVisibility, TaskParameter, TaskParameterType, ToolDeclaration, ToolScope,
    VaultDeclaration, WorkspaceConfig, platform_os_aliases,
};
pub use planner::{
    PlannedJob, PlannedJobStep, PlannedTask, PlannedTaskNode, known_contexts, plan_job, plan_task,
    resolve_task_definition,
};
pub use predicate::{PredicateContext, evaluate_predicate};
