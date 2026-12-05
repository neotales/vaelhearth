//! CLI handlers for `vh tool`, `vh runtime`, `vh use`, and `vh self use`.

use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};
use vaelhearth_core::{
    Diagnostic, DiagnosticCategory, Project, SourceSpan, ToolDeclaration, ToolScope,
};
use vaelhearth_policy::CapabilityPolicy;
use vaelhearth_runtime::load_project;
use vaelhearth_tools::{RuntimeManager, ToolManager, ToolReceipt};

use crate::OutputFormat;

#[derive(Debug, Args)]
pub(crate) struct ToolUseArgs {
    pub id: String,
    #[arg(long = "version")]
    pub version: Option<String>,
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
    /// Purge all managed tools in `VAELHEARTH_DATA_HOME`
    Purge,
    /// Remove unpinned tools not declared by the active project
    Cleanup,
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
            let removed = ToolManager::new(cwd, None).remove(&id, version.as_deref())?;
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
            let removed =
                ToolManager::new(&loaded.discovered.root, None).cleanup(&loaded.project)?;
            if format == OutputFormat::Json {
                println!("{}", serde_json::json!({ "removed": removed }));
            } else {
                println!("cleaned up {removed} unused tool(s)");
            }
            Ok(0)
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
            let status = if entry.installed {
                "installed"
            } else {
                "missing"
            };
            println!(
                "{}@{} ({}) [{}]",
                entry.id, entry.version, entry.target, status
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
    let receipts = install_selected(&mgr, &loaded.project, locked, id, &policy)?;
    if format == OutputFormat::Json {
        println!(
            "{}",
            serde_json::to_string_pretty(&receipts).unwrap_or_default()
        );
    } else {
        for r in receipts {
            println!("installed {}@{} -> {}", r.id, r.version, r.bin_dir);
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
    let receipts = install_selected(&mgr, &loaded.project, false, id, &policy)?;
    if format == OutputFormat::Json {
        println!(
            "{}",
            serde_json::to_string_pretty(&receipts).unwrap_or_default()
        );
    } else {
        for r in receipts {
            println!("updated {}@{} -> {}", r.id, r.version, r.bin_dir);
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
) -> Result<Vec<ToolReceipt>, Diagnostic> {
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
            println!("{}@{} -> {}{}", item.id, item.version, item.bin_dir, pin);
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
    let declared = project.tools.iter().find(|t| t.id == args.id);
    let mut decl = declared.cloned().unwrap_or_else(|| ToolDeclaration {
        id: args.id.clone(),
        version: None,
        provider: None,
        url: None,
        sha256: None,
        binaries: Vec::new(),
        scope: if args.global {
            ToolScope::Global
        } else {
            ToolScope::Project
        },
        source: SourceSpan::default(),
    });
    if let Some(v) = &args.version {
        decl.version = Some(v.clone());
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
    if args.global {
        decl.scope = ToolScope::Global;
    }

    let receipt = ToolManager::new(root, None).install_one(
        &decl,
        args.locked,
        &CapabilityPolicy::AllowAll,
    )?;
    if format == OutputFormat::Json {
        println!(
            "{}",
            serde_json::to_string_pretty(&receipt).unwrap_or_default()
        );
    } else {
        println!(
            "activated {}@{} -> {}",
            receipt.id, receipt.version, receipt.bin_dir
        );
    }
    Ok(0)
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
