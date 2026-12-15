//! Milestone 4 CLI handlers: `shell`, `config`, `workspace`, `export`, and `cache`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};
use indexmap::IndexMap;
use neotales_env::{EnvDiff, Shell};
use serde::Serialize;
use vaelhearth_config::{ENTRY_FILENAMES, ExportFormat, export_project};
use vaelhearth_core::{Diagnostic, DiagnosticCategory, PathOperation};
use vaelhearth_policy::{SecretRedactor, should_redact_key};
use vaelhearth_runtime::{
    JsModulePolicyOverrides, clear_eval_cache, eval_cache_status, load_project,
    load_project_with_policy, resolve_environment_with_managed_env, validate_project,
};
use vaelhearth_tools::vaelget::{current_target_os, resolve_vaelget_project_env};
use vaelhearth_tools::{ToolManager, default_data_home, shims};
use vaelhearth_vaults::VaultManager;

use crate::OutputFormat;

#[derive(Debug, Subcommand)]
pub(crate) enum ShellCommands {
    /// Emit shell export/unset statements for activating or deactivating the environment
    Activate {
        /// Target shell (`bash`, `zsh`, `fish`, `powershell`, or `nushell`)
        shell: String,
        /// Optional project file or directory path
        path: Option<PathBuf>,
        /// Emit deactivation diff reversing the project's environment changes
        #[arg(long = "deactivate")]
        deactivate: bool,
        /// Enable directory-aware PATH switching for interactive shell hooks
        #[arg(long = "hook")]
        hook: bool,
    },
    /// Print a shell hook script (`bash`, `zsh`, `fish`, `powershell`, or `nushell`)
    /// that automatically updates tool PATHs as you change directories
    Hook {
        /// Target shell (`bash`, `zsh`, `fish`, `powershell`, or `nushell`)
        shell: String,
        /// Also prepend `$VAELHEARTH_DATA_HOME/shims` to `PATH`
        #[arg(long = "shims")]
        shims: bool,
    },
}

#[derive(Debug, Args)]
pub(crate) struct ConfigScopeArgs {
    #[arg(long = "global")]
    pub global: bool,
    #[arg(long = "local")]
    pub local: bool,
}

