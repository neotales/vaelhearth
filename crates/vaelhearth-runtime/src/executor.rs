//! Task DAG and ordered Job execution across `exec`, `portable`, `vaeljs`,
//! and explicit script runtimes, with GitHub Actions-style parallelization,
//! matrix expansion, JS lifecycle hooks, and strict CI/CD env isolation.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

#[cfg(windows)]
use process_wrap::std::ChildWrapper;

use indexmap::IndexMap;
use neotales_env::prepend_path_platform;
use serde::Serialize;
use vaelhearth_core::{
    CommandEffects, Diagnostic, DiagnosticCategory, PlannedJob, PlannedJobInstance, PlannedJobStep,
    PlannedTask, PlannedTaskNode, PredicateContext, Project, TaskOutcome, TaskParameter,
    evaluate_predicate, input_to_env_var, interpolate_matrix, normalize_and_validate_input,
    predicate_mentions_always_or_failure,
};
use vaelhearth_js::{
    InventoryHostBridge, OspmHostBridge, ProjectScheduleInfo, StateHostBridge, TaskContextMeta,
    ToolHostBridge, VaelJsOptions, VaultHostBridge,
};
use vaelhearth_policy::{Capability, CapabilityPolicy, SecretRedactor};

use crate::commands::{ActionCommandFiles, process_output_bytes, process_output_line};
use crate::env_resolver::{SecretResolverFn, current_platform, resolve_environment};

/// Cancellation flag shared with signal handlers and `fail_fast` matrix groups.
#[derive(Clone, Debug, Default)]
pub struct TaskCancellation(Arc<AtomicBool>);

impl TaskCancellation {
    /// Creates a new cancellation handle.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a cancellation handle wrapping an existing atomic flag.
    #[must_use]
    pub fn from_shared(flag: Arc<AtomicBool>) -> Self {
        Self(flag)
    }

    /// Signals cancellation.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    /// Returns whether cancellation has been requested.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// Execution configuration passed to task/job runners.
pub struct ExecutionOptions<'a> {
    pub project_root: &'a Path,
    pub entry_path: &'a Path,
    pub context: &'a str,
    pub dry_run: bool,
    pub force: bool,
    pub max_parallel: Option<usize>,
    pub cwd_override: Option<&'a Path>,
    pub cancellation: &'a TaskCancellation,
    pub policy: &'a CapabilityPolicy,
    pub redactor: &'a SecretRedactor,
    pub cli_dotenvs: &'a [String],
    pub cli_overrides: &'a BTreeMap<String, String>,
    pub inputs: &'a BTreeMap<String, String>,
    pub passthrough_args: &'a [String],
    pub tool_bin_dirs: &'a [String],
    pub tool_bridge: Option<Arc<dyn ToolHostBridge>>,
    pub ospm_bridge: Option<Arc<dyn OspmHostBridge>>,
    pub state_bridge: Option<Arc<dyn StateHostBridge>>,
    pub state_scope_prefix: Option<String>,
    pub vault_bridge: Option<Arc<dyn VaultHostBridge>>,
    pub inventory_bridge: Option<Arc<dyn InventoryHostBridge>>,
    pub secret_resolver: Option<SecretResolverFn<'a>>,
    pub js_module_policy: vaelhearth_js::JsModulePolicy,
    pub stdout: Option<vaelhearth_js::host::StreamSink>,
    pub stderr: Option<vaelhearth_js::host::StreamSink>,
}

/// Outcome of one task in a DAG run.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct TaskRunResult {
    pub name: String,
    pub outcome: TaskOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub outputs: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub matrix: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_failure: bool,
}

/// Summary report returned after executing a planned task DAG.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct TaskRunReport {
    pub target: String,
    pub context: String,
    pub tasks: Vec<TaskRunResult>,
    #[serde(skip)]
    pub exported_env: IndexMap<String, String>,
    #[serde(skip)]
    pub added_paths: Vec<String>,
}

impl TaskRunReport {
    /// Returns true if no non-`allow_failure` task failed, timed out, or was cancelled.
    #[must_use]
    pub fn succeeded(&self) -> bool {
        self.tasks.iter().all(|t| {
            t.allow_failure
                || matches!(
                    t.outcome,
                    TaskOutcome::Planned | TaskOutcome::Succeeded | TaskOutcome::Skipped
                )
        })
    }
}

/// Outcome of one step inside a job run.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct StepRunResult {
    pub job_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_id: Option<String>,
    pub step_id: String,
    pub outcome: TaskOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub matrix: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_failure: bool,
}

/// Summary report returned after executing a planned job pipeline.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct JobRunReport {
    pub target: String,
    pub context: String,
    pub steps: Vec<StepRunResult>,
}

impl JobRunReport {
    /// Returns true if all non-`allow_failure` steps succeeded, planned, or skipped cleanly.
    #[must_use]
    pub fn succeeded(&self) -> bool {
        self.steps.iter().all(|s| {
            s.allow_failure
                || matches!(
                    s.outcome,
                    TaskOutcome::Planned | TaskOutcome::Succeeded | TaskOutcome::Skipped
                )
        })
    }
}

#[derive(Clone, Default)]
struct PropagatedState {
    env: IndexMap<String, String>,
    paths: Vec<String>,
}

impl PropagatedState {
    fn merge_from(&mut self, other: &Self) {
        for (k, v) in &other.env {
            self.env.insert(k.clone(), v.clone());
        }
        for p in &other.paths {
            if !self.paths.contains(p) {
                self.paths.push(p.clone());
            }
        }
    }

    fn apply_effects(&mut self, effects: &CommandEffects) {
        for (k, v) in &effects.env {
            self.env.insert(k.clone(), v.clone());
        }
        for p in &effects.paths {
            if !self.paths.contains(p) {
                self.paths.push(p.clone());
            }
        }
    }
}

fn default_parallelism(opts: &ExecutionOptions<'_>) -> usize {
    opts.max_parallel
        .unwrap_or_else(|| {
            std::thread::available_parallelism().map_or(4, std::num::NonZeroUsize::get)
        })
        .max(1)
}

fn is_hard_failure(outcome: TaskOutcome) -> bool {
    matches!(
        outcome,
        TaskOutcome::Failed | TaskOutcome::TimedOut | TaskOutcome::Cancelled | TaskOutcome::Blocked
    )
}

fn outcome_label(outcome: TaskOutcome) -> &'static str {
    match outcome {
        TaskOutcome::Planned => "planned",
        TaskOutcome::Succeeded => "succeeded",
        TaskOutcome::Skipped => "skipped",
        TaskOutcome::Blocked => "blocked",
        TaskOutcome::Failed => "failed",
        TaskOutcome::TimedOut => "timed_out",
        TaskOutcome::Cancelled => "cancelled",
    }
}

fn outcomes_as_strings(outcomes: &BTreeMap<String, TaskOutcome>) -> BTreeMap<String, String> {
    outcomes
        .iter()
        .map(|(k, v)| (k.clone(), outcome_label(*v).to_owned()))
        .collect()
}

fn build_isolated_env(
    project: &Project,
    context: &str,
    extra_dotenvs: &[vaelhearth_core::DotenvImport],
    local_env: &IndexMap<String, String>,
    propagated: &PropagatedState,
    matrix: &BTreeMap<String, String>,
    opts: &ExecutionOptions<'_>,
) -> Result<IndexMap<String, String>, Diagnostic> {
    let empty_env = IndexMap::new();
    let base = resolve_environment(
        project,
        opts.project_root,
        std::env::consts::OS,
        context,
        extra_dotenvs,
        &empty_env,
        opts.cli_dotenvs,
        opts.cli_overrides,
        opts.tool_bin_dirs,
        opts.redactor,
        opts.secret_resolver,
    )?;

    let mut values = base.values;
    for (k, v) in matrix {
        let key = format!(
            "MATRIX_{}",
            k.chars()
                .map(|c| if c.is_ascii_alphanumeric() {
                    c.to_ascii_uppercase()
                } else {
                    '_'
                })
                .collect::<String>()
        );
        values.insert(key, v.clone());
    }
    for (k, v) in &propagated.env {
        values.insert(k.clone(), v.clone());
    }
    if !propagated.paths.is_empty() {
        let platform = current_platform();
        let current = values.get("PATH").map(String::as_str);
        let next = prepend_path_platform(current, &propagated.paths, platform);
        values.insert("PATH".to_owned(), next);
    }
    for (k, raw_v) in local_env {
        let interpolated = interpolate_matrix(raw_v, matrix);
        let expanded =
            expand_inline_vars(&interpolated, &values, opts.secret_resolver, opts.redactor)?;
        values.insert(k.clone(), expanded);
    }
    for (k, v) in opts.cli_overrides {
        values.insert(k.clone(), v.clone());
    }
    Ok(values)
}

fn expand_inline_vars(
    raw: &str,
    values: &IndexMap<String, String>,
    secret_resolver: Option<SecretResolverFn<'_>>,
    redactor: &SecretRedactor,
) -> Result<String, Diagnostic> {
    let val = if raw.starts_with("nv://") {
        let resolved = if let Some(resolver) = secret_resolver {
            resolver(raw)?
        } else {
            raw.to_owned()
        };
        redactor.register(&resolved);
        resolved
    } else {
        raw.to_owned()
    };
    neotales_env::expand_with(&val, |key| values.get(key).map(String::as_str)).map_err(|err| {
        Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH112",
            format!("failed to expand variable in step/task env: {err}"),
        )
    })
}

struct HookEvalInput<'a> {
    project: &'a Project,
    context: &'a str,
    env: &'a IndexMap<String, String>,
    inputs: &'a BTreeMap<String, String>,
    matrix: &'a BTreeMap<String, String>,
    outcomes: &'a BTreeMap<String, TaskOutcome>,
    all_outputs: &'a BTreeMap<String, BTreeMap<String, String>>,
    prior_failure: bool,
    opts: &'a ExecutionOptions<'a>,
}

fn build_hook_js_options(meta: &TaskContextMeta, input: &HookEvalInput<'_>) -> VaelJsOptions {
    VaelJsOptions {
        project_root: meta.cwd.clone(),
        active_context: input.context.to_owned(),
        env: input.env.clone(),
        inputs: input.inputs.clone(),
        all_outputs: input.all_outputs.clone(),
        redactor: input.opts.redactor.clone(),
        policy: input.opts.policy.clone(),
        stdout: input.opts.stdout.clone(),
        stderr: input.opts.stderr.clone(),
        tool_bridge: input.opts.tool_bridge.clone(),
        ospm_bridge: input.opts.ospm_bridge.clone(),
        state_bridge: input.opts.state_bridge.clone(),
        vault_bridge: input.opts.vault_bridge.clone(),
        inventory_bridge: input.opts.inventory_bridge.clone(),
        schedules: collect_project_schedules(input.project),
        task_meta: Some(meta.clone()),
        module_policy: input.opts.js_module_policy.clone(),
        ..VaelJsOptions::default()
    }
}

fn load_scope_strings(
    bridge: Option<&dyn StateHostBridge>,
    scope: &str,
) -> Result<BTreeMap<String, String>, Diagnostic> {
    let Some(store) = bridge else {
        return Ok(BTreeMap::new());
    };
    let entries = store.get_all(scope)?;
    Ok(entries
        .into_iter()
        .map(|(k, v)| {
            let s = match v {
                serde_json::Value::Null => String::new(),
                serde_json::Value::String(text) => text,
                other => other.to_string(),
            };
            (k, s)
        })
        .collect())
}

fn persist_command_state(
    bridge: Option<&dyn StateHostBridge>,
    scope: &str,
    entries: &IndexMap<String, String>,
) -> Result<(), Diagnostic> {
    if entries.is_empty() {
        return Ok(());
    }
    let Some(store) = bridge else {
        return Ok(());
    };
    for (k, v) in entries {
        store.set(scope, k, serde_json::Value::String(v.clone()))?;
    }
    Ok(())
}

fn evaluate_bool_hook(
    js_hook: Option<&str>,
    expr: Option<&str>,
    default_val: bool,
    check_recovery_gate: bool,
    meta: &TaskContextMeta,
    input: &HookEvalInput<'_>,
) -> Result<bool, Diagnostic> {
    if let Some(hook_key) = js_hook {
        let js_opts = build_hook_js_options(meta, input);
        return vaelhearth_js::eval_ts_bool_hook(
            input.opts.entry_path,
            hook_key,
            check_recovery_gate && input.prior_failure,
            js_opts,
        );
    }
    if input.prior_failure
        && check_recovery_gate
        && !expr.is_some_and(predicate_mentions_always_or_failure)
    {
        return Ok(false);
    }
    match expr {
        Some(cond) => {
            let state_strings =
                load_scope_strings(input.opts.state_bridge.as_deref(), &meta.state_scope)?;
            let pred_ctx = PredicateContext {
                environment: input.env,
                context: input.context,
                inputs: input.inputs,
                matrix: input.matrix,
                outcomes: input.outcomes,
                outputs: input.all_outputs,
                state: &state_strings,
                args: input.opts.passthrough_args,
            };
            evaluate_predicate(cond, &pred_ctx)
        }
        None => Ok(default_val),
    }
}

