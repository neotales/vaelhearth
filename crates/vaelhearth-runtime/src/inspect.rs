//! Project validation (`validation-v1`) and inspection (`inspection-v1`) with
//! provenance and automatic secret redaction.

use std::path::Path;

use serde::Serialize;
use vaelhearth_core::{
    CronExpr, DEFAULT_CONTEXT, Diagnostic, Project, SourceSpan, known_contexts, plan_job,
    plan_task, resolve_task_definition,
};
use vaelhearth_policy::{REDACTED_PLACEHOLDER, SecretRedactor};

use crate::env_resolver::{SecretResolverFn, resolve_environment};

/// Validation report matching `docs/schemas/validation-v1.schema.json`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ValidationReport {
    pub schema_version: u32,
    pub valid: bool,
    pub format_version: u32,
    pub source: String,
    pub diagnostics: Vec<Diagnostic>,
}

/// Environment entry inside `InspectionReport`, redacted when secret.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct InspectionEnvEntry {
    pub key: String,
    pub value: String,
    pub source: SourceSpan,
    pub secret: bool,
}

/// Task summary inside `InspectionReport`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct InspectionTask {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub needs: Vec<String>,
    pub template: bool,
    pub source: SourceSpan,
}

/// Inspection report matching `docs/schemas/inspection-v1.schema.json`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct InspectionReport {
    pub schema_version: u32,
    pub format_version: u32,
    pub context: String,
    pub source: String,
    pub contexts: Vec<String>,
    pub environment: Vec<InspectionEnvEntry>,
    pub tasks: Vec<InspectionTask>,
    pub jobs: Vec<String>,
    pub tools: Vec<String>,
    pub vaults: Vec<String>,
}

/// Validates task definitions, inheritance, DAGs, jobs, and predicates without executing them.
#[must_use]
pub fn validate_project(project: &Project, context: &str) -> ValidationReport {
    let mut diagnostics = Vec::new();
    let effective_context = if context.is_empty() {
        DEFAULT_CONTEXT
    } else {
        context
    };

    for key in project.tasks.keys() {
        match resolve_task_definition(project, key) {
            Ok(def) => {
                if let Some(sched) = &def.schedule
                    && let Err(diag) = CronExpr::parse(&sched.cron)
                {
                    diagnostics.push(diag.at(def.source));
                }
                if !def.template
                    && let Err(diag) = plan_task(project, key, effective_context)
                {
                    diagnostics.push(diag);
                }
            }
            Err(diag) => diagnostics.push(diag),
        }
    }

    for (key, job) in &project.jobs {
        if let Some(sched) = &job.schedule
            && let Err(diag) = CronExpr::parse(&sched.cron)
        {
            diagnostics.push(diag.at(job.source.clone()));
        }
        if let Err(diag) = plan_job(project, key, effective_context) {
            diagnostics.push(diag);
        }
    }

    ValidationReport {
        schema_version: 1,
        valid: diagnostics.is_empty(),
        format_version: project.format_version,
        source: project.source.path.clone(),
        diagnostics,
    }
}

/// Produces a redacted inspection report of resolved environment, tasks, jobs, tools, and vaults.
///
/// # Errors
///
/// Returns diagnostics if environment or required dotenv/vault resolution fails.
pub fn inspect_project(
    project: &Project,
    project_root: &Path,
    context: &str,
    tool_bin_dirs: &[String],
    redactor: &SecretRedactor,
    secret_resolver: Option<SecretResolverFn<'_>>,
) -> Result<InspectionReport, Diagnostic> {
    let resolved = resolve_environment(
        project,
        project_root,
        std::env::consts::OS,
        context,
        &[],
        &indexmap::IndexMap::new(),
        &[],
        &std::collections::BTreeMap::new(),
        tool_bin_dirs,
        redactor,
        secret_resolver,
    )?;

    let environment = resolved
        .entries
        .into_values()
        .map(|entry| {
            let value = if entry.secret {
                REDACTED_PLACEHOLDER.to_owned()
            } else {
                redactor.redact_text(&entry.value)
            };
            InspectionEnvEntry {
                key: entry.key,
                value,
                source: entry.source,
                secret: entry.secret,
            }
        })
        .collect();

    let tasks = project
        .tasks
        .iter()
        .map(|(k, t)| InspectionTask {
            name: k.clone(),
            description: t.description.clone(),
            needs: t.needs.clone(),
            template: t.template,
            source: t.source.clone(),
        })
        .collect();

    let contexts = known_contexts(project).into_iter().collect();
    let jobs = project.jobs.keys().cloned().collect();
    let tools = project.tools.iter().map(|t| t.id.clone()).collect();
    let vaults = project.vaults.iter().map(|v| v.name.clone()).collect();

    Ok(InspectionReport {
        schema_version: 1,
        format_version: project.format_version,
        context: context.to_owned(),
        source: project.source.path.clone(),
        contexts,
        environment,
        tasks,
        jobs,
        tools,
        vaults,
    })
}
