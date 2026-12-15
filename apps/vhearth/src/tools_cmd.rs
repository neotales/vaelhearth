//! CLI handlers for `vh tool`, `vh runtime`, `vh use`, and `vh self use`.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};
use indexmap::IndexMap;
use vaelhearth_core::{
    Diagnostic, DiagnosticCategory, Project, SourceSpan, ToolDeclaration, ToolTarget,
};
use vaelhearth_policy::{CapabilityPolicy, SecretRedactor};
use vaelhearth_runtime::{load_project, resolve_environment_with_managed_env};
use vaelhearth_tools::vaelget::{current_target_os, resolve_vaelget_project_env};
use vaelhearth_tools::{RuntimeManager, ToolInstallOutcome, ToolManager, default_data_home, shims};

use crate::OutputFormat;

#[derive(Debug, Args)]
pub(crate) struct ToolUseArgs {
    pub id: String,
    #[arg(long = "version")]
    pub version: Option<String>,
    #[arg(long = "provider")]
    pub provider: Option<String>,
    #[arg(long = "target")]
    pub target: Option<String>,
    #[arg(long = "repo")]
    pub repo: Option<String>,
    #[arg(long = "asset-pattern")]
    pub asset_pattern: Option<String>,
    #[arg(long = "archive-format")]
    pub asset_format: Option<String>,
    #[arg(long = "url")]
    pub url: Option<String>,
    #[arg(long = "sha256")]
    pub sha256: Option<String>,
    #[arg(long = "bin")]
    pub bins: Vec<String>,
    #[arg(long = "global")]
    pub global: bool,
    #[arg(long = "locked")]
    pub locked: bool,
}