fn evaluate_timeout_hook(
    js_hook: Option<&str>,
    static_timeout: Option<u64>,
    meta: &TaskContextMeta,
    input: &HookEvalInput<'_>,
) -> Result<Option<u64>, Diagnostic> {
    if let Some(hook_key) = js_hook {
        let js_opts = build_hook_js_options(meta, input);
        return vaelhearth_js::eval_ts_timeout_hook(input.opts.entry_path, hook_key, js_opts);
    }
    Ok(static_timeout)
}

struct NodeRunOutcome {
    index: usize,
    result: TaskRunResult,
    propagated: PropagatedState,
    hard_failed: bool,
    error: Option<Diagnostic>,
}

struct DagSchedulerState {
    completed: HashMap<String, usize>,
    outcomes: BTreeMap<String, TaskOutcome>,
    all_outputs: BTreeMap<String, BTreeMap<String, String>>,
    propagated: Vec<Option<PropagatedState>>,
    failed: Vec<bool>,
    launched: Vec<bool>,
    first_error: Option<Diagnostic>,
    group_cancels: HashMap<String, TaskCancellation>,
    group_failed_fast: HashSet<String>,
    active_per_group: HashMap<String, usize>,
    active_total: usize,
    global_limit: usize,
}

struct LaunchSnapshot {
    prop_in: PropagatedState,
    prior_failure: bool,
    group_cancel: TaskCancellation,
    outcomes: BTreeMap<String, TaskOutcome>,
    all_outputs: BTreeMap<String, BTreeMap<String, String>>,
}

impl DagSchedulerState {
    fn new(total: usize, opts: &ExecutionOptions<'_>) -> Self {
        Self {
            completed: HashMap::with_capacity(total),
            outcomes: BTreeMap::new(),
            all_outputs: BTreeMap::new(),
            propagated: vec![None; total],
            failed: vec![false; total],
            launched: vec![false; total],
            first_error: None,
            group_cancels: HashMap::new(),
            group_failed_fast: HashSet::new(),
            active_per_group: HashMap::new(),
            active_total: 0,
            global_limit: default_parallelism(opts),
        }
    }

    fn can_launch(
        &self,
        idx: usize,
        deps: &[String],
        group: &str,
        group_limit: Option<usize>,
    ) -> bool {
        if self.launched[idx] || !deps.iter().all(|d| self.completed.contains_key(d)) {
            return false;
        }
        let active_in_group = self.active_per_group.get(group).copied().unwrap_or(0);
        self.active_total < self.global_limit
            && group_limit.is_none_or(|limit| active_in_group < limit)
    }

