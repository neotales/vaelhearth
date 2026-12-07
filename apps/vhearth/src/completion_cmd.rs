//! Dynamic shell completion (`vh completion <shell>` & hidden `vh __complete`).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use clap::Command;
use vaelhearth_core::{
    Diagnostic, DiagnosticCategory, Project, TaskParameter, TaskParameterType,
    effective_job_parameters, known_contexts,
};
use vaelhearth_runtime::{JsModulePolicyOverrides, load_project_with_policy};

const SUPPORTED_SHELLS: &[&str] = &["bash", "sh", "zsh", "fish", "pwsh", "powershell", "nushell"];

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct CompletionItem {
    pub value: String,
    pub description: String,
}

impl CompletionItem {
    fn new(value: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            description: description.into(),
        }
    }
}

pub(crate) fn cmd_completion(shell: &str) -> Result<i32, Diagnostic> {
    let script = match shell.to_ascii_lowercase().as_str() {
        "bash" => bash_script(),
        "sh" => sh_script(),
        "zsh" => zsh_script(),
        "fish" => fish_script(),
        "powershell" | "pwsh" => powershell_script(),
        "nushell" | "nu" => nushell_script(),
        other => {
            return Err(Diagnostic::new(
                DiagnosticCategory::Usage,
                "VH203",
                format!(
                    "unsupported completion shell {other:?}; expected bash, sh, zsh, fish, pwsh, powershell, or nushell"
                ),
            ));
        }
    };
    print!("{script}");
    Ok(0)
}

#[allow(clippy::unnecessary_wraps)]
pub(crate) fn cmd_dynamic_complete(
    shell: &str,
    cword: usize,
    raw_words: &[String],
    cwd: &Path,
) -> Result<i32, Diagnostic> {
    let items = compute_completions(shell, cword, raw_words, cwd);
    let shell_lower = shell.to_ascii_lowercase();
    for item in items {
        let desc = sanitize_description(&item.description);
        match shell_lower.as_str() {
            "bash" | "sh" => println!("{}", item.value),
            _ => {
                if desc.is_empty() {
                    println!("{}", item.value);
                } else {
                    println!("{}\t{}", item.value, desc);
                }
            }
        }
    }
    Ok(0)
}

pub(crate) fn compute_completions(
    shell: &str,
    cword: usize,
    raw_words: &[String],
    cwd: &Path,
) -> Vec<CompletionItem> {
    let is_bash = shell.eq_ignore_ascii_case("bash");
    let (norm_words, norm_cword, bash_eq_prefix) = if is_bash {
        normalize_bash_equals(raw_words, cword)
    } else {
        (raw_words.to_vec(), cword, None)
    };

    let current = norm_words.get(norm_cword).cloned().unwrap_or_default();
    let prev = norm_cword
        .checked_sub(1)
        .and_then(|i| norm_words.get(i))
        .map(String::as_str);
    let before = norm_words
        .get(..norm_cword.min(norm_words.len()))
        .unwrap_or(&[]);

    let (explicit_project, active_ctx) = extract_project_and_context(&norm_words);
    let loaded_project =
        load_project_silent(explicit_project.as_deref(), cwd, active_ctx.as_deref());

    let ctx = CompleteCtx {
        root_cmd: crate::build_cli_command(),
        before,
        prev,
        current: &current,
        project: loaded_project.as_ref(),
    };

    let mut items = resolve_items(&ctx);
    if let Some(eq_prefix) = bash_eq_prefix {
        for item in &mut items {
            if let Some(stripped) = item.value.strip_prefix(&eq_prefix) {
                item.value = stripped.to_owned();
            }
        }
    }
    dedupe_preserve_order(items)
}

struct CompleteCtx<'a> {
    root_cmd: Command,
    before: &'a [String],
    prev: Option<&'a str>,
    current: &'a str,
    project: Option<&'a Project>,
}

fn resolve_items(ctx: &CompleteCtx<'_>) -> Vec<CompletionItem> {
    // 1. Check inline `flag=value` syntax like `--input=foo`, `-ifoo`, `--format=json`, `--context=prod`.
    if let Some(items) = complete_inline_flag_value(ctx) {
        return items;
    }

    // 2. Check previous token expecting a flag argument (`-i env`, `-c prod`, `-f json`, `--target systemd`, ...).
    if let Some(prev) = ctx.prev
        && let Some(items) = complete_flag_value_for_flag(ctx, prev)
    {
        return items;
    }

    // 3. Walk command path & remaining positionals (excluding program name `words[0]`).
    let scan = scan_command_line(
        &ctx.root_cmd,
        ctx.project,
        ctx.before.get(1..).unwrap_or(&[]),
    );

    // 4. Flag completion when the current word starts with `-`.
    if ctx.current.starts_with('-') {
        return complete_flags(ctx.project, &ctx.root_cmd, &scan, ctx.current);
    }

    // 5. Context-specific positional / target-input completion.
    complete_positionals(ctx, &scan)
}

