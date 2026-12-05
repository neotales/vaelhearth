//! Task DAG and ordered job planning with context resolution, inheritance,
//! hooks, and cycle detection.

use std::collections::{BTreeSet, HashMap, HashSet};

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::diagnostics::{Diagnostic, DiagnosticCategory};
use crate::model::{
    DEFAULT_CONTEXT, JobDefinition, Project, StepDefinition, TaskAction, TaskDefinition,
};

/// A resolved task node ready for inspection or execution.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PlannedTaskNode {
    pub key: String,
    pub definition: TaskDefinition,
}

/// Ordered execution plan for a task and its transitive dependencies/hooks.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PlannedTask {
    pub target: String,
    pub context: String,
    pub order: Vec<PlannedTaskNode>,
}

/// A resolved step within a planned job.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PlannedJobStep {
    pub job_key: String,
    pub step_index: usize,
    pub step_id: String,
    pub step: StepDefinition,
}

/// Ordered execution plan for a job (after resolving `job.needs` in `jobs:`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PlannedJob {
    pub target: String,
    pub context: String,
    pub jobs: Vec<String>,
    pub steps: Vec<PlannedJobStep>,
}

/// Returns all context names referenced by tasks/jobs/dotenv/path entries.
#[must_use]
pub fn known_contexts(project: &Project) -> BTreeSet<String> {
    let mut contexts = BTreeSet::new();
    contexts.insert(DEFAULT_CONTEXT.to_owned());
    if let Some(ctx) = &project.context {
        contexts.insert(ctx.clone());
    }
    for key in project.tasks.keys().chain(project.jobs.keys()) {
        if let Some((_, ctx)) = key.rsplit_once(':')
            && !ctx.is_empty()
        {
            contexts.insert(ctx.to_owned());
        }
    }
    for entry in &project.dotenv {
        for ctx in &entry.filter.contexts {
            if ctx != "*" {
                contexts.insert(ctx.clone());
            }
        }
    }
    for op in &project.path {
        for ctx in &op.filter().contexts {
            if ctx != "*" {
                contexts.insert(ctx.clone());
            }
        }
    }
    contexts
}

/// Resolves a key for a context (`<name>:<ctx>` if present, else `<name>`).
fn resolve_context_key<'a, T>(
    map: &'a IndexMap<String, T>,
    name: &str,
    context: &str,
    project: &Project,
    kind: &str,
) -> Result<&'a str, Diagnostic> {
    if context != DEFAULT_CONTEXT {
        let scoped = format!("{name}:{context}");
        if let Some((found, _)) = map.get_key_value(&scoped) {
            return Ok(found.as_str());
        }
        let known = known_contexts(project);
        if !known.contains(context) {
            let list = known.into_iter().collect::<Vec<_>>().join(", ");
            return Err(Diagnostic::new(
                DiagnosticCategory::Validation,
                "VH301",
                format!(
                    "context {context:?} is not used by this project (known: {list}); refusing to silently fall back for {kind} {name:?}"
                ),
            ));
        }
    }
    if let Some((found, _)) = map.get_key_value(name) {
        return Ok(found.as_str());
    }
    Err(Diagnostic::new(
        DiagnosticCategory::NotFound,
        "VH404",
        format!("{kind} {name:?} not found"),
    ))
}

