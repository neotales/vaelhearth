//! Vaelhearth CLI implementation shared by `vhearth` and `vh`.

#![forbid(unsafe_code)]

mod m4_cmd;
mod m5_cmd;
mod m6_cmd;
mod tools_cmd;
mod vaults_cmd;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use clap::{Args, Parser, Subcommand, ValueEnum};
use m4_cmd::{
    CacheCommands, ConfigCommands, ExportArgs, ShellCommands, WorkspaceCommands, handle_cache_cmd,
    handle_config_cmd, handle_export_cmd, handle_shell_cmd, handle_workspace_cmd,
};
use m5_cmd::{
    InventoryCommands, ProjectInventoryBridge, RemoteCommands, TrustCommands, handle_inventory_cmd,
    handle_remote_cmd, handle_trust_cmd, is_strict_trust,
};
use m6_cmd::{ScheduleCommands, ScheduleCtx, handle_schedule_cmd};
use tools_cmd::{
    RuntimeCommands, ToolCommands, ToolUseArgs, handle_runtime_cmd, handle_tool_cmd,
    handle_tool_use,
};
use vaelhearth_core::{
    DEFAULT_CONTEXT, Diagnostic, DiagnosticCategory, known_contexts, plan_job, plan_task,
    resolve_task_definition,
};
use vaelhearth_policy::{SecretRedactor, TrustStore};
use vaelhearth_runtime::{
    ExecutionOptions, TaskCancellation, execute_ad_hoc, execute_job_plan, execute_task_plan,
    inspect_project, load_project, resolve_environment, validate_project,
};
use vaelhearth_tools::{ToolBridgeImpl, ToolManager};
use vaelhearth_vaults::{VaultBridgeImpl, VaultManager};
use vaults_cmd::{VaultCommands, handle_vault_cmd};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum)]
pub enum OutputFormat {
    #[default]
    Text,
    Json,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum)]
pub enum InitFormat {
    #[default]
    Yaml,
    Ts,
    Toml,
    Json,
    Dotenv,
}

#[derive(Debug, Parser)]
#[command(
    name = "vh",
    bin_name = "vh",
    version,
    about = "Vaelhearth — portable dev envs, tasks, jobs, tools, and secrets"
)]
struct Cli {
    #[arg(short = 'p', long = "project", global = true)]
    project: Option<PathBuf>,

    #[arg(short = 'c', long = "context", global = true)]
    context: Option<String>,

    #[arg(short = 'f', long = "format", global = true, default_value = "text")]
    format: OutputFormat,

    #[arg(long = "no-cache", global = true)]
    no_cache: bool,

    #[arg(long = "strict-trust", global = true)]
    strict_trust: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Initialize a new Vaelhearth project entry point
    Init {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long = "kind", default_value = "yaml")]
        kind: InitFormat,
    },
    /// Built-in commands that tasks cannot shadow
    SelfCmd {
        #[command(subcommand)]
        sub: SelfCommands,
    },
    /// Validate project configuration, DAGs, jobs, and predicates
    Validate { path: Option<PathBuf> },
    /// Inspect resolved environment, provenance, tasks, and jobs
    Inspect { path: Option<PathBuf> },
    /// Execute a command inside the resolved project environment
    #[command(alias = "x")]
    Exec(ExecArgs),
    /// Run a named task (shortcut for `vh task run`)
    #[command(alias = "r")]
    Run(TaskRunArgs),
    /// Manage and run project tasks
    #[command(disable_help_subcommand = true)]
    Task {
        #[command(subcommand)]
        sub: TaskCommands,
    },
    /// Manage and run ordered project jobs
    #[command(disable_help_subcommand = true)]
    Job {
        #[command(subcommand)]
        sub: JobCommands,
    },
    /// Manage project and global tools
    Tool {
        #[command(subcommand)]
        sub: ToolCommands,
    },
    /// Inspect managed and native runtimes
    Runtime {
        #[command(subcommand)]
        sub: RuntimeCommands,
    },
    /// Install and activate a tool imperatively (shortcut for `vh tool use`)
    Use(ToolUseArgs),
    /// Manage encrypted project vaults and secrets
    Vault {
        #[command(subcommand)]
        sub: VaultCommands,
    },
    /// Emit shell hook activation/deactivation scripts
    Shell {
        #[command(subcommand)]
        sub: ShellCommands,
    },
    /// Inspect or modify global/project configuration TOML files
    Config {
        #[command(subcommand)]
        sub: ConfigCommands,
    },
    /// Discover and inspect multi-project workspaces
    Workspace {
        #[command(subcommand)]
        sub: WorkspaceCommands,
    },
    /// Export normalized manifest (including evaluated `.vaelenv.ts`) to yaml/json/toml/dotenv
    Export(ExportArgs),
    /// Inspect or clear `.vaelenv.ts` static evaluation cache
    Cache {
        #[command(subcommand)]
        sub: CacheCommands,
    },
    /// Manage project trust and host SSH capability grants
    Trust {
        #[command(subcommand)]
        sub: TrustCommands,
    },
    /// Inspect configured host & group inventory
    Inventory {
        #[command(subcommand)]
        sub: InventoryCommands,
    },
    /// Manage commit-pinned remote module cache
    Remote {
        #[command(subcommand)]
        sub: RemoteCommands,
    },
    /// Inspect, validate, run, and export scheduled tasks and jobs
    Schedule {
        #[command(subcommand)]
        sub: ScheduleCommands,
    },
    /// Inspect project contexts
    Context {
        #[command(subcommand)]
        sub: ContextCommands,
    },
    /// Generate shell completion scripts
    Completion { shell: String },
    /// Run a task directly when no built-in command matched
    #[command(external_subcommand)]
    External(Vec<OsString>),
}