    fn begin_launch(&mut self, idx: usize, deps: &[String], group: &str) -> LaunchSnapshot {
        let prior_failure = deps.iter().any(|d| self.failed[self.completed[d]])
            || self.group_failed_fast.contains(group);
        let mut prop_in = PropagatedState::default();
        for dep in deps {
            if let Some(Some(p)) = self.completed.get(dep).map(|&i| &self.propagated[i]) {
                prop_in.merge_from(p);
            }
        }
        let group_cancel = self
            .group_cancels
            .entry(group.to_owned())
            .or_default()
            .clone();
        self.launched[idx] = true;
        self.active_total += 1;
        *self.active_per_group.entry(group.to_owned()).or_insert(0) += 1;
        LaunchSnapshot {
            prop_in,
            prior_failure,
            group_cancel,
            outcomes: self.outcomes.clone(),
            all_outputs: self.all_outputs.clone(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_one(
        &mut self,
        idx: usize,
        node_id: String,
        group: &str,
        fail_fast: bool,
        hard_failed: bool,
        propagated: PropagatedState,
        outcomes: BTreeMap<String, TaskOutcome>,
        outputs: BTreeMap<String, BTreeMap<String, String>>,
        error: Option<Diagnostic>,
    ) {
        self.active_total = self.active_total.saturating_sub(1);
        if let Some(c) = self.active_per_group.get_mut(group) {
            *c = c.saturating_sub(1);
        }
        if hard_failed && fail_fast {
            self.group_failed_fast.insert(group.to_owned());
            if let Some(cancel) = self.group_cancels.get(group) {
                cancel.cancel();
            }
        }
        self.failed[idx] = hard_failed;
        self.propagated[idx] = Some(propagated);
        self.outcomes.extend(outcomes);
        for (k, v) in outputs {
            if !v.is_empty() {
                self.all_outputs.insert(k, v);
            }
        }
        if self.first_error.is_none() {
            self.first_error = error;
        }
        self.completed.insert(node_id, idx);
    }
}

/// Executes a planned task DAG (`needs`, `before`, target, `after`), running
/// independent DAG waves and matrix cells in parallel.
///
/// # Errors
///
/// Returns diagnostics on policy denials, environment resolution failures, or runtime errors.
pub fn execute_task_plan(
    project: &Project,
    plan: &PlannedTask,
    opts: &ExecutionOptions<'_>,
) -> Result<TaskRunReport, Diagnostic> {
    let total = plan.order.len();
    let mut sched = DagSchedulerState::new(total, opts);
    let mut results_by_idx: Vec<Option<TaskRunResult>> = vec![None; total];
    let (tx, rx) = mpsc::channel::<NodeRunOutcome>();

    std::thread::scope(|scope| {
        while sched.completed.len() < total {
            for (idx, node) in plan.order.iter().enumerate() {
                let group = node.handler_key().to_owned();
                if !sched.can_launch(idx, &node.deps, &group, node.max_parallel) {
                    continue;
                }
                let snap = sched.begin_launch(idx, &node.deps, &group);
                let tx = tx.clone();
                scope.spawn(move || {
                    let res = execute_task_node(
                        idx,
                        project,
                        &plan.context,
                        node,
                        &snap.prop_in,
                        snap.prior_failure,
                        &snap.outcomes,
                        &snap.all_outputs,
                        &snap.group_cancel,
                        opts,
                    );
                    let _ = tx.send(res);
                });
            }
            if sched.active_total == 0 {
                break;
            }
            if let Ok(done) = rx.recv() {
                let node = &plan.order[done.index];
                let mut single_outcome = BTreeMap::new();
                single_outcome.insert(done.result.name.clone(), done.result.outcome);
                let mut single_output = BTreeMap::new();
                if !done.result.outputs.is_empty() {
                    single_output.insert(done.result.name.clone(), done.result.outputs.clone());
                }
                sched.finish_one(
                    done.index,
                    node.key.clone(),
                    node.handler_key(),
                    node.fail_fast,
                    done.hard_failed,
                    done.propagated,
                    single_outcome,
                    single_output,
                    done.error,
                );
                results_by_idx[done.index] = Some(done.result);
            }
        }
    });

    if let Some(err) = sched.first_error {
        return Err(err);
    }
    let mut final_prop = PropagatedState::default();
    for p in sched.propagated.into_iter().flatten() {
        final_prop.merge_from(&p);
    }
    Ok(TaskRunReport {
        target: plan.target.clone(),
        context: plan.context.clone(),
        tasks: results_by_idx.into_iter().flatten().collect(),
        exported_env: final_prop.env,
        added_paths: final_prop.paths,
    })
}

fn task_failure_outcome(
    index: usize,
    node: &PlannedTaskNode,
    prop_in: &PropagatedState,
    diag: Diagnostic,
) -> NodeRunOutcome {
    let allow_fail = node.definition.allow_failure;
    NodeRunOutcome {
        index,
        result: TaskRunResult {
            name: node.key.clone(),
            outcome: TaskOutcome::Failed,
            exit_code: Some(1),
            message: Some(diag.message.clone()),
            outputs: BTreeMap::new(),
            matrix: node.matrix.clone(),
            allow_failure: allow_fail,
        },
        propagated: prop_in.clone(),
        hard_failed: !allow_fail,
        error: (!allow_fail).then_some(diag),
    }
}

fn task_short_circuit_outcome(
    index: usize,
    node: &PlannedTaskNode,
    prop_in: &PropagatedState,
    outcome: TaskOutcome,
    exit_code: Option<i32>,
    message: Option<String>,
    hard_failed: bool,
) -> NodeRunOutcome {
    NodeRunOutcome {
        index,
        result: TaskRunResult {
            name: node.key.clone(),
            outcome,
            exit_code,
            message,
            outputs: BTreeMap::new(),
            matrix: node.matrix.clone(),
            allow_failure: false,
        },
        propagated: prop_in.clone(),
        hard_failed,
        error: None,
    }
}

fn build_task_meta(
    node: &PlannedTaskNode,
    context: &str,
    cwd: &Path,
    prior_failure: bool,
    outcomes: &BTreeMap<String, TaskOutcome>,
    opts: &ExecutionOptions<'_>,
) -> TaskContextMeta {
    let action = node.definition.action.as_ref();
    let task_args: Vec<String> = action
        .map_or(&[][..], |a| a.args.as_slice())
        .iter()
        .chain(opts.passthrough_args.iter())
        .map(|s| interpolate_matrix(s, &node.matrix))
        .collect();
    let state_scope = opts.state_scope_prefix.as_deref().map_or_else(
        || format!("{context}/{}", node.key),
        |prefix| format!("{prefix}/{}", node.key),
    );
    TaskContextMeta {
        id: node
            .definition
            .id
            .clone()
            .unwrap_or_else(|| node.key.clone()),
        name: node
            .definition
            .name
            .clone()
            .unwrap_or_else(|| node.key.clone()),
        kind: "task".to_owned(),
        description: node.definition.description.clone(),
        help: node.definition.help.clone(),
        needs: node.definition.needs.clone(),
        uses: action
            .and_then(|a| a.uses.clone())
            .unwrap_or_else(|| "exec".to_owned()),
        context: context.to_owned(),
        cwd: cwd.to_path_buf(),
        project_root: opts.project_root.to_path_buf(),
        args: task_args,
        force: opts.force,
        timeout: node.definition.timeout,
        allow_failure: node.definition.allow_failure,
        stateful: node.definition.stateful,
        state_scope,
        matrix: node.matrix.clone(),
        outcomes: outcomes_as_strings(outcomes),
        has_failure: prior_failure,
    }
}

#[allow(clippy::too_many_arguments)]
fn execute_task_node(
    index: usize,
    project: &Project,
    context: &str,
    node: &PlannedTaskNode,
    prop_in: &PropagatedState,
    prior_failure: bool,
    outcomes: &BTreeMap<String, TaskOutcome>,
    all_outputs: &BTreeMap<String, BTreeMap<String, String>>,
    group_cancel: &TaskCancellation,
    opts: &ExecutionOptions<'_>,
) -> NodeRunOutcome {
    if opts.cancellation.is_cancelled() || group_cancel.is_cancelled() {
        return task_short_circuit_outcome(
            index,
            node,
            prop_in,
            TaskOutcome::Cancelled,
            Some(130),
            Some("cancelled".to_owned()),
            true,
        );
    }

    for cap_name in &node.definition.capabilities {
        let cap = match Capability::parse(cap_name) {
            Ok(c) => c,
            Err(d) => return task_failure_outcome(index, node, prop_in, d),
        };
        if let Err(d) = opts.policy.require(cap, node.handler_key()) {
            return task_failure_outcome(index, node, prop_in, d);
        }
    }

    let action = node.definition.action.as_ref();
    let empty_env = IndexMap::new();
    let mut env_values = match build_isolated_env(
        project,
        context,
        action.map_or(&[][..], |a| a.dotenv.as_slice()),
        action.map_or(&empty_env, |a| &a.env),
        prop_in,
        &node.matrix,
        opts,
    ) {
        Ok(v) => v,
        Err(d) => return task_failure_outcome(index, node, prop_in, d),
    };

    let task_inputs =
        resolve_task_input_values(&node.definition, action.map(|a| &a.with), opts.inputs);
    inject_input_env_vars(&mut env_values, &task_inputs);
    let cwd = opts.cwd_override.map_or_else(
        || {
            let rel = action
                .and_then(|a| a.cwd.as_deref())
                .map(|c| interpolate_matrix(c, &node.matrix));
            resolve_cwd(opts.project_root, rel.as_deref())
        },
        Path::to_path_buf,
    );
    let mut meta = build_task_meta(node, context, &cwd, prior_failure, outcomes, opts);
    run_task_hooks_and_action(
        index,
        project,
        context,
        node,
        prop_in,
        prior_failure,
        outcomes,
        all_outputs,
        &cwd,
        &env_values,
        &task_inputs,
        &mut meta,
        group_cancel,
        opts,
    )
}

#[allow(clippy::too_many_arguments)]
fn evaluate_task_gate(
    index: usize,
    node: &PlannedTaskNode,
    prop_in: &PropagatedState,
    prior_failure: bool,
    meta: &mut TaskContextMeta,
    hook_in: &HookEvalInput<'_>,
) -> Option<NodeRunOutcome> {
    let forced_by_hook = match evaluate_bool_hook(
        node.definition.js_force_hook.as_deref(),
        node.definition.force.as_deref(),
        false,
        false,
        meta,
        hook_in,
    ) {
        Ok(b) => b,
        Err(d) => return Some(task_failure_outcome(index, node, prop_in, d)),
    };
    meta.force = hook_in.opts.force || forced_by_hook;

    let should_run = if meta.force {
        true
    } else {
        match evaluate_bool_hook(
            node.definition.js_if_hook.as_deref(),
            node.definition.if_condition.as_deref(),
            true,
            true,
            meta,
            hook_in,
        ) {
            Ok(b) => b,
            Err(d) => return Some(task_failure_outcome(index, node, prop_in, d)),
        }
    };
    if !should_run {
        let msg = if prior_failure {
            "skipped after prior failure"
        } else {
            "skipped by condition"
        };
        return Some(task_short_circuit_outcome(
            index,
            node,
            prop_in,
            TaskOutcome::Skipped,
            Some(0),
            Some(msg.to_owned()),
            prior_failure,
        ));
    }
    if hook_in.opts.dry_run {
        return Some(task_short_circuit_outcome(
            index,
            node,
            prop_in,
            TaskOutcome::Planned,
            None,
            None,
            false,
        ));
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn run_task_hooks_and_action(
    index: usize,
    project: &Project,
    context: &str,
    node: &PlannedTaskNode,
    prop_in: &PropagatedState,
    prior_failure: bool,
    outcomes: &BTreeMap<String, TaskOutcome>,
    all_outputs: &BTreeMap<String, BTreeMap<String, String>>,
    cwd: &Path,
    env_values: &IndexMap<String, String>,
    task_inputs: &BTreeMap<String, String>,
    meta: &mut TaskContextMeta,
    group_cancel: &TaskCancellation,
    opts: &ExecutionOptions<'_>,
) -> NodeRunOutcome {
    let hook_in = HookEvalInput {
        project,
        context,
        env: env_values,
        inputs: task_inputs,
        matrix: &node.matrix,
        outcomes,
        all_outputs,
        prior_failure,
        opts,
    };
    if let Some(early) = evaluate_task_gate(index, node, prop_in, prior_failure, meta, &hook_in) {
        return early;
    }

    if let Err(d) = validate_required_task_inputs(&node.key, &node.definition, task_inputs) {
        return task_failure_outcome(index, node, prop_in, d);
    }
    let Some(action) = node.definition.action.as_ref() else {
        return task_failure_outcome(
            index,
            node,
            prop_in,
            Diagnostic::new(
                DiagnosticCategory::Validation,
                "VH303",
                format!("task {:?} has no executable action", node.key),
            ),
        );
    };

    let effective_timeout = match evaluate_timeout_hook(
        node.definition.js_timeout_hook.as_deref(),
        node.definition.timeout,
        meta,
        &hook_in,
    ) {
        Ok(t) => t,
        Err(d) => return task_failure_outcome(index, node, prop_in, d),
    };
    meta.timeout = effective_timeout;

    let combined_cancel = CombinedCancel::new(opts.cancellation, group_cancel);
    let action_outcome = match run_action(&ActionRequest {
        project,
        handler_key: node.handler_key(),
        display_name: &node.key,
        uses: action.uses.as_deref(),
        run_source: action.run.as_deref(),
        extra_args: &action.args,
        js_handler: action.js_handler,
        is_task: true,
        timeout_secs: effective_timeout,
        cwd,
        env: env_values,
        task_inputs,
        matrix: &node.matrix,
        all_outputs,
        task_meta: meta.clone(),
        cancel: &combined_cancel,
        opts,
    }) {
        Ok(o) => o,
        Err(d) => return task_failure_outcome(index, node, prop_in, d),
    };

    if let Err(d) = persist_command_state(
        opts.state_bridge.as_deref(),
        &meta.state_scope,
        &action_outcome.effects.state,
    ) {
        return task_failure_outcome(index, node, prop_in, d);
    }

    let outcome = action_outcome.outcome();
    let allow_fail = node.definition.allow_failure;
    let mut prop_out = prop_in.clone();
    prop_out.apply_effects(&action_outcome.effects);

    NodeRunOutcome {
        index,
        result: TaskRunResult {
            name: node.key.clone(),
            outcome,
            exit_code: Some(action_outcome.code),
            message: action_outcome.message,
            outputs: action_outcome.effects.outputs,
            matrix: node.matrix.clone(),
            allow_failure: allow_fail,
        },
        propagated: prop_out,
        hard_failed: is_hard_failure(outcome) && !allow_fail,
        error: None,
    }
}

struct JobInstanceOutcome {
    index: usize,
    steps: Vec<StepRunResult>,
    outcomes: BTreeMap<String, TaskOutcome>,
    outputs: BTreeMap<String, BTreeMap<String, String>>,
    propagated: PropagatedState,
    hard_failed: bool,
    error: Option<Diagnostic>,
}

/// Executes a planned job DAG, running independent jobs and `strategy.matrix`
/// cells in parallel while keeping steps within each job instance strictly sequential.
///
/// # Errors
///
/// Returns diagnostics on policy, planning, environment, or runtime failures.
pub fn execute_job_plan(
    project: &Project,
    plan: &PlannedJob,
    opts: &ExecutionOptions<'_>,
) -> Result<JobRunReport, Diagnostic> {
    let instances = effective_job_instances(project, plan);
    let total = instances.len();
    let mut sched = DagSchedulerState::new(total, opts);
    let mut steps_by_idx: Vec<Vec<StepRunResult>> = vec![Vec::new(); total];
    let (tx, rx) = mpsc::channel::<JobInstanceOutcome>();

    std::thread::scope(|scope| {
        while sched.completed.len() < total {
            for (idx, inst) in instances.iter().enumerate() {
                if !sched.can_launch(idx, &inst.deps, &inst.job_key, inst.max_parallel) {
                    continue;
                }
                let snap = sched.begin_launch(idx, &inst.deps, &inst.job_key);
                let tx = tx.clone();
                scope.spawn(move || {
                    let res = execute_job_instance(
                        idx,
                        project,
                        &plan.context,
                        inst,
                        &snap.prop_in,
                        snap.prior_failure,
                        &snap.outcomes,
                        &snap.all_outputs,
                        &snap.group_cancel,
                        opts,
                    );
                    let _ = tx.send(res);
                });
            }
            if sched.active_total == 0 {
                break;
            }
            if let Ok(done) = rx.recv() {
                let inst = &instances[done.index];
                sched.finish_one(
                    done.index,
                    inst.instance_id.clone(),
                    &inst.job_key,
                    inst.fail_fast,
                    done.hard_failed,
                    done.propagated,
                    done.outcomes,
                    done.outputs,
                    done.error,
                );
                steps_by_idx[done.index] = done.steps;
            }
        }
    });

    if let Some(err) = sched.first_error {
        return Err(err);
    }
    Ok(JobRunReport {
        target: plan.target.clone(),
        context: plan.context.clone(),
        steps: steps_by_idx.into_iter().flatten().collect(),
    })
}

fn effective_job_instances(project: &Project, plan: &PlannedJob) -> Vec<PlannedJobInstance> {
    if !plan.instances.is_empty() {
        return plan.instances.clone();
    }
    plan.jobs
        .iter()
        .map(|job_key| {
            let deps = project.jobs.get(job_key).map_or_default(|j| {
                j.needs
                    .iter()
                    .filter(|d| plan.jobs.contains(d))
                    .cloned()
                    .collect()
            });
            PlannedJobInstance {
                instance_id: job_key.clone(),
                job_key: job_key.clone(),
                deps,
                matrix: BTreeMap::new(),
                fail_fast: true,
                max_parallel: None,
                steps: plan
                    .steps
                    .iter()
                    .filter(|s| &s.job_key == job_key)
                    .cloned()
                    .collect(),
            }
        })
        .collect()
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn execute_job_instance(
    index: usize,
    project: &Project,
    context: &str,
    inst: &PlannedJobInstance,
    prop_in: &PropagatedState,
    ancestor_failed: bool,
    base_outcomes: &BTreeMap<String, TaskOutcome>,
    base_outputs: &BTreeMap<String, BTreeMap<String, String>>,
    group_cancel: &TaskCancellation,
    opts: &ExecutionOptions<'_>,
) -> JobInstanceOutcome {
    let job = &project.jobs[&inst.job_key];
    let mut step_results = Vec::new();
    let mut local_outcomes = base_outcomes.clone();
    let mut local_outputs = base_outputs.clone();
    let mut prop = prop_in.clone();
    let mut had_failure = ancestor_failed;
    let mut first_error: Option<Diagnostic> = None;

    let mut job_env = match build_isolated_env(
        project,
        context,
        &job.dotenv,
        &job.env,
        &prop,
        &inst.matrix,
        opts,
    ) {
        Ok(v) => v,
        Err(diag) => {
            record_step_error(
                &inst.job_key,
                Some(&inst.instance_id),
                &inst.job_key,
                false,
                &inst.matrix,
                diag,
                &mut local_outcomes,
                &mut step_results,
                &mut had_failure,
                &mut first_error,
            );
            return JobInstanceOutcome {
                index,
                steps: step_results,
                outcomes: local_outcomes,
                outputs: local_outputs,
                propagated: prop,
                hard_failed: true,
                error: first_error,
            };
        }
    };
    let job_inputs = resolve_parameter_input_values(&job.parameters, None, opts.inputs);
    inject_input_env_vars(&mut job_env, &job_inputs);

    let job_cwd = opts.cwd_override.map_or_else(
        || {
            let rel = job
                .cwd
                .as_deref()
                .map(|c| interpolate_matrix(c, &inst.matrix));
            resolve_cwd(opts.project_root, rel.as_deref())
        },
        Path::to_path_buf,
    );
    let mut job_meta = TaskContextMeta {
        id: job.id.clone().unwrap_or_else(|| inst.instance_id.clone()),
        name: job.name.clone().unwrap_or_else(|| inst.job_key.clone()),
        kind: "job".to_owned(),
        description: job.description.clone(),
        help: job.help.clone(),
        needs: job.needs.clone(),
        uses: String::new(),
        context: context.to_owned(),
        cwd: job_cwd,
        project_root: opts.project_root.to_path_buf(),
        args: opts.passthrough_args.to_vec(),
        force: opts.force,
        timeout: job.timeout,
        allow_failure: false,
        stateful: false,
        state_scope: format!("{context}/{}", inst.instance_id),
        matrix: inst.matrix.clone(),
        outcomes: outcomes_as_strings(&local_outcomes),
        has_failure: ancestor_failed,
    };
    let job_hook_in = HookEvalInput {
        project,
        context,
        env: &job_env,
        inputs: &job_inputs,
        matrix: &inst.matrix,
        outcomes: &local_outcomes,
        all_outputs: &local_outputs,
        prior_failure: ancestor_failed,
        opts,
    };
    let job_forced = opts.force
        || evaluate_bool_hook(
            job.js_force_hook.as_deref(),
            job.force.as_deref(),
            false,
            false,
            &job_meta,
            &job_hook_in,
        )
        .unwrap_or_else(|d| {
            first_error.get_or_insert(d);
            false
        });
    job_meta.force = job_forced;

    let job_should_run = if first_error.is_some() {
        false
    } else if job_forced {
        true
    } else {
        match evaluate_bool_hook(
            job.js_if_hook.as_deref(),
            job.if_condition.as_deref(),
            true,
            true,
            &job_meta,
            &job_hook_in,
        ) {
            Ok(b) => b,
            Err(d) => {
                first_error = Some(d);
                false
            }
        }
    };

    if !job_should_run {
        let outcome = if first_error.is_some() {
            TaskOutcome::Failed
        } else {
            TaskOutcome::Skipped
        };
        let msg = if first_error.is_some() {
            first_error.as_ref().map(|d| d.message.clone())
        } else {
            Some("skipped by job condition".to_owned())
        };
        for step in &inst.steps {
            step_results.push(StepRunResult {
                job_key: inst.job_key.clone(),
                instance_id: (inst.instance_id != inst.job_key).then(|| inst.instance_id.clone()),
                step_id: step.step_id.clone(),
                outcome,
                exit_code: Some(i32::from(first_error.is_some())),
                message: msg.clone(),
                matrix: inst.matrix.clone(),
                allow_failure: false,
            });
        }
        return JobInstanceOutcome {
            index,
            steps: step_results,
            outcomes: local_outcomes,
            outputs: local_outputs,
            propagated: prop,
            hard_failed: first_error.is_some() || ancestor_failed,
            error: first_error,
        };
    }

    if let Err(diag) =
        validate_required_and_typed_inputs(&inst.job_key, &job.parameters, &job_inputs)
    {
        record_step_error(
            &inst.job_key,
            Some(&inst.instance_id),
            &inst.job_key,
            false,
            &inst.matrix,
            diag,
            &mut local_outcomes,
            &mut step_results,
            &mut had_failure,
            &mut first_error,
        );
        return JobInstanceOutcome {
            index,
            steps: step_results,
            outcomes: local_outcomes,
            outputs: local_outputs,
            propagated: prop,
            hard_failed: true,
            error: first_error,
        };
    }

    let instance_cancel = CombinedCancel::new(opts.cancellation, group_cancel);
    let mut step_failure = false;

    for step in &inst.steps {
        if instance_cancel.is_cancelled() {
            step_results.push(StepRunResult {
                job_key: inst.job_key.clone(),
                instance_id: (inst.instance_id != inst.job_key).then(|| inst.instance_id.clone()),
                step_id: step.step_id.clone(),
                outcome: TaskOutcome::Cancelled,
                exit_code: Some(130),
                message: Some("cancelled".to_owned()),
                matrix: inst.matrix.clone(),
                allow_failure: false,
            });
            had_failure = true;
            break;
        }
        let outcome = execute_job_step(
            project,
            context,
            job,
            inst,
            step,
            &mut prop,
            &mut local_outcomes,
            &mut local_outputs,
            &mut step_results,
            &mut step_failure,
            &mut first_error,
            &instance_cancel,
            job_forced,
            opts,
        );
        if is_hard_failure(outcome) && !step.step.allow_failure {
            had_failure = true;
        }
    }

    local_outcomes.insert(
        inst.instance_id.clone(),
        if had_failure {
            TaskOutcome::Failed
        } else {
            TaskOutcome::Succeeded
        },
    );
    JobInstanceOutcome {
        index,
        steps: step_results,
        outcomes: local_outcomes,
        outputs: local_outputs,
        propagated: prop,
        hard_failed: had_failure,
        error: first_error,
    }
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn execute_job_step(
    project: &Project,
    context: &str,
    job: &vaelhearth_core::JobDefinition,
    inst: &PlannedJobInstance,
    step: &PlannedJobStep,
    prop: &mut PropagatedState,
    outcomes: &mut BTreeMap<String, TaskOutcome>,
    all_outputs: &mut BTreeMap<String, BTreeMap<String, String>>,
    step_results: &mut Vec<StepRunResult>,
    step_failure: &mut bool,
    first_error: &mut Option<Diagnostic>,
    cancel: &CombinedCancel<'_>,
    job_forced: bool,
    opts: &ExecutionOptions<'_>,
) -> TaskOutcome {
    let instance_tag = (inst.instance_id != inst.job_key).then(|| inst.instance_id.clone());
    let merged_local = merge_env(&job.env, &step.step.env);
    let mut step_env = match build_isolated_env(
        project,
        context,
        &job.dotenv,
        &merged_local,
        prop,
        &inst.matrix,
        opts,
    ) {
        Ok(v) => v,
        Err(diag) => {
            record_step_error(
                &inst.job_key,
                instance_tag.as_deref(),
                &step.step_id,
                step.step.allow_failure,
                &inst.matrix,
                diag,
                outcomes,
                step_results,
                step_failure,
                first_error,
            );
            return TaskOutcome::Failed;
        }
    };
    let step_inputs = resolve_parameter_input_values(&job.parameters, None, opts.inputs);
    inject_input_env_vars(&mut step_env, &step_inputs);

    let cwd_rel = step
        .step
        .cwd
        .as_deref()
        .or(job.cwd.as_deref())
        .map(|c| interpolate_matrix(c, &inst.matrix));
    let effective_cwd = opts.cwd_override.map(Path::to_path_buf).or_else(|| {
        cwd_rel
            .as_deref()
            .map(|rel| resolve_cwd(opts.project_root, Some(rel)))
    });
    let cwd = effective_cwd
        .clone()
        .unwrap_or_else(|| opts.project_root.to_path_buf());

    let step_scope = format!("{context}/{}/{}", inst.instance_id, step.step_id);
    let mut step_meta = TaskContextMeta {
        id: step.step_id.clone(),
        name: step
            .step
            .name
            .clone()
            .unwrap_or_else(|| step.step_id.clone()),
        kind: "step".to_owned(),
        description: None,
        help: None,
        needs: Vec::new(),
        uses: step.step.uses.clone().unwrap_or_else(|| "exec".to_owned()),
        context: context.to_owned(),
        cwd: cwd.clone(),
        project_root: opts.project_root.to_path_buf(),
        args: opts
            .passthrough_args
            .iter()
            .map(|a| interpolate_matrix(a, &inst.matrix))
            .collect(),
        force: job_forced,
        timeout: step.step.timeout.or(job.timeout),
        allow_failure: step.step.allow_failure,
        stateful: step.step.stateful,
        state_scope: step_scope.clone(),
        matrix: inst.matrix.clone(),
        outcomes: outcomes_as_strings(outcomes),
        has_failure: *step_failure,
    };

    let hook_in = HookEvalInput {
        project,
        context,
        env: &step_env,
        inputs: &step_inputs,
        matrix: &inst.matrix,
        outcomes,
        all_outputs,
        prior_failure: *step_failure,
        opts,
    };
    let forced_by_hook = match evaluate_bool_hook(
        step.step.js_force_hook.as_deref(),
        step.step.force.as_deref(),
        false,
        false,
        &step_meta,
        &hook_in,
    ) {
        Ok(b) => b,
        Err(d) => {
            record_step_error(
                &inst.job_key,
                instance_tag.as_deref(),
                &step.step_id,
                step.step.allow_failure,
                &inst.matrix,
                d,
                outcomes,
                step_results,
                step_failure,
                first_error,
            );
            return TaskOutcome::Failed;
        }
    };
    let step_forced = job_forced || forced_by_hook;
    step_meta.force = step_forced;

    let should_run = if step_forced {
        true
    } else {
        match evaluate_bool_hook(
            step.step.js_if_hook.as_deref(),
            step.step.if_condition.as_deref(),
            true,
            true,
            &step_meta,
            &hook_in,
        ) {
            Ok(b) => b,
            Err(d) => {
                record_step_error(
                    &inst.job_key,
                    instance_tag.as_deref(),
                    &step.step_id,
                    step.step.allow_failure,
                    &inst.matrix,
                    d,
                    outcomes,
                    step_results,
                    step_failure,
                    first_error,
                );
                return TaskOutcome::Failed;
            }
        }
    };

    if !should_run {
        let msg = if *step_failure {
            "skipped after prior failure"
        } else {
            "skipped by condition"
        };
        step_results.push(StepRunResult {
            job_key: inst.job_key.clone(),
            instance_id: instance_tag,
            step_id: step.step_id.clone(),
            outcome: TaskOutcome::Skipped,
            exit_code: Some(0),
            message: Some(msg.to_owned()),
            matrix: inst.matrix.clone(),
            allow_failure: false,
        });
        outcomes.insert(step.step_id.clone(), TaskOutcome::Skipped);
        return TaskOutcome::Skipped;
    }

    if let Some(task_name) = &step.step.task {
        let Ok(task_plan) = vaelhearth_core::plan_task(project, task_name, context) else {
            return TaskOutcome::Failed;
        };
        let task_cancel = TaskCancellation::from_shared(Arc::clone(&cancel.group.0));
        let sub_overrides: BTreeMap<String, String> = opts
            .cli_overrides
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let sub_opts = ExecutionOptions {
            project_root: opts.project_root,
            entry_path: opts.entry_path,
            context,
            dry_run: opts.dry_run,
            force: step_forced,
            max_parallel: opts.max_parallel,
            cwd_override: effective_cwd.as_deref(),
            cancellation: &task_cancel,
            policy: opts.policy,
            redactor: opts.redactor,
            cli_dotenvs: opts.cli_dotenvs,
            cli_overrides: &sub_overrides,
            inputs: &step_inputs,
            passthrough_args: opts.passthrough_args,
            tool_bin_dirs: opts.tool_bin_dirs,
            tool_bridge: opts.tool_bridge.clone(),
            ospm_bridge: opts.ospm_bridge.clone(),
            state_bridge: opts.state_bridge.clone(),
            state_scope_prefix: Some(format!("{context}/{}", inst.instance_id)),
            vault_bridge: opts.vault_bridge.clone(),
            inventory_bridge: opts.inventory_bridge.clone(),
            secret_resolver: opts.secret_resolver,
            js_module_policy: opts.js_module_policy.clone(),
            stdout: opts.stdout.clone(),
            stderr: opts.stderr.clone(),
        };
        let task_report = match execute_task_plan(project, &task_plan, &sub_opts) {
            Ok(report) => report,
            Err(diag) => {
                record_step_error(
                    &inst.job_key,
                    instance_tag.as_deref(),
                    &step.step_id,
                    step.step.allow_failure,
                    &inst.matrix,
                    diag,
                    outcomes,
                    step_results,
                    step_failure,
                    first_error,
                );
                return TaskOutcome::Failed;
            }
        };
        let ok = task_report.succeeded();
        let last_code = task_report.tasks.last().and_then(|t| t.exit_code);
        for (k, v) in task_report.exported_env {
            prop.env.insert(k, v);
        }
        for p in task_report.added_paths {
            if !prop.paths.contains(&p) {
                prop.paths.push(p);
            }
        }
        for tr in task_report.tasks {
            if !tr.outputs.is_empty() {
                all_outputs.insert(tr.name.clone(), tr.outputs);
            }
            outcomes.insert(tr.name, tr.outcome);
        }
        let step_outcome = if opts.dry_run {
            TaskOutcome::Planned
        } else if ok {
            TaskOutcome::Succeeded
        } else {
            TaskOutcome::Failed
        };
        outcomes.insert(step.step_id.clone(), step_outcome);
        step_results.push(StepRunResult {
            job_key: inst.job_key.clone(),
            instance_id: instance_tag,
            step_id: step.step_id.clone(),
            outcome: step_outcome,
            exit_code: last_code,
            message: None,
            matrix: inst.matrix.clone(),
            allow_failure: step.step.allow_failure,
        });
        if !ok && !step.step.allow_failure {
            *step_failure = true;
        }
        return step_outcome;
    }

    if opts.dry_run {
        step_results.push(StepRunResult {
            job_key: inst.job_key.clone(),
            instance_id: instance_tag,
            step_id: step.step_id.clone(),
            outcome: TaskOutcome::Planned,
            exit_code: None,
            message: None,
            matrix: inst.matrix.clone(),
            allow_failure: false,
        });
        return TaskOutcome::Planned;
    }

    let effective_timeout = match evaluate_timeout_hook(
        step.step.js_timeout_hook.as_deref(),
        step.step.timeout.or(job.timeout),
        &step_meta,
        &hook_in,
    ) {
        Ok(t) => t,
        Err(d) => {
            record_step_error(
                &inst.job_key,
                instance_tag.as_deref(),
                &step.step_id,
                step.step.allow_failure,
                &inst.matrix,
                d,
                outcomes,
                step_results,
                step_failure,
                first_error,
            );
            return TaskOutcome::Failed;
        }
    };
    step_meta.timeout = effective_timeout;

    let action_res = run_action(&ActionRequest {
        project,
        handler_key: &step.step_id,
        display_name: &step.step_id,
        uses: step.step.uses.as_deref(),
        run_source: step.step.run.as_deref(),
        extra_args: &[],
        js_handler: step.step.js_handler,
        is_task: false,
        timeout_secs: effective_timeout,
        cwd: &cwd,
        env: &step_env,
        task_inputs: &step_inputs,
        matrix: &inst.matrix,
        all_outputs,
        task_meta: step_meta,
        cancel,
        opts,
    });
    let action_outcome = match action_res {
        Ok(o) => o,
        Err(diag) => {
            record_step_error(
                &inst.job_key,
                instance_tag.as_deref(),
                &step.step_id,
                step.step.allow_failure,
                &inst.matrix,
                diag,
                outcomes,
                step_results,
                step_failure,
                first_error,
            );
            return TaskOutcome::Failed;
        }
    };

    if let Err(diag) = persist_command_state(
        opts.state_bridge.as_deref(),
        &step_scope,
        &action_outcome.effects.state,
    ) {
        record_step_error(
            &inst.job_key,
            instance_tag.as_deref(),
            &step.step_id,
            step.step.allow_failure,
            &inst.matrix,
            diag,
            outcomes,
            step_results,
            step_failure,
            first_error,
        );
        return TaskOutcome::Failed;
    }

    let outcome = action_outcome.outcome();
    prop.apply_effects(&action_outcome.effects);
    if !action_outcome.effects.outputs.is_empty() {
        all_outputs.insert(step.step_id.clone(), action_outcome.effects.outputs);
    }
    outcomes.insert(step.step_id.clone(), outcome);
    step_results.push(StepRunResult {
        job_key: inst.job_key.clone(),
        instance_id: instance_tag,
        step_id: step.step_id.clone(),
        outcome,
        exit_code: Some(action_outcome.code),
        message: action_outcome.message,
        matrix: inst.matrix.clone(),
        allow_failure: step.step.allow_failure,
    });
    if is_hard_failure(outcome) && !step.step.allow_failure {
        *step_failure = true;
    }
    outcome
}

#[allow(clippy::too_many_arguments)]
fn record_step_error(
    job_key: &str,
    instance_id: Option<&str>,
    step_id: &str,
    allow_failure: bool,
    matrix: &BTreeMap<String, String>,
    diag: Diagnostic,
    outcomes: &mut BTreeMap<String, TaskOutcome>,
    step_results: &mut Vec<StepRunResult>,
    had_failure: &mut bool,
    first_error: &mut Option<Diagnostic>,
) {
    outcomes.insert(step_id.to_owned(), TaskOutcome::Failed);
    step_results.push(StepRunResult {
        job_key: job_key.to_owned(),
        instance_id: instance_id.map(str::to_owned),
        step_id: step_id.to_owned(),
        outcome: TaskOutcome::Failed,
        exit_code: Some(1),
        message: Some(diag.message.clone()),
        matrix: matrix.clone(),
        allow_failure,
    });
    if !allow_failure {
        *had_failure = true;
        if first_error.is_none() {
            *first_error = Some(diag);
        }
    }
}

/// Runs an ad-hoc command (`vh exec -- <cmd> [args...]`) inside the resolved project environment.
///
/// # Errors
///
/// Returns diagnostics if the command argv is empty or cannot spawn.
pub fn execute_ad_hoc(
    argv: &[String],
    cwd: &Path,
    env: &IndexMap<String, String>,
) -> Result<i32, Diagnostic> {
    let Some(program) = argv.first() else {
        return Err(Diagnostic::new(
            DiagnosticCategory::Usage,
            "VH202",
            "exec requires a command after `--`",
        ));
    };
    let mut cmd = neotales_exec::Command::new(program)
        .args(&argv[1..])
        .current_dir(cwd)
        .env_clear();
    for (k, v) in env {
        cmd = cmd.env(k, v);
    }
    let status = cmd.status().map_err(|err| {
        Diagnostic::new(
            DiagnosticCategory::Runtime,
            "VH610",
            format!("failed to execute {program:?}: {err}"),
        )
    })?;
    Ok(status.code().unwrap_or(1))
}

struct CombinedCancel<'a> {
    global: &'a TaskCancellation,
    group: &'a TaskCancellation,
}

impl<'a> CombinedCancel<'a> {
    fn new(global: &'a TaskCancellation, group: &'a TaskCancellation) -> Self {
        Self { global, group }
    }

    fn is_cancelled(&self) -> bool {
        self.global.is_cancelled() || self.group.is_cancelled()
    }
}

struct ActionRequest<'a> {
    project: &'a Project,
    handler_key: &'a str,
    display_name: &'a str,
    uses: Option<&'a str>,
    run_source: Option<&'a str>,
    extra_args: &'a [String],
    js_handler: bool,
    is_task: bool,
    timeout_secs: Option<u64>,
    cwd: &'a Path,
    env: &'a IndexMap<String, String>,
    task_inputs: &'a BTreeMap<String, String>,
    matrix: &'a BTreeMap<String, String>,
    all_outputs: &'a BTreeMap<String, BTreeMap<String, String>>,
    task_meta: TaskContextMeta,
    cancel: &'a CombinedCancel<'a>,
    opts: &'a ExecutionOptions<'a>,
}

struct ActionOutcome {
    code: i32,
    timed_out: bool,
    cancelled: bool,
    effects: CommandEffects,
    message: Option<String>,
}

impl ActionOutcome {
    fn outcome(&self) -> TaskOutcome {
        if self.timed_out {
            TaskOutcome::TimedOut
        } else if self.cancelled {
            TaskOutcome::Cancelled
        } else if self.code == 0 {
            TaskOutcome::Succeeded
        } else {
            TaskOutcome::Failed
        }
    }
}

#[derive(Clone, Copy)]
enum WaitStatus {
    Exited(i32),
    TimedOut,
    Cancelled,
}

fn spawn_line_reader<R: Read + Send + 'static>(
    reader: R,
    is_stderr: bool,
    effects: Arc<Mutex<CommandEffects>>,
    redactor: SecretRedactor,
    sink: Option<vaelhearth_js::host::StreamSink>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut buf = BufReader::new(reader);
        let mut line = String::new();
        loop {
            line.clear();
            match buf.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => process_output_line(&line, is_stderr, &effects, &redactor, sink.as_ref()),
            }
        }
    })
}

/// Rebuilds a [`std::process::Command`] from a [`neotales_exec::Command`] (Windows only).
///
/// `neotales-exec` alpha.3 exposes no conversion to a std command, and process-wrap
/// job wrapping only accepts std commands, so the fields vh sets are copied through
/// the public getters. The sole caller (`run_process_action`, via `spawn_supervised`)
/// clears the wrapper environment first, so the rebuilt command starts from a cleared
/// environment and then applies the wrapper's explicit entries. Current producers (raw
/// argv tokens and the `neotales-run-script` builders) set only program, arguments,
/// environment, and working directory -- temp-script paths are already argv entries.
/// Not carried over: Windows raw-arg metadata (no current producer calls `raw_arg`),
/// custom stdio, managed timeout/isolation overrides, and logger hooks. The hook gap
/// needs an upstream conversion API in neotales-exec; see `spawn_supervised`.
#[cfg(windows)]
fn std_command_from(cmd: &neotales_exec::Command) -> std::process::Command {
    let mut std_cmd = std::process::Command::new(cmd.get_program());
    std_cmd.args(cmd.get_args()).env_clear();
    for (key, value) in cmd.get_envs() {
        match value {
            Some(value) => {
                std_cmd.env(key, value);
            }
            None => {
                std_cmd.env_remove(key);
            }
        }
    }
    if let Some(dir) = cmd.get_current_dir() {
        std_cmd.current_dir(dir);
    }
    std_cmd
}

/// How long tree termination may take to confirm every process is gone before
/// `spawn_and_wait` reports a diagnostic instead of waiting further.
const TERMINATE_GRACE: Duration = Duration::from_secs(2);

/// How long a supervised (Windows) reader thread may take to finish after the
/// process tree is gone before `spawn_and_wait` reports a diagnostic instead of
/// joining it unboundedly. Job emptiness does not by itself guarantee reader
/// completion: a reader can stall in an output callback, or a pipe write end can
/// be inherited by a process outside the job.
#[cfg(windows)]
const READER_GRACE: Duration = Duration::from_secs(2);

/// A spawned task child.
///
/// Windows: the child runs in a `process-wrap` job object. The wrapper creates the
/// process suspended, assigns it to the job, and only then resumes it, so descendants
/// spawned the moment the child starts are already in the job (no spawn race), and
/// terminating the job terminates the whole tree.
///
/// Every other platform: a plain child from `neotales_exec::Command::spawn`,
/// preserving logger hooks, the inherited process group, and interactive terminal
/// behaviour exactly as before. Unix tree supervision is deliberately not armed: a
/// fresh process group would need foreground-terminal handling to avoid SIGTTIN
/// regressions for interactive commands, and descendants that `setsid` escape a
/// process group anyway, so a group is not an inescapable tree there.
enum SupervisedChild {
    /// Plain child (every platform except Windows).
    #[cfg(not(windows))]
    Plain(std::process::Child),
    /// Child in a Windows job object; terminating it terminates the whole job.
    #[cfg(windows)]
    Job(Box<dyn ChildWrapper>),
}

/// Spawns `cmd` in a Windows job object so the whole descendant tree can be terminated.
///
/// Known gap: rebuilding a std command bypasses `neotales_exec::Command::spawn`, so
/// registered global logger hooks do not fire for Windows tasks. vh itself registers
/// none, but embedders using the neotales-exec audit hook lose visibility on Windows
/// until neotales-exec exposes a faithful conversion/spawn extension (exact proposal
/// sent for rs-exec coordination). This is a deliberate, documented replacement on
/// Windows only; all other platforms keep using `Command::spawn` unchanged. When
/// the upstream conversion lands, adoption must set `ignore_defaults(true)` on the
/// command before converting, so inherited global managed policies stay inert
/// exactly as alpha.3 `spawn` behaved (hearth enforces only its own timeout).
#[cfg(windows)]
#[allow(clippy::needless_pass_by_value)] // ownership matches the plain spawn; conversion only reads getters
fn spawn_supervised(cmd: neotales_exec::Command) -> std::io::Result<SupervisedChild> {
    let mut std_cmd = std_command_from(&cmd);
    std_cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut wrapped = process_wrap::std::CommandWrap::from(std_cmd);
    wrapped.wrap(process_wrap::std::JobObject);
    wrapped.spawn().map(SupervisedChild::Job)
}

/// Spawns `cmd` plainly through `neotales_exec::Command::spawn` (hooks fire, child
/// inherits vh's process group and terminal foreground status).
#[cfg(not(windows))]
fn spawn_supervised(cmd: neotales_exec::Command) -> std::io::Result<SupervisedChild> {
    cmd.stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map(SupervisedChild::Plain)
        .map_err(|err| std::io::Error::other(err.to_string()))
}

impl SupervisedChild {
    /// Takes the child's captured stdout pipe, if any.
    fn take_stdout(&mut self) -> Option<std::process::ChildStdout> {
        match self {
            #[cfg(not(windows))]
            Self::Plain(child) => child.stdout.take(),
            #[cfg(windows)]
            Self::Job(child) => child.stdout().take(),
        }
    }

