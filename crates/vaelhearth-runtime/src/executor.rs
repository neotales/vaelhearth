//! Task DAG and ordered Job execution across `exec`, `portable`, `vaeljs`,
//! and explicit script runtimes.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use indexmap::IndexMap;
use serde::Serialize;
use vaelhearth_core::{
    Diagnostic, DiagnosticCategory, PlannedJob, PlannedTask, PredicateContext, Project,
    TaskOutcome, evaluate_predicate, predicate_mentions_always_or_failure,
};
use vaelhearth_js::{
    InventoryHostBridge, ProjectScheduleInfo, ToolHostBridge, VaelJsOptions, VaultHostBridge,
};
use vaelhearth_policy::{Capability, CapabilityPolicy, SecretRedactor};

use crate::env_resolver::{SecretResolverFn, resolve_environment};

/// Cancellation flag shared with signal handlers.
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
    pub vault_bridge: Option<Arc<dyn VaultHostBridge>>,
    pub inventory_bridge: Option<Arc<dyn InventoryHostBridge>>,
    pub secret_resolver: Option<SecretResolverFn<'a>>,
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
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_failure: bool,
}

/// Summary report returned after executing a planned task DAG.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct TaskRunReport {
    pub target: String,
    pub context: String,
    pub tasks: Vec<TaskRunResult>,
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
    pub step_id: String,
    pub outcome: TaskOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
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