#[derive(Debug, Subcommand)]
pub(crate) enum ConfigCommands {
    /// List configuration key/value pairs
    List(ConfigScopeArgs),
    /// Get a configuration value by key
    Get {
        #[command(flatten)]
        scope: ConfigScopeArgs,
        key: String,
    },
    /// Set a configuration key to a value
    Set {
        #[command(flatten)]
        scope: ConfigScopeArgs,
        key: String,
        value: String,
    },
    /// Remove a configuration key
    Unset {
        #[command(flatten)]
        scope: ConfigScopeArgs,
        key: String,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum WorkspaceCommands {
    /// Discover and list workspace member projects
    List { path: Option<PathBuf> },
}

#[derive(Debug, Args)]
pub(crate) struct ExportArgs {
    /// Target export format (`yaml`, `json`, `toml`, or `dotenv`)
    #[arg(long = "kind", alias = "to", default_value = "yaml")]
    pub kind: String,
    /// Optional output path (writes to stdout when omitted)
    #[arg(short = 'o', long = "out")]
    pub out: Option<PathBuf>,
    /// Optional project file or directory path
    pub path: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, Subcommand)]
pub(crate) enum CacheCommands {
    /// Show `.vaelenv.ts` static evaluation cache location, entry count, and bytes
    Status,
    /// Clear all cached `.vaelenv.ts` static evaluation entries
    Clear,
}

#[derive(Debug, Serialize)]
struct WorkspaceListReport {
    schema_version: u32,
    root: String,
    members: Vec<WorkspaceMemberEntry>,
}

#[derive(Debug, Serialize)]
struct WorkspaceMemberEntry {
    name: String,
    path: String,
    entry: String,
    tasks: usize,
    jobs: usize,
    valid: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

pub(crate) fn handle_shell_cmd(
    explicit_project: Option<&Path>,
    cwd: &Path,
    active_ctx: &str,
    use_cache: bool,
    sub: ShellCommands,
) -> Result<i32, Diagnostic> {
    match sub {
        ShellCommands::Hook { shell, shims } => cmd_shell_hook(&shell, shims),
        ShellCommands::Activate {
            shell,
            path,
            deactivate,
            hook,
        } => cmd_shell_activate(
            explicit_project,
            cwd,
            active_ctx,
            use_cache,
            &shell,
            path.as_deref(),
            deactivate,
            hook,
        ),
    }
}

fn parse_shell_name(shell: &str) -> Result<Shell, Diagnostic> {
    let lower = shell.to_ascii_lowercase();
    let normalized = match lower.as_str() {
        "pwsh" => "powershell",
        "nu" => "nushell",
        other => other,
    };
    Shell::parse(normalized).ok_or_else(|| {
        Diagnostic::new(
            DiagnosticCategory::Usage,
            "VH203",
            format!(
                "unsupported shell {shell:?}; expected bash, zsh, fish, pwsh, powershell, or nushell"
            ),
        )
    })
}

fn cmd_shell_hook(shell: &str, include_shims: bool) -> Result<i32, Diagnostic> {
    let parsed_shell = parse_shell_name(shell)?;
    let mut out = String::new();
    if include_shims {
        let shims_path = shims::shims_dir(&default_data_home());
        let mut diff = EnvDiff::new();
        diff.path_prepend("PATH", shims_path.to_string_lossy().into_owned())
            .map_err(|e| Diagnostic::new(DiagnosticCategory::Validation, "VH360", e.to_string()))?;
        out.push_str(&diff.render(parsed_shell));
    }
    let hook_snippet = match parsed_shell {
        Shell::Sh => {
            return Err(Diagnostic::new(
                DiagnosticCategory::Usage,
                "VH203",
                "directory hooks are not supported for plain `sh`; use bash, zsh, fish, powershell, or nushell (or use `--shims`)",
            ));
        }
        Shell::Bash => concat!(
            "_vh_hook() {\n",
            "  local prev=$?\n",
            "  eval \"$(vh shell activate bash --hook 2>/dev/null)\"\n",
            "  return $prev\n",
            "}\n",
            "if [[ \";${PROMPT_COMMAND:-};\" != *\";_vh_hook;\"* ]]; then\n",
            "  PROMPT_COMMAND=\"_vh_hook${PROMPT_COMMAND:+;$PROMPT_COMMAND}\"\n",
            "fi\n",
        ),
        Shell::Zsh => concat!(
            "_vh_hook() {\n",
            "  eval \"$(vh shell activate zsh --hook 2>/dev/null)\"\n",
            "}\n",
            "autoload -Uz add-zsh-hook\n",
            "add-zsh-hook chpwd _vh_hook\n",
            "_vh_hook\n",
        ),
        Shell::Fish => concat!(
            "function _vh_hook --on-variable PWD\n",
            "  vh shell activate fish --hook 2>/dev/null | source\n",
            "end\n",
            "_vh_hook\n",
        ),
        Shell::PowerShell => concat!(
            "$script:_vhLastDir = ''\n",
            "$function:_vhOrigPrompt = $function:prompt\n",
            "function prompt {\n",
            "  if ($PWD.Path -ne $script:_vhLastDir) {\n",
            "    $script:_vhLastDir = $PWD.Path\n",
            "    $hookOut = (& vh shell activate powershell --hook 2>$null | Out-String)\n",
            "    if ($hookOut) { Invoke-Expression $hookOut }\n",
            "  }\n",
            "  & $function:_vhOrigPrompt\n",
            "}\n",
        ),
        Shell::Nushell => concat!(
            "$env.config = ($env.config | upsert hooks.env_change.PWD ($env.config.hooks.env_change.PWD? | default [] | append {\n",
            "  condition: { |before, after| $before != $after }\n",
            "  code: { |before, after| vh shell activate nushell --hook | lines | each { |l| nu -c $l } | ignore }\n",
            "}))\n",
        ),
    };
    out.push_str(hook_snippet);
    print!("{out}");
    Ok(0)
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn cmd_shell_activate(
    explicit_project: Option<&Path>,
    cwd: &Path,
    active_ctx: &str,
    use_cache: bool,
    shell: &str,
    path: Option<&Path>,
    deactivate: bool,
    hook: bool,
) -> Result<i32, Diagnostic> {
    let parsed_shell = parse_shell_name(shell)?;
    let explicit = path.or(explicit_project);
    let loaded = match load_project(explicit, cwd, Some(active_ctx), use_cache, None) {
        Ok(proj) => Some(proj),
        Err(_) if hook => None,
        Err(diag) => return Err(diag),
    };

    if hook {
        let prev_joined = std::env::var("__VH_PREV_TOOL_PATHS").unwrap_or_default();
        let prev_dirs: Vec<PathBuf> = if prev_joined.is_empty() {
            Vec::new()
        } else {
            std::env::split_paths(&prev_joined).collect()
        };
        let prev_managed_raw = std::env::var("__VH_PREV_MANAGED_ENV").unwrap_or_default();
        let prev_managed_env: BTreeMap<String, Option<String>> = if prev_managed_raw.is_empty() {
            BTreeMap::new()
        } else {
            serde_json::from_str::<BTreeMap<String, Option<String>>>(&prev_managed_raw)
                .unwrap_or_default()
                .into_iter()
                .filter(|(k, _)| is_allowed_hook_env_key(k))
                .collect()
        };

        let current_env: BTreeMap<String, String> = std::env::vars().collect();
        let current_path =
            lookup_env_value(&current_env, "PATH").map_or_default(|(_, v)| v.clone());
        let cleaned_parts: Vec<PathBuf> = std::env::split_paths(&current_path)
            .filter(|entry| !prev_dirs.iter().any(|p| p == entry))
            .collect();

        let mut cleaned_env = current_env.clone();
        remove_env_case_aware(&mut cleaned_env, "__VH_PREV_TOOL_PATHS");
        remove_env_case_aware(&mut cleaned_env, "__VH_PREV_MANAGED_ENV");
        for (key, prior_opt) in &prev_managed_env {
            if key.eq_ignore_ascii_case("PATH") {
                continue;
            }
            match prior_opt {
                Some(old) => set_env_case_aware(&mut cleaned_env, key, old.clone()),
                None => remove_env_case_aware(&mut cleaned_env, key),
            }
        }
        if let Ok(cleaned_path) = std::env::join_paths(&cleaned_parts) {
            set_env_case_aware(
                &mut cleaned_env,
                "PATH",
                cleaned_path.to_string_lossy().into_owned(),
            );
        }

        let mut next_managed_overrides: BTreeMap<String, String> = BTreeMap::new();
        let mut next_added = Vec::new();
        if let Some(ref loaded_proj) = loaded {
            let vget_env = resolve_vaelget_project_env(&loaded_proj.discovered.root, &cleaned_env)?;
            let vget_overrides = vget_env.apply_to_env(&cleaned_env, current_target_os());

            let mut expansion_env: BTreeMap<String, String> = cleaned_env
                .iter()
                .filter(|(k, _)| !should_redact_key(k))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            for (k, v) in vget_overrides {
                if !is_allowed_hook_env_key(&k) {
                    continue;
                }
                if !should_redact_key(&k) {
                    set_env_case_aware(&mut expansion_env, &k, v.clone());
                }
                set_env_case_aware(&mut next_managed_overrides, &k, v);
            }

            for entry in &loaded_proj.project.environment {
                if entry.secret
                    || should_redact_key(&entry.key)
                    || entry.value.starts_with("nv://")
                    || !is_allowed_hook_env_key(&entry.key)
                {
                    continue;
                }
                let expanded = neotales_env::expand_with(&entry.value, |var| {
                    if should_redact_key(var) {
                        None
                    } else {
                        lookup_env_value(&expansion_env, var).map(|(_, v)| v.as_str())
                    }
                })
                .map_err(|err| {
                    Diagnostic::new(
                        DiagnosticCategory::Validation,
                        "VH122",
                        format!("environment interpolation failed: {err}"),
                    )
                    .at(entry.source.clone())
                })?;
                set_env_case_aware(&mut expansion_env, &entry.key, expanded.clone());
                set_env_case_aware(&mut next_managed_overrides, &entry.key, expanded);
            }

            next_managed_overrides
                .retain(|k, v| lookup_env_value(&cleaned_env, k).map(|(_, old)| old) != Some(v));

            let push_unique_path = |list: &mut Vec<PathBuf>, p: PathBuf| {
                if !list.contains(&p) {
                    list.push(p);
                }
            };
            for dir in &vget_env.path_entries {
                push_unique_path(&mut next_added, dir.clone());
            }
            let tool_mgr = ToolManager::new(&loaded_proj.discovered.root, None);
            for dir in tool_mgr.activated_bin_dirs(&loaded_proj.project) {
                push_unique_path(&mut next_added, PathBuf::from(dir));
            }
            for op in &loaded_proj.project.path {
                if op.filter().matches(std::env::consts::OS, active_ctx)
                    && let PathOperation::Prepend { path: p, .. } = op
                {
                    push_unique_path(&mut next_added, PathBuf::from(p));
                }
            }
        }

        let mut next_prev_managed: BTreeMap<String, Option<String>> = BTreeMap::new();
        for key in next_managed_overrides.keys() {
            let prior = lookup_env_value(&cleaned_env, key).map(|(_, v)| v.clone());
            next_prev_managed.insert(key.clone(), prior);
        }

        let mut diff = EnvDiff::new();
        for (key, prior_opt) in &prev_managed_env {
            if key.eq_ignore_ascii_case("PATH")
                || contains_env_case_aware(&next_managed_overrides, key)
            {
                continue;
            }
            match prior_opt {
                Some(old) => {
                    if lookup_env_value(&current_env, key).map(|(_, v)| v) != Some(old) {
                        diff.set(key, old).map_err(|e| {
                            Diagnostic::new(DiagnosticCategory::Validation, "VH360", e.to_string())
                        })?;
                    }
                }
                None => {
                    if lookup_env_value(&current_env, key).is_some() {
                        diff.unset(key).map_err(|e| {
                            Diagnostic::new(DiagnosticCategory::Validation, "VH360", e.to_string())
                        })?;
                    }
                }
            }
        }
        for (key, val) in &next_managed_overrides {
            if lookup_env_value(&current_env, key).map(|(_, v)| v) != Some(val) {
                diff.set(key, val).map_err(|e| {
                    Diagnostic::new(DiagnosticCategory::Validation, "VH360", e.to_string())
                })?;
            }
        }

        if next_prev_managed.is_empty() {
            if !prev_managed_raw.is_empty() {
                diff.unset("__VH_PREV_MANAGED_ENV").map_err(|e| {
                    Diagnostic::new(DiagnosticCategory::Validation, "VH360", e.to_string())
                })?;
            }
        } else {
            let serialized = serde_json::to_string(&next_prev_managed).map_err(|e| {
                Diagnostic::new(DiagnosticCategory::Internal, "VH701", e.to_string())
            })?;
            if serialized != prev_managed_raw {
                diff.set("__VH_PREV_MANAGED_ENV", serialized).map_err(|e| {
                    Diagnostic::new(DiagnosticCategory::Validation, "VH360", e.to_string())
                })?;
            }
        }

        let mut new_path_parts = next_added.clone();
        new_path_parts.extend(cleaned_parts);
        if let Ok(joined_path) = std::env::join_paths(&new_path_parts) {
            let next_path_str = joined_path.to_string_lossy().into_owned();
            if next_path_str != current_path {
                diff.set("PATH", next_path_str).map_err(|e| {
                    Diagnostic::new(DiagnosticCategory::Validation, "VH360", e.to_string())
                })?;
            }
        }
        if next_added.is_empty() {
            if !prev_joined.is_empty() {
                diff.unset("__VH_PREV_TOOL_PATHS").map_err(|e| {
                    Diagnostic::new(DiagnosticCategory::Validation, "VH360", e.to_string())
                })?;
            }
        } else if let Ok(joined_prev) = std::env::join_paths(&next_added) {
            let joined_prev_str = joined_prev.to_string_lossy().into_owned();
            if joined_prev_str != prev_joined {
                diff.set("__VH_PREV_TOOL_PATHS", joined_prev_str)
                    .map_err(|e| {
                        Diagnostic::new(DiagnosticCategory::Validation, "VH360", e.to_string())
                    })?;
            }
        }
        print!("{}", diff.render(parsed_shell));
        return Ok(0);
    }

    let loaded = loaded.expect("non-hook errors returned early");
    let redactor = SecretRedactor::new();
    let base_env: BTreeMap<String, String> = std::env::vars().collect();
    let vget_env = resolve_vaelget_project_env(&loaded.discovered.root, &base_env)?;
    let vget_overrides = vget_env.apply_to_env(&base_env, current_target_os());
    let tool_mgr = ToolManager::new(&loaded.discovered.root, None);
    let tool_bins = merge_bin_dirs(
        &vget_env.path_entries,
        tool_mgr.activated_bin_dirs(&loaded.project),
    );
    let vault_mgr = VaultManager::from_project(&loaded.discovered.root, &loaded.project)?;
    let secret_fn = |uri: &str| vault_mgr.get_uri(uri, &redactor);
    let resolved = resolve_environment_with_managed_env(
        &loaded.project,
        &loaded.discovered.root,
        std::env::consts::OS,
        active_ctx,
        &[],
        &IndexMap::new(),
        &[],
        &BTreeMap::new(),
        &tool_bins,
        &redactor,
        Some(&secret_fn),
        &vget_overrides,
    )?;

    let mut baseline: IndexMap<String, String> = IndexMap::new();
    for (k, v) in std::env::vars() {
        let key = if cfg!(windows) && k.eq_ignore_ascii_case("PATH") {
            "PATH".to_owned()
        } else {
            k
        };
        baseline.insert(key, v);
    }
    let mut diff = EnvDiff::new();
    for (k, v) in &resolved.values {
        if k.eq_ignore_ascii_case("PATH") {
            continue;
        }
        let (baseline_key, baseline_val) = if cfg!(windows) {
            baseline
                .iter()
                .find(|(bk, _)| bk.eq_ignore_ascii_case(k))
                .map_or((k.as_str(), None), |(bk, bv)| (bk.as_str(), Some(bv)))
        } else {
            (k.as_str(), baseline.get(k))
        };
        if baseline_val != Some(v) {
            diff.set(baseline_key, v).map_err(|e| {
                Diagnostic::new(DiagnosticCategory::Validation, "VH360", e.to_string())
            })?;
        }
    }
    for op in &loaded.project.path {
        match op {
            PathOperation::Prepend { path: p, .. } => {
                diff.path_prepend("PATH", p).map_err(|e| {
                    Diagnostic::new(DiagnosticCategory::Validation, "VH360", e.to_string())
                })?;
            }
            PathOperation::Append { path: p, .. } => {
                diff.path_append("PATH", p).map_err(|e| {
                    Diagnostic::new(DiagnosticCategory::Validation, "VH360", e.to_string())
                })?;
            }
        }
    }
    for dir in tool_bins.iter().rev() {
        diff.path_prepend("PATH", dir)
            .map_err(|e| Diagnostic::new(DiagnosticCategory::Validation, "VH360", e.to_string()))?;
    }

    let rendered = if deactivate {
        diff.reverse(&baseline).render(parsed_shell)
    } else {
        diff.render(parsed_shell)
    };
    print!("{rendered}");
    Ok(0)
}

fn merge_bin_dirs(vget_paths: &[PathBuf], tool_bins: Vec<String>) -> Vec<String> {
    let mut out = Vec::with_capacity(vget_paths.len() + tool_bins.len());
    for dir in vget_paths {
        let s = dir.to_string_lossy().into_owned();
        if !out.contains(&s) {
            out.push(s);
        }
    }
    for dir in tool_bins {
        if !out.contains(&dir) {
            out.push(dir);
        }
    }
    out
}

fn is_allowed_hook_env_key(key: &str) -> bool {
    let mut chars = key.bytes();
    let valid_ident = matches!(chars.next(), Some(b) if b.is_ascii_alphabetic() || b == b'_')
        && chars.all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if !valid_ident {
        return false;
    }
    let upper = key.to_ascii_uppercase();
    if upper.starts_with("__VH_PREV_") {
        return false;
    }
    vaelget_core::validate_env_key(&upper).is_ok()
}

fn lookup_env_value<'a>(
    env: &'a BTreeMap<String, String>,
    key: &str,
) -> Option<(&'a String, &'a String)> {
    lookup_env_value_with(env, key, cfg!(windows))
}

fn lookup_env_value_with<'a>(
    env: &'a BTreeMap<String, String>,
    key: &str,
    case_insensitive: bool,
) -> Option<(&'a String, &'a String)> {
    if let Some(pair) = env.get_key_value(key) {
        return Some(pair);
    }
    if case_insensitive {
        return env.iter().find(|(k, _)| k.eq_ignore_ascii_case(key));
    }
    None
}

fn contains_env_case_aware(env: &BTreeMap<String, String>, key: &str) -> bool {
    lookup_env_value(env, key).is_some()
}

fn set_env_case_aware(env: &mut BTreeMap<String, String>, key: &str, value: String) {
    set_env_case_aware_with(env, key, value, cfg!(windows));
}

fn set_env_case_aware_with(
    env: &mut BTreeMap<String, String>,
    key: &str,
    value: String,
    case_insensitive: bool,
) {
    if case_insensitive
        && let Some(existing_key) = env.keys().find(|k| k.eq_ignore_ascii_case(key)).cloned()
    {
        env.insert(existing_key, value);
        return;
    }
    env.insert(key.to_owned(), value);
}

fn remove_env_case_aware(env: &mut BTreeMap<String, String>, key: &str) {
    if cfg!(windows) {
        let keys: Vec<String> = env
            .keys()
            .filter(|k| k.eq_ignore_ascii_case(key))
            .cloned()
            .collect();
        for k in keys {
            env.remove(&k);
        }
    } else {
        env.remove(key);
    }
}

pub(crate) fn handle_config_cmd(
    explicit_project: Option<&Path>,
    cwd: &Path,
    format: OutputFormat,
    sub: ConfigCommands,
) -> Result<i32, Diagnostic> {
    match sub {
        ConfigCommands::List(scope) => {
            let path = resolve_config_path(&scope, explicit_project, cwd)?;
            let flat = flatten_toml(&read_toml_table(&path)?);
            if format == OutputFormat::Json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&flat).unwrap_or_default()
                );
            } else {
                for (k, v) in flat {
                    println!("{k}={v}");
                }
            }
            Ok(0)
        }
        ConfigCommands::Get { scope, key } => {
            let path = resolve_config_path(&scope, explicit_project, cwd)?;
            let table = read_toml_table(&path)?;
            let val = get_toml_key(&table, &key).ok_or_else(|| {
                Diagnostic::new(
                    DiagnosticCategory::NotFound,
                    "VH404",
                    format!("config key {key:?} not set in {}", path.display()),
                )
            })?;
            let text = toml_value_to_string(val);
            if format == OutputFormat::Json {
                println!("{}", serde_json::json!({ "key": key, "value": text }));
            } else {
                println!("{text}");
            }
            Ok(0)
        }
        ConfigCommands::Set { scope, key, value } => {
            let path = resolve_config_path(&scope, explicit_project, cwd)?;
            let mut table = read_toml_table(&path)?;
            set_toml_key(&mut table, &key, toml::Value::String(value.clone()))?;
            write_toml_atomic(&path, &table)?;
            if format == OutputFormat::Json {
                println!(
                    "{}",
                    serde_json::json!({ "path": path.display().to_string(), "key": key, "value": value })
                );
            } else {
                println!("set {key} in {}", path.display());
            }
            Ok(0)
        }
        ConfigCommands::Unset { scope, key } => {
            let path = resolve_config_path(&scope, explicit_project, cwd)?;
            let mut table = read_toml_table(&path)?;
            let removed = unset_toml_key(&mut table, &key);
            if removed {
                write_toml_atomic(&path, &table)?;
            }
            if format == OutputFormat::Json {
                println!(
                    "{}",
                    serde_json::json!({ "path": path.display().to_string(), "key": key, "removed": removed })
                );
            } else if removed {
                println!("unset {key} in {}", path.display());
            } else {
                println!("{key} was not set");
            }
            Ok(0)
        }
    }
}