/// Resolves `extends` inheritance for one task, checking for cycles and missing bases.
///
/// # Errors
///
/// Returns a validation or not-found diagnostic on broken inheritance or missing action.
pub fn resolve_task_definition(project: &Project, key: &str) -> Result<TaskDefinition, Diagnostic> {
    let mut chain = Vec::new();
    let mut visited = HashSet::new();
    let mut current_key = key.to_owned();

    loop {
        if !visited.insert(current_key.clone()) {
            let mut trace = chain.clone();
            trace.push(current_key);
            return Err(Diagnostic::new(
                DiagnosticCategory::Validation,
                "VH302",
                format!("task inheritance cycle: {}", trace.join(" -> ")),
            ));
        }
        let def = project.tasks.get(&current_key).ok_or_else(|| {
            Diagnostic::new(
                DiagnosticCategory::NotFound,
                "VH404",
                format!("task {key:?} references missing base task {current_key:?}"),
            )
        })?;
        chain.push(current_key.clone());
        match &def.extends {
            Some(parent) => current_key.clone_from(parent),
            None => break,
        }
    }

    // Merge from root ancestor down to the leaf task.
    let mut merged = TaskDefinition::default();
    for (idx, ancestor_key) in chain.iter().rev().enumerate() {
        let part = &project.tasks[ancestor_key];
        if idx == 0 {
            merged = part.clone();
            merged.extends = None;
            continue;
        }
        if part.id.is_some() {
            merged.id.clone_from(&part.id);
        }
        if part.name.is_some() {
            merged.name.clone_from(&part.name);
        }
        if part.description.is_some() {
            merged.description.clone_from(&part.description);
        }
        if part.help.is_some() {
            merged.help.clone_from(&part.help);
        }
        if part.if_condition.is_some() {
            merged.if_condition.clone_from(&part.if_condition);
        }
        if part.force.is_some() {
            merged.force.clone_from(&part.force);
        }
        if part.timeout.is_some() {
            merged.timeout = part.timeout;
        }
        if part.allow_failure {
            merged.allow_failure = true;
        }
        if part.schedule.is_some() {
            merged.schedule.clone_from(&part.schedule);
        }
        merged.needs.extend(part.needs.iter().cloned());
        merged
            .hooks
            .before
            .extend(part.hooks.before.iter().cloned());
        merged.hooks.after.extend(part.hooks.after.iter().cloned());
        merged
            .capabilities
            .extend(part.capabilities.iter().cloned());
        for param in &part.parameters {
            if let Some(existing) = merged.parameters.iter_mut().find(|p| p.name == param.name) {
                *existing = param.clone();
            } else {
                merged.parameters.push(param.clone());
            }
        }
        for (k, v) in &part.outputs {
            merged.outputs.insert(k.clone(), v.clone());
        }
        merged.action = merge_actions(merged.action.take(), part.action.clone());
        merged.template = part.template;
        merged.source = part.source.clone();
    }

    if !merged.template && merged.action.is_none() {
        return Err(Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH303",
            format!("task {key:?} has no action (missing `run` or `uses`)"),
        )
        .at(merged.source));
    }

    Ok(merged)
}

fn merge_actions(base: Option<TaskAction>, child: Option<TaskAction>) -> Option<TaskAction> {
    match (base, child) {
        (None, None) => None,
        (Some(b), None) => Some(b),
        (None, Some(c)) => Some(c),
        (Some(mut b), Some(c)) => {
            if c.uses.is_some() {
                b.uses = c.uses;
            }
            if c.run.is_some() {
                b.run = c.run;
                b.js_handler = c.js_handler;
            } else if c.js_handler {
                b.js_handler = true;
            }
            if !c.args.is_empty() {
                b.args = c.args;
            }
            if c.cwd.is_some() {
                b.cwd = c.cwd;
            }
            for (k, v) in c.env {
                b.env.insert(k, v);
            }
            b.dotenv.extend(c.dotenv);
            for (k, v) in c.with {
                b.with.insert(k, v);
            }
            Some(b)
        }
    }
}

/// Plans a task DAG (including `needs` and `before`/`after` hooks).
///
/// # Errors
///
/// Returns diagnostics on missing tasks, mistyped contexts, template-only invocation,
/// missing dependencies, or cycles.
pub fn plan_task(
    project: &Project,
    task_name: &str,
    context: &str,
) -> Result<PlannedTask, Diagnostic> {
    let target_key =
        resolve_context_key(&project.tasks, task_name, context, project, "task")?.to_owned();
    let target_def = resolve_task_definition(project, &target_key)?;
    if target_def.template {
        return Err(Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH304",
            format!("task {target_key:?} is marked as a template and cannot be run directly"),
        )
        .at(target_def.source));
    }

    let mut order = Vec::new();
    let mut state: HashMap<String, VisitState> = HashMap::new();
    let mut stack = Vec::new();
    visit_task(
        project,
        &target_key,
        context,
        &mut state,
        &mut stack,
        &mut order,
    )?;

    Ok(PlannedTask {
        target: target_key,
        context: context.to_owned(),
        order,
    })
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum VisitState {
    Visiting,
    Done,
}