struct CommandScan<'a> {
    cmd_path: Vec<&'a Command>,
    active_cmd: &'a Command,
    positionals: Vec<String>,
    shorthand_task: Option<String>,
    used_inputs: BTreeSet<String>,
    positional_arg_count: usize,
}

#[allow(clippy::too_many_lines)]
fn scan_command_line<'a>(
    root: &'a Command,
    project: Option<&Project>,
    tokens: &[String],
) -> CommandScan<'a> {
    let mut cmd_path: Vec<&'a Command> = Vec::new();
    let mut active = root;
    let mut positionals = Vec::new();
    let mut shorthand_task = None;
    let mut used_inputs = BTreeSet::new();
    let mut positional_arg_count = 0usize;

    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i].as_str();
        if tok == "--" {
            break;
        }
        if let Some(after_eq) = tok.strip_prefix("--input=") {
            if let Some((k, _)) = after_eq.split_once('=') {
                used_inputs.insert(k.to_owned());
            }
            i += 1;
            continue;
        }

        // Resolve target parameters once task/job token has been seen.
        let target_params =
            resolve_scan_parameters(project, &cmd_path, &positionals, shorthand_task.as_deref());
        if tok.starts_with('-') && tok != "-" {
            if tok == "-i" || tok == "--input" {
                if let Some(val) = tokens.get(i + 1)
                    && let Some((k, _)) = val.split_once('=')
                {
                    used_inputs.insert(k.to_owned());
                }
                i += 2;
                continue;
            }
            if !target_params.is_empty() {
                if let Some(after_dashes) = tok.strip_prefix("--") {
                    let (opt, inline) = after_dashes
                        .split_once('=')
                        .map_or((after_dashes, None), |(k, v)| (k, Some(v)));
                    if let Some(neg) = opt.strip_prefix("no-")
                        && let Some(param) = target_params
                            .iter()
                            .find(|p| p.kind == TaskParameterType::Bool && p.matches_long(neg))
                    {
                        if !param.repeatable {
                            used_inputs.insert(param.name.clone());
                        }
                        i += 1;
                        continue;
                    }
                    if let Some(param) = target_params.iter().find(|p| p.matches_long(opt)) {
                        if !param.repeatable {
                            used_inputs.insert(param.name.clone());
                        }
                        if inline.is_none() && param.kind != TaskParameterType::Bool {
                            i += 2;
                        } else {
                            i += 1;
                        }
                        continue;
                    }
                } else {
                    let after_dash = &tok[1..];
                    let (short_part, inline) = after_dash
                        .split_once('=')
                        .map_or((after_dash, None), |(k, v)| (k, Some(v)));
                    if short_part.chars().count() == 1
                        && let Some(ch) = short_part.chars().next()
                        && let Some(param) = target_params.iter().find(|p| p.short == Some(ch))
                    {
                        if !param.repeatable {
                            used_inputs.insert(param.name.clone());
                        }
                        if inline.is_none() && param.kind != TaskParameterType::Bool {
                            i += 2;
                        } else {
                            i += 1;
                        }
                        continue;
                    }
                }
            }
            if let Some(rest) = tok.strip_prefix("-i")
                && !rest.is_empty()
            {
                if let Some((k, _)) = rest.split_once('=') {
                    used_inputs.insert(k.to_owned());
                }
                i += 1;
                continue;
            }
            if flag_takes_value(active, root, tok) {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }

        if positionals.is_empty()
            && shorthand_task.is_none()
            && let Some(sub) = find_visible_subcommand(active, tok)
        {
            cmd_path.push(sub);
            active = sub;
            i += 1;
            continue;
        }

        if cmd_path.is_empty() && shorthand_task.is_none() {
            shorthand_task = Some(tok.to_owned());
        } else {
            let target_already_chosen = !positionals.is_empty() || shorthand_task.is_some();
            if target_already_chosen {
                if let Some(pos_param) = target_params
                    .iter()
                    .find(|p| p.position == Some(positional_arg_count))
                {
                    if !pos_param.repeatable {
                        used_inputs.insert(pos_param.name.clone());
                    }
                    if !pos_param.repeatable {
                        positional_arg_count += 1;
                    }
                } else {
                    positional_arg_count += 1;
                }
            }
            positionals.push(tok.to_owned());
        }
        i += 1;
    }

    CommandScan {
        cmd_path,
        active_cmd: active,
        positionals,
        shorthand_task,
        used_inputs,
        positional_arg_count,
    }
}