pub(crate) fn handle_workspace_cmd(
    explicit_project: Option<&Path>,
    cwd: &Path,
    active_ctx: &str,
    use_cache: bool,
    format: OutputFormat,
    sub: WorkspaceCommands,
) -> Result<i32, Diagnostic> {
    let WorkspaceCommands::List { path } = sub;
    let explicit = path.as_deref().or(explicit_project);
    let loaded = load_project(explicit, cwd, Some(active_ctx), use_cache, None)?;
    let root = &loaded.discovered.root;
    let excludes = collect_excluded_paths(root, &loaded.project.workspace.exclude)?;
    let member_dirs = collect_member_dirs(root, &loaded.project.workspace.members, &excludes)?;

    let mut members = Vec::new();
    for dir in member_dirs {
        let name = dir
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("member")
            .to_owned();
        let rel = dir
            .strip_prefix(root)
            .unwrap_or(&dir)
            .to_string_lossy()
            .into_owned();
        let Some(entry_path) = ENTRY_FILENAMES
            .iter()
            .map(|f| dir.join(f))
            .find(|p| p.is_file())
        else {
            continue;
        };
        let member_entry =
            match load_project(Some(&entry_path), &dir, Some(active_ctx), use_cache, None) {
                Ok(member) => {
                    let valid = validate_project(&member.project, active_ctx).valid;
                    WorkspaceMemberEntry {
                        name,
                        path: rel,
                        entry: entry_path.to_string_lossy().into_owned(),
                        tasks: member.project.tasks.len(),
                        jobs: member.project.jobs.len(),
                        valid,
                        error: None,
                    }
                }
                Err(err) => WorkspaceMemberEntry {
                    name,
                    path: rel,
                    entry: entry_path.to_string_lossy().into_owned(),
                    tasks: 0,
                    jobs: 0,
                    valid: false,
                    error: Some(err.message),
                },
            };
        members.push(member_entry);
    }

    let report = WorkspaceListReport {
        schema_version: 1,
        root: root.to_string_lossy().into_owned(),
        members,
    };
    if format == OutputFormat::Json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_default()
        );
    } else {
        for m in &report.members {
            println!(
                "{:<18} {} (tasks={}, jobs={})",
                m.name, m.path, m.tasks, m.jobs
            );
        }
    }
    Ok(0)
}