    /// Takes the child's captured stderr pipe, if any.
    fn take_stderr(&mut self) -> Option<std::process::ChildStderr> {
        match self {
            #[cfg(not(windows))]
            Self::Plain(child) => child.stderr.take(),
            #[cfg(windows)]
            Self::Job(child) => child.stderr().take(),
        }
    }

    /// Polls the leader process only. On Windows this deliberately bypasses the job
    /// wrapper's `try_wait`, which would otherwise wait for the whole job to empty
    /// before reporting the leader's exit; the caller tracks leader exit and stream
    /// EOF separately. The leader's exit status is retained by the caller once seen.
    fn try_wait_leader(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        match self {
            #[cfg(not(windows))]
            Self::Plain(child) => child.try_wait(),
            #[cfg(windows)]
            Self::Job(child) => child.inner_mut().try_wait(),
        }
    }

    /// Polls for the whole tree to be gone: on Windows the job wrapper reports the
    /// leader status only once the job is empty; elsewhere this is the leader alone.
    fn try_wait_tree(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        match self {
            #[cfg(not(windows))]
            Self::Plain(child) => child.try_wait(),
            #[cfg(windows)]
            Self::Job(child) => child.try_wait(),
        }
    }

    /// Terminates the whole tree where supervised (job object). If the job-wide
    /// termination fails, the leader alone is killed as a fallback but the original
    /// job error is preserved and returned, so `finish_termination` can report it
    /// instead of masking it behind a successful leader-only kill. On the plain
    /// path this is the leader only: descendants share vh's process group and
    /// cannot be signalled without endangering vh and sibling tasks.
    fn kill_tree(&mut self) -> std::io::Result<()> {
        match self {
            #[cfg(not(windows))]
            Self::Plain(child) => child.kill(),
            #[cfg(windows)]
            Self::Job(child) => match child.start_kill() {
                Ok(()) => Ok(()),
                Err(job_err) => {
                    let _ = child.inner_mut().start_kill();
                    Err(job_err)
                }
            },
        }
    }