fn resolve_scan_parameters(
    project: Option<&Project>,
    cmd_path: &[&Command],
    positionals: &[String],
    shorthand_task: Option<&str>,
) -> Vec<TaskParameter> {
    let Some(project) = project else {
        return Vec::new();
    };
    let path_names: Vec<&str> = cmd_path.iter().map(|c| c.get_name()).collect();
    match path_names.as_slice() {
        ["job", "run"] => positionals
            .first()
            .map_or_else(Vec::new, |j| collect_job_parameters(project, j)),
        ["run"] | ["task", "run"] => positionals
            .first()
            .map_or_else(Vec::new, |t| collect_task_parameters(project, t)),
        [] => shorthand_task.map_or_else(Vec::new, |t| collect_task_parameters(project, t)),
        _ => Vec::new(),
    }
}

fn find_visible_subcommand<'a>(parent: &'a Command, token: &str) -> Option<&'a Command> {
    let normalized = if token == "self" { "self-cmd" } else { token };
    parent.get_subcommands().find(|sub| {
        !sub.is_hide_set()
            && (sub.get_name() == normalized || sub.get_all_aliases().any(|a| a == token))
    })
}

fn flag_takes_value(active: &Command, root: &Command, tok: &str) -> bool {
    if tok.contains('=') {
        return false;
    }
    let check_cmd = |cmd: &Command| {
        cmd.get_arguments().any(|arg| {
            arg.get_num_args().is_some_and(|r| r.takes_values())
                && (arg.get_short().is_some_and(|s| tok == format!("-{s}"))
                    || arg.get_long().is_some_and(|l| tok == format!("--{l}"))
                    || arg
                        .get_all_aliases()
                        .is_some_and(|aliases| aliases.iter().any(|a| tok == format!("--{a}"))))
        })
    };
    if check_cmd(active) || check_cmd(root) {
        return true;
    }
    // Also recognize task-run value flags when using direct `vh <task>` shorthand.
    matches!(
        tok,
        "-E" | "--dotenv"
            | "-e"
            | "--env"
            | "-i"
            | "--input"
            | "-j"
            | "--jobs"
            | "--max-parallel"
            | "--cwd"
    )
}

fn complete_inline_flag_value(ctx: &CompleteCtx<'_>) -> Option<Vec<CompletionItem>> {
    if let Some(partial) = ctx.current.strip_prefix("--input=") {
        let scan = scan_command_line(
            &ctx.root_cmd,
            ctx.project,
            ctx.before.get(1..).unwrap_or(&[]),
        );
        return Some(complete_task_inputs(
            ctx.project,
            &scan,
            partial,
            "--input=",
        ));
    }
    if ctx.current.starts_with("-i") && ctx.current.len() > 2 && !ctx.current.starts_with("--") {
        let scan = scan_command_line(
            &ctx.root_cmd,
            ctx.project,
            ctx.before.get(1..).unwrap_or(&[]),
        );
        let params = target_parameters_for_scan(ctx.project, &scan);
        if let Some(eq_after_short) = ctx.current.strip_prefix("-i=")
            && let Some(param) = params.iter().find(|p| p.short == Some('i'))
        {
            return Some(param_value_completions(param, "-i=", eq_after_short));
        }
        if !params.iter().any(|p| p.short == Some('i')) {
            let partial = &ctx.current[2..];
            return Some(complete_task_inputs(ctx.project, &scan, partial, "-i"));
        }
    }
    // Check inline `--<param>=<val>` and `-<short>=<val>` for declared task/job inputs.
    if let Some((flag_part, val_partial)) = ctx.current.split_once('=') {
        let scan = scan_command_line(
            &ctx.root_cmd,
            ctx.project,
            ctx.before.get(1..).unwrap_or(&[]),
        );
        let params = target_parameters_for_scan(ctx.project, &scan);
        if let Some(long_opt) = flag_part.strip_prefix("--")
            && let Some(param) = params.iter().find(|p| p.matches_long(long_opt))
        {
            return Some(param_value_completions(
                param,
                &format!("--{long_opt}="),
                val_partial,
            ));
        }
        if let Some(short_str) = flag_part.strip_prefix('-')
            && !flag_part.starts_with("--")
            && short_str.chars().count() == 1
            && let Some(ch) = short_str.chars().next()
            && let Some(param) = params.iter().find(|p| p.short == Some(ch))
        {
            return Some(param_value_completions(
                param,
                &format!("-{ch}="),
                val_partial,
            ));
        }
    }
    for (prefix, flag) in [
        ("--context=", "--context"),
        ("--format=", "--format"),
        ("--kind=", "--kind"),
        ("--target=", "--target"),
        ("--shell=", "--shell"),
    ] {
        if let Some(partial) = ctx.current.strip_prefix(prefix) {
            let sub_ctx = CompleteCtx {
                root_cmd: ctx.root_cmd.clone(),
                before: ctx.before,
                prev: ctx.prev,
                current: partial,
                project: ctx.project,
            };
            if let Some(mut vals) = complete_flag_value_for_flag(&sub_ctx, flag) {
                for item in &mut vals {
                    item.value = format!("{prefix}{}", item.value);
                }
                return Some(vals);
            }
        }
    }
    None
}

