//! Desired-state configuration CLI (`vh state {list, get, set, clear, apply}`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::{Args, Subcommand};
use vael_mod_tasks::StateHostBridge;
use vaelhearth_core::{Diagnostic, DiagnosticCategory, plan_stateful_tasks};
use vaelhearth_policy::{SecretRedactor, TrustStore};
use vaelhearth_runtime::{
    ExecutionOptions, JsModulePolicyOverrides, ProjectStateStore, TaskCancellation,
    execute_task_plan, load_project_with_policy, resolve_js_module_policy,
};
use vaelhearth_tools::{OspmRegistry, ToolBridgeImpl, ToolManager};
use vaelhearth_vaults::{VaultBridgeImpl, VaultManager};

use crate::m5_cmd::ProjectInventoryBridge;
use crate::{OutputFormat, parse_kv_pairs, resolve_optional_cwd};

#[derive(Debug, Subcommand)]
pub(crate) enum StateCommands {
    /// List persisted state scopes and keys
    List {
        #[arg(long = "scope")]
        scope: Option<String>,
    },
    /// Read one key (or all keys) from a scope (`workflow/task` or `workflow/job/task`)
    Get { scope: String, key: Option<String> },
    /// Set a key under a scope (`workflow/task` or `workflow/job/task`)
    Set {
        scope: String,
        key: String,
        value: String,
        #[arg(long = "json")]
        json_value: bool,
    },
    /// Clear one scope or all persisted state scopes
    Clear {
        scope: Option<String>,
        #[arg(long = "all")]
        all: bool,
    },
    /// Plan and converge all `state: true` tasks active in the selected context
    Apply(StateApplyArgs),
}

#[derive(Debug, Args)]
pub(crate) struct StateApplyArgs {
    #[arg(short = 'E', long = "dotenv")]
    dotenv: Vec<String>,
    #[arg(short = 'e', long = "env")]
    env: Vec<String>,
    #[arg(long = "input")]
    inputs: Vec<String>,
    #[arg(long = "dry-run")]
    dry_run: bool,
    #[arg(long = "force")]
    force: bool,
    #[arg(short = 'j', long = "jobs", alias = "max-parallel")]
    max_parallel: Option<usize>,
    #[arg(long = "cwd")]
    cwd: Option<PathBuf>,
    #[arg(last = true)]
    args: Vec<String>,
}

pub(crate) struct StateCliCtx<'a> {
    pub explicit_project: Option<&'a Path>,
    pub cwd: &'a Path,
    pub active_ctx: &'a str,
    pub use_cache: bool,
    pub strict: bool,
    pub format: OutputFormat,
    pub cancellation: &'a TaskCancellation,
    pub js_overrides: &'a JsModulePolicyOverrides,
}

pub(crate) fn handle_state_cmd(
    cmd: StateCommands,
    ctx: &StateCliCtx<'_>,
) -> Result<i32, Diagnostic> {
    match cmd {
        StateCommands::List { scope } => cmd_state_list(ctx, scope.as_deref()),
        StateCommands::Get { scope, key } => cmd_state_get(ctx, &scope, key.as_deref()),
        StateCommands::Set {
            scope,
            key,
            value,
            json_value,
        } => cmd_state_set(ctx, &scope, &key, &value, json_value),
        StateCommands::Clear { scope, all } => cmd_state_clear(ctx, scope.as_deref(), all),
        StateCommands::Apply(args) => cmd_state_apply(ctx, &args),
    }
}

fn load_store(ctx: &StateCliCtx<'_>) -> Result<ProjectStateStore, Diagnostic> {
    let loaded = load_project_with_policy(
        ctx.explicit_project,
        ctx.cwd,
        Some(ctx.active_ctx),
        ctx.use_cache,
        None,
        Some(ctx.js_overrides),
    )?;
    Ok(ProjectStateStore::for_project(&loaded.discovered.root))
}

fn format_json_plain(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn cmd_state_list(ctx: &StateCliCtx<'_>, scope: Option<&str>) -> Result<i32, Diagnostic> {
    let store = load_store(ctx)?;
    if let Some(target_scope) = scope {
        let entries = store.get_all(target_scope)?;
        if ctx.format == OutputFormat::Json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "scope": target_scope,
                    "entries": entries,
                }))
                .unwrap_or_else(|_| "{}".to_owned())
            );
        } else {
            for (k, v) in &entries {
                println!("{target_scope}: {k}={}", format_json_plain(v));
            }
        }
        return Ok(0);
    }

    let all_scopes = store.list_all_scopes()?;
    if ctx.format == OutputFormat::Json {
        println!(
            "{}",
            serde_json::to_string_pretty(&all_scopes).unwrap_or_else(|_| "{}".to_owned())
        );
    } else {
        for (sc, entries) in &all_scopes {
            println!("{sc} ({} keys)", entries.len());
            for (k, v) in entries {
                println!("  {k}={}", format_json_plain(v));
            }
        }
    }
    Ok(0)
}

