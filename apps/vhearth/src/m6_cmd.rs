//! Milestone 6 CLI handlers: `vh schedule {list, validate, next, run, export}`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::Subcommand;
use serde::Serialize;
use vaelhearth_core::{
    CronExpr, Diagnostic, DiagnosticCategory, ScheduleExportTarget, ScheduleSpec, ScheduledRun,
    plan_job, plan_task, render_schedule_export,
};
use vaelhearth_policy::{SecretRedactor, TrustStore};
use vaelhearth_runtime::{
    ExecutionOptions, JsModulePolicyOverrides, LoadedProject, ProjectStateStore, TaskCancellation,
    execute_job_plan, execute_task_plan, load_project_with_policy, resolve_js_module_policy,
};
use vaelhearth_tools::{OspmRegistry, ToolBridgeImpl, ToolManager};
use vaelhearth_vaults::{VaultBridgeImpl, VaultManager};

use crate::OutputFormat;
use crate::m5_cmd::ProjectInventoryBridge;

#[derive(Debug, Subcommand)]
pub(crate) enum ScheduleCommands {
    /// List scheduled tasks and jobs declared on the project
    List,
    /// Validate all cron expressions attached to tasks and jobs
    Validate,
    /// Compute upcoming UTC run timestamps for a scheduled task or job
    Next {
        target: String,
        #[arg(long = "count", default_value_t = 5)]
        count: usize,
    },
    /// Execute scheduled targets in foreground
    Run {
        target: Option<String>,
        #[arg(long = "once")]
        once: bool,
        #[arg(long = "max-runs", default_value_t = 1)]
        max_runs: usize,
        #[arg(long = "dry-run")]
        dry_run: bool,
    },
    /// Export OS scheduler definitions (`systemd`, `cron`, `launchd`, or `taskscheduler`)
    Export {
        #[arg(long = "target")]
        target: String,
        #[arg(short = 'o', long = "out")]
        out: Option<PathBuf>,
    },
}

pub(crate) struct ScheduleCtx<'a> {
    pub explicit_project: Option<&'a Path>,
    pub cwd: &'a Path,
    pub active_ctx: &'a str,
    pub use_cache: bool,
    pub strict_trust: bool,
    pub format: OutputFormat,
    pub cancellation: &'a TaskCancellation,
    pub js_overrides: &'a JsModulePolicyOverrides,
}

#[derive(Debug, Serialize)]
struct ScheduleListReport {
    schema_version: u32,
    schedules: Vec<ScheduleListItem>,
}

#[derive(Debug, Clone, Serialize)]
struct ScheduleListItem {
    name: String,
    kind: String,
    cron: String,
    timezone: Option<String>,
    enabled: bool,
}

#[derive(Debug, Serialize)]
struct ScheduleNextReport {
    target: String,
    cron: String,
    runs: Vec<ScheduledRun>,
}

pub(crate) fn handle_schedule_cmd(
    ctx: &ScheduleCtx<'_>,
    sub: ScheduleCommands,
) -> Result<i32, Diagnostic> {
    let loaded = load_project_with_policy(
        ctx.explicit_project,
        ctx.cwd,
        Some(ctx.active_ctx),
        ctx.use_cache,
        None,
        Some(ctx.js_overrides),
    )?;
    let entries = collect_schedules(&loaded.project);

    match sub {
        ScheduleCommands::List => Ok(cmd_schedule_list(&entries, ctx.format)),
        ScheduleCommands::Validate => Ok(cmd_schedule_validate(&entries, ctx.format)),
        ScheduleCommands::Next { target, count } => {
            cmd_schedule_next(&entries, &target, count, ctx.format)
        }
        ScheduleCommands::Run {
            target,
            once,
            max_runs,
            dry_run,
        } => {
            let ticks = if once { 1 } else { max_runs.max(1) };
            cmd_schedule_run(ctx, &loaded, &entries, target.as_deref(), ticks, dry_run)
        }
        ScheduleCommands::Export { target, out } => {
            cmd_schedule_export(&loaded, &entries, ctx.cwd, &target, out.as_deref())
        }
    }
}