fn complete_flag_value_for_flag(ctx: &CompleteCtx<'_>, flag: &str) -> Option<Vec<CompletionItem>> {
    let scan = scan_command_line(
        &ctx.root_cmd,
        ctx.project,
        ctx.before.get(1..).unwrap_or(&[]),
    );
    let params = target_parameters_for_scan(ctx.project, &scan);
    if !params.is_empty() {
        if let Some(long_opt) = flag.strip_prefix("--")
            && let Some(param) = params
                .iter()
                .find(|p| p.kind != TaskParameterType::Bool && p.matches_long(long_opt))
        {
            return Some(param_value_completions(param, "", ctx.current));
        }
        if let Some(short_str) = flag.strip_prefix('-')
            && !flag.starts_with("--")
            && short_str.chars().count() == 1
            && let Some(ch) = short_str.chars().next()
            && let Some(param) = params
                .iter()
                .find(|p| p.kind != TaskParameterType::Bool && p.short == Some(ch))
        {
            return Some(param_value_completions(param, "", ctx.current));
        }
    }
    match flag {
        "-i" | "--input" => Some(complete_task_inputs(ctx.project, &scan, ctx.current, "")),
        "-c" | "--context" => Some(complete_contexts(ctx.project, ctx.current)),
        "-f" | "--format" => Some(filter_prefix(
            [
                CompletionItem::new("text", "Human-readable text output"),
                CompletionItem::new("json", "Structured JSON output"),
            ],
            ctx.current,
        )),
        "--kind" | "--to" => {
            let top = scan.cmd_path.first().map_or("", |c| c.get_name());
            let is_init = top == "init"
                || (top == "self-cmd"
                    && scan.cmd_path.get(1).is_some_and(|c| c.get_name() == "init"));
            let mut items = vec![
                CompletionItem::new("yaml", "YAML manifest"),
                CompletionItem::new("json", "JSON manifest"),
                CompletionItem::new("toml", "TOML manifest"),
                CompletionItem::new("dotenv", ".env key-value format"),
            ];
            if is_init {
                items.push(CompletionItem::new("ts", "TypeScript .vaelenv.ts"));
            }
            Some(filter_prefix(items, ctx.current))
        }
        "--target" => {
            if scan
                .cmd_path
                .first()
                .is_some_and(|c| c.get_name() == "schedule")
            {
                return Some(filter_prefix(
                    [
                        CompletionItem::new("systemd", "systemd user service + timer"),
                        CompletionItem::new("cron", "Crontab schedule entries"),
                        CompletionItem::new("launchd", "macOS launchd plist"),
                        CompletionItem::new("taskscheduler", "Windows Task Scheduler XML"),
                    ],
                    ctx.current,
                ));
            }
            if scan
                .cmd_path
                .first()
                .is_some_and(|c| c.get_name() == "use" || c.get_name() == "tool")
            {
                return Some(filter_prefix(
                    [
                        CompletionItem::new("project", "Project-local tool store"),
                        CompletionItem::new("user", "User bin directory"),
                        CompletionItem::new("host", "System-wide host target"),
                    ],
                    ctx.current,
                ));
            }
            None
        }
        "--shell" => Some(complete_shell_names(ctx.current)),
        _ if flag_takes_value(scan.active_cmd, &ctx.root_cmd, flag) => Some(Vec::new()),
        _ => None,
    }
}

fn complete_flags(
    project: Option<&Project>,
    root: &Command,
    scan: &CommandScan<'_>,
    current: &str,
) -> Vec<CompletionItem> {
    let mut items = collect_target_input_flags(project, scan, current);
    let collect = |cmd: &Command, dst: &mut Vec<CompletionItem>| {
        for arg in cmd.get_arguments() {
            if arg.is_hide_set() {
                continue;
            }
            let help = arg
                .get_help()
                .map_or_default(std::string::ToString::to_string);
            if let Some(long) = arg.get_long() {
                dst.push(CompletionItem::new(format!("--{long}"), help.clone()));
            }
            if let Some(short) = arg.get_short()
                && (current.len() <= 2 || !current.starts_with("--"))
            {
                dst.push(CompletionItem::new(format!("-{short}"), help));
            }
        }
    };

    if scan.shorthand_task.is_some()
        && let Some(run_cmd) = root.find_subcommand("run")
    {
        collect(run_cmd, &mut items);
    } else {
        collect(scan.active_cmd, &mut items);
    }
    collect(root, &mut items);
    items.push(CompletionItem::new("--help", "Print help"));
    if !current.starts_with("--") {
        items.push(CompletionItem::new("-h", "Print help"));
    }

    filter_prefix(items, current)
}