#[derive(Debug, Subcommand)]
enum SelfCommands {
    /// Initialize a new Vaelhearth project entry point
    Init {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long = "kind", default_value = "yaml")]
        kind: InitFormat,
    },
    /// Install and activate a tool imperatively (cannot be shadowed by a task)
    Use(ToolUseArgs),
}

#[derive(Debug, Args)]
struct ExecArgs {
    #[arg(short = 'E', long = "dotenv")]
    dotenv: Vec<String>,
    #[arg(short = 'e', long = "env")]
    env: Vec<String>,
    #[arg(long = "cwd")]
    cwd: Option<PathBuf>,
    #[arg(last = true, required = true)]
    argv: Vec<String>,
}

#[derive(Debug, Args)]
struct TaskRunArgs {
    #[arg(short = 'E', long = "dotenv")]
    dotenv: Vec<String>,
    #[arg(short = 'e', long = "env")]
    env: Vec<String>,
    #[arg(short = 'i', long = "input")]
    inputs: Vec<String>,
    #[arg(long = "dry-run")]
    dry_run: bool,
    #[arg(short = 'F', long = "force")]
    force: bool,
    #[arg(long = "cwd")]
    cwd: Option<PathBuf>,
    name: String,
    #[arg(last = true)]
    args: Vec<String>,
}

#[derive(Debug, Subcommand)]
enum TaskCommands {
    List,
    Help { name: String },
    Plan { name: String },
    Run(TaskRunArgs),
    Complete,
}

#[derive(Debug, Subcommand)]
enum JobCommands {
    List,
    Help { name: String },
    Plan { name: String },
    Run(JobRunArgs),
}

#[derive(Debug, Args)]
struct JobRunArgs {
    #[arg(short = 'E', long = "dotenv")]
    dotenv: Vec<String>,
    #[arg(short = 'e', long = "env")]
    env: Vec<String>,
    #[arg(long = "dry-run")]
    dry_run: bool,
    #[arg(short = 'F', long = "force")]
    force: bool,
    #[arg(long = "cwd")]
    cwd: Option<PathBuf>,
    name: String,
    #[arg(last = true)]
    args: Vec<String>,
}

#[derive(Debug, Subcommand)]
enum ContextCommands {
    Current,
    List,
}

/// Runs the CLI entrypoint and returns a stable exit code.
pub fn run_cli<I, T>(args: I) -> i32
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let raw_args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    // Normalize `self` subcommand name since `self` is a Rust keyword.
    let normalized_args: Vec<OsString> = raw_args
        .into_iter()
        .enumerate()
        .map(|(idx, a)| {
            if idx == 1 && a == "self" {
                OsString::from("self-cmd")
            } else {
                a
            }
        })
        .collect();

    let parsed = match Cli::try_parse_from(normalized_args) {
        Ok(cli) => cli,
        Err(err) => {
            let code = err.exit_code();
            let _ = err.print();
            return code;
        }
    };

    let format = parsed.format;
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let signal_flag = Arc::clone(&cancel_flag);
    let _ = ctrlc::set_handler(move || {
        signal_flag.store(true, std::sync::atomic::Ordering::Release);
    });
    let cancellation = TaskCancellation::from_shared(cancel_flag);

    match dispatch(parsed, &cancellation) {
        Ok(code) => code,
        Err(diag) => {
            if format == OutputFormat::Json {
                let json = serde_json::to_string_pretty(&diag).unwrap_or_else(|_| {
                    format!("{{\"code\":\"{}\",\"message\":\"internal\"}}", diag.code)
                });
                eprintln!("{json}");
            } else {
                eprintln!("vh: {diag}");
            }
            diag.exit_code()
        }
    }
}