pub(crate) fn handle_export_cmd(
    explicit_project: Option<&Path>,
    cwd: &Path,
    active_ctx: &str,
    use_cache: bool,
    js_overrides: &JsModulePolicyOverrides,
    args: &ExportArgs,
) -> Result<i32, Diagnostic> {
    let explicit = args.path.as_deref().or(explicit_project);
    let loaded = load_project_with_policy(
        explicit,
        cwd,
        Some(active_ctx),
        use_cache,
        None,
        Some(js_overrides),
    )?;
    let fmt = ExportFormat::parse(&args.kind)?;
    let rendered = export_project(&loaded.project, fmt)?;
    if let Some(out_path) = &args.out {
        let dest = if out_path.is_absolute() {
            out_path.clone()
        } else {
            cwd.join(out_path)
        };
        write_bytes_atomic(&dest, rendered.as_bytes())?;
    } else {
        print!("{rendered}");
    }
    Ok(0)
}

pub(crate) fn handle_cache_cmd(
    format: OutputFormat,
    sub: CacheCommands,
) -> Result<i32, Diagnostic> {
    match sub {
        CacheCommands::Status => {
            let status = eval_cache_status(None);
            if format == OutputFormat::Json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&status).unwrap_or_default()
                );
            } else {
                println!(
                    "dir: {}\nentries: {}\ntotal_bytes: {}",
                    status.dir, status.entries, status.total_bytes
                );
            }
            Ok(0)
        }
        CacheCommands::Clear => {
            let removed = clear_eval_cache(None)?;
            if format == OutputFormat::Json {
                println!("{}", serde_json::json!({ "removed": removed }));
            } else {
                println!("cleared {removed} cached evaluation file(s)");
            }
            Ok(0)
        }
    }
}