fn collect_target_input_flags(
    project: Option<&Project>,
    scan: &CommandScan<'_>,
    current: &str,
) -> Vec<CompletionItem> {
    let mut items = Vec::new();
    let params = target_parameters_for_scan(project, scan);
    for param in params {
        if !param.repeatable && scan.used_inputs.contains(&param.name) {
            continue;
        }
        let desc = format_param_description(&param);
        if let Some(long) = param.cli_long() {
            items.push(CompletionItem::new(format!("--{long}"), desc.clone()));
            if param.kind == TaskParameterType::Bool {
                items.push(CompletionItem::new(
                    format!("--no-{long}"),
                    format!("Disable {} (false)", param.name),
                ));
            }
        }
        if let Some(short) = param.short
            && !current.starts_with("--")
        {
            items.push(CompletionItem::new(format!("-{short}"), desc));
        }
    }
    items
}

fn complete_positionals(ctx: &CompleteCtx<'_>, scan: &CommandScan<'_>) -> Vec<CompletionItem> {
    let path_names: Vec<&str> = scan.cmd_path.iter().map(|c| c.get_name()).collect();
    match path_names.as_slice() {
        [] => {
            if ctx.before.len() <= 1 || scan.shorthand_task.is_none() {
                let mut items = subcommand_items(scan.active_cmd);
                items.extend(task_items(ctx.project));
                filter_prefix(items, ctx.current)
            } else {
                complete_selected_target_positionals(ctx, scan)
            }
        }
        ["run"] | ["task", "run" | "help" | "plan"] if scan.positionals.is_empty() => {
            filter_prefix(task_items(ctx.project), ctx.current)
        }
        ["job", "run" | "help" | "plan"] if scan.positionals.is_empty() => {
            filter_prefix(job_items(ctx.project), ctx.current)
        }
        ["run"] | ["task" | "job", "run"] => complete_selected_target_positionals(ctx, scan),
        ["completion"] | ["shell", "activate"] if scan.positionals.is_empty() => {
            complete_shell_names(ctx.current)
        }
        ["shell", "hook"] if scan.positionals.is_empty() => {
            let mut shells = complete_shell_names(ctx.current);
            shells.retain(|s| s.value != "sh");
            shells
        }
        ["vault", "keys" | "get" | "set" | "remove"] if scan.positionals.is_empty() => {
            filter_prefix(vault_items(ctx.project), ctx.current)
        }
        [
            "tool",
            "install" | "where" | "remove" | "update" | "pin" | "unpin",
        ] if scan.positionals.is_empty() => filter_prefix(tool_items(ctx.project), ctx.current),
        ["schedule", "next" | "run"] if scan.positionals.is_empty() => {
            filter_prefix(schedule_target_items(ctx.project), ctx.current)
        }
        _ => {
            if scan.positionals.is_empty() {
                filter_prefix(subcommand_items(scan.active_cmd), ctx.current)
            } else {
                Vec::new()
            }
        }
    }
}

fn complete_selected_target_positionals(
    ctx: &CompleteCtx<'_>,
    scan: &CommandScan<'_>,
) -> Vec<CompletionItem> {
    let params = target_parameters_for_scan(ctx.project, scan);
    if let Some(pos_param) = params
        .iter()
        .find(|p| p.position == Some(scan.positional_arg_count))
    {
        return param_value_completions(pos_param, "", ctx.current);
    }
    if ctx.current.is_empty() {
        return collect_target_input_flags(ctx.project, scan, "--");
    }
    Vec::new()
}

fn target_parameters_for_scan(
    project: Option<&Project>,
    scan: &CommandScan<'_>,
) -> Vec<TaskParameter> {
    resolve_scan_parameters(
        project,
        &scan.cmd_path,
        &scan.positionals,
        scan.shorthand_task.as_deref(),
    )
}

fn param_value_completions(
    param: &TaskParameter,
    prefix: &str,
    val_partial: &str,
) -> Vec<CompletionItem> {
    let mut out = Vec::new();
    for choice in &param.selection {
        if choice.starts_with(val_partial) {
            out.push(CompletionItem::new(
                format!("{prefix}{choice}"),
                param.description.as_deref().unwrap_or("allowed choice"),
            ));
        }
    }
    if param.kind == TaskParameterType::Bool {
        for b in ["true", "false"] {
            if b.starts_with(val_partial) && !out.iter().any(|i| i.value == format!("{prefix}{b}"))
            {
                out.push(CompletionItem::new(
                    format!("{prefix}{b}"),
                    param.description.as_deref().unwrap_or("boolean input"),
                ));
            }
        }
    }
    if let Some(default_val) = &param.default
        && default_val.starts_with(val_partial)
        && !out
            .iter()
            .any(|i| i.value == format!("{prefix}{default_val}"))
    {
        out.push(CompletionItem::new(
            format!("{prefix}{default_val}"),
            "default value",
        ));
    }
    out
}

fn format_param_description(param: &TaskParameter) -> String {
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
    let def = param
        .default
        .as_deref()
        .map_or_else(String::new, |d| format!(", default={d}"));
    let meta = format!("({ty}, {req}{def})");
    param
        .description
        .as_deref()
        .map_or(meta.clone(), |d| format!("{meta} {d}"))
}

