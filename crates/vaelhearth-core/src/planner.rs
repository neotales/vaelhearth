//! Task DAG and ordered job planning with context resolution, inheritance,
//! hooks, and cycle detection.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::diagnostics::{Diagnostic, DiagnosticCategory};
use crate::model::{
    DEFAULT_CONTEXT, JobDefinition, Project, StepDefinition, StrategyConfig, TaskAction,
    TaskDefinition,
};

const fn default_true_planner() -> bool {
    true
}

/// A resolved task node ready for inspection or execution.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PlannedTaskNode {
    pub key: String,
    #[serde(default)]
    pub base_key: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deps: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub matrix: BTreeMap<String, String>,
    #[serde(default = "default_true_planner")]
    pub fail_fast: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_parallel: Option<usize>,
    pub definition: TaskDefinition,
}

impl PlannedTaskNode {
    /// Returns the defining task key (used for JS handler and hook lookups on matrix nodes).
    #[must_use]
    pub fn handler_key(&self) -> &str {
        if self.base_key.is_empty() {
            &self.key
        } else {
            &self.base_key
        }
    }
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

/// One matrix-expanded job instance in the execution DAG.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PlannedJobInstance {
    pub instance_id: String,
    pub job_key: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deps: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub matrix: BTreeMap<String, String>,
    #[serde(default = "default_true_planner")]
    pub fail_fast: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_parallel: Option<usize>,
    pub steps: Vec<PlannedJobStep>,
}

/// Ordered execution plan for a job (after resolving `job.needs` in `jobs:`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PlannedJob {
    pub target: String,
    pub context: String,
    pub jobs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub instances: Vec<PlannedJobInstance>,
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
        } else {
            merge_task_layer(&mut merged, part);
        }
    }

    if !merged.template && merged.action.is_none() {
        return Err(Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH303",
            format!("task {key:?} has no action (missing `run` or `uses`)"),
        )
        .at(merged.source));
    }

    if let Some(action) = &mut merged.action
        && action.uses.is_none()
    {
        action.uses = Some("exec".to_owned());
    }

    Ok(merged)
}

fn merge_task_layer(merged: &mut TaskDefinition, part: &TaskDefinition) {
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
        merged.js_if_hook = None;
    }
    if part.js_if_hook.is_some() {
        merged.js_if_hook.clone_from(&part.js_if_hook);
        merged.if_condition = None;
    }
    if part.force.is_some() {
        merged.force.clone_from(&part.force);
        merged.js_force_hook = None;
    }
    if part.js_force_hook.is_some() {
        merged.js_force_hook.clone_from(&part.js_force_hook);
        merged.force = None;
    }
    if part.timeout.is_some() {
        merged.timeout = part.timeout;
        merged.js_timeout_hook = None;
    }
    if part.js_timeout_hook.is_some() {
        merged.js_timeout_hook.clone_from(&part.js_timeout_hook);
        merged.timeout = None;
    }
    if part.strategy.is_some() {
        merged.strategy.clone_from(&part.strategy);
    }
    if part.allow_failure {
        merged.allow_failure = true;
    }
    if part.stateful {
        merged.stateful = true;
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
    let mut expanded_keys: HashMap<String, Vec<String>> = HashMap::new();
    visit_task(
        project,
        &target_key,
        context,
        &mut state,
        &mut stack,
        &mut expanded_keys,
        &mut order,
    )?;

    Ok(PlannedTask {
        target: target_key,
        context: context.to_owned(),
        order,
    })
}