#[allow(clippy::too_many_lines)]
fn dispatch(cli: Cli, cancellation: &TaskCancellation) -> Result<i32, Diagnostic> {
    let cwd = std::env::current_dir().map_err(|err| {
        Diagnostic::new(
            DiagnosticCategory::Internal,
            "VH700",
            format!("failed to determine current directory: {err}"),
        )
    })?;
    let active_ctx = cli
        .context
        .clone()
        .or_else(|| std::env::var("VAELHEARTH_CONTEXT").ok())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_CONTEXT.to_owned());

    match cli.command {
        Commands::Init { path, kind }
        | Commands::SelfCmd {
            sub: SelfCommands::Init { path, kind },
        } => cmd_init(&cwd, &path, kind, cli.format),
        Commands::Validate { path } => {
            let explicit = path.as_deref().or(cli.project.as_deref());
            let loaded = load_project(explicit, &cwd, Some(&active_ctx), !cli.no_cache, None)?;
            let report = validate_project(&loaded.project, &active_ctx);
            if cli.format == OutputFormat::Json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".to_owned())
                );
            } else if report.valid {
                println!("valid: {}", report.source);
            } else {
                for diag in &report.diagnostics {
                    eprintln!("vh: {diag}");
                }
            }
            Ok(if report.valid { 0 } else { 3 })
        }
        Commands::Inspect { path } => {
            let explicit = path.as_deref().or(cli.project.as_deref());
            let loaded = load_project(explicit, &cwd, Some(&active_ctx), !cli.no_cache, None)?;
            let redactor = SecretRedactor::new();
            let tool_mgr = ToolManager::new(&loaded.discovered.root, None);
            let tool_bins = tool_mgr.activated_bin_dirs(&loaded.project);
            let vault_mgr = VaultManager::from_project(&loaded.discovered.root, &loaded.project)?;
            let resolver = |uri: &str| vault_mgr.get_uri(uri, &redactor);
            let report = inspect_project(
                &loaded.project,
                &loaded.discovered.root,
                &active_ctx,
                &tool_bins,
                &redactor,
                Some(&resolver),
            )?;
            if cli.format == OutputFormat::Json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".to_owned())
                );
            } else {
                println!("source: {}", report.source);
                println!("context: {}", report.context);
                println!("tasks: {}", report.tasks.len());
                println!("jobs: {}", report.jobs.len());
                for entry in &report.environment {
                    println!("  {}={} ({})", entry.key, entry.value, entry.source);
                }
            }
            Ok(0)
        }
        Commands::Exec(args) => {
            let loaded = load_project(
                cli.project.as_deref(),
                &cwd,
                Some(&active_ctx),
                !cli.no_cache,
                None,
            )?;
            let overrides = parse_kv_pairs(&args.env, "--env")?;
            let redactor = SecretRedactor::new();
            let tool_mgr = ToolManager::new(&loaded.discovered.root, None);
            let tool_bins = tool_mgr.activated_bin_dirs(&loaded.project);
            let vault_mgr = VaultManager::from_project(&loaded.discovered.root, &loaded.project)?;
            let secret_fn = |uri: &str| vault_mgr.get_uri(uri, &redactor);
            let resolved = resolve_environment(
                &loaded.project,
                &loaded.discovered.root,
                std::env::consts::OS,
                &active_ctx,
                &[],
                &indexmap::IndexMap::new(),
                &args.dotenv,
                &overrides,
                &tool_bins,
                &redactor,
                Some(&secret_fn),
            )?;
            let exec_cwd =
                resolve_optional_cwd(&cwd, args.cwd.as_deref()).unwrap_or_else(|| cwd.clone());
            execute_ad_hoc(&args.argv, &exec_cwd, &resolved.values)
        }
        Commands::Run(args)
        | Commands::Task {
            sub: TaskCommands::Run(args),
        } => run_task_cmd(
            cli.project.as_deref(),
            &cwd,
            &active_ctx,
            !cli.no_cache,
            is_strict_trust(cli.strict_trust),
            cli.format,
            &args,
            cancellation,
        ),
        Commands::Task { sub } => {
            let loaded = load_project(
                cli.project.as_deref(),
                &cwd,
                Some(&active_ctx),
                !cli.no_cache,
                None,
            )?;
            match sub {
                TaskCommands::List => {
                    let items: Vec<_> = loaded
                        .project
                        .tasks
                        .iter()
                        .filter(|(_, t)| !t.template)
                        .map(|(k, t)| (k.as_str(), t.description.as_deref().unwrap_or("")))
                        .collect();
                    if cli.format == OutputFormat::Json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&items).unwrap_or_default()
                        );
                    } else {
                        for (k, desc) in items {
                            if desc.is_empty() {
                                println!("{k}");
                            } else {
                                println!("{k:<20} {desc}");
                            }
                        }
                    }
                    Ok(0)
                }
                TaskCommands::Complete => {
                    for (k, t) in &loaded.project.tasks {
                        if !t.template {
                            println!("{k}");
                        }
                    }
                    Ok(0)
                }
                TaskCommands::Help { name } => {
                    let def = resolve_task_definition(&loaded.project, &name)?;
                    if cli.format == OutputFormat::Json {
                        println!("{}", serde_json::to_string_pretty(&def).unwrap_or_default());
                    } else {
                        println!("task: {name}");
                        if let Some(d) = &def.description {
                            println!("description: {d}");
                        }
                        if let Some(h) = &def.help {
                            println!("help: {h}");
                        }
                        if !def.needs.is_empty() {
                            println!("needs: {}", def.needs.join(", "));
                        }
                    }
                    Ok(0)
                }
                TaskCommands::Plan { name } => {
                    let plan = plan_task(&loaded.project, &name, &active_ctx)?;
                    if cli.format == OutputFormat::Json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&plan).unwrap_or_default()
                        );
                    } else {
                        println!("target: {} (context: {})", plan.target, plan.context);
                        for (i, node) in plan.order.iter().enumerate() {
                            println!("  {}. {}", i + 1, node.key);
                        }
                    }
                    Ok(0)
                }
                TaskCommands::Run(_) => unreachable!(),
            }
        }
        Commands::Job { sub } => {
            let loaded = load_project(
                cli.project.as_deref(),
                &cwd,
                Some(&active_ctx),
                !cli.no_cache,
                None,
            )?;
            match sub {
                JobCommands::List => {
                    let items: Vec<_> = loaded
                        .project
                        .jobs
                        .iter()
                        .map(|(k, j)| (k.as_str(), j.description.as_deref().unwrap_or("")))
                        .collect();
                    if cli.format == OutputFormat::Json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&items).unwrap_or_default()
                        );
                    } else {
                        for (k, desc) in items {
                            if desc.is_empty() {
                                println!("{k}");
                            } else {
                                println!("{k:<20} {desc}");
                            }
                        }
                    }
                    Ok(0)
                }
                JobCommands::Help { name } => {
                    let job = loaded.project.jobs.get(&name).ok_or_else(|| {
                        Diagnostic::new(
                            DiagnosticCategory::NotFound,
                            "VH404",
                            format!("job {name:?} not found"),
                        )
                    })?;
                    println!("job: {name}");
                    if let Some(d) = &job.description {
                        println!("description: {d}");
                    }
                    for (i, step) in job.steps.iter().enumerate() {
                        let label = step
                            .name
                            .as_deref()
                            .or(step.task.as_deref())
                            .unwrap_or("step");
                        println!("  {}. {label}", i + 1);
                    }
                    Ok(0)
                }
                JobCommands::Plan { name } => {
                    let plan = plan_job(&loaded.project, &name, &active_ctx)?;
                    if cli.format == OutputFormat::Json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&plan).unwrap_or_default()
                        );
                    } else {
                        println!("job: {} (context: {})", plan.target, plan.context);
                        for step in &plan.steps {
                            println!("  {}. {}", step.step_index + 1, step.step_id);
                        }
                    }
                    Ok(0)
                }
                JobCommands::Run(args) => {
                    let overrides = parse_kv_pairs(&args.env, "--env")?;
                    let inputs = BTreeMap::new();
                    let plan = plan_job(&loaded.project, &args.name, &active_ctx)?;
                    let redactor = SecretRedactor::new();
                    let strict = is_strict_trust(cli.strict_trust);
                    let trust = TrustStore::new(None);
                    let policy = trust.policy_for(&loaded.discovered.root, strict)?;
                    let tool_mgr = ToolManager::new(&loaded.discovered.root, None);
                    let tool_bins = tool_mgr.activated_bin_dirs(&loaded.project);
                    let tool_bridge =
                        ToolBridgeImpl::new(tool_mgr, loaded.project.clone(), policy.clone());
                    let vault_mgr = Arc::new(VaultManager::from_project(
                        &loaded.discovered.root,
                        &loaded.project,
                    )?);
                    let resolver = |uri: &str| vault_mgr.get_uri(uri, &redactor);
                    let vault_bridge = VaultBridgeImpl::new(
                        Arc::clone(&vault_mgr),
                        redactor.clone(),
                        policy.clone(),
                    );
                    let inv_bridge = ProjectInventoryBridge::new(
                        loaded.discovered.root.clone(),
                        loaded.project.clone(),
                        trust,
                        strict,
                        Arc::clone(&vault_mgr),
                        redactor.clone(),
                    );
                    let job_cwd_override = resolve_optional_cwd(&cwd, args.cwd.as_deref());
                    let exec_opts = ExecutionOptions {
                        project_root: &loaded.discovered.root,
                        entry_path: &loaded.discovered.entry,
                        context: &active_ctx,
                        dry_run: args.dry_run,
                        force: args.force,
                        cwd_override: job_cwd_override.as_deref(),
                        cancellation,
                        policy: &policy,
                        redactor: &redactor,
                        cli_dotenvs: &args.dotenv,
                        cli_overrides: &overrides,
                        inputs: &inputs,
                        passthrough_args: &args.args,
                        tool_bin_dirs: &tool_bins,
                        tool_bridge: Some(tool_bridge),
                        vault_bridge: Some(vault_bridge),
                        inventory_bridge: Some(inv_bridge),
                        secret_resolver: Some(&resolver),
                        stdout: None,
                        stderr: None,
                    };
                    let report = execute_job_plan(&loaded.project, &plan, &exec_opts)?;
                    if cli.format == OutputFormat::Json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&report).unwrap_or_default()
                        );
                    }
                    Ok(if report.succeeded() { 0 } else { 6 })
                }
            }
        }
        Commands::Tool { sub } => handle_tool_cmd(
            cli.project.as_deref(),
            &cwd,
            &active_ctx,
            !cli.no_cache,
            cli.format,
            sub,
        ),
        Commands::Runtime { sub } => handle_runtime_cmd(&cwd, cli.format, sub),
        Commands::Use(args)
        | Commands::SelfCmd {
            sub: SelfCommands::Use(args),
        } => handle_tool_use(
            cli.project.as_deref(),
            &cwd,
            &active_ctx,
            !cli.no_cache,
            cli.format,
            &args,
        ),
        Commands::Vault { sub } => handle_vault_cmd(
            cli.project.as_deref(),
            &cwd,
            &active_ctx,
            !cli.no_cache,
            cli.format,
            sub,
        ),
        Commands::Shell { sub } => handle_shell_cmd(
            cli.project.as_deref(),
            &cwd,
            &active_ctx,
            !cli.no_cache,
            sub,
        ),
        Commands::Config { sub } => {
            handle_config_cmd(cli.project.as_deref(), &cwd, cli.format, sub)
        }
        Commands::Workspace { sub } => handle_workspace_cmd(
            cli.project.as_deref(),
            &cwd,
            &active_ctx,
            !cli.no_cache,
            cli.format,
            sub,
        ),
        Commands::Export(args) => handle_export_cmd(
            cli.project.as_deref(),
            &cwd,
            &active_ctx,
            !cli.no_cache,
            &args,
        ),
        Commands::Cache { sub } => handle_cache_cmd(cli.format, sub),
        Commands::Trust { sub } => handle_trust_cmd(
            cli.project.as_deref(),
            &cwd,
            is_strict_trust(cli.strict_trust),
            cli.format,
            sub,
        ),
        Commands::Inventory { sub } => handle_inventory_cmd(
            cli.project.as_deref(),
            &cwd,
            &active_ctx,
            !cli.no_cache,
            cli.format,
            sub,
        ),
        Commands::Remote { sub } => handle_remote_cmd(
            cli.project.as_deref(),
            &cwd,
            &active_ctx,
            !cli.no_cache,
            cli.format,
            is_strict_trust(cli.strict_trust),
            sub,
        ),
        Commands::Schedule { sub } => handle_schedule_cmd(
            &ScheduleCtx {
                explicit_project: cli.project.as_deref(),
                cwd: &cwd,
                active_ctx: &active_ctx,
                use_cache: !cli.no_cache,
                strict_trust: is_strict_trust(cli.strict_trust),
                format: cli.format,
                cancellation,
            },
            sub,
        ),
        Commands::Context { sub } => {
            let loaded = load_project(
                cli.project.as_deref(),
                &cwd,
                Some(&active_ctx),
                !cli.no_cache,
                None,
            )?;
            match sub {
                ContextCommands::Current => {
                    println!("{active_ctx}");
                    Ok(0)
                }
                ContextCommands::List => {
                    let contexts: Vec<String> =
                        known_contexts(&loaded.project).into_iter().collect();
                    if cli.format == OutputFormat::Json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&contexts).unwrap_or_default()
                        );
                    } else {
                        for c in contexts {
                            println!("{c}");
                        }
                    }
                    Ok(0)
                }
            }
        }
        Commands::Completion { shell } => {
            match shell.to_ascii_lowercase().as_str() {
                "bash" => println!(
                    "_vh_complete() {{ COMPREPLY=( $(vh task complete 2>/dev/null) ); }}\ncomplete -F _vh_complete vh vhearth"
                ),
                "zsh" => println!(
                    "#compdef vh vhearth\ncompdef '_values tasks $(vh task complete 2>/dev/null)' vh vhearth"
                ),
                "fish" => println!(
                    "complete -c vh -f -a '(vh task complete 2>/dev/null)'\ncomplete -c vhearth -f -a '(vh task complete 2>/dev/null)'"
                ),
                "powershell" | "pwsh" => println!(
                    "Register-ArgumentCompleter -CommandName vh,vhearth -ScriptBlock {{ vh task complete 2>$null }}"
                ),
                other => {
                    return Err(Diagnostic::new(
                        DiagnosticCategory::Usage,
                        "VH203",
                        format!("unsupported completion shell {other:?}"),
                    ));
                }
            }
            Ok(0)
        }
        Commands::External(tokens) => {
            let Some(task_name) = tokens.first().and_then(|s| s.to_str()).map(str::to_owned) else {
                return Err(Diagnostic::new(
                    DiagnosticCategory::Usage,
                    "VH200",
                    "no command specified",
                ));
            };
            let passthrough: Vec<String> = tokens[1..]
                .iter()
                .filter_map(|s| s.to_str().map(str::to_owned))
                .collect();
            let args = TaskRunArgs {
                dotenv: Vec::new(),
                env: Vec::new(),
                inputs: Vec::new(),
                dry_run: false,
                force: false,
                cwd: None,
                name: task_name,
                args: passthrough,
            };
            run_task_cmd(
                cli.project.as_deref(),
                &cwd,
                &active_ctx,
                !cli.no_cache,
                is_strict_trust(cli.strict_trust),
                cli.format,
                &args,
                cancellation,
            )
        }
    }
}