/// Executes a planned task DAG (`needs`, `before`, target, `after`).
///
/// # Errors
///
/// Returns diagnostics on policy denials, environment resolution failures, or runtime errors.
#[allow(clippy::too_many_lines)]
pub fn execute_task_plan(
    project: &Project,
    plan: &PlannedTask,
    opts: &ExecutionOptions<'_>,
) -> Result<TaskRunReport, Diagnostic> {
    let mut results = Vec::new();
    let mut outcomes: BTreeMap<String, TaskOutcome> = BTreeMap::new();
    let mut all_outputs: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let host_os = std::env::consts::OS;

    let mut had_failure = false;
    let mut first_error: Option<Diagnostic> = None;

    for node in &plan.order {
        if opts.cancellation.is_cancelled() {
            results.push(TaskRunResult {
                name: node.key.clone(),
                outcome: TaskOutcome::Cancelled,
                exit_code: Some(130),
                message: Some("cancelled".to_owned()),
                outputs: BTreeMap::new(),
                allow_failure: false,
            });
            outcomes.insert(node.key.clone(), TaskOutcome::Cancelled);
            continue;
        }

        // Check declared capabilities before running.
        for cap_name in &node.definition.capabilities {
            let cap = Capability::parse(cap_name)?;
            opts.policy.require(cap, &node.key)?;
        }

        let action = node.definition.action.as_ref();
        let extra_dotenvs = action.map_or(&[][..], |a| a.dotenv.as_slice());
        let empty_env = IndexMap::new();
        let extra_env = action.map_or(&empty_env, |a| &a.env);
        let resolved = resolve_environment(
            project,
            opts.project_root,
            host_os,
            &plan.context,
            extra_dotenvs,
            extra_env,
            opts.cli_dotenvs,
            opts.cli_overrides,
            opts.tool_bin_dirs,
            opts.redactor,
            opts.secret_resolver,
        )?;

        let pred_ctx = PredicateContext {
            environment: &resolved.values,
            context: &plan.context,
            inputs: opts.inputs,
            outcomes: &outcomes,
            outputs: &all_outputs,
            args: opts.passthrough_args,
        };

        let forced_by_expr = node
            .definition
            .force
            .as_deref()
            .map(|f| evaluate_predicate(f, &pred_ctx))
            .transpose()?
            .unwrap_or(false);
        let recovery_allowed = node
            .definition
            .if_condition
            .as_deref()
            .is_some_and(predicate_mentions_always_or_failure);

        let should_run = if opts.force || forced_by_expr {
            true
        } else if had_failure && !recovery_allowed {
            false
        } else if let Some(cond) = &node.definition.if_condition {
            evaluate_predicate(cond, &pred_ctx)?
        } else {
            true
        };

        if !should_run {
            let msg = if had_failure {
                "skipped after prior failure"
            } else {
                "skipped by condition"
            };
            results.push(TaskRunResult {
                name: node.key.clone(),
                outcome: TaskOutcome::Skipped,
                exit_code: Some(0),
                message: Some(msg.to_owned()),
                outputs: BTreeMap::new(),
                allow_failure: false,
            });
            outcomes.insert(node.key.clone(), TaskOutcome::Skipped);
            continue;
        }

        if opts.dry_run {
            results.push(TaskRunResult {
                name: node.key.clone(),
                outcome: TaskOutcome::Planned,
                exit_code: None,
                message: None,
                outputs: BTreeMap::new(),
                allow_failure: false,
            });
            outcomes.insert(node.key.clone(), TaskOutcome::Planned);
            continue;
        }

        let Some(action) = action else {
            return Err(Diagnostic::new(
                DiagnosticCategory::Validation,
                "VH303",
                format!("task {:?} has no executable action", node.key),
            ));
        };

        let cwd = opts.cwd_override.map_or_else(
            || resolve_cwd(opts.project_root, action.cwd.as_deref()),
            Path::to_path_buf,
        );
        let action_outcome = match run_action(
            project,
            &node.key,
            action.uses.as_deref(),
            action.run.as_deref(),
            &action.args,
            action.js_handler,
            true,
            node.definition.timeout,
            &cwd,
            &resolved.values,
            &all_outputs,
            opts,
        ) {
            Ok(outcome) => outcome,
            Err(diag) => {
                let allow_fail = node.definition.allow_failure;
                outcomes.insert(node.key.clone(), TaskOutcome::Failed);
                results.push(TaskRunResult {
                    name: node.key.clone(),
                    outcome: TaskOutcome::Failed,
                    exit_code: Some(1),
                    message: Some(diag.message.clone()),
                    outputs: BTreeMap::new(),
                    allow_failure: allow_fail,
                });
                if !allow_fail {
                    had_failure = true;
                    if first_error.is_none() {
                        first_error = Some(diag);
                    }
                }
                continue;
            }
        };
        let (code, task_outputs, err_msg) = (
            action_outcome.code,
            action_outcome.outputs,
            action_outcome.message,
        );

        let outcome = if action_outcome.timed_out {
            TaskOutcome::TimedOut
        } else if action_outcome.cancelled {
            TaskOutcome::Cancelled
        } else if code == 0 {
            TaskOutcome::Succeeded
        } else {
            TaskOutcome::Failed
        };
        if !task_outputs.is_empty() {
            all_outputs.insert(node.key.clone(), task_outputs.clone());
        }
        outcomes.insert(node.key.clone(), outcome);
        let allow_fail = node.definition.allow_failure;
        results.push(TaskRunResult {
            name: node.key.clone(),
            outcome,
            exit_code: Some(code),
            message: err_msg,
            outputs: task_outputs,
            allow_failure: allow_fail,
        });

        if matches!(
            outcome,
            TaskOutcome::Failed | TaskOutcome::TimedOut | TaskOutcome::Cancelled
        ) && !allow_fail
        {
            had_failure = true;
        }
    }

    if let Some(err) = first_error {
        return Err(err);
    }

    Ok(TaskRunReport {
        target: plan.target.clone(),
        context: plan.context.clone(),
        tasks: results,
    })
}