fn visit_task(
    project: &Project,
    key: &str,
    context: &str,
    state: &mut HashMap<String, VisitState>,
    stack: &mut Vec<String>,
    order: &mut Vec<PlannedTaskNode>,
) -> Result<(), Diagnostic> {
    match state.get(key) {
        Some(VisitState::Done) => return Ok(()),
        Some(VisitState::Visiting) => {
            let start = stack.iter().position(|k| k == key).unwrap_or(0);
            let mut trace = stack[start..].to_vec();
            trace.push(key.to_owned());
            return Err(Diagnostic::new(
                DiagnosticCategory::Validation,
                "VH305",
                format!("task dependency cycle: {}", trace.join(" -> ")),
            ));
        }
        None => {}
    }

    state.insert(key.to_owned(), VisitState::Visiting);
    stack.push(key.to_owned());

    let def = resolve_task_definition(project, key)?;
    for dep in &def.needs {
        let dep_key = resolve_context_key(&project.tasks, dep, context, project, "task")
            .map_err(|_| {
                Diagnostic::new(
                    DiagnosticCategory::Validation,
                    "VH306",
                    format!("task {key:?} depends on missing task {dep:?}"),
                )
            })?
            .to_owned();
        visit_task(project, &dep_key, context, state, stack, order)?;
    }

    for hook in &def.hooks.before {
        let hook_key = resolve_context_key(&project.tasks, hook, context, project, "task")
            .map_err(|_| {
                Diagnostic::new(
                    DiagnosticCategory::Validation,
                    "VH306",
                    format!("task {key:?} before hook references missing task {hook:?}"),
                )
            })?
            .to_owned();
        visit_task(project, &hook_key, context, state, stack, order)?;
    }

    order.push(PlannedTaskNode {
        key: key.to_owned(),
        definition: def.clone(),
    });

    for hook in &def.hooks.after {
        let hook_key = resolve_context_key(&project.tasks, hook, context, project, "task")
            .map_err(|_| {
                Diagnostic::new(
                    DiagnosticCategory::Validation,
                    "VH306",
                    format!("task {key:?} after hook references missing task {hook:?}"),
                )
            })?
            .to_owned();
        visit_task(project, &hook_key, context, state, stack, order)?;
    }

    stack.pop();
    state.insert(key.to_owned(), VisitState::Done);
    Ok(())
}

/// Plans an ordered job and its `needs` (resolved strictly against `jobs:`).
///
/// # Errors
///
/// Returns diagnostics on missing jobs, job cycles, or steps referencing missing tasks.
pub fn plan_job(
    project: &Project,
    job_name: &str,
    context: &str,
) -> Result<PlannedJob, Diagnostic> {
    let target_key =
        resolve_context_key(&project.jobs, job_name, context, project, "job")?.to_owned();
    let mut job_order = Vec::new();
    let mut state: HashMap<String, VisitState> = HashMap::new();
    let mut stack = Vec::new();

    visit_job(
        project,
        &target_key,
        context,
        &mut state,
        &mut stack,
        &mut job_order,
    )?;

    let mut steps = Vec::new();
    for job_key in &job_order {
        let job: &JobDefinition = &project.jobs[job_key];
        for (idx, step) in job.steps.iter().enumerate() {
            if let Some(task_ref) = &step.task {
                // Validate task reference exists in tasks: (never jobs:).
                let _ = resolve_context_key(&project.tasks, task_ref, context, project, "task")
                    .map_err(|_| {
                        Diagnostic::new(
                            DiagnosticCategory::Validation,
                            "VH307",
                            format!(
                                "job {job_key:?} step {} references missing task {task_ref:?}",
                                idx + 1
                            ),
                        )
                    })?;
            } else if step.run.is_none() && !step.js_handler {
                return Err(Diagnostic::new(
                    DiagnosticCategory::Validation,
                    "VH308",
                    format!(
                        "job {job_key:?} step {} has neither `task` nor `run`",
                        idx + 1
                    ),
                )
                .at(job.source.clone()));
            }
            let step_id = step
                .id
                .clone()
                .unwrap_or_else(|| format!("{job_key}:step:{}", idx + 1));
            steps.push(PlannedJobStep {
                job_key: job_key.clone(),
                step_index: idx,
                step_id,
                step: step.clone(),
            });
        }
    }

    Ok(PlannedJob {
        target: target_key,
        context: context.to_owned(),
        jobs: job_order,
        steps,
    })
}