    /// Reaps within `grace`, returning a `TimedOut` I/O error if the tree is not
    /// confirmed gone by then instead of waiting unboundedly.
    fn wait_reap_bounded(&mut self, grace: Duration) -> std::io::Result<std::process::ExitStatus> {
        reap_bounded(|| self.try_wait_tree(), grace)
    }
}

/// Polls `poll` until it reports completion or `grace` elapses.
fn reap_bounded(
    mut poll: impl FnMut() -> std::io::Result<Option<std::process::ExitStatus>>,
    grace: Duration,
) -> std::io::Result<std::process::ExitStatus> {
    let started = Instant::now();
    loop {
        if let Some(status) = poll()? {
            return Ok(status);
        }
        let elapsed = started.elapsed();
        if elapsed >= grace {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "process tree did not exit within the grace period",
            ));
        }
        std::thread::sleep(Duration::from_millis(10).min(grace.saturating_sub(elapsed)));
    }
}

/// Decides the outcome of a tree termination attempt from the signal and reap results.
///
/// A reap that confirms the supervised tree is gone (the leader alone on the plain
/// path) counts as success even if the signal raced with natural exit and errored;
/// the original signal error is still reported when the reap fails. Anything else
/// is a VH610 diagnostic carrying the underlying errors, so failed cleanup is
/// discoverable instead of being silently discarded and followed by unbounded waits.
fn finish_termination(
    kill: std::io::Result<()>,
    reap: std::io::Result<std::process::ExitStatus>,
    label: &str,
    grace: Duration,
) -> Result<(), Diagnostic> {
    match reap {
        Ok(_) => Ok(()),
        Err(reap_err) => Err(Diagnostic::new(
            DiagnosticCategory::Runtime,
            "VH610",
            match kill {
                Ok(()) => format!(
                    "process tree for {label} did not exit within {grace:?} after termination: {reap_err}"
                ),
                Err(kill_err) => format!(
                    "failed to terminate process tree for {label}: {kill_err}; \
                     tree did not exit within {grace:?}: {reap_err}"
                ),
            },
        )),
    }
}