fn collect_excluded_paths(
    root: &Path,
    patterns: &[String],
) -> Result<BTreeSet<PathBuf>, Diagnostic> {
    let mut set = BTreeSet::new();
    for pat in patterns {
        let full = root.join(pat).to_string_lossy().into_owned();
        let paths = glob::glob(&full).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Validation,
                "VH361",
                format!("invalid workspace exclude glob {pat:?}: {e}"),
            )
        })?;
        for matched in paths.flatten() {
            if let Ok(canon) = std::fs::canonicalize(&matched) {
                set.insert(canon);
            }
            set.insert(matched);
        }
    }
    Ok(set)
}

fn collect_member_dirs(
    root: &Path,
    patterns: &[String],
    excludes: &BTreeSet<PathBuf>,
) -> Result<Vec<PathBuf>, Diagnostic> {
    let mut seen = BTreeSet::new();
    let mut dirs = Vec::new();
    for pat in patterns {
        let full = root.join(pat).to_string_lossy().into_owned();
        let paths = glob::glob(&full).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Validation,
                "VH361",
                format!("invalid workspace member glob {pat:?}: {e}"),
            )
        })?;
        for matched in paths.flatten() {
            let candidate = if matched.is_file() {
                matched.parent().unwrap_or(root).to_path_buf()
            } else {
                matched
            };
            if !candidate.is_dir() {
                continue;
            }
            let canon = std::fs::canonicalize(&candidate).unwrap_or_else(|_| candidate.clone());
            if excludes.contains(&canon) || excludes.contains(&candidate) {
                continue;
            }
            if seen.insert(canon) {
                dirs.push(candidate);
            }
        }
    }
    dirs.sort();
    Ok(dirs)
}