fn visit_job(
    project: &Project,
    key: &str,
    context: &str,
    state: &mut HashMap<String, VisitState>,
    stack: &mut Vec<String>,
    order: &mut Vec<String>,
) -> Result<(), Diagnostic> {
    match state.get(key) {
        Some(VisitState::Done) => return Ok(()),
        Some(VisitState::Visiting) => {
            let start = stack.iter().position(|k| k == key).unwrap_or(0);
            let mut trace = stack[start..].to_vec();
            trace.push(key.to_owned());
            return Err(Diagnostic::new(
                DiagnosticCategory::Validation,
                "VH309",
                format!("job dependency cycle: {}", trace.join(" -> ")),
            ));
        }
        None => {}
    }
    state.insert(key.to_owned(), VisitState::Visiting);
    stack.push(key.to_owned());

    let job = &project.jobs[key];
    for dep in &job.needs {
        let dep_key = resolve_context_key(&project.jobs, dep, context, project, "job")
            .map_err(|_| {
                Diagnostic::new(
                    DiagnosticCategory::Validation,
                    "VH310",
                    format!(
                        "job {key:?} depends on missing job {dep:?} (jobs only depend on jobs)"
                    ),
                )
            })?
            .to_owned();
        visit_job(project, &dep_key, context, state, stack, order)?;
    }

    stack.pop();
    state.insert(key.to_owned(), VisitState::Done);
    order.push(key.to_owned());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::TaskHooks;

    #[test]
    fn plans_dag_with_hooks_and_inheritance() {
        let mut project = Project {
            format_version: 1,
            ..Project::default()
        };
        project.tasks.insert(
            "base".into(),
            TaskDefinition {
                template: true,
                action: Some(TaskAction {
                    uses: Some("exec".into()),
                    ..TaskAction::default()
                }),
                ..TaskDefinition::default()
            },
        );
        project.tasks.insert(
            "prep".into(),
            TaskDefinition {
                action: Some(TaskAction {
                    run: Some("echo prep".into()),
                    ..TaskAction::default()
                }),
                ..TaskDefinition::default()
            },
        );
        project.tasks.insert(
            "pre".into(),
            TaskDefinition {
                action: Some(TaskAction {
                    run: Some("echo pre".into()),
                    ..TaskAction::default()
                }),
                ..TaskDefinition::default()
            },
        );
        project.tasks.insert(
            "post".into(),
            TaskDefinition {
                action: Some(TaskAction {
                    run: Some("echo post".into()),
                    ..TaskAction::default()
                }),
                ..TaskDefinition::default()
            },
        );
        project.tasks.insert(
            "build".into(),
            TaskDefinition {
                extends: Some("base".into()),
                needs: vec!["prep".into()],
                hooks: TaskHooks {
                    before: vec!["pre".into()],
                    after: vec!["post".into()],
                },
                action: Some(TaskAction {
                    run: Some("echo build".into()),
                    ..TaskAction::default()
                }),
                ..TaskDefinition::default()
            },
        );

        let plan = plan_task(&project, "build", DEFAULT_CONTEXT).expect("plan succeeds");
        let keys: Vec<&str> = plan.order.iter().map(|n| n.key.as_str()).collect();
        assert_eq!(keys, vec!["prep", "pre", "build", "post"]);
        assert_eq!(
            plan.order[2]
                .definition
                .action
                .as_ref()
                .unwrap()
                .uses
                .as_deref(),
            Some("exec")
        );
    }

    #[test]
    fn detects_dependency_cycles() {
        let mut project = Project {
            format_version: 1,
            ..Project::default()
        };
        for (k, dep) in [("a", "b"), ("b", "a")] {
            project.tasks.insert(
                k.into(),
                TaskDefinition {
                    needs: vec![dep.into()],
                    action: Some(TaskAction {
                        run: Some("echo".into()),
                        ..TaskAction::default()
                    }),
                    ..TaskDefinition::default()
                },
            );
        }
        let err = plan_task(&project, "a", DEFAULT_CONTEXT).unwrap_err();
        assert_eq!(err.code, "VH305");
        assert!(err.message.contains("a -> b -> a"));
    }

    #[test]
    fn job_needs_stay_in_job_namespace() {
        let mut project = Project {
            format_version: 1,
            ..Project::default()
        };
        project.tasks.insert(
            "build".into(),
            TaskDefinition {
                action: Some(TaskAction {
                    run: Some("echo build".into()),
                    ..TaskAction::default()
                }),
                ..TaskDefinition::default()
            },
        );
        project.jobs.insert(
            "deploy".into(),
            JobDefinition {
                needs: vec!["build".into()],
                steps: vec![StepDefinition {
                    task: Some("build".into()),
                    ..StepDefinition::default()
                }],
                ..JobDefinition::default()
            },
        );
        let err = plan_job(&project, "deploy", DEFAULT_CONTEXT).unwrap_err();
        assert_eq!(err.code, "VH310");
    }
}