#[derive(Debug, Subcommand)]
pub(crate) enum ToolCommands {
    /// Preview declared tool installation plan and target triple
    Plan,
    /// Write `vaelenv.lock` for declared tools
    Lock,
    /// Verify installed receipted tools against declared specs and lockfile
    Verify,
    /// Install declared tools (optionally only one tool id)
    Install {
        #[arg(long = "locked")]
        locked: bool,
        id: Option<String>,
    },
    /// List installed receipted tools
    List,
    /// Resolve executable path of a binary from active receipted tools
    Which { binary: String },
    /// Show installation directory of an installed receipted tool
    Where { id: String },
    /// Install and activate a tool imperatively
    Use(ToolUseArgs),
    /// Remove an installed tool (or one version)
    Remove {
        id: String,
        #[arg(long = "version")]
        version: Option<String>,
    },
    /// Refresh lockfile and reinstall declared tools
    Update { id: Option<String> },
    /// Pin an installed tool globally
    Pin {
        id: String,
        #[arg(long = "version")]
        version: Option<String>,
    },
    /// Unpin a globally pinned tool
    Unpin {
        id: String,
        #[arg(long = "version")]
        version: Option<String>,
    },
    /// Purge all managed tools and shims in `VAELHEARTH_DATA_HOME`
    Purge,
    /// Remove unpinned tools not declared by the active project
    Cleanup,
    /// Rebuild multi-call shims in `$VAELHEARTH_DATA_HOME/shims`
    Reshim,
    /// Resolve and execute a managed tool binary for the active directory
    Exec {
        binary: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum RuntimeCommands {
    /// List known managed/native runtimes and availability
    List,
    /// Locate a native runtime binary
    Where { name: String },
}

pub(crate) fn handle_tool_cmd(
    explicit_project: Option<&Path>,
    cwd: &Path,
    active_ctx: &str,
    use_cache: bool,
    format: OutputFormat,
    sub: ToolCommands,
) -> Result<i32, Diagnostic> {
    match sub {
        ToolCommands::Plan => cmd_tool_plan(explicit_project, cwd, active_ctx, use_cache, format),
        ToolCommands::Lock => cmd_tool_lock(explicit_project, cwd, active_ctx, use_cache, format),
        ToolCommands::Verify => {
            cmd_tool_verify(explicit_project, cwd, active_ctx, use_cache, format)
        }
        ToolCommands::Install { locked, id } => cmd_tool_install(
            explicit_project,
            cwd,
            active_ctx,
            use_cache,
            format,
            locked,
            id.as_deref(),
        ),
        ToolCommands::List => Ok(cmd_tool_list(cwd, format)),
        ToolCommands::Which { binary } => cmd_tool_which(
            explicit_project,
            cwd,
            active_ctx,
            use_cache,
            format,
            &binary,
        ),
        ToolCommands::Where { id } => cmd_tool_where(cwd, format, &id),
        ToolCommands::Use(args) => {
            handle_tool_use(explicit_project, cwd, active_ctx, use_cache, format, &args)
        }
        ToolCommands::Remove { id, version } => {
            let mgr = ToolManager::new(cwd, None);
            let removed = mgr.remove(&id, version.as_deref())?;
            maybe_reshim(&mgr);
            if format == OutputFormat::Json {
                println!("{}", serde_json::json!({ "id": id, "removed": removed }));
            } else {
                println!("removed {removed} version(s) of {id}");
            }
            Ok(0)
        }
        ToolCommands::Update { id } => cmd_tool_update(
            explicit_project,
            cwd,
            active_ctx,
            use_cache,
            format,
            id.as_deref(),
        ),
        ToolCommands::Pin { id, version } => {
            cmd_tool_pin(cwd, format, &id, version.as_deref(), true)
        }
        ToolCommands::Unpin { id, version } => {
            cmd_tool_pin(cwd, format, &id, version.as_deref(), false)
        }
        ToolCommands::Purge => {
            let purged = ToolManager::new(cwd, None).purge()?;
            if format == OutputFormat::Json {
                println!("{}", serde_json::json!({ "purged": purged }));
            } else {
                println!("purged {purged} tool installation(s)");
            }
            Ok(0)
        }
        ToolCommands::Cleanup => {
            let loaded = load_project(explicit_project, cwd, Some(active_ctx), use_cache, None)?;
            let mgr = ToolManager::new(&loaded.discovered.root, None);
            let removed = mgr.cleanup(&loaded.project)?;
            maybe_reshim(&mgr);
            if format == OutputFormat::Json {
                println!("{}", serde_json::json!({ "removed": removed }));
            } else {
                println!("cleaned up {removed} unused tool(s)");
            }
            Ok(0)
        }
        ToolCommands::Reshim => cmd_tool_reshim(cwd, format),
        ToolCommands::Exec { binary, args } => {
            let raw: Vec<OsString> = args.into_iter().map(OsString::from).collect();
            Ok(exec_shim_binary(&binary, &raw))
        }
    }
}

fn cmd_tool_pin(
    cwd: &Path,
    format: OutputFormat,
    id: &str,
    version: Option<&str>,
    pinned: bool,
) -> Result<i32, Diagnostic> {
    ToolManager::new(cwd, None).set_pinned(id, version, pinned)?;
    if format == OutputFormat::Json {
        println!("{}", serde_json::json!({ "id": id, "pinned": pinned }));
    } else if pinned {
        println!("pinned {id}");
    } else {
        println!("unpinned {id}");
    }
    Ok(0)
}

fn cmd_tool_plan(
    explicit_project: Option<&Path>,
    cwd: &Path,
    active_ctx: &str,
    use_cache: bool,
    format: OutputFormat,
) -> Result<i32, Diagnostic> {
    let loaded = load_project(explicit_project, cwd, Some(active_ctx), use_cache, None)?;
    let plan = ToolManager::new(&loaded.discovered.root, None).plan(&loaded.project);
    if format == OutputFormat::Json {
        println!(
            "{}",
            serde_json::to_string_pretty(&plan).unwrap_or_default()
        );
    } else {
        for entry in plan {
            let status = if entry.skipped {
                "skipped"
            } else if entry.installed {
                "installed"
            } else {
                "missing"
            };
            let target_str = entry.install_target.map_or("auto", ToolTarget::as_str);
            println!(
                "{}@{} [provider={}, target={}] ({}) [{}]",
                entry.id, entry.version, entry.provider, target_str, entry.target, status
            );
        }
    }
    Ok(0)
}

fn cmd_tool_lock(
    explicit_project: Option<&Path>,
    cwd: &Path,
    active_ctx: &str,
    use_cache: bool,
    format: OutputFormat,
) -> Result<i32, Diagnostic> {
    let loaded = load_project(explicit_project, cwd, Some(active_ctx), use_cache, None)?;
    let mgr = ToolManager::new(&loaded.discovered.root, None);
    let lock = mgr.lock(&loaded.project)?;
    if format == OutputFormat::Json {
        println!(
            "{}",
            serde_json::to_string_pretty(&lock).unwrap_or_default()
        );
    } else {
        println!(
            "locked {} tool(s) -> {}",
            lock.tools.len(),
            mgr.lockfile_path().display()
        );
    }
    Ok(0)
}

fn cmd_tool_verify(
    explicit_project: Option<&Path>,
    cwd: &Path,
    active_ctx: &str,
    use_cache: bool,
    format: OutputFormat,
) -> Result<i32, Diagnostic> {
    let loaded = load_project(explicit_project, cwd, Some(active_ctx), use_cache, None)?;
    let results = ToolManager::new(&loaded.discovered.root, None).verify(&loaded.project)?;
    let all_ok = results.iter().all(|r| r.ok);
    if format == OutputFormat::Json {
        println!(
            "{}",
            serde_json::to_string_pretty(&results).unwrap_or_default()
        );
    } else {
        for r in &results {
            let badge = if r.ok { "ok" } else { "FAIL" };
            println!("{}@{}: {} ({})", r.id, r.version, badge, r.reason);
        }
    }
    Ok(if all_ok { 0 } else { 6 })
}

fn cmd_tool_install(
    explicit_project: Option<&Path>,
    cwd: &Path,
    active_ctx: &str,
    use_cache: bool,
    format: OutputFormat,
    locked: bool,
    id: Option<&str>,
) -> Result<i32, Diagnostic> {
    let loaded = load_project(explicit_project, cwd, Some(active_ctx), use_cache, None)?;
    let mgr = ToolManager::new(&loaded.discovered.root, None);
    let policy = CapabilityPolicy::AllowAll;
    let outcomes = install_selected(&mgr, &loaded.project, locked, id, &policy)?;
    maybe_reshim(&mgr);
    if format == OutputFormat::Json {
        println!(
            "{}",
            serde_json::to_string_pretty(&outcomes).unwrap_or_default()
        );
    } else {
        for o in outcomes {
            match o {
                ToolInstallOutcome::Installed(r) => {
                    println!("installed {}@{} -> {}", r.id, r.version, r.bin_dir);
                }
                ToolInstallOutcome::Skipped {
                    id,
                    provider,
                    reason,
                } => println!("skipped {id} ({provider}): {reason}"),
            }
        }
    }
    Ok(0)
}

fn cmd_tool_update(
    explicit_project: Option<&Path>,
    cwd: &Path,
    active_ctx: &str,
    use_cache: bool,
    format: OutputFormat,
    id: Option<&str>,
) -> Result<i32, Diagnostic> {
    let loaded = load_project(explicit_project, cwd, Some(active_ctx), use_cache, None)?;
    let mgr = ToolManager::new(&loaded.discovered.root, None);
    let policy = CapabilityPolicy::AllowAll;
    let _ = mgr.lock(&loaded.project)?;
    let outcomes = install_selected(&mgr, &loaded.project, false, id, &policy)?;
    maybe_reshim(&mgr);
    if format == OutputFormat::Json {
        println!(
            "{}",
            serde_json::to_string_pretty(&outcomes).unwrap_or_default()
        );
    } else {
        for o in outcomes {
            match o {
                ToolInstallOutcome::Installed(r) => {
                    println!("updated {}@{} -> {}", r.id, r.version, r.bin_dir);
                }
                ToolInstallOutcome::Skipped {
                    id,
                    provider,
                    reason,
                } => println!("skipped {id} ({provider}): {reason}"),
            }
        }
    }
    Ok(0)
}

fn install_selected(
    mgr: &ToolManager,
    project: &Project,
    locked: bool,
    id: Option<&str>,
    policy: &CapabilityPolicy,
) -> Result<Vec<ToolInstallOutcome>, Diagnostic> {
    if let Some(target_id) = id {
        let decl = project
            .tools
            .iter()
            .find(|t| t.id == target_id)
            .cloned()
            .ok_or_else(|| {
                Diagnostic::new(
                    DiagnosticCategory::NotFound,
                    "VH404",
                    format!("tool {target_id:?} is not declared in this project"),
                )
            })?;
        Ok(vec![mgr.install_one(&decl, locked, policy)?])
    } else {
        mgr.install(project, locked, policy)
    }
}

fn cmd_tool_list(cwd: &Path, format: OutputFormat) -> i32 {
    let items = ToolManager::new(cwd, None).list();
    if format == OutputFormat::Json {
        println!(
            "{}",
            serde_json::to_string_pretty(&items).unwrap_or_default()
        );
    } else {
        for item in items {
            let pin = if item.pinned { " [pinned]" } else { "" };
            let prov = item.provider.as_deref().unwrap_or("archive");
            println!(
                "{}@{} [{prov}/{}] -> {}{}",
                item.id,
                item.version,
                item.target.as_str(),
                item.bin_dir,
                pin
            );
        }
    }
    0
}

fn cmd_tool_which(
    explicit_project: Option<&Path>,
    cwd: &Path,
    active_ctx: &str,
    use_cache: bool,
    format: OutputFormat,
    binary: &str,
) -> Result<i32, Diagnostic> {
    let (root, project) = try_project_or_empty(explicit_project, cwd, active_ctx, use_cache);
    let found = ToolManager::new(root, None)
        .which(&project, binary)
        .ok_or_else(|| {
            Diagnostic::new(
                DiagnosticCategory::NotFound,
                "VH404",
                format!("binary {binary:?} not found in active managed tools"),
            )
        })?;
    let path_str = found.to_string_lossy().into_owned();
    if format == OutputFormat::Json {
        println!(
            "{}",
            serde_json::json!({ "binary": binary, "path": path_str })
        );
    } else {
        println!("{path_str}");
    }
    Ok(0)
}

fn cmd_tool_where(cwd: &Path, format: OutputFormat, id: &str) -> Result<i32, Diagnostic> {
    let found = ToolManager::new(cwd, None).where_tool(id).ok_or_else(|| {
        Diagnostic::new(
            DiagnosticCategory::NotFound,
            "VH404",
            format!("tool {id:?} is not installed"),
        )
    })?;
    let path_str = found.to_string_lossy().into_owned();
    if format == OutputFormat::Json {
        println!("{}", serde_json::json!({ "id": id, "path": path_str }));
    } else {
        println!("{path_str}");
    }
    Ok(0)
}

pub(crate) fn handle_tool_use(
    explicit_project: Option<&Path>,
    cwd: &Path,
    active_ctx: &str,
    use_cache: bool,
    format: OutputFormat,
    args: &ToolUseArgs,
) -> Result<i32, Diagnostic> {
    let (root, project) = try_project_or_empty(explicit_project, cwd, active_ctx, use_cache);
    let explicit_target = match args.target.as_deref() {
        Some(t) => Some(ToolTarget::parse(t)?),
        None if args.global => Some(ToolTarget::User),
        None => None,
    };
    let declared = project.tools.iter().find(|t| t.id == args.id);
    let mut decl = declared.cloned().unwrap_or_else(|| ToolDeclaration {
        id: args.id.clone(),
        target: explicit_target,
        source: SourceSpan::default(),
        ..ToolDeclaration::default()
    });
    if let Some(v) = &args.version {
        decl.version = Some(v.clone());
    }
    if let Some(p) = &args.provider {
        decl.provider = Some(p.clone());
    }
    if explicit_target.is_some() {
        decl.target = explicit_target;
    }
    if let Some(r) = &args.repo {
        decl.repo = Some(r.clone());
    }
    if let Some(ap) = &args.asset_pattern {
        decl.asset_pattern = Some(ap.clone());
    }
    if let Some(f) = &args.asset_format {
        decl.format = Some(f.clone());
    }
    if let Some(u) = &args.url {
        decl.url = Some(u.clone());
    }
    if let Some(s) = &args.sha256 {
        decl.sha256 = Some(s.clone());
    }
    if !args.bins.is_empty() {
        decl.binaries.clone_from(&args.bins);
    }

    let mgr = ToolManager::new(root, None);
    let outcome = mgr.install_one(&decl, args.locked, &CapabilityPolicy::AllowAll)?;
    maybe_reshim(&mgr);
    if format == OutputFormat::Json {
        println!(
            "{}",
            serde_json::to_string_pretty(&outcome).unwrap_or_default()
        );
    } else {
        match outcome {
            ToolInstallOutcome::Installed(receipt) => {
                println!(
                    "activated {}@{} -> {}",
                    receipt.id, receipt.version, receipt.bin_dir
                );
            }
            ToolInstallOutcome::Skipped {
                id,
                provider,
                reason,
            } => println!("skipped {id} ({provider}): {reason}"),
        }
    }
    Ok(0)
}

fn find_vh_executable() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let stem = exe
        .file_stem()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())?;
    (stem == "vh" || stem == "vhearth").then_some(exe)
}