fn complete_task_inputs(
    project: Option<&Project>,
    scan: &CommandScan<'_>,
    partial: &str,
    prefix: &str,
) -> Vec<CompletionItem> {
    let params = target_parameters_for_scan(project, scan);
    if params.is_empty() {
        return Vec::new();
    }

    let mut out = Vec::new();
    if let Some((key, val_partial)) = partial.split_once('=') {
        let Some(param) = params.iter().find(|p| p.name == key) else {
            return Vec::new();
        };
        return param_value_completions(param, &format!("{prefix}{key}="), val_partial);
    }

    for param in params {
        if (!param.repeatable && scan.used_inputs.contains(&param.name))
            || !param.name.starts_with(partial)
        {
            continue;
        }
        out.push(CompletionItem::new(
            format!("{prefix}{}=", param.name),
            format_param_description(&param),
        ));
    }
    out
}

fn collect_task_parameters(project: &Project, task_name: &str) -> Vec<TaskParameter> {
    if let Ok(resolved) = vaelhearth_core::resolve_task_definition(project, task_name) {
        return resolved.parameters;
    }
    project
        .tasks
        .get(task_name)
        .map_or_default(|t| t.parameters.clone())
}

fn collect_job_parameters(project: &Project, job_name: &str) -> Vec<TaskParameter> {
    effective_job_parameters(project, job_name)
}

fn subcommand_items(cmd: &Command) -> Vec<CompletionItem> {
    cmd.get_subcommands()
        .filter(|sub| !sub.is_hide_set())
        .map(|sub| {
            let name = if sub.get_name() == "self-cmd" {
                "self".to_owned()
            } else {
                sub.get_name().to_owned()
            };
            let desc = sub
                .get_about()
                .map_or_default(std::string::ToString::to_string);
            CompletionItem::new(name, desc)
        })
        .collect()
}

fn task_items(project: Option<&Project>) -> Vec<CompletionItem> {
    let Some(proj) = project else {
        return Vec::new();
    };
    proj.tasks
        .iter()
        .filter(|(_, t)| !t.template)
        .map(|(k, t)| {
            let desc = t.description.as_deref().unwrap_or("");
            let label = if desc.is_empty() {
                "task".to_owned()
            } else {
                desc.to_owned()
            };
            CompletionItem::new(k, label)
        })
        .collect()
}

fn job_items(project: Option<&Project>) -> Vec<CompletionItem> {
    let Some(proj) = project else {
        return Vec::new();
    };
    proj.jobs
        .iter()
        .map(|(k, j)| {
            let desc = j.description.as_deref().unwrap_or("");
            let label = if desc.is_empty() {
                "job".to_owned()
            } else {
                desc.to_owned()
            };
            CompletionItem::new(k, label)
        })
        .collect()
}

fn vault_items(project: Option<&Project>) -> Vec<CompletionItem> {
    let Some(proj) = project else {
        return Vec::new();
    };
    proj.vaults
        .iter()
        .map(|v| CompletionItem::new(&v.name, format!("{} vault", v.driver)))
        .collect()
}

fn tool_items(project: Option<&Project>) -> Vec<CompletionItem> {
    let Some(proj) = project else {
        return Vec::new();
    };
    proj.tools
        .iter()
        .map(|t| {
            let ver = t.version.as_deref().unwrap_or("latest");
            CompletionItem::new(&t.id, format!("tool ({ver})"))
        })
        .collect()
}

fn schedule_target_items(project: Option<&Project>) -> Vec<CompletionItem> {
    let Some(proj) = project else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for (k, t) in &proj.tasks {
        if t.schedule.is_some() {
            items.push(CompletionItem::new(k, "scheduled task"));
        }
    }
    for (k, j) in &proj.jobs {
        if j.schedule.is_some() {
            items.push(CompletionItem::new(k, "scheduled job"));
        }
    }
    items
}

fn complete_contexts(project: Option<&Project>, current: &str) -> Vec<CompletionItem> {
    let Some(proj) = project else {
        return filter_prefix([CompletionItem::new("default", "Default context")], current);
    };
    let items = known_contexts(proj)
        .into_iter()
        .map(|c| CompletionItem::new(c, "context"));
    filter_prefix(items, current)
}

fn complete_shell_names(current: &str) -> Vec<CompletionItem> {
    filter_prefix(
        SUPPORTED_SHELLS
            .iter()
            .map(|s| CompletionItem::new(*s, format!("{s} shell"))),
        current,
    )
}