/// Terminates the child's tree and reaps it within [`TERMINATE_GRACE`]. On failure
/// the caller returns the diagnostic immediately rather than joining the reader
/// threads unboundedly (their handles are dropped, detaching the threads).
fn terminate_tree(child: &mut SupervisedChild, label: &str) -> Result<(), Diagnostic> {
    let kill = child.kill_tree();
    let reap = child.wait_reap_bounded(TERMINATE_GRACE);
    finish_termination(kill, reap, label, TERMINATE_GRACE)
}

/// Awaits one reader thread, optionally within `grace`.
///
/// With `Some(grace)` (the supervised Windows path), a reader that has not finished
/// within the grace period yields a VH610 diagnostic instead of an unbounded join;
/// dropping its handle detaches the thread. Detachment is ownership-safe: reader
/// threads own clones of every captured value (the `Arc<Mutex<CommandEffects>>`
/// capture, the redactor, and the optional output sink), so a late-finishing
/// detached reader writes only into Arc-owned state that no caller snapshots after
/// the error, and may still forward late lines to the sink. With `None` (the plain
/// non-Windows legacy path) the join is unbounded, exactly as before.
///
/// # Errors
/// Returns a VH610 diagnostic when a bounded reader does not finish within `grace`.
fn await_reader(
    handle: std::thread::JoinHandle<()>,
    grace: Option<Duration>,
    label: &str,
    stream: &str,
) -> Result<(), Diagnostic> {
    let Some(grace) = grace else {
        let _ = handle.join();
        return Ok(());
    };
    let started = Instant::now();
    loop {
        if handle.is_finished() {
            let _ = handle.join();
            return Ok(());
        }
        if started.elapsed() >= grace {
            return Err(Diagnostic::new(
                DiagnosticCategory::Runtime,
                "VH610",
                format!(
                    "{stream} reader for {label} did not finish within {grace:?} \
                     after process termination; reader thread detached"
                ),
            ));
        }
        std::thread::sleep(Duration::from_millis(10).min(grace.saturating_sub(started.elapsed())));
    }
}

/// Spawns `cmd` with piped stdout/stderr and polls it for leader exit, stream EOF,
/// cancellation, and deadline.
///
/// Supervision runs through both leader exit and stream EOF: the leader's exit code
/// is retained once observed, and deadline/cancellation stay armed while a descendant
/// still holds the pipes open. If either fires before EOF, the tree is terminated
/// and reaped (bounded; diagnostic on failure) before the readers are awaited.
/// Job emptiness normally lets readers see EOF, but does not guarantee it (a reader
/// can stall in an output callback, or an outside-job process can inherit a pipe),
/// so on Windows the reader await is itself bounded and reports a diagnostic --
/// detaching the reader thread -- rather than joining unboundedly. On the plain
/// (non-Windows) path only the leader can be killed and the join remains unbounded,
/// exactly as before tree supervision existed; that Unix pipe-holding-descendant
/// hang is a known separate issue, intentionally unchanged here.
fn spawn_and_wait(
    cmd: neotales_exec::Command,
    timeout_secs: Option<u64>,
    cancellation: &CombinedCancel<'_>,
    label: &str,
    effects: &Arc<Mutex<CommandEffects>>,
    opts: &ExecutionOptions<'_>,
) -> Result<WaitStatus, Diagnostic> {
    let mut child = spawn_supervised(cmd).map_err(|err| {
        Diagnostic::new(
            DiagnosticCategory::Runtime,
            "VH610",
            format!("failed to start {label}: {err}"),
        )
    })?;
    let stdout_handle = child.take_stdout().map(|out| {
        spawn_line_reader(
            out,
            false,
            Arc::clone(effects),
            opts.redactor.clone(),
            opts.stdout.clone(),
        )
    });
    let stderr_handle = child.take_stderr().map(|err| {
        spawn_line_reader(
            err,
            true,
            Arc::clone(effects),
            opts.redactor.clone(),
            opts.stderr.clone(),
        )
    });

    let deadline = timeout_secs.map(|s| Instant::now() + Duration::from_secs(s));
    let mut leader_status: Option<std::process::ExitStatus> = None;
    let wait_status = loop {
        if leader_status.is_none() {
            leader_status = child.try_wait_leader().map_err(|err| {
                Diagnostic::new(
                    DiagnosticCategory::Runtime,
                    "VH610",
                    format!("failed waiting on {label}: {err}"),
                )
            })?;
        }
        let readers_done = stdout_handle
            .as_ref()
            .is_none_or(std::thread::JoinHandle::is_finished)
            && stderr_handle
                .as_ref()
                .is_none_or(std::thread::JoinHandle::is_finished);
        if let Some(status) = leader_status
            && readers_done
        {
            break WaitStatus::Exited(status.code().unwrap_or(1));
        }
        if cancellation.is_cancelled() {
            terminate_tree(&mut child, label)?;
            break WaitStatus::Cancelled;
        }
        if deadline.is_some_and(|d| Instant::now() >= d) {
            terminate_tree(&mut child, label)?;
            break WaitStatus::TimedOut;
        }
        std::thread::sleep(Duration::from_millis(20));
    };

    // Windows: bounded reader await (see await_reader). Other platforms: legacy
    // unbounded join, unchanged.
    #[cfg(windows)]
    let reader_grace = Some(READER_GRACE);
    #[cfg(not(windows))]
    let reader_grace: Option<Duration> = None;
    if let Some(h) = stdout_handle {
        await_reader(h, reader_grace, label, "stdout")?;
    }
    if let Some(h) = stderr_handle {
        await_reader(h, reader_grace, label, "stderr")?;
    }
    Ok(wait_status)
}
fn wait_status_to_outcome(wait: WaitStatus, label: &str, effects: CommandEffects) -> ActionOutcome {
    match wait {
        WaitStatus::Exited(code) => ActionOutcome {
            code,
            timed_out: false,
            cancelled: false,
            effects,
            message: (code != 0).then(|| format!("{label} exited with status {code}")),
        },
        WaitStatus::TimedOut => ActionOutcome {
            code: 124,
            timed_out: true,
            cancelled: false,
            effects,
            message: Some(format!("{label} timed out")),
        },
        WaitStatus::Cancelled => ActionOutcome {
            code: 130,
            timed_out: false,
            cancelled: true,
            effects,
            message: Some(format!("{label} cancelled")),
        },
    }
}

fn run_action(req: &ActionRequest<'_>) -> Result<ActionOutcome, Diagnostic> {
    let cmd_files = ActionCommandFiles::new()?;
    let mut action_env = req.env.clone();
    cmd_files.inject_into_env(&mut action_env);

    let runner_kind = req.uses.unwrap_or("exec");
    let mut outcome = if runner_kind.eq_ignore_ascii_case("vaeljs") || req.js_handler {
        run_vaeljs_action(req, &action_env)?
    } else {
        let Some(raw_script) = req.run_source else {
            return Err(Diagnostic::new(
                DiagnosticCategory::Validation,
                "VH303",
                format!("task {:?} has no `run` command", req.display_name),
            ));
        };
        let script = interpolate_matrix(raw_script, req.matrix);
        let extra_args: Vec<String> = req
            .extra_args
            .iter()
            .map(|a| interpolate_matrix(a, req.matrix))
            .collect();
        let passthrough: Vec<String> = req
            .opts
            .passthrough_args
            .iter()
            .map(|a| interpolate_matrix(a, req.matrix))
            .collect();

        if matches!(
            runner_kind.to_ascii_lowercase().as_str(),
            "exec" | "portable" | "shell" | "vrun" | "exec-script"
        ) {
            run_portable_script(
                req.display_name,
                &script,
                &extra_args,
                &passthrough,
                req.cwd,
                &action_env,
                req.task_inputs,
                req.matrix,
                req.all_outputs,
                req.opts,
            )?
        } else {
            run_process_action(
                req.display_name,
                runner_kind,
                &script,
                &extra_args,
                &passthrough,
                req.timeout_secs,
                req.cwd,
                &action_env,
                req.cancel,
                req.opts,
            )?
        }
    };

    let file_effects = cmd_files.read_effects()?;
    outcome.effects.merge(file_effects);
    for secret in &outcome.effects.masks {
        req.opts.redactor.register(secret);
    }
    Ok(outcome)
}

fn run_vaeljs_action(
    req: &ActionRequest<'_>,
    env: &IndexMap<String, String>,
) -> Result<ActionOutcome, Diagnostic> {
    let opts = req.opts;
    let js_opts = VaelJsOptions {
        project_root: req.cwd.to_path_buf(),
        active_context: opts.context.to_owned(),
        env: env.clone(),
        inputs: req.task_inputs.clone(),
        all_outputs: req.all_outputs.clone(),
        redactor: opts.redactor.clone(),
        policy: opts.policy.clone(),
        stdout: opts.stdout.clone(),
        stderr: opts.stderr.clone(),
        tool_bridge: opts.tool_bridge.clone(),
        ospm_bridge: opts.ospm_bridge.clone(),
        state_bridge: opts.state_bridge.clone(),
        vault_bridge: opts.vault_bridge.clone(),
        inventory_bridge: opts.inventory_bridge.clone(),
        schedules: collect_project_schedules(req.project),
        task_meta: Some(req.task_meta.clone()),
        module_policy: opts.js_module_policy.clone(),
        ..VaelJsOptions::default()
    };
    let out = if req.js_handler {
        if req.is_task {
            vaelhearth_js::run_ts_task_handler(opts.entry_path, req.handler_key, js_opts)?
        } else {
            vaelhearth_js::run_ts_step_handler(opts.entry_path, req.handler_key, js_opts)?
        }
    } else if let Some(src) = req.run_source {
        let trimmed = src.trim();
        let candidate = opts.project_root.join(trimmed);
        if !trimmed.contains('\n') && candidate.is_file() {
            let file_src = std::fs::read_to_string(&candidate).map_err(|err| {
                Diagnostic::new(
                    DiagnosticCategory::Runtime,
                    "VH611",
                    format!("failed to read script {}: {err}", candidate.display()),
                )
            })?;
            vaelhearth_js::run_inline_script(
                req.display_name,
                &file_src,
                candidate.parent().unwrap_or(opts.project_root),
                js_opts,
            )?
        } else {
            vaelhearth_js::run_inline_script(req.display_name, src, opts.project_root, js_opts)?
        }
    } else {
        return Err(Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH303",
            format!(
                "vaeljs task {:?} has no `run` script or handler",
                req.display_name
            ),
        ));
    };

    Ok(ActionOutcome {
        code: 0,
        timed_out: false,
        cancelled: false,
        effects: CommandEffects {
            env: out.exported_env,
            outputs: out.outputs,
            state: IndexMap::new(),
            paths: out.added_paths,
            masks: Vec::new(),
        },
        message: None,
    })
}

#[allow(clippy::too_many_arguments)]
fn run_process_action(
    display_name: &str,
    runner_kind: &str,
    script: &str,
    extra_args: &[String],
    passthrough: &[String],
    timeout_secs: Option<u64>,
    cwd: &Path,
    env: &IndexMap<String, String>,
    cancel: &CombinedCancel<'_>,
    opts: &ExecutionOptions<'_>,
) -> Result<ActionOutcome, Diagnostic> {
    let (mut cmd, label) = if matches!(runner_kind.to_ascii_lowercase().as_str(), "raw" | "argv") {
        let mut tokens = neotales_args::split(script);
        tokens.extend(extra_args.iter().cloned());
        tokens.extend(passthrough.iter().cloned());
        let Some(program) = tokens.first().cloned() else {
            return Err(Diagnostic::new(
                DiagnosticCategory::Usage,
                "VH202",
                format!("raw command task {display_name:?} has empty command"),
            ));
        };
        (
            neotales_exec::Command::new(&program).args(&tokens[1..]),
            program,
        )
    } else {
        let arg_refs: Vec<&str> = extra_args
            .iter()
            .chain(passthrough.iter())
            .map(String::as_str)
            .collect();
        (
            build_run_script_command(runner_kind, script, arg_refs)?,
            runner_kind.to_owned(),
        )
    };

    cmd = cmd.current_dir(cwd).env_clear();
    for (k, v) in env {
        cmd = cmd.env(k, v);
    }
    let effects = Arc::new(Mutex::new(CommandEffects::default()));
    let wait = spawn_and_wait(cmd, timeout_secs, cancel, &label, &effects, opts)?;
    let collected = effects
        .lock()
        .map_or_else(|_| CommandEffects::default(), |g| g.clone());
    Ok(wait_status_to_outcome(wait, &label, collected))
}