fn cmd_schedule_list(entries: &[(ScheduleListItem, ScheduleSpec)], format: OutputFormat) -> i32 {
    let report = ScheduleListReport {
        schema_version: 1,
        schedules: entries.iter().map(|(item, _)| item.clone()).collect(),
    };
    if format == OutputFormat::Json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_default()
        );
    } else {
        for item in &report.schedules {
            println!(
                "{:<18} {:<5} {:<18} enabled={}",
                item.name, item.kind, item.cron, item.enabled
            );
        }
    }
    0
}

fn cmd_schedule_validate(
    entries: &[(ScheduleListItem, ScheduleSpec)],
    format: OutputFormat,
) -> i32 {
    let mut errors = Vec::new();
    for (item, spec) in entries {
        if let Err(err) = CronExpr::parse(&spec.cron) {
            errors.push((item.name.clone(), err));
        }
    }
    if format == OutputFormat::Json {
        let diags: Vec<_> = errors.iter().map(|(_, d)| d).collect();
        println!(
            "{}",
            serde_json::json!({ "valid": errors.is_empty(), "diagnostics": diags })
        );
    } else if errors.is_empty() {
        println!("validated {} schedule(s)", entries.len());
    } else {
        for (name, diag) in &errors {
            eprintln!("vh: {name}: {diag}");
        }
    }
    if errors.is_empty() { 0 } else { 3 }
}

fn cmd_schedule_next(
    entries: &[(ScheduleListItem, ScheduleSpec)],
    target: &str,
    count: usize,
    format: OutputFormat,
) -> Result<i32, Diagnostic> {
    let (item, spec) = entries
        .iter()
        .find(|(item, _)| item.name == target)
        .ok_or_else(|| {
            Diagnostic::new(
                DiagnosticCategory::NotFound,
                "VH404",
                format!("no schedule defined for {target:?}"),
            )
        })?;
    let expr = CronExpr::parse(&spec.cron)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let runs = expr.next_runs(now, count);
    let out = ScheduleNextReport {
        target: item.name.clone(),
        cron: item.cron.clone(),
        runs,
    };
    if format == OutputFormat::Json {
        println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
    } else {
        for r in &out.runs {
            println!("{} ({})", r.utc_rfc3339, r.unix_seconds);
        }
    }
    Ok(0)
}

fn cmd_schedule_run(
    ctx: &ScheduleCtx<'_>,
    loaded: &LoadedProject,
    entries: &[(ScheduleListItem, ScheduleSpec)],
    target: Option<&str>,
    ticks: usize,
    dry_run: bool,
) -> Result<i32, Diagnostic> {
    let selected: Vec<_> = entries
        .iter()
        .filter(|(item, _)| item.enabled && target.is_none_or(|t| t == item.name))
        .collect();
    if selected.is_empty() {
        return Err(Diagnostic::new(
            DiagnosticCategory::NotFound,
            "VH404",
            "no enabled scheduled tasks or jobs matched",
        ));
    }
    let trust = TrustStore::new(None);
    let policy = trust.policy_for(&loaded.discovered.root, ctx.strict_trust)?;
    let redactor = SecretRedactor::new();
    let tool_mgr = ToolManager::new(&loaded.discovered.root, None);
    let tool_bins = tool_mgr.activated_bin_dirs(&loaded.project);
    let tool_bridge = ToolBridgeImpl::new(tool_mgr, loaded.project.clone(), policy.clone());
    let vault_mgr = Arc::new(VaultManager::from_project(
        &loaded.discovered.root,
        &loaded.project,
    )?);
    let resolver = |uri: &str| vault_mgr.get_uri(uri, &redactor);
    let vault_bridge =
        VaultBridgeImpl::new(Arc::clone(&vault_mgr), redactor.clone(), policy.clone());
    let inv_bridge = ProjectInventoryBridge::new(
        loaded.discovered.root.clone(),
        loaded.project.clone(),
        trust,
        ctx.strict_trust,
        Arc::clone(&vault_mgr),
        redactor.clone(),
    );

    let js_module_policy =
        resolve_js_module_policy(Some(&loaded.discovered.root), ctx.js_overrides);
    let mut ran = Vec::new();
    for _ in 0..ticks {
        for (item, spec) in &selected {
            let inputs = BTreeMap::new();
            let cli_env = spec.env.clone().into_iter().collect();
            let exec_opts = ExecutionOptions {
                project_root: &loaded.discovered.root,
                entry_path: &loaded.discovered.entry,
                context: ctx.active_ctx,
                dry_run,
                force: false,
                max_parallel: None,
                cwd_override: None,
                cancellation: ctx.cancellation,
                policy: &policy,
                redactor: &redactor,
                cli_dotenvs: &[],
                cli_overrides: &cli_env,
                inputs: &inputs,
                passthrough_args: &spec.args,
                tool_bin_dirs: &tool_bins,
                tool_bridge: Some(Arc::clone(&tool_bridge) as _),
                ospm_bridge: Some(Arc::new(OspmRegistry::new())),
                state_bridge: Some(Arc::new(ProjectStateStore::for_project(
                    &loaded.discovered.root,
                ))),
                state_scope_prefix: None,
                vault_bridge: Some(Arc::clone(&vault_bridge) as _),
                inventory_bridge: Some(Arc::clone(&inv_bridge) as _),
                secret_resolver: Some(&resolver),
                js_module_policy: js_module_policy.clone(),
                stdout: None,
                stderr: None,
            };
            let ok = if item.kind == "job" {
                let plan = plan_job(&loaded.project, &item.name, ctx.active_ctx)?;
                execute_job_plan(&loaded.project, &plan, &exec_opts)?.succeeded()
            } else {
                let plan = plan_task(&loaded.project, &item.name, ctx.active_ctx)?;
                execute_task_plan(&loaded.project, &plan, &exec_opts)?.succeeded()
            };
            ran.push(serde_json::json!({
                "target": item.name,
                "kind": item.kind,
                "succeeded": ok,
            }));
            if !ok {
                if ctx.format == OutputFormat::Json {
                    println!("{}", serde_json::to_string_pretty(&ran).unwrap_or_default());
                }
                return Ok(6);
            }
        }
    }
    if ctx.format == OutputFormat::Json {
        println!("{}", serde_json::to_string_pretty(&ran).unwrap_or_default());
    } else {
        for r in &ran {
            println!("ran {} ({})", r["target"], r["kind"]);
        }
    }
    Ok(0)
}