fn maybe_reshim(mgr: &ToolManager) {
    if let Some(vh_exe) = find_vh_executable() {
        let _ = shims::reshim(mgr.data_home(), &vh_exe, &mgr.all_receipts());
    }
}

fn cmd_tool_reshim(cwd: &Path, format: OutputFormat) -> Result<i32, Diagnostic> {
    let mgr = ToolManager::new(cwd, None);
    let vh_exe = std::env::current_exe().map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Internal,
            "VH700",
            format!("cannot resolve current vh executable: {e}"),
        )
    })?;
    let written = shims::reshim(mgr.data_home(), &vh_exe, &mgr.all_receipts())?;
    let paths: Vec<String> = written
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    if format == OutputFormat::Json {
        println!(
            "{}",
            serde_json::json!({
                "shims_dir": shims::shims_dir(mgr.data_home()).display().to_string(),
                "shims": paths,
            })
        );
    } else {
        println!(
            "generated {} shim(s) in {}",
            paths.len(),
            shims::shims_dir(mgr.data_home()).display()
        );
    }
    Ok(0)
}

/// Resolves and runs `binary` using the active project context (for shims and `vh tool exec`).
pub(crate) fn exec_shim_binary(binary: &str, args: &[OsString]) -> i32 {
    let cwd = match std::env::current_dir() {
        Ok(d) => d,
        Err(err) => {
            eprintln!("vh: failed to determine cwd: {err}");
            return 1;
        }
    };
    let data_home = default_data_home();
    let loaded = load_project(None, &cwd, None, true, None).ok();
    let project_root = loaded.as_ref().map(|l| l.discovered.root.as_path());
    let project = loaded.as_ref().map(|l| &l.project);

    let base_env: BTreeMap<String, String> = std::env::vars().collect();
    let vget_env = if let Some(root) = project_root {
        match resolve_vaelget_project_env(root, &base_env) {
            Ok(env) => Some(env),
            Err(diag) => {
                eprintln!("vh: {diag}");
                return 1;
            }
        }
    } else {
        None
    };

    let vget_exe = vget_env
        .as_ref()
        .and_then(|env| find_vaelget_binary(&env.path_entries, binary));

    let Some(target_exe) = vget_exe
        .or_else(|| shims::resolve_binary_for_cwd(project_root, project, &data_home, binary))
    else {
        eprintln!(
            "vh: managed tool `{binary}` not found for `{}`",
            cwd.display()
        );
        return 127;
    };

    let mut cmd = std::process::Command::new(&target_exe);
    cmd.args(args);
    if let Some(loaded_proj) = &loaded {
        let mgr = ToolManager::new(&loaded_proj.discovered.root, Some(data_home.clone()));
        let mut bins: Vec<String> = vget_env.as_ref().map_or_default(|env| {
            env.path_entries
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect()
        });
        for dir in mgr.activated_bin_dirs(&loaded_proj.project) {
            if !bins.contains(&dir) {
                bins.push(dir);
            }
        }
        let vget_overrides = vget_env
            .as_ref()
            .map_or_default(|env| env.apply_to_env(&base_env, current_target_os()));
        let redactor = SecretRedactor::new();
        if let Ok(resolved) = resolve_environment_with_managed_env(
            &loaded_proj.project,
            &loaded_proj.discovered.root,
            std::env::consts::OS,
            "default",
            &[],
            &IndexMap::new(),
            &[],
            &BTreeMap::new(),
            &bins,
            &redactor,
            None,
            &vget_overrides,
        ) {
            for (k, v) in resolved.values {
                let final_v = if k.eq_ignore_ascii_case("PATH") {
                    shims::strip_dir_from_path(&v, &shims::shims_dir(&data_home))
                } else {
                    v
                };
                cmd.env(k, final_v);
            }
        }
    } else if let Ok(raw_path) = std::env::var("PATH") {
        cmd.env(
            "PATH",
            shims::strip_dir_from_path(&raw_path, &shims::shims_dir(&data_home)),
        );
    }

    match cmd.status() {
        Ok(status) => status.code().unwrap_or(1),
        Err(err) => {
            eprintln!("vh: failed to execute `{}`: {err}", target_exe.display());
            126
        }
    }
}