#[allow(clippy::too_many_arguments)]
fn run_portable_script(
    name: &str,
    script: &str,
    extra_args: &[String],
    passthrough: &[String],
    cwd: &Path,
    env: &IndexMap<String, String>,
    task_inputs: &BTreeMap<String, String>,
    matrix: &BTreeMap<String, String>,
    all_outputs: &BTreeMap<String, BTreeMap<String, String>>,
    opts: &ExecutionOptions<'_>,
) -> Result<ActionOutcome, Diagnostic> {
    use neotales_exec_script::Value as TemplateValue;

    let inputs_map: BTreeMap<String, TemplateValue> = task_inputs
        .iter()
        .map(|(k, v)| (k.clone(), TemplateValue::String(v.clone())))
        .collect();
    let matrix_map: BTreeMap<String, TemplateValue> = matrix
        .iter()
        .map(|(k, v)| (k.clone(), TemplateValue::String(v.clone())))
        .collect();
    let outputs_map: BTreeMap<String, TemplateValue> = all_outputs
        .iter()
        .map(|(task, pairs)| {
            let inner: BTreeMap<String, TemplateValue> = pairs
                .iter()
                .map(|(k, v)| (k.clone(), TemplateValue::String(v.clone())))
                .collect();
            (task.clone(), TemplateValue::Map(inner))
        })
        .collect();

    let mut runner = neotales_exec_script::Runner::new()
        .current_dir(cwd)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .data("context", TemplateValue::String(opts.context.to_owned()))
        .data("inputs", TemplateValue::Map(inputs_map))
        .data("matrix", TemplateValue::Map(matrix_map))
        .data("outputs", TemplateValue::Map(outputs_map))
        .fail_fast(true);
    for a in extra_args.iter().chain(passthrough.iter()) {
        runner = runner.arg(a);
    }

    let output = if runner.is_script_file(script) {
        let trimmed = script.trim();
        let trimmed_path = Path::new(trimmed);
        let script_path = if trimmed_path.is_absolute() {
            trimmed_path.to_path_buf()
        } else {
            let cwd_candidate = cwd.join(trimmed_path);
            if cwd_candidate.is_file() {
                cwd_candidate
            } else {
                let root_candidate = opts.project_root.join(trimmed_path);
                if root_candidate.is_file() {
                    root_candidate
                } else {
                    cwd_candidate
                }
            }
        };
        runner.output_file(script_path)
    } else {
        runner.output(script)
    }
    .map_err(|err| {
        Diagnostic::new(
            DiagnosticCategory::Runtime,
            "VH612",
            format!("portable script failed for {name:?}: {err}"),
        )
    })?;

    let effects = Mutex::new(CommandEffects::default());
    process_output_bytes(
        &output.stdout,
        false,
        &effects,
        opts.redactor,
        opts.stdout.as_ref(),
    );
    process_output_bytes(
        &output.stderr,
        true,
        &effects,
        opts.redactor,
        opts.stderr.as_ref(),
    );

    let collected = effects
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let code = output.code;
    Ok(ActionOutcome {
        code,
        timed_out: false,
        cancelled: false,
        effects: collected,
        message: (code != 0).then(|| format!("portable script exited with status {code}")),
    })
}

fn merge_env(
    base: &IndexMap<String, String>,
    top: &IndexMap<String, String>,
) -> IndexMap<String, String> {
    let mut out = base.clone();
    for (k, v) in top {
        out.insert(k.clone(), v.clone());
    }
    out
}

fn resolve_cwd(project_root: &Path, cwd: Option<&str>) -> PathBuf {
    match cwd {
        Some(rel) => {
            let p = Path::new(rel);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                project_root.join(p)
            }
        }
        None => project_root.to_path_buf(),
    }
}

fn collect_project_schedules(project: &Project) -> Vec<ProjectScheduleInfo> {
    let mut out = Vec::new();
    for (name, task) in &project.tasks {
        if let Some(s) = &task.schedule {
            out.push(ProjectScheduleInfo {
                name: name.clone(),
                kind: "task".to_owned(),
                cron: s.cron.clone(),
                timezone: s.timezone.clone(),
                enabled: s.enabled,
            });
        }
    }
    for (name, job) in &project.jobs {
        if let Some(s) = &job.schedule {
            out.push(ProjectScheduleInfo {
                name: name.clone(),
                kind: "job".to_owned(),
                cron: s.cron.clone(),
                timezone: s.timezone.clone(),
                enabled: s.enabled,
            });
        }
    }
    out
}

fn resolve_task_input_values(
    def: &vaelhearth_core::TaskDefinition,
    with_map: Option<&IndexMap<String, String>>,
    cli_inputs: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    resolve_parameter_input_values(&def.parameters, with_map, cli_inputs)
}

fn resolve_parameter_input_values(
    parameters: &[TaskParameter],
    with_map: Option<&IndexMap<String, String>>,
    cli_inputs: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut resolved = BTreeMap::new();
    for param in parameters {
        if let Some(default) = &param.default {
            resolved.insert(param.name.clone(), default.clone());
        }
    }
    if let Some(with_map) = with_map {
        for (k, v) in with_map {
            resolved.insert(k.clone(), v.clone());
        }
    }
    for (k, v) in cli_inputs {
        resolved.insert(k.clone(), v.clone());
    }
    resolved
}

fn inject_input_env_vars(
    env_values: &mut IndexMap<String, String>,
    task_inputs: &BTreeMap<String, String>,
) {
    for (k, v) in task_inputs {
        env_values.insert(input_to_env_var(k), v.clone());
    }
}

fn validate_required_task_inputs(
    task_key: &str,
    def: &vaelhearth_core::TaskDefinition,
    resolved: &BTreeMap<String, String>,
) -> Result<(), Diagnostic> {
    validate_required_and_typed_inputs(task_key, &def.parameters, resolved)
}

fn validate_required_and_typed_inputs(
    target_key: &str,
    parameters: &[TaskParameter],
    resolved: &BTreeMap<String, String>,
) -> Result<(), Diagnostic> {
    for param in parameters {
        let Some(raw) = resolved.get(&param.name) else {
            if param.required {
                return Err(Diagnostic::new(
                    DiagnosticCategory::Usage,
                    "VH205",
                    format!(
                        "missing required input {:?} for task {target_key:?}",
                        param.name
                    ),
                ));
            }
            continue;
        };
        if param.repeatable
            && raw.starts_with('[')
            && let Ok(items) = serde_json::from_str::<Vec<String>>(raw)
        {
            for item in &items {
                normalize_and_validate_input(param, item)?;
            }
        } else {
            normalize_and_validate_input(param, raw)?;
        }
    }
    Ok(())
}