fn resolve_optional_cwd(base: &Path, override_dir: Option<&Path>) -> Option<PathBuf> {
    override_dir.map(|p| {
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            base.join(p)
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn run_task_cmd(
    explicit_project: Option<&Path>,
    cwd: &Path,
    active_ctx: &str,
    use_cache: bool,
    strict: bool,
    format: OutputFormat,
    args: &TaskRunArgs,
    cancellation: &TaskCancellation,
) -> Result<i32, Diagnostic> {
    let loaded = load_project(explicit_project, cwd, Some(active_ctx), use_cache, None)?;
    let overrides = parse_kv_pairs(&args.env, "--env")?;
    let inputs = parse_kv_pairs(&args.inputs, "--input")?;
    let plan = plan_task(&loaded.project, &args.name, active_ctx)?;
    let redactor = SecretRedactor::new();
    let trust = TrustStore::new(None);
    let policy = trust.policy_for(&loaded.discovered.root, strict)?;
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
        strict,
        Arc::clone(&vault_mgr),
        redactor.clone(),
    );
    let task_cwd_override = resolve_optional_cwd(cwd, args.cwd.as_deref());
    let exec_opts = ExecutionOptions {
        project_root: &loaded.discovered.root,
        entry_path: &loaded.discovered.entry,
        context: active_ctx,
        dry_run: args.dry_run,
        force: args.force,
        cwd_override: task_cwd_override.as_deref(),
        cancellation,
        policy: &policy,
        redactor: &redactor,
        cli_dotenvs: &args.dotenv,
        cli_overrides: &overrides,
        inputs: &inputs,
        passthrough_args: &args.args,
        tool_bin_dirs: &tool_bins,
        tool_bridge: Some(tool_bridge),
        vault_bridge: Some(vault_bridge),
        inventory_bridge: Some(inv_bridge),
        secret_resolver: Some(&resolver),
        stdout: None,
        stderr: None,
    };
    let report = execute_task_plan(&loaded.project, &plan, &exec_opts)?;
    if format == OutputFormat::Json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_default()
        );
    }
    Ok(if report.succeeded() { 0 } else { 6 })
}