fn extract_project_and_context(words: &[String]) -> (Option<PathBuf>, Option<String>) {
    let mut project = None;
    let mut context = None;
    let mut i = 1;
    while i < words.len() {
        let tok = words[i].as_str();
        if tok == "--" {
            break;
        }
        if let Some(p) = tok.strip_prefix("--project=") {
            project = Some(PathBuf::from(p));
        } else if (tok == "-p" || tok == "--project")
            && let Some(p) = words.get(i + 1)
            && !p.is_empty()
        {
            project = Some(PathBuf::from(p));
            i += 1;
        } else if let Some(c) = tok.strip_prefix("--context=") {
            context = Some(c.to_owned());
        } else if (tok == "-c" || tok == "--context")
            && let Some(c) = words.get(i + 1)
            && !c.is_empty()
        {
            context = Some(c.to_owned());
            i += 1;
        }
        i += 1;
    }
    (project, context)
}

fn load_project_silent(
    explicit: Option<&Path>,
    cwd: &Path,
    active_ctx: Option<&str>,
) -> Option<Project> {
    let ctx = active_ctx.unwrap_or(vaelhearth_core::DEFAULT_CONTEXT);
    let overrides = JsModulePolicyOverrides::default();
    load_project_with_policy(explicit, cwd, Some(ctx), true, None, Some(&overrides))
        .ok()
        .map(|loaded| loaded.project)
}

/// Bash splits `COMP_WORDS` around `=` by default (`COMP_WORDBREAKS`).
/// Rejoin `flag = value` and `key = value` tokens cleanly so completions match `prefix=value`.
fn normalize_bash_equals(
    raw_words: &[String],
    cword: usize,
) -> (Vec<String>, usize, Option<String>) {
    let mut words = Vec::with_capacity(raw_words.len());
    let mut mapped_cword = 0usize;
    let mut i = 0usize;
    while i < raw_words.len() {
        if i == cword {
            mapped_cword = words.len();
        }
        let cur = raw_words[i].as_str();
        if i + 1 < raw_words.len() && raw_words[i + 1] == "=" {
            let val = raw_words.get(i + 2).map_or("", String::as_str);
            let joined = format!("{cur}={val}");
            let spans_cword = cword == i || cword == i + 1 || cword == i + 2;
            if spans_cword {
                mapped_cword = words.len();
            }
            words.push(joined);
            i += if i + 2 < raw_words.len() { 3 } else { 2 };
            continue;
        }
        words.push(cur.to_owned());
        i += 1;
    }
    if cword >= raw_words.len() {
        mapped_cword = words.len();
    }

    let eq_prefix = words.get(mapped_cword).and_then(|tok| {
        if let Some((before_eq, _)) = tok.split_once('=') {
            Some(format!("{before_eq}="))
        } else {
            None
        }
    });
    (words, mapped_cword, eq_prefix)
}

fn filter_prefix<I>(items: I, prefix: &str) -> Vec<CompletionItem>
where
    I: IntoIterator<Item = CompletionItem>,
{
    items
        .into_iter()
        .filter(|i| i.value.starts_with(prefix))
        .collect()
}

fn dedupe_preserve_order(items: Vec<CompletionItem>) -> Vec<CompletionItem> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if seen.insert(item.value.clone()) {
            out.push(item);
        }
    }
    out
}

fn sanitize_description(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn bash_script() -> &'static str {
    concat!(
        "# Vaelhearth dynamic completion for bash\n",
        "_vh_complete() {\n",
        "  local cur=\"${COMP_WORDS[COMP_CWORD]:-}\"\n",
        "  local lines=\"\"\n",
        "  lines=\"$(vh __complete --shell bash --cword \"$COMP_CWORD\" -- \"${COMP_WORDS[@]}\" 2>/dev/null)\" || return 0\n",
        "  COMPREPLY=()\n",
        "  local line\n",
        "  while IFS= read -r line; do\n",
        "    [[ -n \"$line\" ]] && COMPREPLY+=(\"$line\")\n",
        "  done <<< \"$lines\"\n",
        "  local c\n",
        "  for c in \"${COMPREPLY[@]}\"; do\n",
        "    if [[ \"$c\" == *= ]]; then\n",
        "      compopt -o nospace 2>/dev/null || true\n",
        "      break\n",
        "    fi\n",
        "  done\n",
        "}\n",
        "complete -o default -F _vh_complete vh vhearth\n",
    )
}

fn sh_script() -> &'static str {
    concat!(
        "# Vaelhearth POSIX sh completion helper (delegates when sourced in bash/zsh)\n",
        "vh_complete() {\n",
        "  vh __complete --shell sh --cword \"$#\" -- vh \"$@\" 2>/dev/null\n",
        "}\n",
        "vhearth_complete() {\n",
        "  vhearth __complete --shell sh --cword \"$#\" -- vhearth \"$@\" 2>/dev/null\n",
        "}\n",
        "if [ -n \"${BASH_VERSION:-}\" ]; then\n",
        "  eval \"$(vh completion bash 2>/dev/null)\"\n",
        "elif [ -n \"${ZSH_VERSION:-}\" ]; then\n",
        "  eval \"$(vh completion zsh 2>/dev/null)\"\n",
        "fi\n",
    )
}