fn build_run_script_command(
    runner_kind: &str,
    script: &str,
    arg_refs: Vec<&str>,
) -> Result<neotales_exec::Command, Diagnostic> {
    let map_io =
        |e: std::io::Error| Diagnostic::new(DiagnosticCategory::Runtime, "VH613", e.to_string());
    let cmd = match runner_kind.to_ascii_lowercase().as_str() {
        "awk" => neotales_run_script::awk::script(script, arg_refs),
        "bash" => neotales_run_script::bash::script(script, arg_refs),
        "brush" => neotales_run_script::brush::script(script, arg_refs),
        "bun" => neotales_run_script::bun::script(script, arg_refs),
        "cmd" => neotales_run_script::cmd::script(script, arg_refs),
        "deno" => neotales_run_script::deno::script(script, arg_refs),
        "elixir" => neotales_run_script::elixir::script(script, arg_refs),
        "groovy" => neotales_run_script::groovy::script(script, arg_refs),
        "julia" => neotales_run_script::julia::script(script, arg_refs),
        "lua" => neotales_run_script::lua::script(script, arg_refs),
        "node" => neotales_run_script::node::script(script, arg_refs),
        "perl" => neotales_run_script::perl::script(script, arg_refs),
        "powershell" => neotales_run_script::powershell::script(script, arg_refs),
        "pwsh" => neotales_run_script::pwsh::script(script, arg_refs),
        "python" | "python3" => neotales_run_script::python::script(script, arg_refs),
        "racket" => neotales_run_script::racket::script(script, arg_refs),
        "ruby" => neotales_run_script::ruby::script(script, arg_refs),
        "sh" => neotales_run_script::sh::script(script, arg_refs),
        "zsh" => neotales_run_script::zsh::script(script, arg_refs),
        "dart" => neotales_run_script::dart::script(script, arg_refs).map_err(map_io)?,
        "dotnet" | "csharp" => {
            neotales_run_script::dotnet::script(script, arg_refs).map_err(map_io)?
        }
        "fish" => neotales_run_script::fish::script(script, arg_refs).map_err(map_io)?,
        "go" | "golang" => neotales_run_script::golang::script(script, arg_refs).map_err(map_io)?,
        "nu" | "nushell" => {
            neotales_run_script::nushell::script(script, arg_refs).map_err(map_io)?
        }
        "php" => neotales_run_script::php::script(script, arg_refs).map_err(map_io)?,
        "r" => neotales_run_script::r::script(script, arg_refs).map_err(map_io)?,
        "tcl" => neotales_run_script::tcl::script(script, arg_refs).map_err(map_io)?,
        "uv" => neotales_run_script::uv::script(script, arg_refs).map_err(map_io)?,
        other => {
            return Err(Diagnostic::new(
                DiagnosticCategory::Validation,
                "VH311",
                format!(
                    "unknown task runner {other:?}; expected exec (default portable runner), portable (`shell`/`vrun`), raw (`argv`), vaeljs, or a supported neotales-run-script runtime"
                ),
            ));
        }
    };
    Ok(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vaelhearth_config::{ConfigFormat, parse_project_str};

    #[test]
    fn executes_yaml_tasks_with_vaeljs_and_jobs() {
        let dir = tempfile::tempdir().unwrap();
        let entry = dir.path().join("vaelenv.yaml");
        let yaml = r#"
format_version: 1
env:
  GREETING: hello
tasks:
  prep:
    use: vaeljs
    run: |
      import { setOutput } from "vael:tasks";
      import { env } from "vael:hearth";
      setOutput("banner", `${env.get("GREETING")}-world`);
  check:
    needs: [prep]
    if: "outputs.prep.banner == 'hello-world'"
    use: exec
    run: "true"
jobs:
  ci:
    steps:
      - check
"#;
        std::fs::write(&entry, yaml).unwrap();
        let project = parse_project_str(&entry, ConfigFormat::Yaml, yaml).unwrap();
        let redactor = SecretRedactor::new();
        let policy = CapabilityPolicy::AllowAll;
        let cancel = TaskCancellation::new();
        let overrides = BTreeMap::new();
        let inputs = BTreeMap::new();
        let opts = ExecutionOptions {
            project_root: dir.path(),
            entry_path: &entry,
            context: "default",
            dry_run: false,
            force: false,
            max_parallel: None,
            cwd_override: None,
            cancellation: &cancel,
            policy: &policy,
            redactor: &redactor,
            cli_dotenvs: &[],
            cli_overrides: &overrides,
            inputs: &inputs,
            passthrough_args: &[],
            tool_bin_dirs: &[],
            tool_bridge: None,
            ospm_bridge: None,
            state_bridge: None,
            state_scope_prefix: None,
            vault_bridge: None,
            inventory_bridge: None,
            secret_resolver: None,
            js_module_policy: vaelhearth_js::JsModulePolicy::default(),
            stdout: None,
            stderr: None,
        };

        let job_plan = vaelhearth_core::plan_job(&project, "ci", "default").unwrap();
        let report = execute_job_plan(&project, &job_plan, &opts).unwrap();
        assert!(report.succeeded());
        assert_eq!(report.steps[0].outcome, TaskOutcome::Succeeded);
    }

    /// Clears the environment like the production caller, keeping only `PATH` (and
    /// `SystemRoot` on Windows) so the test shell can find its own tools.
    #[cfg(any(unix, windows))]
    fn command_with_parent_path(mut cmd: neotales_exec::Command) -> neotales_exec::Command {
        cmd = cmd.env_clear();
        if let Some(path) = std::env::var_os("PATH") {
            cmd = cmd.env("PATH", path);
        }
        #[cfg(windows)]
        if let Some(root) = std::env::var_os("SystemRoot") {
            cmd = cmd.env("SystemRoot", root);
        }
        cmd
    }

    /// Builds a short-lived leader exiting with code 3.
    #[cfg(any(unix, windows))]
    fn exiting_command(cwd: &Path) -> neotales_exec::Command {
        #[cfg(unix)]
        let cmd = neotales_exec::Command::new("/bin/sh")
            .args(["-c", "exit 3"])
            .current_dir(cwd);
        #[cfg(windows)]
        let cmd = neotales_exec::Command::new("cmd")
            .args(["/d", "/C", "exit /b 3"])
            .current_dir(cwd);
        command_with_parent_path(cmd)
    }

    /// Builds a PowerShell leader that starts `ping` as a grandchild (inheriting the
    /// captured pipes), records the grandchild pid for readiness/liveness checks,
    /// and then either sleeps (`leader_sleeps`) or exits immediately.
    #[cfg(windows)]
    fn powershell_grandchild_command(
        cwd: &Path,
        pid_path: &Path,
        leader_sleeps: bool,
    ) -> neotales_exec::Command {
        let tail = if leader_sleeps {
            "; Start-Sleep -Seconds 30"
        } else {
            ""
        };
        let script = format!(
            "$p = Start-Process -FilePath ping -ArgumentList '-n','31','127.0.0.1' -PassThru; \
             Set-Content -Path '{}' -Value $p.Id -Encoding ascii{tail}",
            pid_path.display()
        );
        let program = std::env::var_os("SystemRoot").map_or_else(
            || "powershell".to_owned(),
            |root| {
                format!(
                    r"{}\System32\WindowsPowerShell\v1.0\powershell.exe",
                    root.to_string_lossy()
                )
            },
        );
        command_with_parent_path(
            neotales_exec::Command::new(program)
                .args(["-NoProfile", "-NonInteractive", "-Command", &script])
                .current_dir(cwd),
        )
    }

    /// Polls until `pid_path` contains a parseable pid (the readiness handshake).
    #[cfg(windows)]
    fn read_pid(pid_path: &Path, wait: Duration) -> std::io::Result<u32> {
        let deadline = Instant::now() + wait;
        loop {
            if let Ok(text) = std::fs::read_to_string(pid_path)
                && let Ok(pid) = text.trim().parse::<u32>()
            {
                return Ok(pid);
            }
            if Instant::now() >= deadline {
                return Err(std::io::ErrorKind::NotFound.into());
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }

    /// Reports whether `pid` is alive via a PowerShell probe with distinct exit
    /// codes: 0 = alive, 3 = dead. A probe that cannot launch or exits any other
    /// way is a panic, never silently treated as dead.
    #[cfg(windows)]
    fn pid_alive(pid: u32) -> bool {
        let status = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                &format!(
                    "if (Get-Process -Id {pid} -ErrorAction SilentlyContinue) \
                     {{ exit 0 }} else {{ exit 3 }}"
                ),
            ])
            .status()
            .expect("pid probe failed to launch");
        match status.code() {
            Some(0) => true,
            Some(3) => false,
            other => panic!("pid probe inconclusive for {pid}: exit {other:?}"),
        }
    }

    /// Asserts the recorded grandchild pid is gone, polling briefly for exit.
    #[cfg(windows)]
    fn assert_pid_dead(pid: u32) {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let alive = pid_alive(pid);
            if !alive {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "grandchild {pid} still alive after tree termination"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// When the test canceller fires.
    #[cfg(any(unix, windows))]
    #[derive(Clone)]
    enum CancelWhen {
        /// Never cancel.
        Never,
        /// Cancel once the grandchild pid file is readable (readiness handshake).
        #[cfg(windows)]
        PidReady(PathBuf),
    }

    /// Runs `spawn_and_wait` on a worker thread behind a bounded watchdog, so a
    /// regression that hangs the wait fails fast instead of hanging the suite.
    #[cfg(any(unix, windows))]
    fn run_spawn_case(
        cmd: neotales_exec::Command,
        timeout_secs: Option<u64>,
        cancel: &CancelWhen,
    ) -> (WaitStatus, Duration) {
        let cancel = cancel.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let dir = tempfile::tempdir().unwrap();
            let entry = dir.path().join("vaelenv.yaml");
            let redactor = SecretRedactor::new();
            let policy = CapabilityPolicy::AllowAll;
            let cancel_flag = TaskCancellation::new();
            let group_cancel = TaskCancellation::new();
            let overrides = BTreeMap::new();
            let inputs = BTreeMap::new();
            let empty: Vec<String> = Vec::new();
            let opts = ExecutionOptions {
                project_root: dir.path(),
                entry_path: &entry,
                context: "default",
                dry_run: false,
                force: false,
                max_parallel: None,
                cwd_override: None,
                cancellation: &cancel_flag,
                policy: &policy,
                redactor: &redactor,
                cli_dotenvs: &empty,
                cli_overrides: &overrides,
                inputs: &inputs,
                passthrough_args: &empty,
                tool_bin_dirs: &empty,
                tool_bridge: None,
                ospm_bridge: None,
                state_bridge: None,
                state_scope_prefix: None,
                vault_bridge: None,
                inventory_bridge: None,
                secret_resolver: None,
                js_module_policy: vaelhearth_js::JsModulePolicy::default(),
                stdout: None,
                stderr: None,
            };
            match cancel {
                CancelWhen::Never => {}
                #[cfg(windows)]
                CancelWhen::PidReady(pid_path) => {
                    let canceller = cancel_flag.clone();
                    std::thread::spawn(move || {
                        let _ = read_pid(&pid_path, Duration::from_secs(10));
                        canceller.cancel();
                    });
                }
            }
            let combined = CombinedCancel::new(&cancel_flag, &group_cancel);
            let effects = Arc::new(Mutex::new(CommandEffects::default()));
            let started = Instant::now();
            let outcome = spawn_and_wait(cmd, timeout_secs, &combined, "test", &effects, &opts);
            let _ = tx.send(
                outcome
                    .map(|status| (status, started.elapsed()))
                    .map_err(|diag| diag.message),
            );
        });
        rx.recv_timeout(Duration::from_secs(20))
            .expect("watchdog: spawn_and_wait did not return within 20s")
            .expect("spawn_and_wait failed")
    }

    /// Returns a real completed exit status for termination-outcome tests.
    #[cfg(any(unix, windows))]
    fn completed_exit_status() -> std::process::ExitStatus {
        #[cfg(unix)]
        let status = std::process::Command::new("/bin/true").status().unwrap();
        #[cfg(windows)]
        let status = std::process::Command::new("cmd")
            .args(["/C", "exit 0"])
            .status()
            .unwrap();
        status
    }

    /// Injected termination failures surface as diagnostics, not silent timeouts,
    /// and a signal that raced with natural exit is not an error when the reap
    /// confirms the tree is gone.
    #[cfg(any(unix, windows))]
    #[test]
    fn termination_failure_returns_diagnostic() {
        let reap_err = || Err::<std::process::ExitStatus, _>(std::io::Error::other("reap boom"));
        let err =
            finish_termination(Ok(()), reap_err(), "mytask", Duration::from_secs(2)).unwrap_err();
        assert!(err.message.contains("mytask"), "{err:?}");
        assert!(err.message.contains("reap boom"), "{err:?}");
        assert_eq!(err.code, "VH610");

        let err = finish_termination(
            Err(std::io::Error::other("kill boom")),
            reap_err(),
            "mytask",
            Duration::from_secs(2),
        )
        .unwrap_err();
        assert!(err.message.contains("kill boom"), "{err:?}");
        assert!(err.message.contains("reap boom"), "{err:?}");

        finish_termination(
            Err(std::io::Error::other("kill boom")),
            Ok(completed_exit_status()),
            "mytask",
            Duration::from_secs(2),
        )
        .unwrap();
    }

    /// The bounded reap polls to completion or times out within the grace period.
    #[cfg(any(unix, windows))]
    #[test]
    fn reap_bounded_times_out_and_succeeds() {
        let started = Instant::now();
        let err = reap_bounded(|| Ok(None), Duration::from_millis(60)).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(2));

        let status = completed_exit_status();
        let got = reap_bounded(|| Ok(Some(status)), Duration::from_millis(60)).unwrap();
        assert!(got.success());
    }

    /// Injected blocked reader: a bounded await returns a VH610 diagnostic within
    /// the grace instead of joining unboundedly (simulates a reader stalled in an
    /// output callback or on a pipe held outside the supervised tree). The sender
    /// is held by the test so the reader stays blocked until after the await.
    #[cfg(any(unix, windows))]
    #[test]
    fn await_reader_times_out_on_blocked_reader() {
        let (tx, rx) = mpsc::channel::<()>();
        let handle = std::thread::spawn(move || {
            let _ = rx.recv();
        });
        let started = Instant::now();
        let err =
            await_reader(handle, Some(Duration::from_millis(60)), "mytask", "stdout").unwrap_err();
        assert_eq!(err.code, "VH610");
        assert!(err.message.contains("stdout"), "{err:?}");
        assert!(err.message.contains("mytask"), "{err:?}");
        assert!(started.elapsed() < Duration::from_secs(2));
        drop(tx); // release the detached reader so it can finish and exit
    }

    /// Finished readers await cleanly bounded or legacy-unbounded.
    #[cfg(any(unix, windows))]
    #[test]
    fn await_reader_joins_finished_reader() {
        await_reader(
            std::thread::spawn(|| {}),
            Some(Duration::from_millis(60)),
            "mytask",
            "stderr",
        )
        .unwrap();
        await_reader(std::thread::spawn(|| {}), None, "mytask", "stderr").unwrap();
    }

    /// Regression (Windows): a timeout terminates descendants holding the pipes, not
    /// just the leader. The pid file proves the grandchild existed; the liveness
    /// check proves job termination actually killed it.
    #[cfg(windows)]
    #[test]
    fn windows_timeout_terminates_grandchild_holding_pipes() {
        let dir = tempfile::tempdir().unwrap();
        let pid_path = dir.path().join("grandchild.pid");
        let cmd = powershell_grandchild_command(dir.path(), &pid_path, true);
        let (status, elapsed) = run_spawn_case(cmd, Some(4), &CancelWhen::Never);
        assert!(matches!(status, WaitStatus::TimedOut));
        assert!(
            elapsed < Duration::from_secs(10),
            "timeout took too long: {elapsed:?}"
        );
        let pid = read_pid(&pid_path, Duration::from_secs(1)).expect("grandchild pid");
        assert_pid_dead(pid);
    }

    /// Regression (Windows): cancellation takes the same tree-termination path,
    /// fired only after the grandchild readiness handshake.
    #[cfg(windows)]
    #[test]
    fn windows_cancellation_terminates_grandchild_holding_pipes() {
        let dir = tempfile::tempdir().unwrap();
        let pid_path = dir.path().join("grandchild.pid");
        let cmd = powershell_grandchild_command(dir.path(), &pid_path, true);
        let (status, elapsed) = run_spawn_case(cmd, None, &CancelWhen::PidReady(pid_path.clone()));
        assert!(matches!(status, WaitStatus::Cancelled));
        assert!(
            elapsed < Duration::from_secs(10),
            "cancellation took too long: {elapsed:?}"
        );
        let pid = read_pid(&pid_path, Duration::from_secs(1)).expect("grandchild pid");
        assert_pid_dead(pid);
    }

    /// Regression (Windows): the leader exits immediately while the grandchild
    /// keeps the pipes open. The deadline stays armed through stream EOF and
    /// terminates the descendant instead of joining readers indefinitely.
    #[cfg(windows)]
    #[test]
    fn windows_leader_exit_first_deadline_terminates_descendant() {
        let dir = tempfile::tempdir().unwrap();
        let pid_path = dir.path().join("grandchild.pid");
        let cmd = powershell_grandchild_command(dir.path(), &pid_path, false);
        let (status, elapsed) = run_spawn_case(cmd, Some(4), &CancelWhen::Never);
        assert!(matches!(status, WaitStatus::TimedOut));
        assert!(
            elapsed >= Duration::from_secs(3),
            "deadline fired before leader-exit drain: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_secs(10),
            "leader-exit drain took too long: {elapsed:?}"
        );
        let pid = read_pid(&pid_path, Duration::from_secs(1)).expect("grandchild pid");
        assert_pid_dead(pid);
    }

    /// Normal leader exit still reports its own exit code.
    #[cfg(any(unix, windows))]
    #[test]
    fn supervised_child_reports_leader_exit_code() {
        let dir = tempfile::tempdir().unwrap();
        let cmd = exiting_command(dir.path());
        let (status, elapsed) = run_spawn_case(cmd, Some(10), &CancelWhen::Never);
        assert!(matches!(status, WaitStatus::Exited(3)));
        assert!(
            elapsed < Duration::from_secs(6),
            "exit took too long: {elapsed:?}"
        );
    }
}