/// Executes a planned job pipeline strictly in step order.
///
/// # Errors
///
/// Returns diagnostics on policy, planning, environment, or runtime failures.
#[allow(clippy::too_many_lines)]
pub fn execute_job_plan(
    project: &Project,
    plan: &PlannedJob,
    opts: &ExecutionOptions<'_>,
) -> Result<JobRunReport, Diagnostic> {
    let mut step_results = Vec::new();
    let mut outcomes: BTreeMap<String, TaskOutcome> = BTreeMap::new();
    let mut all_outputs: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut first_error: Option<Diagnostic> = None;
    let host_os = std::env::consts::OS;

    for job_key in &plan.jobs {
        let job = &project.jobs[job_key];
        let job_env = resolve_environment(
            project,
            opts.project_root,
            host_os,
            &plan.context,
            &job.dotenv,
            &job.env,
            opts.cli_dotenvs,
            opts.cli_overrides,
            opts.tool_bin_dirs,
            opts.redactor,
            opts.secret_resolver,
        )?;

        if !opts.force
            && let Some(cond) = &job.if_condition
        {
            let pred_ctx = PredicateContext {
                environment: &job_env.values,
                context: &plan.context,
                inputs: opts.inputs,
                outcomes: &outcomes,
                outputs: &all_outputs,
                args: opts.passthrough_args,
            };
            if !evaluate_predicate(cond, &pred_ctx)? {
                for step in plan.steps.iter().filter(|s| &s.job_key == job_key) {
                    step_results.push(StepRunResult {
                        job_key: job_key.clone(),
                        step_id: step.step_id.clone(),
                        outcome: TaskOutcome::Skipped,
                        exit_code: Some(0),
                        message: Some("skipped by job condition".to_owned()),
                        allow_failure: false,
                    });
                }
                continue;
            }
        }

        let mut had_failure = false;
        for step in plan.steps.iter().filter(|s| &s.job_key == job_key) {
            if opts.cancellation.is_cancelled() {
                step_results.push(StepRunResult {
                    job_key: job_key.clone(),
                    step_id: step.step_id.clone(),
                    outcome: TaskOutcome::Cancelled,
                    exit_code: Some(130),
                    message: Some("cancelled".to_owned()),
                    allow_failure: false,
                });
                break;
            }

            let step_env = resolve_environment(
                project,
                opts.project_root,
                host_os,
                &plan.context,
                &job.dotenv,
                &merge_env(&job.env, &step.step.env),
                opts.cli_dotenvs,
                opts.cli_overrides,
                opts.tool_bin_dirs,
                opts.redactor,
                opts.secret_resolver,
            )?;

            let pred_ctx = PredicateContext {
                environment: &step_env.values,
                context: &plan.context,
                inputs: opts.inputs,
                outcomes: &outcomes,
                outputs: &all_outputs,
                args: opts.passthrough_args,
            };
            let forced_by_expr = step
                .step
                .force
                .as_deref()
                .map(|f| evaluate_predicate(f, &pred_ctx))
                .transpose()?
                .unwrap_or(false);
            let step_forced = opts.force || forced_by_expr;
            let recovery_allowed = step
                .step
                .if_condition
                .as_deref()
                .is_some_and(predicate_mentions_always_or_failure);
            let should_run = if step_forced {
                true
            } else if had_failure && !recovery_allowed {
                false
            } else if let Some(c) = &step.step.if_condition {
                evaluate_predicate(c, &pred_ctx)?
            } else {
                true
            };
            if !should_run {
                let msg = if had_failure {
                    "skipped after prior failure"
                } else {
                    "skipped by condition"
                };
                step_results.push(StepRunResult {
                    job_key: job_key.clone(),
                    step_id: step.step_id.clone(),
                    outcome: TaskOutcome::Skipped,
                    exit_code: Some(0),
                    message: Some(msg.to_owned()),
                    allow_failure: false,
                });
                continue;
            }

            let cwd_rel = step.step.cwd.as_deref().or(job.cwd.as_deref());
            let effective_cwd = opts
                .cwd_override
                .map(Path::to_path_buf)
                .or_else(|| cwd_rel.map(|rel| resolve_cwd(opts.project_root, Some(rel))));

            if let Some(task_name) = &step.step.task {
                let task_plan = vaelhearth_core::plan_task(project, task_name, &plan.context)?;
                let sub_opts = ExecutionOptions {
                    project_root: opts.project_root,
                    entry_path: opts.entry_path,
                    context: opts.context,
                    dry_run: opts.dry_run,
                    force: step_forced,
                    cwd_override: effective_cwd.as_deref(),
                    cancellation: opts.cancellation,
                    policy: opts.policy,
                    redactor: opts.redactor,
                    cli_dotenvs: opts.cli_dotenvs,
                    cli_overrides: opts.cli_overrides,
                    inputs: opts.inputs,
                    passthrough_args: opts.passthrough_args,
                    tool_bin_dirs: opts.tool_bin_dirs,
                    tool_bridge: opts.tool_bridge.clone(),
                    vault_bridge: opts.vault_bridge.clone(),
                    inventory_bridge: opts.inventory_bridge.clone(),
                    secret_resolver: opts.secret_resolver,
                    stdout: opts.stdout.clone(),
                    stderr: opts.stderr.clone(),
                };
                let task_report = match execute_task_plan(project, &task_plan, &sub_opts) {
                    Ok(report) => report,
                    Err(diag) => {
                        record_step_error(
                            job_key,
                            &step.step_id,
                            step.step.allow_failure,
                            diag,
                            &mut outcomes,
                            &mut step_results,
                            &mut had_failure,
                            &mut first_error,
                        );
                        continue;
                    }
                };
                let ok = task_report.succeeded();
                let last_code = task_report.tasks.last().and_then(|t| t.exit_code);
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
                    job_key: job_key.clone(),
                    step_id: step.step_id.clone(),
                    outcome: step_outcome,
                    exit_code: last_code,
                    message: None,
                    allow_failure: step.step.allow_failure,
                });
                if !ok && !step.step.allow_failure {
                    had_failure = true;
                }
                continue;
            }

            if opts.dry_run {
                step_results.push(StepRunResult {
                    job_key: job_key.clone(),
                    step_id: step.step_id.clone(),
                    outcome: TaskOutcome::Planned,
                    exit_code: None,
                    message: None,
                    allow_failure: false,
                });
                continue;
            }

            let cwd = effective_cwd.unwrap_or_else(|| opts.project_root.to_path_buf());
            let action_outcome = match run_action(
                project,
                &step.step_id,
                step.step.uses.as_deref(),
                step.step.run.as_deref(),
                &[],
                step.step.js_handler,
                false,
                step.step.timeout,
                &cwd,
                &step_env.values,
                &all_outputs,
                opts,
            ) {
                Ok(outcome) => outcome,
                Err(diag) => {
                    record_step_error(
                        job_key,
                        &step.step_id,
                        step.step.allow_failure,
                        diag,
                        &mut outcomes,
                        &mut step_results,
                        &mut had_failure,
                        &mut first_error,
                    );
                    continue;
                }
            };
            let (code, step_outputs, err_msg) = (
                action_outcome.code,
                action_outcome.outputs,
                action_outcome.message,
            );
            let outcome = if action_outcome.timed_out {
                TaskOutcome::TimedOut
            } else if action_outcome.cancelled {
                TaskOutcome::Cancelled
            } else if code == 0 {
                TaskOutcome::Succeeded
            } else {
                TaskOutcome::Failed
            };
            if !step_outputs.is_empty() {
                all_outputs.insert(step.step_id.clone(), step_outputs);
            }
            outcomes.insert(step.step_id.clone(), outcome);
            step_results.push(StepRunResult {
                job_key: job_key.clone(),
                step_id: step.step_id.clone(),
                outcome,
                exit_code: Some(code),
                message: err_msg,
                allow_failure: step.step.allow_failure,
            });
            if matches!(
                outcome,
                TaskOutcome::Failed | TaskOutcome::TimedOut | TaskOutcome::Cancelled
            ) && !step.step.allow_failure
            {
                had_failure = true;
            }
        }
    }

    if let Some(err) = first_error {
        return Err(err);
    }

    Ok(JobRunReport {
        target: plan.target.clone(),
        context: plan.context.clone(),
        steps: step_results,
    })
}

