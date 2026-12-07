//! Vaelhearth CLI implementation shared by `vhearth` and `vh`.

#![forbid(unsafe_code)]

mod completion_cmd;
mod m4_cmd;
mod m5_cmd;
mod m6_cmd;
mod state_cmd;
mod tools_cmd;
mod types_cmd;
mod vaults_cmd;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum};
use m4_cmd::{
    CacheCommands, ConfigCommands, ExportArgs, ShellCommands, WorkspaceCommands, handle_cache_cmd,
    handle_config_cmd, handle_export_cmd, handle_shell_cmd, handle_workspace_cmd,
};
use m5_cmd::{
    InventoryCommands, ProjectInventoryBridge, RemoteCommands, TrustCommands, handle_inventory_cmd,
    handle_remote_cmd, handle_trust_cmd, is_strict_trust,
};
use m6_cmd::{ScheduleCommands, ScheduleCtx, handle_schedule_cmd};
use state_cmd::{StateCliCtx, StateCommands, handle_state_cmd};
use tools_cmd::{
    RuntimeCommands, ToolCommands, ToolUseArgs, handle_runtime_cmd, handle_tool_cmd,
    handle_tool_use,
};
use types_cmd::{TypesArgs, handle_types_cmd};
use vaelhearth_core::{
    DEFAULT_CONTEXT, Diagnostic, DiagnosticCategory, TaskParameter, TaskParameterType,
    effective_job_parameters, known_contexts, normalize_and_validate_input, plan_job, plan_task,
    resolve_task_definition,
};
use vaelhearth_policy::{SecretRedactor, TrustStore};
use vaelhearth_runtime::{
    ExecutionOptions, JsModulePolicyOverrides, ProjectStateStore, TaskCancellation, execute_ad_hoc,
    execute_job_plan, execute_task_plan, inspect_project, load_project, load_project_with_policy,
    resolve_environment, resolve_js_module_policy, validate_project,
};
use vaelhearth_tools::{OspmRegistry, ToolBridgeImpl, ToolManager};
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

#[allow(clippy::struct_excessive_bools)]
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

    #[arg(long = "allow-npm", global = true, conflicts_with = "no_npm")]
    allow_npm: bool,

    #[arg(long = "no-npm", global = true, conflicts_with = "allow_npm")]
    no_npm: bool,

    #[arg(
        long = "allow-github",
        alias = "allow-remote",
        global = true,
        conflicts_with = "no_github"
    )]
    allow_github: bool,

    #[arg(
        long = "no-github",
        alias = "no-remote",
        global = true,
        conflicts_with = "allow_github"
    )]
    no_github: bool,

    #[arg(long = "offline", global = true)]
    offline: bool,

    #[arg(long = "frozen-lockfile", global = true)]
    frozen_lockfile: bool,

    #[command(subcommand)]
    command: Commands,
}

impl Cli {
    fn js_policy_overrides(&self) -> JsModulePolicyOverrides {
        JsModulePolicyOverrides {
            allow_npm: self
                .allow_npm
                .then_some(true)
                .or_else(|| self.no_npm.then_some(false)),
            allow_github: self
                .allow_github
                .then_some(true)
                .or_else(|| self.no_github.then_some(false)),
            offline: self.offline.then_some(true),
            frozen_lockfile: self.frozen_lockfile.then_some(true),
            npm_registry_origin: None,
        }
    }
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
    #[command(alias = "r", disable_help_flag = true)]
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
    Use(Box<ToolUseArgs>),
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
    /// Manage persisted task state and apply stateful DSC convergence
    State {
        #[command(subcommand)]
        sub: StateCommands,
    },
    /// Generate TypeScript declarations (`.d.ts`) and `tsconfig.json` for editor `IntelliSense`
    Types(TypesArgs),
    /// Inspect project contexts
    Context {
        #[command(subcommand)]
        sub: ContextCommands,
    },
    /// Generate shell completion scripts (`bash`, `sh`, `zsh`, `fish`, `pwsh`, `powershell`, `nushell`)
    Completion { shell: String },
    /// Internal dynamic completion engine invoked by shell completion scripts
    #[command(name = "__complete", hide = true)]
    Complete {
        #[arg(long = "shell", default_value = "bash")]
        shell: String,
        #[arg(long = "cword", default_value_t = 0)]
        cword: usize,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        words: Vec<String>,
    },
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
    Use(Box<ToolUseArgs>),
    /// Generate TypeScript declarations (`.d.ts`) and `tsconfig.json` (cannot be shadowed by a task)
    Types(TypesArgs),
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
    #[arg(short = 'h', long = "help")]
    help: bool,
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
    #[arg(short = 'j', long = "jobs", alias = "max-parallel")]
    max_parallel: Option<usize>,
    #[arg(long = "cwd")]
    cwd: Option<PathBuf>,
    name: Option<String>,
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    args: Vec<String>,
}

#[derive(Debug, Subcommand)]
enum TaskCommands {
    List,
    Help {
        name: String,
    },
    Plan {
        name: String,
    },
    #[command(disable_help_flag = true)]
    Run(TaskRunArgs),
    Complete,
}