fn parse_kv_pairs(raw: &[String], flag: &str) -> Result<BTreeMap<String, String>, Diagnostic> {
    let mut map = BTreeMap::new();
    for item in raw {
        let Some((k, v)) = item.split_once('=') else {
            return Err(Diagnostic::new(
                DiagnosticCategory::Usage,
                "VH204",
                format!("{flag} expects KEY=VALUE, got {item:?}"),
            ));
        };
        map.insert(k.to_owned(), v.to_owned());
    }
    Ok(map)
}

fn cmd_init(
    cwd: &Path,
    target_dir: &Path,
    kind: InitFormat,
    format: OutputFormat,
) -> Result<i32, Diagnostic> {
    let dir = if target_dir.is_absolute() {
        target_dir.to_path_buf()
    } else {
        cwd.join(target_dir)
    };
    std::fs::create_dir_all(&dir).map_err(|err| {
        Diagnostic::new(
            DiagnosticCategory::Runtime,
            "VH630",
            format!("failed to create directory {}: {err}", dir.display()),
        )
    })?;

    let (filename, contents) = match kind {
        InitFormat::Yaml => (
            "vaelenv.yaml",
            "format_version: 1\n\nenv:\n  APP_ENV: development\n\ntasks:\n  hello:\n    description: Print greeting\n    use: exec\n    run: echo hello from vaelhearth\n",
        ),
        InitFormat::Ts => (
            ".vaelenv.ts",
            "import { defineEnv } from \"vael:hearth\";\n\nexport default defineEnv({\n  env: { APP_ENV: \"development\" },\n  tasks: {\n    hello: {\n      description: \"Print greeting\",\n      run() {\n        console.log(\"hello from vaelhearth\");\n      },\n    },\n  },\n});\n",
        ),
        InitFormat::Toml => (
            "vaelenv.toml",
            "format_version = 1\n\n[env]\nAPP_ENV = \"development\"\n\n[tasks.hello]\ndescription = \"Print greeting\"\nuse = \"exec\"\nrun = \"echo hello from vaelhearth\"\n",
        ),
        InitFormat::Json => (
            "vaelenv.json",
            "{\n  \"format_version\": 1,\n  \"env\": {\n    \"APP_ENV\": \"development\"\n  },\n  \"tasks\": {\n    \"hello\": {\n      \"description\": \"Print greeting\",\n      \"use\": \"exec\",\n      \"run\": \"echo hello from vaelhearth\"\n    }\n  }\n}\n",
        ),
        InitFormat::Dotenv => (".vaelenv", "APP_ENV=development\n"),
    };

    let dest = dir.join(filename);
    if dest.exists() {
        return Err(Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH130",
            format!("refusing to overwrite existing {}", dest.display()),
        ));
    }
    std::fs::write(&dest, contents).map_err(|err| {
        Diagnostic::new(
            DiagnosticCategory::Runtime,
            "VH631",
            format!("failed to write {}: {err}", dest.display()),
        )
    })?;

    if format == OutputFormat::Json {
        println!("{{\"created\":\"{}\"}}", dest.display());
    } else {
        println!("created {}", dest.display());
    }
    Ok(0)
}