fn zsh_script() -> &'static str {
    concat!(
        "#compdef vh vhearth\n",
        "_vh_dynamic() {\n",
        "  local -a lines entries\n",
        "  local line val desc\n",
        "  local has_eq=0\n",
        "  lines=(${(f)\"$(vh __complete --shell zsh --cword $((CURRENT - 1)) -- \"${words[@]}\" 2>/dev/null)\"})\n",
        "  (( ${#lines[@]} == 0 )) && return 1\n",
        "  entries=()\n",
        "  for line in \"${lines[@]}\"; do\n",
        "    val=\"${line%%$'\\t'*}\"\n",
        "    desc=\"${line#*$'\\t'}\"\n",
        "    [[ \"$val\" == \"$line\" ]] && desc=\"\"\n",
        "    [[ \"$val\" == *= ]] && has_eq=1\n",
        "    if [[ -n \"$desc\" ]]; then\n",
        "      entries+=(\"${val//:/\\\\:}:${desc}\")\n",
        "    else\n",
        "      entries+=(\"${val//:/\\\\:}\")\n",
        "    fi\n",
        "  done\n",
        "  if (( has_eq )); then\n",
        "    _describe -t vaelhearth 'vaelhearth' entries -S ''\n",
        "  else\n",
        "    _describe -t vaelhearth 'vaelhearth' entries\n",
        "  fi\n",
        "}\n",
        "compdef _vh_dynamic vh vhearth\n",
    )
}

fn fish_script() -> &'static str {
    concat!(
        "# Vaelhearth dynamic completion for fish\n",
        "function __vh_complete\n",
        "  set -l tokens (commandline -opc)\n",
        "  set -l current (commandline -ct)\n",
        "  set -l cword (count $tokens)\n",
        "  vh __complete --shell fish --cword $cword -- $tokens $current 2>/dev/null\n",
        "end\n",
        "complete -c vh -f -a '(__vh_complete)'\n",
        "complete -c vhearth -f -a '(__vh_complete)'\n",
    )
}

fn powershell_script() -> &'static str {
    concat!(
        "# Vaelhearth dynamic completion for pwsh & Windows PowerShell\n",
        "$script:__vhCompleter = {\n",
        "  param($wordToComplete, $commandAst, $cursorPosition)\n",
        "  $tokens = @()\n",
        "  foreach ($el in $commandAst.CommandElements) {\n",
        "    $tokens += $el.ToString()\n",
        "  }\n",
        "  if ([string]::IsNullOrEmpty($wordToComplete) -and ($cursorPosition -gt $commandAst.Extent.EndOffset)) {\n",
        "    $tokens += ''\n",
        "  }\n",
        "  $cword = [Math]::Max(0, $tokens.Count - 1)\n",
        "  $lines = & vh __complete --shell pwsh --cword $cword -- @tokens 2>$null\n",
        "  foreach ($line in $lines) {\n",
        "    if ([string]::IsNullOrWhiteSpace($line)) { continue }\n",
        "    $parts = $line -split \"`t\", 2\n",
        "    $val = $parts[0]\n",
        "    $desc = if ($parts.Count -gt 1 -and -not [string]::IsNullOrWhiteSpace($parts[1])) { $parts[1] } else { $val }\n",
        "    [System.Management.Automation.CompletionResult]::new($val, $val, 'ParameterValue', $desc)\n",
        "  }\n",
        "}\n",
        "Register-ArgumentCompleter -Native -CommandName @('vh', 'vhearth') -ScriptBlock $script:__vhCompleter\n",
    )
}

fn nushell_script() -> &'static str {
    concat!(
        "# Vaelhearth dynamic completion for Nushell\n",
        "let __vh_prev_completer = ($env.config.completions.external.completer? | default null)\n",
        "let __vh_completer = {|spans|\n",
        "  let cmd = ($spans | get 0 | path basename | str replace -r '\\\\.exe$' '')\n",
        "  if $cmd == \"vh\" or $cmd == \"vhearth\" {\n",
        "    let cword = (($spans | length) - 1)\n",
        "    ^vh __complete --shell nushell --cword $cword -- ...$spans\n",
        "    | lines\n",
        "    | where {|l| ($l | str trim | is-not-empty) }\n",
        "    | each {|l|\n",
        "        let parts = ($l | split row \"\\t\")\n",
        "        let val = ($parts | get 0)\n",
        "        let desc = if ($parts | length) > 1 { $parts | get 1 } else { \"\" }\n",
        "        { value: $val, description: $desc }\n",
        "      }\n",
        "  } else if $__vh_prev_completer != null {\n",
        "    do $__vh_prev_completer $spans\n",
        "  } else {\n",
        "    null\n",
        "  }\n",
        "}\n",
        "$env.config.completions.external.enable = true\n",
        "$env.config.completions.external.completer = $__vh_completer\n",
    )
}