fn cmd_state_get(ctx: &StateCliCtx<'_>, scope: &str, key: Option<&str>) -> Result<i32, Diagnostic> {
    let store = load_store(ctx)?;
    let Some(target_key) = key else {
        return cmd_state_list(ctx, Some(scope));
    };
    let Some(val) = store.get(scope, target_key)? else {
        return Err(Diagnostic::new(
            DiagnosticCategory::NotFound,
            "VH404",
            format!("state key {target_key:?} not found in scope {scope:?}"),
        ));
    };
    if ctx.format == OutputFormat::Json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "scope": scope,
                "key": target_key,
                "value": val,
            }))
            .unwrap_or_else(|_| "{}".to_owned())
        );
    } else {
        println!("{}", format_json_plain(&val));
    }
    Ok(0)
}

fn cmd_state_set(
    ctx: &StateCliCtx<'_>,
    scope: &str,
    key: &str,
    raw_value: &str,
    parse_json: bool,
) -> Result<i32, Diagnostic> {
    let store = load_store(ctx)?;
    let value = if parse_json {
        serde_json::from_str(raw_value).map_err(|err| {
            Diagnostic::new(
                DiagnosticCategory::Usage,
                "VH204",
                format!("invalid JSON value for --json: {err}"),
            )
        })?
    } else {
        serde_json::Value::String(raw_value.to_owned())
    };
    store.set(scope, key, value.clone())?;
    if ctx.format == OutputFormat::Json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "scope": scope,
                "key": key,
                "value": value,
            }))
            .unwrap_or_else(|_| "{}".to_owned())
        );
    } else {
        println!("{scope}: {key}={}", format_json_plain(&value));
    }
    Ok(0)
}

fn cmd_state_clear(
    ctx: &StateCliCtx<'_>,
    scope: Option<&str>,
    all: bool,
) -> Result<i32, Diagnostic> {
    let store = load_store(ctx)?;
    if let Some(target_scope) = scope {
        store.clear(target_scope)?;
        if ctx.format == OutputFormat::Json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({ "cleared": [target_scope] }))
                    .unwrap_or_else(|_| "{}".to_owned())
            );
        } else {
            println!("cleared scope {target_scope}");
        }
        return Ok(0);
    }
    if all {
        let scopes = store.list_scopes()?;
        for sc in &scopes {
            store.clear(sc)?;
        }
        if ctx.format == OutputFormat::Json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({ "cleared": scopes }))
                    .unwrap_or_else(|_| "{}".to_owned())
            );
        } else {
            println!("cleared {} scope(s)", scopes.len());
        }
        return Ok(0);
    }
    Err(Diagnostic::new(
        DiagnosticCategory::Usage,
        "VH204",
        "specify a scope name or `--all` for `vh state clear`",
    ))
}

fn cmd_state_apply(ctx: &StateCliCtx<'_>, args: &StateApplyArgs) -> Result<i32, Diagnostic> {
    let loaded = load_project_with_policy(
        ctx.explicit_project,
        ctx.cwd,
        Some(ctx.active_ctx),
        ctx.use_cache,
        None,
        Some(ctx.js_overrides),
    )?;
    let overrides = parse_kv_pairs(&args.env, "--env")?;
    let inputs: BTreeMap<String, String> = parse_kv_pairs(&args.inputs, "--input")?;
    let plan = plan_stateful_tasks(&loaded.project, ctx.active_ctx)?;
    let redactor = SecretRedactor::new();
    let trust = TrustStore::new(None);
    let policy = trust.policy_for(&loaded.discovered.root, ctx.strict)?;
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
        ctx.strict,
        Arc::clone(&vault_mgr),
        redactor.clone(),
    );
    let cwd_override = resolve_optional_cwd(ctx.cwd, args.cwd.as_deref());
    let js_module_policy =
        resolve_js_module_policy(Some(&loaded.discovered.root), ctx.js_overrides);
    let exec_opts = ExecutionOptions {
        project_root: &loaded.discovered.root,
        entry_path: &loaded.discovered.entry,
        context: ctx.active_ctx,
        dry_run: args.dry_run,
        force: args.force,
        max_parallel: args.max_parallel,
        cwd_override: cwd_override.as_deref(),
        cancellation: ctx.cancellation,
        policy: &policy,
        redactor: &redactor,
        cli_dotenvs: &args.dotenv,
        cli_overrides: &overrides,
        inputs: &inputs,
        passthrough_args: &args.args,
        tool_bin_dirs: &tool_bins,
        tool_bridge: Some(tool_bridge),
        ospm_bridge: Some(Arc::new(OspmRegistry::new())),
        state_bridge: Some(Arc::new(ProjectStateStore::for_project(
            &loaded.discovered.root,
        ))),
        state_scope_prefix: None,
        vault_bridge: Some(vault_bridge),
        inventory_bridge: Some(inv_bridge),
        secret_resolver: Some(&resolver),
        js_module_policy,
        stdout: None,
        stderr: None,
    };
    let report = execute_task_plan(&loaded.project, &plan, &exec_opts)?;
    if ctx.format == OutputFormat::Json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_default()
        );
    }
    Ok(if report.succeeded() { 0 } else { 6 })
}
