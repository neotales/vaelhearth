//! Task DAG and ordered Job execution across `exec`, `portable`, `vaeljs`,
//! and explicit script runtimes.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use indexmap::IndexMap;
use serde::Serialize;
use vaelhearth_core::{
    Diagnostic, DiagnosticCategory, PlannedJob, PlannedTask, PredicateContext, Project,
    TaskOutcome, evaluate_predicate,
};
use vaelhearth_js::{ToolHostBridge, VaelJsOptions, VaultHostBridge};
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
}

/// Summary report returned after executing a planned task DAG.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct TaskRunReport {
    pub target: String,
    pub context: String,
    pub tasks: Vec<TaskRunResult>,
}

impl TaskRunReport {
    /// Returns true if no task failed, timed out, or was cancelled.
    #[must_use]
    pub fn succeeded(&self) -> bool {
        self.tasks.iter().all(|t| {
            matches!(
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
}

/// Summary report returned after executing a planned job pipeline.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct JobRunReport {
    pub target: String,
    pub context: String,
    pub steps: Vec<StepRunResult>,
}

impl JobRunReport {
    /// Returns true if all steps succeeded, planned, or skipped cleanly.
    #[must_use]
    pub fn succeeded(&self) -> bool {
        self.steps.iter().all(|s| {
            matches!(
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

    for node in &plan.order {
        if opts.cancellation.is_cancelled() {
            results.push(TaskRunResult {
                name: node.key.clone(),
                outcome: TaskOutcome::Cancelled,
                exit_code: Some(130),
                message: Some("cancelled".to_owned()),
                outputs: BTreeMap::new(),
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

        let should_run = match (&node.definition.if_condition, &node.definition.force) {
            (Some(cond), Some(force_cond)) => {
                evaluate_predicate(cond, &pred_ctx)? || evaluate_predicate(force_cond, &pred_ctx)?
            }
            (Some(cond), None) => evaluate_predicate(cond, &pred_ctx)?,
            (None, Some(_) | None) => true,
        };

        if !should_run {
            results.push(TaskRunResult {
                name: node.key.clone(),
                outcome: TaskOutcome::Skipped,
                exit_code: Some(0),
                message: Some("skipped by condition".to_owned()),
                outputs: BTreeMap::new(),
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

        let cwd = resolve_cwd(opts.project_root, action.cwd.as_deref());
        let outcome = run_action(
            &node.key,
            action.uses.as_deref(),
            action.run.as_deref(),
            &action.args,
            action.js_handler,
            true,
            &cwd,
            &resolved.values,
            &all_outputs,
            opts,
        )?;
        let (code, task_outputs, err_msg) = (outcome.code, outcome.outputs, outcome.message);

        let outcome = if code == 0 {
            TaskOutcome::Succeeded
        } else {
            TaskOutcome::Failed
        };
        if !task_outputs.is_empty() {
            all_outputs.insert(node.key.clone(), task_outputs.clone());
        }
        outcomes.insert(node.key.clone(), outcome);
        results.push(TaskRunResult {
            name: node.key.clone(),
            outcome,
            exit_code: Some(code),
            message: err_msg,
            outputs: task_outputs,
        });

        if outcome == TaskOutcome::Failed {
            break;
        }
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

        if let Some(cond) = &job.if_condition {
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
                    });
                }
                continue;
            }
        }

        for step in plan.steps.iter().filter(|s| &s.job_key == job_key) {
            if opts.cancellation.is_cancelled() {
                step_results.push(StepRunResult {
                    job_key: job_key.clone(),
                    step_id: step.step_id.clone(),
                    outcome: TaskOutcome::Cancelled,
                    exit_code: Some(130),
                    message: Some("cancelled".to_owned()),
                });
                break;
            }

            if let Some(task_name) = &step.step.task {
                let task_plan = vaelhearth_core::plan_task(project, task_name, &plan.context)?;
                let task_report = execute_task_plan(project, &task_plan, opts)?;
                let ok = task_report.succeeded();
                let last_code = task_report.tasks.last().and_then(|t| t.exit_code);
                for tr in task_report.tasks {
                    if !tr.outputs.is_empty() {
                        all_outputs.insert(tr.name.clone(), tr.outputs);
                    }
                    outcomes.insert(tr.name, tr.outcome);
                }
                step_results.push(StepRunResult {
                    job_key: job_key.clone(),
                    step_id: step.step_id.clone(),
                    outcome: if opts.dry_run {
                        TaskOutcome::Planned
                    } else if ok {
                        TaskOutcome::Succeeded
                    } else {
                        TaskOutcome::Failed
                    },
                    exit_code: last_code,
                    message: None,
                });
                if !ok {
                    return Ok(JobRunReport {
                        target: plan.target.clone(),
                        context: plan.context.clone(),
                        steps: step_results,
                    });
                }
                continue;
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
            let should_run = match (&step.step.if_condition, &step.step.force) {
                (Some(c), Some(f)) => {
                    evaluate_predicate(c, &pred_ctx)? || evaluate_predicate(f, &pred_ctx)?
                }
                (Some(c), None) => evaluate_predicate(c, &pred_ctx)?,
                (None, _) => true,
            };
            if !should_run {
                step_results.push(StepRunResult {
                    job_key: job_key.clone(),
                    step_id: step.step_id.clone(),
                    outcome: TaskOutcome::Skipped,
                    exit_code: Some(0),
                    message: Some("skipped by condition".to_owned()),
                });
                continue;
            }

            if opts.dry_run {
                step_results.push(StepRunResult {
                    job_key: job_key.clone(),
                    step_id: step.step_id.clone(),
                    outcome: TaskOutcome::Planned,
                    exit_code: None,
                    message: None,
                });
                continue;
            }

            let cwd_rel = step.step.cwd.as_deref().or(job.cwd.as_deref());
            let cwd = resolve_cwd(opts.project_root, cwd_rel);
            let outcome = run_action(
                &step.step_id,
                step.step.uses.as_deref(),
                step.step.run.as_deref(),
                &[],
                step.step.js_handler,
                false,
                &cwd,
                &step_env.values,
                &all_outputs,
                opts,
            )?;
            let (code, step_outputs, err_msg) = (outcome.code, outcome.outputs, outcome.message);
            let outcome = if code == 0 {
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
            });
            if outcome == TaskOutcome::Failed {
                return Ok(JobRunReport {
                    target: plan.target.clone(),
                    context: plan.context.clone(),
                    steps: step_results,
                });
            }
        }
    }

    Ok(JobRunReport {
        target: plan.target.clone(),
        context: plan.context.clone(),
        steps: step_results,
    })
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
    outputs: BTreeMap<String, String>,
    message: Option<String>,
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

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn run_action(
    name: &str,
    uses: Option<&str>,
    run_source: Option<&str>,
    extra_args: &[String],
    js_handler: bool,
    is_task: bool,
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
        let code = execute_ad_hoc(&tokens, cwd, env)?;
        let msg = if code == 0 {
            None
        } else {
            Some(format!("command exited with status {code}"))
        };
        return Ok(ActionOutcome {
            code,
            outputs: BTreeMap::new(),
            message: msg,
        });
    }

    if runner_kind.eq_ignore_ascii_case("portable") {
        let mut runner = neotales_exec_script::Runner::new()
            .current_dir(cwd)
            .env_clear()
            .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .fail_fast(true);
        for a in extra_args.iter().chain(opts.passthrough_args.iter()) {
            runner = runner.arg(a);
        }
        let output = runner.run(script).map_err(|err| {
            Diagnostic::new(
                DiagnosticCategory::Runtime,
                "VH612",
                format!("portable script failed for {name:?}: {err}"),
            )
        })?;
        let code = output.code;
        let msg = if code == 0 {
            None
        } else {
            Some(format!("portable script exited with status {code}"))
        };
        return Ok(ActionOutcome {
            code,
            outputs: BTreeMap::new(),
            message: msg,
        });
    }

    // Explicit script runtime via neotales-run-script.
    let arg_refs: Vec<&str> = extra_args
        .iter()
        .chain(opts.passthrough_args.iter())
        .map(String::as_str)
        .collect();
    let mut cmd = match runner_kind.to_ascii_lowercase().as_str() {
        "bash" => neotales_run_script::bash::script(script, arg_refs),
        "sh" => neotales_run_script::sh::script(script, arg_refs),
        "zsh" => neotales_run_script::zsh::script(script, arg_refs),
        "python" | "python3" => neotales_run_script::python::script(script, arg_refs),
        "pwsh" => neotales_run_script::pwsh::script(script, arg_refs),
        "powershell" => neotales_run_script::powershell::script(script, arg_refs),
        "node" => neotales_run_script::node::script(script, arg_refs),
        "deno" => neotales_run_script::deno::script(script, arg_refs),
        "bun" => neotales_run_script::bun::script(script, arg_refs),
        "ruby" => neotales_run_script::ruby::script(script, arg_refs),
        "go" | "golang" => neotales_run_script::golang::script(script, arg_refs)
            .map_err(|e| Diagnostic::new(DiagnosticCategory::Runtime, "VH613", e.to_string()))?,
        other => {
            return Err(Diagnostic::new(
                DiagnosticCategory::Validation,
                "VH311",
                format!(
                    "unknown task runner {other:?}; expected exec, portable, vaeljs, or a supported script runtime"
                ),
            ));
        }
    };
    cmd = cmd.current_dir(cwd).env_clear();
    for (k, v) in env {
        cmd = cmd.env(k, v);
    }
    let status = cmd.status().map_err(|err| {
        Diagnostic::new(
            DiagnosticCategory::Runtime,
            "VH614",
            format!("failed to start {runner_kind} runner for {name:?}: {err}"),
        )
    })?;
    let code = status.code().unwrap_or(1);
    let msg = if code == 0 {
        None
    } else {
        Some(format!("{runner_kind} exited with status {code}"))
    };
    Ok(ActionOutcome {
        code,
        outputs: BTreeMap::new(),
        message: msg,
    })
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