fn global_config_path() -> PathBuf {
    let base = std::env::var_os("VAELHEARTH_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))
        .unwrap_or_else(|| std::env::temp_dir().join("vaelhearth-config"));
    base.join("vaelhearth").join("config.toml")
}

fn resolve_config_path(
    scope: &ConfigScopeArgs,
    explicit_project: Option<&Path>,
    cwd: &Path,
) -> Result<PathBuf, Diagnostic> {
    if scope.global && scope.local {
        return Err(Diagnostic::new(
            DiagnosticCategory::Usage,
            "VH202",
            "cannot pass both --global and --local",
        ));
    }
    if scope.global {
        return Ok(global_config_path());
    }
    let root = match load_project(explicit_project, cwd, None, false, None) {
        Ok(loaded) => loaded.discovered.root,
        Err(_) => cwd.to_path_buf(),
    };
    Ok(root.join(".vaelenv.local.toml"))
}

fn read_toml_table(path: &Path) -> Result<toml::Table, Diagnostic> {
    if !path.is_file() {
        return Ok(toml::Table::new());
    }
    let raw = std::fs::read_to_string(path).map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Runtime,
            "VH631",
            format!("failed to read config {}: {e}", path.display()),
        )
    })?;
    if raw.trim().is_empty() {
        return Ok(toml::Table::new());
    }
    toml::from_str(&raw).map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH120",
            format!("invalid TOML in {}: {e}", path.display()),
        )
    })
}