/// Plans all non-template `state: true` tasks active in `context`, ordered by their
/// dependencies, hooks, and matrix expansions without duplicating nodes.
///
/// # Errors
///
/// Returns diagnostics on broken inheritance, missing dependencies, or cycles.
pub fn plan_stateful_tasks(project: &Project, context: &str) -> Result<PlannedTask, Diagnostic> {
    let mut base_names = Vec::new();
    for key in project.tasks.keys() {
        let base = if let Some((prefix, scoped_ctx)) = key.rsplit_once(':')
            && !scoped_ctx.is_empty()
        {
            if scoped_ctx != context {
                continue;
            }
            prefix
        } else {
            key.as_str()
        };
        if !base_names.iter().any(|b: &String| b == base) {
            base_names.push(base.to_owned());
        }
    }

    let mut order = Vec::new();
    let mut state: HashMap<String, VisitState> = HashMap::new();
    let mut stack = Vec::new();
    let mut expanded_keys: HashMap<String, Vec<String>> = HashMap::new();

    for base in &base_names {
        let Ok(resolved_key) = resolve_context_key(&project.tasks, base, context, project, "task")
        else {
            continue;
        };
        let resolved_key = resolved_key.to_owned();
        let def = resolve_task_definition(project, &resolved_key)?;
        if !def.template && def.stateful {
            visit_task(
                project,
                &resolved_key,
                context,
                &mut state,
                &mut stack,
                &mut expanded_keys,
                &mut order,
            )?;
        }
    }

    Ok(PlannedTask {
        target: "state".to_owned(),
        context: context.to_owned(),
        order,
    })
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum VisitState {
    Visiting,
    Done,
}

fn expand_matrix(strategy: Option<&StrategyConfig>) -> Vec<BTreeMap<String, String>> {
    let Some(strategy) = strategy else {
        return vec![BTreeMap::new()];
    };
    if strategy.matrix.is_empty() {
        return vec![BTreeMap::new()];
    }
    let mut combos = vec![BTreeMap::new()];
    for (axis, values) in &strategy.matrix {
        if values.is_empty() {
            return Vec::new();
        }
        let mut next = Vec::with_capacity(combos.len() * values.len());
        for existing in &combos {
            for val in values {
                let mut updated = existing.clone();
                updated.insert(axis.clone(), val.clone());
                next.push(updated);
            }
        }
        combos = next;
    }
    combos
}

fn format_matrix_instance_id(base: &str, matrix: &BTreeMap<String, String>) -> String {
    if matrix.is_empty() {
        return base.to_owned();
    }
    let parts: Vec<String> = matrix.iter().map(|(k, v)| format!("{k}={v}")).collect();
    format!("{base}[{}]", parts.join(","))
}

fn push_unique_dep(deps: &mut Vec<String>, item: String) {
    if !deps.contains(&item) {
        deps.push(item);
    }
}

#[allow(clippy::too_many_arguments)]
fn visit_task_edge_list(
    project: &Project,
    parent_key: &str,
    context: &str,
    refs: &[String],
    relation: &str,
    state: &mut HashMap<String, VisitState>,
    stack: &mut Vec<String>,
    expanded_keys: &mut HashMap<String, Vec<String>>,
    order: &mut Vec<PlannedTaskNode>,
    collect_into: &mut Vec<String>,
) -> Result<(), Diagnostic> {
    for target in refs {
        let resolved = resolve_context_key(&project.tasks, target, context, project, "task")
            .map_err(|_| {
                Diagnostic::new(
                    DiagnosticCategory::Validation,
                    "VH306",
                    format!("task {parent_key:?} {relation} {target:?}"),
                )
            })?
            .to_owned();
        visit_task(
            project,
            &resolved,
            context,
            state,
            stack,
            expanded_keys,
            order,
        )?;
        if let Some(instances) = expanded_keys.get(&resolved) {
            for inst in instances {
                push_unique_dep(collect_into, inst.clone());
            }
        }
    }
    Ok(())
}

fn visit_task(
    project: &Project,
    key: &str,
    context: &str,
    state: &mut HashMap<String, VisitState>,
    stack: &mut Vec<String>,
    expanded_keys: &mut HashMap<String, Vec<String>>,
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
    let mut prereqs = Vec::new();
    visit_task_edge_list(
        project,
        key,
        context,
        &def.needs,
        "depends on missing task",
        state,
        stack,
        expanded_keys,
        order,
        &mut prereqs,
    )?;
    visit_task_edge_list(
        project,
        key,
        context,
        &def.hooks.before,
        "before hook references missing task",
        state,
        stack,
        expanded_keys,
        order,
        &mut prereqs,
    )?;

    let combos = expand_matrix(def.strategy.as_ref());
    let fail_fast = def.strategy.as_ref().is_none_or(|s| s.fail_fast);
    let max_parallel = def.strategy.as_ref().and_then(|s| s.max_parallel);
    let mut self_keys = Vec::with_capacity(combos.len());
    for combo in combos {
        let node_key = format_matrix_instance_id(key, &combo);
        self_keys.push(node_key.clone());
        order.push(PlannedTaskNode {
            key: node_key,
            base_key: key.to_owned(),
            deps: prereqs.clone(),
            matrix: combo,
            fail_fast,
            max_parallel,
            definition: def.clone(),
        });
    }
    expanded_keys.insert(key.to_owned(), self_keys.clone());

    let mut after_nodes = Vec::new();
    visit_task_edge_list(
        project,
        key,
        context,
        &def.hooks.after,
        "after hook references missing task",
        state,
        stack,
        expanded_keys,
        order,
        &mut after_nodes,
    )?;
    if !after_nodes.is_empty() {
        let after_set: HashSet<&str> = after_nodes.iter().map(String::as_str).collect();
        for node in order.iter_mut() {
            if after_set.contains(node.key.as_str()) {
                for self_key in &self_keys {
                    push_unique_dep(&mut node.deps, self_key.clone());
                }
            }
        }
        // Dependents waiting on `key` must also wait for its `after` hooks to finish.
        if let Some(entry) = expanded_keys.get_mut(key) {
            for after_key in after_nodes {
                push_unique_dep(entry, after_key);
            }
        }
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
    let mut instances = Vec::new();
    let mut expanded_job_ids: HashMap<String, Vec<String>> = HashMap::new();

    for job_key in &job_order {
        let job: &JobDefinition = &project.jobs[job_key];
        let mut job_steps = Vec::with_capacity(job.steps.len());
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
            let mut planned_step = step.clone();
            if planned_step.task.is_none() && planned_step.uses.is_none() {
                planned_step.uses = Some("exec".to_owned());
            }
            let planned = PlannedJobStep {
                job_key: job_key.clone(),
                step_index: idx,
                step_id,
                step: planned_step,
            };
            steps.push(planned.clone());
            job_steps.push(planned);
        }

        let mut deps = Vec::new();
        for dep in &job.needs {
            let dep_key = resolve_context_key(&project.jobs, dep, context, project, "job")?;
            if let Some(dep_instances) = expanded_job_ids.get(dep_key) {
                for id in dep_instances {
                    push_unique_dep(&mut deps, id.clone());
                }
            }
        }

        let combos = expand_matrix(job.strategy.as_ref());
        let fail_fast = job.strategy.as_ref().is_none_or(|s| s.fail_fast);
        let max_parallel = job.strategy.as_ref().and_then(|s| s.max_parallel);
        let mut emitted_ids = Vec::with_capacity(combos.len());
        for combo in combos {
            let instance_id = format_matrix_instance_id(job_key, &combo);
            emitted_ids.push(instance_id.clone());
            instances.push(PlannedJobInstance {
                instance_id,
                job_key: job_key.clone(),
                deps: deps.clone(),
                matrix: combo,
                fail_fast,
                max_parallel,
                steps: job_steps.clone(),
            });
        }
        expanded_job_ids.insert(job_key.clone(), emitted_ids);
    }

    Ok(PlannedJob {
        target: target_key,
        context: context.to_owned(),
        jobs: job_order,
        instances,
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
            plan.order[0]
                .definition
                .action
                .as_ref()
                .unwrap()
                .uses
                .as_deref(),
            Some("exec")
        );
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

    #[test]
    fn expands_matrix_and_tracks_diamond_job_deps() {
        let mut project = Project {
            format_version: 1,
            ..Project::default()
        };
        let mut matrix = IndexMap::new();
        matrix.insert("os".into(), vec!["linux".into(), "macos".into()]);
        matrix.insert("arch".into(), vec!["x64".into(), "arm64".into()]);
        project.jobs.insert(
            "build".into(),
            JobDefinition {
                strategy: Some(StrategyConfig {
                    matrix,
                    fail_fast: false,
                    max_parallel: Some(2),
                }),
                steps: vec![StepDefinition {
                    run: Some("echo ${{ matrix.os }}".into()),
                    ..StepDefinition::default()
                }],
                ..JobDefinition::default()
            },
        );
        project.jobs.insert(
            "lint".into(),
            JobDefinition {
                steps: vec![StepDefinition {
                    run: Some("echo lint".into()),
                    ..StepDefinition::default()
                }],
                ..JobDefinition::default()
            },
        );
        project.jobs.insert(
            "package".into(),
            JobDefinition {
                needs: vec!["build".into(), "lint".into()],
                steps: vec![StepDefinition {
                    run: Some("echo pkg".into()),
                    ..StepDefinition::default()
                }],
                ..JobDefinition::default()
            },
        );

        let plan = plan_job(&project, "package", DEFAULT_CONTEXT).unwrap();
        assert_eq!(plan.instances.len(), 6);
        let build_instances: Vec<&str> = plan
            .instances
            .iter()
            .filter(|i| i.job_key == "build")
            .map(|i| i.instance_id.as_str())
            .collect();
        assert_eq!(
            build_instances,
            vec![
                "build[arch=x64,os=linux]",
                "build[arch=arm64,os=linux]",
                "build[arch=x64,os=macos]",
                "build[arch=arm64,os=macos]",
            ]
        );
        let pkg = plan
            .instances
            .iter()
            .find(|i| i.job_key == "package")
            .unwrap();
        assert_eq!(pkg.deps.len(), 5);
        assert!(pkg.deps.contains(&"lint".to_owned()));
        assert!(pkg.deps.contains(&"build[arch=x64,os=linux]".to_owned()));
    }

    #[test]
    fn plans_only_stateful_tasks_and_dependencies() {
        let mut project = Project {
            format_version: 1,
            ..Project::default()
        };
        project.tasks.insert(
            "ordinary".into(),
            TaskDefinition {
                action: Some(TaskAction {
                    run: Some("echo ordinary".into()),
                    ..TaskAction::default()
                }),
                ..TaskDefinition::default()
            },
        );
        project.tasks.insert(
            "prereq".into(),
            TaskDefinition {
                action: Some(TaskAction {
                    run: Some("echo prereq".into()),
                    ..TaskAction::default()
                }),
                ..TaskDefinition::default()
            },
        );
        project.tasks.insert(
            "ensure_tool".into(),
            TaskDefinition {
                stateful: true,
                needs: vec!["prereq".into()],
                action: Some(TaskAction {
                    run: Some("echo ensure".into()),
                    ..TaskAction::default()
                }),
                ..TaskDefinition::default()
            },
        );

        let plan = plan_stateful_tasks(&project, DEFAULT_CONTEXT).unwrap();
        let keys: Vec<&str> = plan.order.iter().map(|n| n.key.as_str()).collect();
        assert_eq!(keys, vec!["prereq", "ensure_tool"]);
    }
}