#[allow(clippy::too_many_arguments)]
fn record_step_error(
    job_key: &str,
    step_id: &str,
    allow_failure: bool,
    diag: Diagnostic,
    outcomes: &mut BTreeMap<String, TaskOutcome>,
    step_results: &mut Vec<StepRunResult>,
    had_failure: &mut bool,
    first_error: &mut Option<Diagnostic>,
) {
    outcomes.insert(step_id.to_owned(), TaskOutcome::Failed);
    step_results.push(StepRunResult {
        job_key: job_key.to_owned(),
        step_id: step_id.to_owned(),
        outcome: TaskOutcome::Failed,
        exit_code: Some(1),
        message: Some(diag.message.clone()),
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

struct ActionOutcome {
    code: i32,
    timed_out: bool,
    cancelled: bool,
    outputs: BTreeMap<String, String>,
    message: Option<String>,
}

#[derive(Clone, Copy)]
enum WaitStatus {
    Exited(i32),
    TimedOut,
    Cancelled,
}

fn spawn_and_wait(
    cmd: neotales_exec::Command,
    timeout_secs: Option<u64>,
    cancellation: &TaskCancellation,
    label: &str,
) -> Result<WaitStatus, Diagnostic> {
    let mut child = cmd.spawn().map_err(|err| {
        Diagnostic::new(
            DiagnosticCategory::Runtime,
            "VH610",
            format!("failed to start {label}: {err}"),
        )
    })?;
    let deadline = timeout_secs.map(|s| Instant::now() + Duration::from_secs(s));
    loop {
        if let Some(status) = child.try_wait().map_err(|err| {
            Diagnostic::new(
                DiagnosticCategory::Runtime,
                "VH610",
                format!("failed waiting on {label}: {err}"),
            )
        })? {
            return Ok(WaitStatus::Exited(status.code().unwrap_or(1)));
        }
        if cancellation.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(WaitStatus::Cancelled);
        }
        if deadline.is_some_and(|d| Instant::now() >= d) {
            let _ = child.kill();
            let _ = child.wait();
            return Ok(WaitStatus::TimedOut);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_status_to_outcome(wait: WaitStatus, label: &str) -> ActionOutcome {
    match wait {
        WaitStatus::Exited(code) => ActionOutcome {
            code,
            timed_out: false,
            cancelled: false,
            outputs: BTreeMap::new(),
            message: (code != 0).then(|| format!("{label} exited with status {code}")),
        },
        WaitStatus::TimedOut => ActionOutcome {
            code: 124,
            timed_out: true,
            cancelled: false,
            outputs: BTreeMap::new(),
            message: Some(format!("{label} timed out")),
        },
        WaitStatus::Cancelled => ActionOutcome {
            code: 130,
            timed_out: false,
            cancelled: true,
            outputs: BTreeMap::new(),
            message: Some(format!("{label} cancelled")),
        },
    }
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

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn run_action(
    project: &Project,
    name: &str,
    uses: Option<&str>,
    run_source: Option<&str>,
    extra_args: &[String],
    js_handler: bool,
    is_task: bool,
    timeout_secs: Option<u64>,
    cwd: &Path,
    env: &IndexMap<String, String>,
    all_outputs: &BTreeMap<String, BTreeMap<String, String>>,
    opts: &ExecutionOptions<'_>,
) -> Result<ActionOutcome, Diagnostic> {
    let runner_kind = uses.unwrap_or("portable");

    if runner_kind.eq_ignore_ascii_case("vaeljs") || js_handler {
        let js_opts = VaelJsOptions {
            project_root: cwd.to_path_buf(),
            active_context: opts.context.to_owned(),
            env: env.clone(),
            inputs: opts.inputs.clone(),
            all_outputs: all_outputs.clone(),
            redactor: opts.redactor.clone(),
            policy: opts.policy.clone(),
            stdout: opts.stdout.clone(),
            stderr: opts.stderr.clone(),
            tool_bridge: opts.tool_bridge.clone(),
            vault_bridge: opts.vault_bridge.clone(),
            inventory_bridge: opts.inventory_bridge.clone(),
            schedules: collect_project_schedules(project),
        };
        let out = if js_handler {
            if is_task {
                vaelhearth_js::run_ts_task_handler(opts.entry_path, name, js_opts)?
            } else {
                vaelhearth_js::run_ts_step_handler(opts.entry_path, name, js_opts)?
            }
        } else if let Some(src) = run_source {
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
                    name,
                    &file_src,
                    candidate.parent().unwrap_or(opts.project_root),
                    js_opts,
                )?
            } else {
                vaelhearth_js::run_inline_script(name, src, opts.project_root, js_opts)?
            }
        } else {
            return Err(Diagnostic::new(
                DiagnosticCategory::Validation,
                "VH303",
                format!("vaeljs task {name:?} has no `run` script or handler"),
            ));
        };
        return Ok(ActionOutcome {
            code: 0,
            timed_out: false,
            cancelled: false,
            outputs: out.outputs,
            message: None,
        });
    }

    let Some(script) = run_source else {
        return Err(Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH303",
            format!("task {name:?} has no `run` command"),
        ));
    };

    if runner_kind.eq_ignore_ascii_case("exec") {
        let mut tokens = neotales_args::split(script);
        tokens.extend(extra_args.iter().cloned());
        tokens.extend(opts.passthrough_args.iter().cloned());
        let Some(program) = tokens.first() else {
            return Err(Diagnostic::new(
                DiagnosticCategory::Usage,
                "VH202",
                format!("exec task {name:?} has empty command"),
            ));
        };
        let mut cmd = neotales_exec::Command::new(program)
            .args(&tokens[1..])
            .current_dir(cwd)
            .env_clear();
        for (k, v) in env {
            cmd = cmd.env(k, v);
        }
        let wait = spawn_and_wait(cmd, timeout_secs, opts.cancellation, program)?;
        return Ok(wait_status_to_outcome(wait, program));
    }

    if matches!(
        runner_kind.to_ascii_lowercase().as_str(),
        "portable" | "shell" | "vrun" | "exec-script"
    ) {
        return run_portable_script(name, script, extra_args, cwd, env, all_outputs, opts);
    }

    // Explicit script runtime via neotales-run-script.
    let arg_refs: Vec<&str> = extra_args
        .iter()
        .chain(opts.passthrough_args.iter())
        .map(String::as_str)
        .collect();
    let mut cmd = build_run_script_command(runner_kind, script, arg_refs)?;
    cmd = cmd.current_dir(cwd).env_clear();
    for (k, v) in env {
        cmd = cmd.env(k, v);
    }
    let wait = spawn_and_wait(cmd, timeout_secs, opts.cancellation, runner_kind)?;
    Ok(wait_status_to_outcome(wait, runner_kind))
}

fn run_portable_script(
    name: &str,
    script: &str,
    extra_args: &[String],
    cwd: &Path,
    env: &IndexMap<String, String>,
    all_outputs: &BTreeMap<String, BTreeMap<String, String>>,
    opts: &ExecutionOptions<'_>,
) -> Result<ActionOutcome, Diagnostic> {
    use neotales_exec_script::Value as TemplateValue;

    let inputs_map: BTreeMap<String, TemplateValue> = opts
        .inputs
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
        .data("outputs", TemplateValue::Map(outputs_map))
        .fail_fast(true);
    for a in extra_args.iter().chain(opts.passthrough_args.iter()) {
        runner = runner.arg(a);
    }

    let capture = opts.stdout.is_some() || opts.stderr.is_some();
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
        if capture {
            runner.output_file(script_path)
        } else {
            runner.run_file(script_path)
        }
    } else if capture {
        runner.output(script)
    } else {
        runner.run(script)
    }
    .map_err(|err| {
        Diagnostic::new(
            DiagnosticCategory::Runtime,
            "VH612",
            format!("portable script failed for {name:?}: {err}"),
        )
    })?;

    if capture {
        write_redacted_stream(opts.stdout.as_ref(), &output.stdout, opts.redactor);
        write_redacted_stream(opts.stderr.as_ref(), &output.stderr, opts.redactor);
    }

    let code = output.code;
    Ok(ActionOutcome {
        code,
        timed_out: false,
        cancelled: false,
        outputs: BTreeMap::new(),
        message: (code != 0).then(|| format!("portable script exited with status {code}")),
    })
}

fn write_redacted_stream(
    sink: Option<&vaelhearth_js::host::StreamSink>,
    bytes: &[u8],
    redactor: &SecretRedactor,
) {
    let Some(sink) = sink else {
        return;
    };
    if bytes.is_empty() {
        return;
    }
    let redacted = redactor.redact_text(&String::from_utf8_lossy(bytes));
    if let Ok(mut guard) = sink.lock() {
        let _ = guard.write_all(redacted.as_bytes());
        let _ = guard.flush();
    }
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
                    "unknown task runner {other:?}; expected exec, portable (`shell`/`vrun`), vaeljs, or a supported neotales-run-script runtime"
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
            vault_bridge: None,
            inventory_bridge: None,
            secret_resolver: None,
            stdout: None,
            stderr: None,
        };

        let job_plan = vaelhearth_core::plan_job(&project, "ci", "default").unwrap();
        let report = execute_job_plan(&project, &job_plan, &opts).unwrap();
        assert!(report.succeeded());
        assert_eq!(report.steps[0].outcome, TaskOutcome::Succeeded);
    }
}