fn write_toml_atomic(path: &Path, table: &toml::Table) -> Result<(), Diagnostic> {
    let rendered = toml::to_string_pretty(table).map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Internal,
            "VH702",
            format!("failed to serialize TOML config: {e}"),
        )
    })?;
    write_bytes_atomic(path, rendered.as_bytes())
}

fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<(), Diagnostic> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Runtime,
                "VH630",
                format!("failed to create directory {}: {e}", parent.display()),
            )
        })?;
    }
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let tmp = parent.join(format!(
        ".{}.tmp-{}",
        path.file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("vaelhearth"),
        std::process::id()
    ));
    std::fs::write(&tmp, bytes).map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Runtime,
            "VH631",
            format!("failed to write temp file {}: {e}", tmp.display()),
        )
    })?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        Diagnostic::new(
            DiagnosticCategory::Runtime,
            "VH631",
            format!("failed to finalize {}: {e}", path.display()),
        )
    })
}

fn flatten_toml(table: &toml::Table) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    flatten_into("", table, &mut out);
    out
}

fn flatten_into(prefix: &str, table: &toml::Table, out: &mut BTreeMap<String, String>) {
    for (k, v) in table {
        let full = if prefix.is_empty() {
            k.clone()
        } else {
            format!("{prefix}.{k}")
        };
        if let toml::Value::Table(sub) = v {
            flatten_into(&full, sub, out);
        } else {
            out.insert(full, toml_value_to_string(v));
        }
    }
}