fn cmd_schedule_export(
    loaded: &LoadedProject,
    entries: &[(ScheduleListItem, ScheduleSpec)],
    cwd: &Path,
    target: &str,
    out: Option<&Path>,
) -> Result<i32, Diagnostic> {
    let export_target = ScheduleExportTarget::parse(target)?;
    let mut blocks = Vec::new();
    for (item, spec) in entries {
        blocks.push(render_schedule_export(
            &item.name,
            item.kind == "job",
            spec,
            &loaded.discovered.root,
            export_target,
        )?);
    }
    let combined = blocks.join("\n");
    if let Some(dest) = out {
        let resolved = if dest.is_absolute() {
            dest.to_path_buf()
        } else {
            cwd.join(dest)
        };
        if let Some(parent) = resolved.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| {
                Diagnostic::new(
                    DiagnosticCategory::Runtime,
                    "VH630",
                    format!("failed to create export dir {}: {e}", parent.display()),
                )
            })?;
        }
        std::fs::write(&resolved, &combined).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Runtime,
                "VH631",
                format!(
                    "failed to write schedule export {}: {e}",
                    resolved.display()
                ),
            )
        })?;
    } else {
        print!("{combined}");
    }
    Ok(0)
}

fn collect_schedules(project: &vaelhearth_core::Project) -> Vec<(ScheduleListItem, ScheduleSpec)> {
    let mut out = Vec::new();
    for (name, task) in &project.tasks {
        if let Some(spec) = &task.schedule {
            out.push((
                ScheduleListItem {
                    name: name.clone(),
                    kind: "task".to_owned(),
                    cron: spec.cron.clone(),
                    timezone: spec.timezone.clone(),
                    enabled: spec.enabled,
                },
                spec.clone(),
            ));
        }
    }
    for (name, job) in &project.jobs {
        if let Some(spec) = &job.schedule {
            out.push((
                ScheduleListItem {
                    name: name.clone(),
                    kind: "job".to_owned(),
                    cron: spec.cron.clone(),
                    timezone: spec.timezone.clone(),
                    enabled: spec.enabled,
                },
                spec.clone(),
            ));
        }
    }
    out
}