#[derive(Debug, Subcommand)]
enum JobCommands {
    List,
    Help {
        name: String,
    },
    Plan {
        name: String,
    },
    #[command(disable_help_flag = true)]
    Run(JobRunArgs),
}

#[derive(Debug, Args)]
struct JobRunArgs {
    #[arg(short = 'h', long = "help")]
    help: bool,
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
    #[arg(short = 'j', long = "jobs", alias = "max-parallel")]
    max_parallel: Option<usize>,
    #[arg(long = "cwd")]
    cwd: Option<PathBuf>,
    name: Option<String>,
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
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
    if let Some(arg0) = raw_args.first()
        && let Some(shim_bin) = detect_shim_invocation(arg0)
    {
        return tools_cmd::exec_shim_binary(&shim_bin, &raw_args[1..]);
    }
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

    let (clap_args, explicit_passthrough) = split_run_double_dash(&normalized_args);

    let parsed = match Cli::try_parse_from(clap_args) {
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

    match dispatch(parsed, &explicit_passthrough, &cancellation) {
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
fn dispatch(
    cli: Cli,
    explicit_passthrough: &[String],
    cancellation: &TaskCancellation,
) -> Result<i32, Diagnostic> {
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

    let js_overrides = cli.js_policy_overrides();
    let base_ctx = EffectiveTailContext {
        project: cli.project.clone(),
        context: active_ctx.clone(),
        use_cache: !cli.no_cache,
        strict_trust: is_strict_trust(cli.strict_trust),
        format: cli.format,
        js_overrides: js_overrides.clone(),
    };
    match cli.command {
        Commands::Init { path, kind }
        | Commands::SelfCmd {
            sub: SelfCommands::Init { path, kind },
        } => cmd_init(&cwd, &path, kind, cli.format),
        Commands::Validate { path } => {
            let explicit = path.as_deref().or(cli.project.as_deref());
            let loaded = load_project_with_policy(
                explicit,
                &cwd,
                Some(&active_ctx),
                !cli.no_cache,
                None,
                Some(&js_overrides),
            )?;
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
            let loaded = load_project_with_policy(
                explicit,
                &cwd,
                Some(&active_ctx),
                !cli.no_cache,
                None,
                Some(&js_overrides),
            )?;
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
            let loaded = load_project_with_policy(
                cli.project.as_deref(),
                &cwd,
                Some(&active_ctx),
                !cli.no_cache,
                None,
                Some(&js_overrides),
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
        } => run_task_cmd(&base_ctx, &cwd, &args, explicit_passthrough, cancellation),
        Commands::Task { sub } => {
            let loaded = load_project_with_policy(
                cli.project.as_deref(),
                &cwd,
                Some(&active_ctx),
                !cli.no_cache,
                None,
                Some(&js_overrides),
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
                TaskCommands::Help { name } => print_task_help(
                    cli.project.as_deref(),
                    &cwd,
                    &active_ctx,
                    !cli.no_cache,
                    cli.format,
                    &name,
                    &js_overrides,
                ),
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
        Commands::Job {
            sub: JobCommands::Run(args),
        } => run_job_cmd(&base_ctx, &cwd, &args, explicit_passthrough, cancellation),
        Commands::Job { sub } => {
            let loaded = load_project_with_policy(
                cli.project.as_deref(),
                &cwd,
                Some(&active_ctx),
                !cli.no_cache,
                None,
                Some(&js_overrides),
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
                JobCommands::Help { name } => print_job_help(
                    cli.project.as_deref(),
                    &cwd,
                    &active_ctx,
                    !cli.no_cache,
                    cli.format,
                    &name,
                    &js_overrides,
                ),
                JobCommands::Plan { name } => {
                    let plan = plan_job(&loaded.project, &name, &active_ctx)?;
                    if cli.format == OutputFormat::Json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&plan).unwrap_or_default()
                        );
                    } else {
                        println!("job: {} (context: {})", plan.target, plan.context);
                        if plan.instances.len() > plan.jobs.len() {
                            for inst in &plan.instances {
                                println!("  instance: {}", inst.instance_id);
                                for step in &inst.steps {
                                    println!("    {}. {}", step.step_index + 1, step.step_id);
                                }
                            }
                        } else {
                            for step in &plan.steps {
                                println!("  {}. {}", step.step_index + 1, step.step_id);
                            }
                        }
                    }
                    Ok(0)
                }
                JobCommands::Run(_) => unreachable!(),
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
            &js_overrides,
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
                js_overrides: &js_overrides,
            },
            sub,
        ),
        Commands::State { sub } => handle_state_cmd(
            sub,
            &StateCliCtx {
                explicit_project: cli.project.as_deref(),
                cwd: &cwd,
                active_ctx: &active_ctx,
                use_cache: !cli.no_cache,
                strict: is_strict_trust(cli.strict_trust),
                format: cli.format,
                cancellation,
                js_overrides: &js_overrides,
            },
        ),
        Commands::Types(args)
        | Commands::SelfCmd {
            sub: SelfCommands::Types(args),
        } => handle_types_cmd(&cwd, cli.format, &args),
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
        Commands::Completion { shell } => completion_cmd::cmd_completion(&shell),
        Commands::Complete {
            shell,
            cword,
            words,
        } => completion_cmd::cmd_dynamic_complete(&shell, cword, &words, &cwd),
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
                help: false,
                dotenv: Vec::new(),
                env: Vec::new(),
                inputs: Vec::new(),
                dry_run: false,
                force: false,
                max_parallel: None,
                cwd: None,
                name: Some(task_name),
                args: passthrough,
            };
            run_task_cmd(&base_ctx, &cwd, &args, explicit_passthrough, cancellation)
        }
    }
}

pub(crate) fn build_cli_command() -> clap::Command {
    Cli::command()
}

fn split_run_double_dash(args: &[OsString]) -> (Vec<OsString>, Vec<String>) {
    let mut i = 1usize;
    let mut subcmd: Vec<String> = Vec::new();
    while i < args.len() {
        let tok = args[i].to_string_lossy();
        if tok == "--" {
            break;
        }
        if tok.starts_with('-') {
            if matches!(
                tok.as_ref(),
                "-p" | "--project" | "-c" | "--context" | "-f" | "--format"
            ) {
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        subcmd.push(tok.into_owned());
        if subcmd.len() == 1 && !matches!(subcmd[0].as_str(), "task" | "job") {
            break;
        }
        if subcmd.len() >= 2 {
            break;
        }
        i += 1;
    }

    let is_run_target = matches!(
        subcmd
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .as_slice(),
        ["run" | "r", ..] | ["task" | "job", "run"]
    );
    if !is_run_target {
        return (args.to_vec(), Vec::new());
    }

    if let Some(pos) = args.iter().position(|a| a == "--") {
        let head = args[..pos].to_vec();
        let tail = args[pos + 1..]
            .iter()
            .filter_map(|s| s.to_str().map(str::to_owned))
            .collect();
        return (head, tail);
    }
    (args.to_vec(), Vec::new())
}

struct EffectiveTailContext {
    project: Option<PathBuf>,
    context: String,
    use_cache: bool,
    strict_trust: bool,
    format: OutputFormat,
    js_overrides: JsModulePolicyOverrides,
}

fn extract_tail_global_overrides(
    base: &EffectiveTailContext,
    tokens: &[String],
) -> EffectiveTailContext {
    let mut ctx = EffectiveTailContext {
        project: base.project.clone(),
        context: base.context.clone(),
        use_cache: base.use_cache,
        strict_trust: base.strict_trust,
        format: base.format,
        js_overrides: base.js_overrides.clone(),
    };
    let mut i = 0usize;
    while i < tokens.len() {
        let tok = tokens[i].as_str();
        if tok == "--" {
            break;
        }
        match tok {
            "-p" | "--project" => {
                if let Some(v) = tokens.get(i + 1) {
                    ctx.project = Some(PathBuf::from(v));
                    i += 2;
                    continue;
                }
            }
            "-c" | "--context" => {
                if let Some(v) = tokens.get(i + 1)
                    && !v.is_empty()
                {
                    v.clone_into(&mut ctx.context);
                    i += 2;
                    continue;
                }
            }
            "-f" | "--format" => {
                if let Some(v) = tokens.get(i + 1) {
                    match v.as_str() {
                        "json" => ctx.format = OutputFormat::Json,
                        "text" => ctx.format = OutputFormat::Text,
                        _ => {}
                    }
                    i += 2;
                    continue;
                }
            }
            "--no-cache" => ctx.use_cache = false,
            "--strict-trust" => ctx.strict_trust = true,
            "--allow-npm" => ctx.js_overrides.allow_npm = Some(true),
            "--no-npm" => ctx.js_overrides.allow_npm = Some(false),
            "--allow-github" | "--allow-remote" => ctx.js_overrides.allow_github = Some(true),
            "--no-github" | "--no-remote" => ctx.js_overrides.allow_github = Some(false),
            "--offline" => ctx.js_overrides.offline = Some(true),
            "--frozen-lockfile" => ctx.js_overrides.frozen_lockfile = Some(true),
            _ => {
                if let Some(v) = tok.strip_prefix("--project=") {
                    ctx.project = Some(PathBuf::from(v));
                } else if let Some(v) = tok.strip_prefix("--context=")
                    && !v.is_empty()
                {
                    v.clone_into(&mut ctx.context);
                } else if let Some(v) = tok.strip_prefix("--format=") {
                    match v {
                        "json" => ctx.format = OutputFormat::Json,
                        "text" => ctx.format = OutputFormat::Text,
                        _ => {}
                    }
                }
            }
        }
        i += 1;
    }
    ctx
}

fn next_flag_value(tokens: &[String], index: &mut usize, msg: &str) -> Result<String, Diagnostic> {
    *index += 1;
    tokens
        .get(*index)
        .cloned()
        .ok_or_else(|| Diagnostic::new(DiagnosticCategory::Usage, "VH202", msg.to_owned()))
}

struct TargetCliSeed<'a> {
    help: bool,
    dotenv: &'a [String],
    env: &'a [String],
    inputs: &'a [String],
    dry_run: bool,
    force: bool,
    max_parallel: Option<usize>,
    cwd: Option<&'a Path>,
    tokens: &'a [String],
    explicit_passthrough: &'a [String],
}

struct BoundTargetCli {
    help: bool,
    inputs: BTreeMap<String, String>,
    dotenv: Vec<String>,
    env: Vec<String>,
    dry_run: bool,
    force: bool,
    max_parallel: Option<usize>,
    cwd: Option<PathBuf>,
    passthrough: Vec<String>,
}

fn record_param_value(
    param: &TaskParameter,
    raw: &str,
    inputs: &mut BTreeMap<String, String>,
    repeatable_lists: &mut BTreeMap<String, Vec<String>>,
    seen_single: &mut BTreeSet<String>,
) -> Result<(), Diagnostic> {
    let normalized = normalize_and_validate_input(param, raw)?;
    if param.repeatable {
        let list = repeatable_lists.entry(param.name.clone()).or_default();
        list.push(normalized);
        let serialized = serde_json::to_string(list).unwrap_or_default();
        inputs.insert(param.name.clone(), serialized);
    } else {
        if !seen_single.insert(param.name.clone()) {
            return Err(Diagnostic::new(
                DiagnosticCategory::Usage,
                "VH202",
                format!("input {:?} was provided more than once", param.name),
            ));
        }
        inputs.insert(param.name.clone(), normalized);
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
fn bind_target_cli_args(
    target_kind: &str,
    target_name: &str,
    parameters: &[TaskParameter],
    seed: &TargetCliSeed<'_>,
) -> Result<BoundTargetCli, Diagnostic> {
    let mut bound = BoundTargetCli {
        help: seed.help,
        inputs: parse_kv_pairs(seed.inputs, "--input")?,
        dotenv: seed.dotenv.to_vec(),
        env: seed.env.to_vec(),
        dry_run: seed.dry_run,
        force: seed.force,
        max_parallel: seed.max_parallel,
        cwd: seed.cwd.map(Path::to_path_buf),
        passthrough: Vec::new(),
    };
    let mut repeatable_lists: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut seen_single: BTreeSet<String> = bound.inputs.keys().cloned().collect();
    for param in parameters {
        if let Some(existing) = bound.inputs.get(&param.name).cloned() {
            let norm = normalize_and_validate_input(param, &existing)?;
            if param.repeatable {
                repeatable_lists.insert(param.name.clone(), vec![norm]);
                let serialized =
                    serde_json::to_string(&repeatable_lists[&param.name]).unwrap_or_default();
                bound.inputs.insert(param.name.clone(), serialized);
            } else {
                bound.inputs.insert(param.name.clone(), norm);
            }
        }
    }

    let positional_params: Vec<(usize, &TaskParameter)> = parameters
        .iter()
        .filter_map(|p| p.position.map(|pos| (pos, p)))
        .collect();
    let has_positional_contract = !positional_params.is_empty();
    let mut next_pos_idx = 0usize;

    let mut i = 0usize;
    while i < seed.tokens.len() {
        let tok = seed.tokens[i].as_str();
        if tok == "--" {
            bound
                .passthrough
                .extend(seed.tokens[i + 1..].iter().cloned());
            break;
        }
        if tok == "-h" || tok == "--help" {
            bound.help = true;
            i += 1;
            continue;
        }

        // 1. Check declared task/job input flags (`--<long>`, `--no-<long>`, `--<long>=val`, `-<short>`).
        if let Some(after_dashes) = tok.strip_prefix("--") {
            let (opt, inline_val) = after_dashes
                .split_once('=')
                .map_or((after_dashes, None), |(k, v)| (k, Some(v)));
            if let Some(neg_name) = opt.strip_prefix("no-")
                && let Some(param) = parameters
                    .iter()
                    .find(|p| p.kind == TaskParameterType::Bool && p.matches_long(neg_name))
            {
                if inline_val.is_some() {
                    return Err(Diagnostic::new(
                        DiagnosticCategory::Usage,
                        "VH202",
                        format!("boolean negation flag --{opt} does not take a value"),
                    ));
                }
                record_param_value(
                    param,
                    "false",
                    &mut bound.inputs,
                    &mut repeatable_lists,
                    &mut seen_single,
                )?;
                i += 1;
                continue;
            }
            if let Some(param) = parameters.iter().find(|p| p.matches_long(opt)) {
                let raw_val = if let Some(v) = inline_val {
                    v.to_owned()
                } else if param.kind == TaskParameterType::Bool {
                    "true".to_owned()
                } else {
                    let msg = format!(
                        "option --{opt} for {target_kind} {target_name:?} requires a value"
                    );
                    next_flag_value(seed.tokens, &mut i, &msg)?
                };
                record_param_value(
                    param,
                    &raw_val,
                    &mut bound.inputs,
                    &mut repeatable_lists,
                    &mut seen_single,
                )?;
                i += 1;
                continue;
            }
        } else if tok.starts_with('-') && tok != "-" {
            let after_dash = &tok[1..];
            let (short_part, inline_val) = after_dash
                .split_once('=')
                .map_or((after_dash, None), |(k, v)| (k, Some(v)));
            if short_part.chars().count() == 1
                && let Some(short_ch) = short_part.chars().next()
                && let Some(param) = parameters.iter().find(|p| p.short == Some(short_ch))
            {
                let raw_val = if let Some(v) = inline_val {
                    v.to_owned()
                } else if param.kind == TaskParameterType::Bool {
                    "true".to_owned()
                } else {
                    let msg = format!(
                        "option -{short_ch} for {target_kind} {target_name:?} requires a value"
                    );
                    next_flag_value(seed.tokens, &mut i, &msg)?
                };
                record_param_value(
                    param,
                    &raw_val,
                    &mut bound.inputs,
                    &mut repeatable_lists,
                    &mut seen_single,
                )?;
                i += 1;
                continue;
            }
        }

        // 2. Standard runner & global flags appearing after the task/job name.
        match tok {
            "--dry-run" => {
                bound.dry_run = true;
                i += 1;
                continue;
            }
            "-F" | "--force" => {
                bound.force = true;
                i += 1;
                continue;
            }
            "-i" | "--input" => {
                let kv = next_flag_value(
                    seed.tokens,
                    &mut i,
                    &format!("{tok} requires a KEY=VALUE argument"),
                )?;
                let parsed = parse_kv_pairs(std::slice::from_ref(&kv), tok)?;
                for (k, v) in parsed {
                    if let Some(param) = parameters.iter().find(|p| p.name == k) {
                        record_param_value(
                            param,
                            &v,
                            &mut bound.inputs,
                            &mut repeatable_lists,
                            &mut seen_single,
                        )?;
                    } else {
                        bound.inputs.insert(k, v);
                    }
                }
                i += 1;
                continue;
            }
            "-e" | "--env" => {
                bound.env.push(next_flag_value(
                    seed.tokens,
                    &mut i,
                    &format!("{tok} requires a KEY=VALUE argument"),
                )?);
                i += 1;
                continue;
            }
            "-E" | "--dotenv" => {
                bound.dotenv.push(next_flag_value(
                    seed.tokens,
                    &mut i,
                    &format!("{tok} requires a path argument"),
                )?);
                i += 1;
                continue;
            }
            "--cwd" => {
                bound.cwd = Some(PathBuf::from(next_flag_value(
                    seed.tokens,
                    &mut i,
                    "--cwd requires a directory path",
                )?));
                i += 1;
                continue;
            }
            "-j" | "--jobs" | "--max-parallel" => {
                let val = next_flag_value(
                    seed.tokens,
                    &mut i,
                    &format!("{tok} requires an integer value"),
                )?;
                let n = val.parse::<usize>().map_err(|_| {
                    Diagnostic::new(
                        DiagnosticCategory::Usage,
                        "VH202",
                        format!("invalid integer for {tok}: {val:?}"),
                    )
                })?;
                bound.max_parallel = Some(n);
                i += 1;
                continue;
            }
            "-p" | "--project" | "-c" | "--context" | "-f" | "--format" => {
                let _ = next_flag_value(seed.tokens, &mut i, &format!("{tok} requires a value"))?;
                i += 1;
                continue;
            }
            "--no-cache" | "--strict-trust" | "--allow-npm" | "--no-npm" | "--allow-github"
            | "--allow-remote" | "--no-github" | "--no-remote" | "--offline"
            | "--frozen-lockfile" => {
                i += 1;
                continue;
            }
            _ => {}
        }

        if let Some(v) = tok.strip_prefix("--input=") {
            let parsed = parse_kv_pairs(&[v.to_owned()], "--input")?;
            for (k, val) in parsed {
                if let Some(param) = parameters.iter().find(|p| p.name == k) {
                    record_param_value(
                        param,
                        &val,
                        &mut bound.inputs,
                        &mut repeatable_lists,
                        &mut seen_single,
                    )?;
                } else {
                    bound.inputs.insert(k, val);
                }
            }
            i += 1;
            continue;
        }
        if let Some(v) = tok.strip_prefix("-i")
            && !tok.starts_with("--")
            && !v.is_empty()
            && !parameters.iter().any(|p| p.short == Some('i'))
        {
            let parsed = parse_kv_pairs(&[v.to_owned()], "-i")?;
            for (k, val) in parsed {
                if let Some(param) = parameters.iter().find(|p| p.name == k) {
                    record_param_value(
                        param,
                        &val,
                        &mut bound.inputs,
                        &mut repeatable_lists,
                        &mut seen_single,
                    )?;
                } else {
                    bound.inputs.insert(k, val);
                }
            }
            i += 1;
            continue;
        }
        if let Some(v) = tok.strip_prefix("--env=") {
            bound.env.push(v.to_owned());
            i += 1;
            continue;
        }
        if let Some(v) = tok.strip_prefix("--dotenv=") {
            bound.dotenv.push(v.to_owned());
            i += 1;
            continue;
        }
        if let Some(v) = tok.strip_prefix("--cwd=") {
            bound.cwd = Some(PathBuf::from(v));
            i += 1;
            continue;
        }
        if tok.starts_with("--project=")
            || tok.starts_with("--context=")
            || tok.starts_with("--format=")
        {
            i += 1;
            continue;
        }

        // 3. Unknown flags or positional arguments.
        if tok.starts_with('-') && tok != "-" {
            if !parameters.is_empty() {
                return Err(Diagnostic::new(
                    DiagnosticCategory::Usage,
                    "VH202",
                    format!(
                        "{target_kind} {target_name:?} does not define option {tok:?} (pass \"--\" before passthrough arguments)"
                    ),
                ));
            }
            bound.passthrough.push(tok.to_owned());
            i += 1;
            continue;
        }

        if let Some((_, param)) = positional_params
            .iter()
            .find(|(pos, _)| *pos == next_pos_idx)
        {
            record_param_value(
                param,
                tok,
                &mut bound.inputs,
                &mut repeatable_lists,
                &mut seen_single,
            )?;
            if !param.repeatable {
                next_pos_idx += 1;
            }
        } else if has_positional_contract {
            return Err(Diagnostic::new(
                DiagnosticCategory::Usage,
                "VH202",
                format!(
                    "{target_kind} {target_name:?} does not accept unexpected positional argument {tok:?}"
                ),
            ));
        } else {
            bound.passthrough.push(tok.to_owned());
        }
        i += 1;
    }

    bound
        .passthrough
        .extend(seed.explicit_passthrough.iter().cloned());
    Ok(bound)
}

pub(crate) fn resolve_optional_cwd(base: &Path, override_dir: Option<&Path>) -> Option<PathBuf> {
    override_dir.map(|p| {
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            base.join(p)
        }
    })
}

fn print_parameter_help(parameters: &[TaskParameter]) {
    if parameters.is_empty() {
        return;
    }
    println!("inputs:");
    for param in parameters {
        let ty = match param.kind {
            TaskParameterType::String => "string",
            TaskParameterType::Bool => "bool",
            TaskParameterType::Int => "int",
        };
        let req = if param.required {
            "required"
        } else {
            "optional"
        };
        let mut flag_parts = Vec::new();
        if let Some(short) = param.short {
            flag_parts.push(format!("-{short}"));
        }
        if let Some(long) = param.cli_long() {
            flag_parts.push(format!("--{long}"));
            if param.kind == TaskParameterType::Bool {
                flag_parts.push(format!("--no-{long}"));
            }
        }
        if let Some(pos) = param.position {
            flag_parts.push(format!("<{}> (pos {pos})", param.name));
        }
        let flag_col = flag_parts.join(", ");
        let default_part = param
            .default
            .as_deref()
            .map_or_else(String::new, |v| format!(", default={v}"));
        let choices_part = if param.selection.is_empty() {
            String::new()
        } else {
            format!(", choices={}", param.selection.join("|"))
        };
        let env_part = format!(" [env: {}]", param.env_var_name());
        let desc_part = param
            .description
            .as_deref()
            .map_or_else(String::new, |d| format!(" — {d}"));
        if flag_col.is_empty() {
            println!(
                "  {} ({ty}, {req}{default_part}{choices_part}){env_part}{desc_part}",
                param.name
            );
        } else {
            println!(
                "  {flag_col}  {} ({ty}, {req}{default_part}{choices_part}){env_part}{desc_part}",
                param.name
            );
        }
    }
}

fn format_usage_suffix(parameters: &[TaskParameter]) -> String {
    let mut positional: Vec<(usize, &TaskParameter)> = parameters
        .iter()
        .filter_map(|p| p.position.map(|pos| (pos, p)))
        .collect();
    positional.sort_by_key(|(pos, _)| *pos);
    let mut out = String::new();
    for (_, p) in positional {
        if p.required {
            let _ = write!(out, " <{}>", p.name);
        } else {
            let _ = write!(out, " [{}]", p.name);
        }
    }
    if parameters
        .iter()
        .any(|p| p.cli_long().is_some() || p.short.is_some())
    {
        out.push_str(" [options]");
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn print_task_help(
    explicit_project: Option<&Path>,
    cwd: &Path,
    active_ctx: &str,
    use_cache: bool,
    format: OutputFormat,
    name: &str,
    js_overrides: &JsModulePolicyOverrides,
) -> Result<i32, Diagnostic> {
    let loaded = load_project_with_policy(
        explicit_project,
        cwd,
        Some(active_ctx),
        use_cache,
        None,
        Some(js_overrides),
    )?;
    let def = resolve_task_definition(&loaded.project, name)?;
    if format == OutputFormat::Json {
        println!("{}", serde_json::to_string_pretty(&def).unwrap_or_default());
        return Ok(0);
    }
    println!("task: {name}");
    println!(
        "usage: vh {name}{} [-- <args>...]",
        format_usage_suffix(&def.parameters)
    );
    if let Some(d) = &def.description {
        println!("description: {d}");
    }
    if let Some(h) = &def.help {
        if h.contains('\n') {
            println!("help:\n{h}");
        } else {
            println!("help: {h}");
        }
    }
    print_parameter_help(&def.parameters);
    if !def.needs.is_empty() {
        println!("needs: {}", def.needs.join(", "));
    }
    Ok(0)
}

#[allow(clippy::too_many_arguments)]
fn print_job_help(
    explicit_project: Option<&Path>,
    cwd: &Path,
    active_ctx: &str,
    use_cache: bool,
    format: OutputFormat,
    name: &str,
    js_overrides: &JsModulePolicyOverrides,
) -> Result<i32, Diagnostic> {
    let loaded = load_project_with_policy(
        explicit_project,
        cwd,
        Some(active_ctx),
        use_cache,
        None,
        Some(js_overrides),
    )?;
    let job = loaded.project.jobs.get(name).ok_or_else(|| {
        Diagnostic::new(
            DiagnosticCategory::NotFound,
            "VH404",
            format!("job {name:?} not found"),
        )
    })?;
    if format == OutputFormat::Json {
        println!("{}", serde_json::to_string_pretty(&job).unwrap_or_default());
        return Ok(0);
    }
    let params = effective_job_parameters(&loaded.project, name);
    println!("job: {name}");
    println!(
        "usage: vh job run {name}{} [-- <args>...]",
        format_usage_suffix(&params)
    );
    if let Some(d) = &job.description {
        println!("description: {d}");
    }
    if let Some(h) = &job.help {
        if h.contains('\n') {
            println!("help:\n{h}");
        } else {
            println!("help: {h}");
        }
    }
    print_parameter_help(&params);
    if !job.steps.is_empty() {
        println!("steps:");
        for (i, step) in job.steps.iter().enumerate() {
            let label = step
                .name
                .as_deref()
                .or(step.task.as_deref())
                .unwrap_or("step");
            println!("  {}. {label}", i + 1);
        }
    }
    Ok(0)
}

#[allow(clippy::too_many_lines)]
fn run_task_cmd(
    base: &EffectiveTailContext,
    cwd: &Path,
    args: &TaskRunArgs,
    explicit_passthrough: &[String],
    cancellation: &TaskCancellation,
) -> Result<i32, Diagnostic> {
    let tail_ctx = extract_tail_global_overrides(base, &args.args);
    let wants_help = args.help
        || args
            .args
            .iter()
            .take_while(|t| t.as_str() != "--")
            .any(|t| t == "-h" || t == "--help");
    if wants_help && args.name.is_none() {
        let mut cmd = Cli::command();
        if let Some(sub) = cmd.find_subcommand_mut("run") {
            let _ = sub.print_help();
            println!();
        }
        return Ok(0);
    }
    let Some(task_name) = args.name.as_deref() else {
        return Err(Diagnostic::new(
            DiagnosticCategory::Usage,
            "VH200",
            "missing task name",
        ));
    };
    let loaded = load_project_with_policy(
        tail_ctx.project.as_deref(),
        cwd,
        Some(&tail_ctx.context),
        tail_ctx.use_cache,
        None,
        Some(&tail_ctx.js_overrides),
    )?;
    if wants_help {
        return print_task_help(
            tail_ctx.project.as_deref(),
            cwd,
            &tail_ctx.context,
            tail_ctx.use_cache,
            tail_ctx.format,
            task_name,
            &tail_ctx.js_overrides,
        );
    }
    let def = resolve_task_definition(&loaded.project, task_name)?;
    let bound = bind_target_cli_args(
        "task",
        task_name,
        &def.parameters,
        &TargetCliSeed {
            help: args.help,
            dotenv: &args.dotenv,
            env: &args.env,
            inputs: &args.inputs,
            dry_run: args.dry_run,
            force: args.force,
            max_parallel: args.max_parallel,
            cwd: args.cwd.as_deref(),
            tokens: &args.args,
            explicit_passthrough,
        },
    )?;
    if bound.help {
        return print_task_help(
            tail_ctx.project.as_deref(),
            cwd,
            &tail_ctx.context,
            tail_ctx.use_cache,
            tail_ctx.format,
            task_name,
            &tail_ctx.js_overrides,
        );
    }
    let overrides = parse_kv_pairs(&bound.env, "--env")?;
    let plan = plan_task(&loaded.project, task_name, &tail_ctx.context)?;
    let redactor = SecretRedactor::new();
    let trust = TrustStore::new(None);
    let policy = trust.policy_for(&loaded.discovered.root, tail_ctx.strict_trust)?;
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
        tail_ctx.strict_trust,
        Arc::clone(&vault_mgr),
        redactor.clone(),
    );
    let task_cwd_override = resolve_optional_cwd(cwd, bound.cwd.as_deref());
    let js_module_policy =
        resolve_js_module_policy(Some(&loaded.discovered.root), &tail_ctx.js_overrides);
    let exec_opts = ExecutionOptions {
        project_root: &loaded.discovered.root,
        entry_path: &loaded.discovered.entry,
        context: &tail_ctx.context,
        dry_run: bound.dry_run,
        force: bound.force,
        max_parallel: bound.max_parallel,
        cwd_override: task_cwd_override.as_deref(),
        cancellation,
        policy: &policy,
        redactor: &redactor,
        cli_dotenvs: &bound.dotenv,
        cli_overrides: &overrides,
        inputs: &bound.inputs,
        passthrough_args: &bound.passthrough,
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
    if tail_ctx.format == OutputFormat::Json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_default()
        );
    }
    Ok(if report.succeeded() { 0 } else { 6 })
}

#[allow(clippy::too_many_lines)]
fn run_job_cmd(
    base: &EffectiveTailContext,
    cwd: &Path,
    args: &JobRunArgs,
    explicit_passthrough: &[String],
    cancellation: &TaskCancellation,
) -> Result<i32, Diagnostic> {
    let tail_ctx = extract_tail_global_overrides(base, &args.args);
    let wants_help = args.help
        || args
            .args
            .iter()
            .take_while(|t| t.as_str() != "--")
            .any(|t| t == "-h" || t == "--help");
    if wants_help && args.name.is_none() {
        let mut cmd = Cli::command();
        if let Some(job_sub) = cmd.find_subcommand_mut("job")
            && let Some(run_sub) = job_sub.find_subcommand_mut("run")
        {
            let _ = run_sub.print_help();
            println!();
        }
        return Ok(0);
    }
    let Some(job_name) = args.name.as_deref() else {
        return Err(Diagnostic::new(
            DiagnosticCategory::Usage,
            "VH200",
            "missing job name",
        ));
    };
    let loaded = load_project_with_policy(
        tail_ctx.project.as_deref(),
        cwd,
        Some(&tail_ctx.context),
        tail_ctx.use_cache,
        None,
        Some(&tail_ctx.js_overrides),
    )?;
    if wants_help {
        return print_job_help(
            tail_ctx.project.as_deref(),
            cwd,
            &tail_ctx.context,
            tail_ctx.use_cache,
            tail_ctx.format,
            job_name,
            &tail_ctx.js_overrides,
        );
    }
    let params = effective_job_parameters(&loaded.project, job_name);
    let bound = bind_target_cli_args(
        "job",
        job_name,
        &params,
        &TargetCliSeed {
            help: args.help,
            dotenv: &args.dotenv,
            env: &args.env,
            inputs: &args.inputs,
            dry_run: args.dry_run,
            force: args.force,
            max_parallel: args.max_parallel,
            cwd: args.cwd.as_deref(),
            tokens: &args.args,
            explicit_passthrough,
        },
    )?;
    if bound.help {
        return print_job_help(
            tail_ctx.project.as_deref(),
            cwd,
            &tail_ctx.context,
            tail_ctx.use_cache,
            tail_ctx.format,
            job_name,
            &tail_ctx.js_overrides,
        );
    }
    let overrides = parse_kv_pairs(&bound.env, "--env")?;
    let plan = plan_job(&loaded.project, job_name, &tail_ctx.context)?;
    let redactor = SecretRedactor::new();
    let trust = TrustStore::new(None);
    let policy = trust.policy_for(&loaded.discovered.root, tail_ctx.strict_trust)?;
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
        tail_ctx.strict_trust,
        Arc::clone(&vault_mgr),
        redactor.clone(),
    );
    let job_cwd_override = resolve_optional_cwd(cwd, bound.cwd.as_deref());
    let js_module_policy =
        resolve_js_module_policy(Some(&loaded.discovered.root), &tail_ctx.js_overrides);
    let exec_opts = ExecutionOptions {
        project_root: &loaded.discovered.root,
        entry_path: &loaded.discovered.entry,
        context: &tail_ctx.context,
        dry_run: bound.dry_run,
        force: bound.force,
        max_parallel: bound.max_parallel,
        cwd_override: job_cwd_override.as_deref(),
        cancellation,
        policy: &policy,
        redactor: &redactor,
        cli_dotenvs: &bound.dotenv,
        cli_overrides: &overrides,
        inputs: &bound.inputs,
        passthrough_args: &bound.passthrough,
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
    let report = execute_job_plan(&loaded.project, &plan, &exec_opts)?;
    if tail_ctx.format == OutputFormat::Json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_default()
        );
    }
    Ok(if report.succeeded() { 0 } else { 6 })
}

fn detect_shim_invocation(arg0: &OsString) -> Option<String> {
    let path = Path::new(arg0);
    let file_name = path.file_name()?.to_string_lossy();
    let stem = file_name
        .strip_suffix(".exe")
        .or_else(|| file_name.strip_suffix(".EXE"))
        .unwrap_or(&file_name);
    let lower = stem.to_ascii_lowercase();
    if lower == "vh" || lower == "vhearth" {
        return None;
    }
    let shims_root = vaelhearth_tools::shims::shims_dir(&vaelhearth_tools::default_data_home());
    let canon_shims_root =
        std::fs::canonicalize(&shims_root).unwrap_or_else(|_| shims_root.clone());
    let in_shims_dir = path.parent().is_some_and(|p| {
        p == shims_root || std::fs::canonicalize(p).is_ok_and(|canon_p| canon_p == canon_shims_root)
    });
    let is_symlink = std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink());
    if in_shims_dir || is_symlink {
        Some(stem.to_owned())
    } else {
        None
    }
}

pub(crate) fn parse_kv_pairs(
    raw: &[String],
    flag: &str,
) -> Result<BTreeMap<String, String>, Diagnostic> {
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
            "import { defineConfig } from \"vael:hearth\";\nimport { task } from \"vael:tasks\";\n\ntask(\"hello\", {\n  desc: \"Print greeting\",\n  run(ctx) {\n    console.log(`hello from ${ctx.projectRoot} (${ctx.context})`);\n  },\n});\n\nexport default defineConfig({\n  env: { APP_ENV: \"development\" },\n});\n",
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

    if kind == InitFormat::Ts {
        let _ = types_cmd::cmd_types_init(
            cwd,
            &dir,
            Path::new(".vaelhearth/types"),
            false,
            false,
            OutputFormat::Json,
        )
        .map(|_| ());
    }

    if format == OutputFormat::Json {
        println!("{{\"created\":\"{}\"}}", dest.display());
    } else {
        println!("created {}", dest.display());
    }
    Ok(0)
}