fn find_vaelget_binary(path_entries: &[PathBuf], binary: &str) -> Option<PathBuf> {
    path_entries
        .iter()
        .find_map(|dir| vaelhearth_tools::shims::find_bin_in_dir(dir, binary))
}

pub(crate) fn handle_runtime_cmd(
    cwd: &Path,
    format: OutputFormat,
    sub: RuntimeCommands,
) -> Result<i32, Diagnostic> {
    let rm = RuntimeManager::new(ToolManager::new(cwd, None));
    match sub {
        RuntimeCommands::List => {
            let list = rm.list();
            if format == OutputFormat::Json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&list).unwrap_or_default()
                );
            } else {
                for r in list {
                    let status = if r.available {
                        r.path.as_deref().unwrap_or("available")
                    } else {
                        "unavailable"
                    };
                    println!("{:<10} {}", r.name, status);
                }
            }
            Ok(0)
        }
        RuntimeCommands::Where { name } => {
            let found = rm.where_runtime(&name).ok_or_else(|| {
                Diagnostic::new(
                    DiagnosticCategory::NotFound,
                    "VH404",
                    format!("runtime {name:?} not found"),
                )
            })?;
            if format == OutputFormat::Json {
                println!("{}", serde_json::json!({ "name": name, "path": found }));
            } else {
                println!("{found}");
            }
            Ok(0)
        }
    }
}

fn try_project_or_empty(
    explicit_project: Option<&Path>,
    cwd: &Path,
    active_ctx: &str,
    use_cache: bool,
) -> (PathBuf, Project) {
    match load_project(explicit_project, cwd, Some(active_ctx), use_cache, None) {
        Ok(loaded) => (loaded.discovered.root, loaded.project),
        Err(_) => (cwd.to_path_buf(), Project::default()),
    }
}