fn get_toml_key<'a>(table: &'a toml::Table, key: &str) -> Option<&'a toml::Value> {
    let parts: Vec<&str> = key.split('.').collect();
    let mut cur = table;
    for (i, part) in parts.iter().enumerate() {
        let val = cur.get(*part)?;
        if i + 1 == parts.len() {
            return Some(val);
        }
        cur = val.as_table()?;
    }
    None
}

fn set_toml_key(table: &mut toml::Table, key: &str, val: toml::Value) -> Result<(), Diagnostic> {
    let parts: Vec<&str> = key.split('.').collect();
    if parts.iter().any(|p| p.is_empty()) {
        return Err(Diagnostic::new(
            DiagnosticCategory::Usage,
            "VH204",
            format!("invalid config key {key:?}"),
        ));
    }
    let mut cur = table;
    for part in &parts[..parts.len() - 1] {
        cur = cur
            .entry((*part).to_owned())
            .or_insert_with(|| toml::Value::Table(toml::Table::new()))
            .as_table_mut()
            .ok_or_else(|| {
                Diagnostic::new(
                    DiagnosticCategory::Validation,
                    "VH362",
                    format!("config path conflict at {part:?}"),
                )
            })?;
    }
    cur.insert(parts[parts.len() - 1].to_owned(), val);
    Ok(())
}

fn unset_toml_key(table: &mut toml::Table, key: &str) -> bool {
    let parts: Vec<&str> = key.split('.').collect();
    let mut cur = table;
    for part in &parts[..parts.len() - 1] {
        let Some(next) = cur.get_mut(*part).and_then(toml::Value::as_table_mut) else {
            return false;
        };
        cur = next;
    }
    cur.remove(parts[parts.len() - 1]).is_some()
}

fn toml_value_to_string(v: &toml::Value) -> String {
    match v {
        toml::Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_env_key_filter_rejects_blocked_internal_and_invalid_keys() {
        assert!(is_allowed_hook_env_key("JAVA_HOME"));
        assert!(is_allowed_hook_env_key("Java_Home"));
        assert!(!is_allowed_hook_env_key("BAD-KEY"));
        assert!(!is_allowed_hook_env_key("1BAD"));
        assert!(!is_allowed_hook_env_key(""));
        assert!(!is_allowed_hook_env_key("PATH"));
        assert!(!is_allowed_hook_env_key("Path"));
        assert!(!is_allowed_hook_env_key("LD_PRELOAD"));
        assert!(!is_allowed_hook_env_key("ld_library_path"));
        assert!(!is_allowed_hook_env_key("DYLD_INSERT_LIBRARIES"));
        assert!(!is_allowed_hook_env_key("PROMPT_COMMAND"));
        assert!(!is_allowed_hook_env_key("prompt_command"));
        assert!(!is_allowed_hook_env_key("BASH_ENV"));
        assert!(!is_allowed_hook_env_key("NODE_OPTIONS"));
        assert!(!is_allowed_hook_env_key("GIT_SSH_COMMAND"));
        assert!(!is_allowed_hook_env_key("__VH_PREV_MANAGED_ENV"));
        assert!(!is_allowed_hook_env_key("__vh_prev_tool_paths"));
    }

    #[test]
    fn windows_case_insensitive_env_helpers_override_in_place() {
        let mut overrides = BTreeMap::new();
        set_env_case_aware_with(&mut overrides, "Java_Home", r"C:\vpkg\jdk".to_owned(), true);
        set_env_case_aware_with(&mut overrides, "JAVA_HOME", r"C:\proj\jdk".to_owned(), true);

        assert_eq!(overrides.len(), 1);
        assert_eq!(
            lookup_env_value_with(&overrides, "java_home", true)
                .map(|(k, v)| (k.as_str(), v.as_str())),
            Some(("Java_Home", r"C:\proj\jdk"))
        );
        assert!(!overrides.contains_key("JAVA_HOME"));
    }
}
