//! Ephemeral per-action command files (`VH_ENV`, `VH_OUTPUT`, `VH_PATH`) and
//! line-oriented stdout/stderr workflow command filtering & redaction.

use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;

use indexmap::IndexMap;
use vaelhearth_core::{
    CommandEffects, Diagnostic, DiagnosticCategory, WorkflowCommand, parse_env_file_contents,
    parse_path_file_contents, parse_workflow_command,
};
use vaelhearth_js::host::StreamSink;
use vaelhearth_policy::SecretRedactor;

/// Temporary per-action command files injected into subprocesses so explicit
/// env, output, and PATH mutations remain strictly scoped to the pipeline run.
pub struct ActionCommandFiles {
    _dir: tempfile::TempDir,
    env_path: PathBuf,
    output_path: PathBuf,
    path_file: PathBuf,
}

impl ActionCommandFiles {
    /// Creates an isolated temporary directory with empty `env`, `output`, and `path` files.
    ///
    /// # Errors
    ///
    /// Returns a runtime diagnostic if temporary directory or file creation fails.
    pub fn new() -> Result<Self, Diagnostic> {
        let dir = tempfile::tempdir().map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Runtime,
                "VH614",
                format!("failed to create action command temp dir: {e}"),
            )
        })?;
        let env_path = dir.path().join("env");
        let output_path = dir.path().join("output");
        let path_file = dir.path().join("path");
        for file in [&env_path, &output_path, &path_file] {
            std::fs::write(file, b"").map_err(|e| {
                Diagnostic::new(
                    DiagnosticCategory::Runtime,
                    "VH614",
                    format!("failed to create {}: {e}", file.display()),
                )
            })?;
        }
        Ok(Self {
            _dir: dir,
            env_path,
            output_path,
            path_file,
        })
    }

    /// Injects `VH_*` and `VAELHEARTH_*` file pointers into an isolated action env map.
    pub fn inject_into_env(&self, env: &mut IndexMap<String, String>) {
        let env_s = self.env_path.to_string_lossy().into_owned();
        let out_s = self.output_path.to_string_lossy().into_owned();
        let path_s = self.path_file.to_string_lossy().into_owned();
        env.insert("VH_ENV".to_owned(), env_s.clone());
        env.insert("VAELHEARTH_ENV".to_owned(), env_s);
        env.insert("VH_OUTPUT".to_owned(), out_s.clone());
        env.insert("VAELHEARTH_OUTPUT".to_owned(), out_s);
        env.insert("VH_PATH".to_owned(), path_s.clone());
        env.insert("VAELHEARTH_PATH".to_owned(), path_s);
    }

    /// Reads and parses explicit env, output, and path updates written by the subprocess.
    ///
    /// # Errors
    ///
    /// Returns a runtime diagnostic if reading a command file fails.
    pub fn read_effects(&self) -> Result<CommandEffects, Diagnostic> {
        let env_text = std::fs::read_to_string(&self.env_path).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Runtime,
                "VH614",
                format!("failed to read VH_ENV file: {e}"),
            )
        })?;
        let out_text = std::fs::read_to_string(&self.output_path).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Runtime,
                "VH614",
                format!("failed to read VH_OUTPUT file: {e}"),
            )
        })?;
        let path_text = std::fs::read_to_string(&self.path_file).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Runtime,
                "VH614",
                format!("failed to read VH_PATH file: {e}"),
            )
        })?;

        Ok(CommandEffects {
            env: parse_env_file_contents(&env_text),
            outputs: parse_env_file_contents(&out_text).into_iter().collect(),
            state: IndexMap::new(),
            paths: parse_path_file_contents(&path_text),
            masks: Vec::new(),
        })
    }
}

/// Disposition of one interpreted output line: either consumed as a workflow
/// command already applied to effects/the redactor registry, or scrubbed bytes
/// owned by the caller for delivery.
pub(crate) enum OutputDisposition {
    /// Workflow command applied; nothing to deliver.
    Consumed,
    /// Scrubbed bytes to deliver to the destination.
    Deliver(Vec<u8>),
}

/// Interprets one output line (with or without trailing newline) without any
/// delivery: intercepts stdout `::command::` instructions (registering masks on
/// the shared redactor immediately) and scrubs all other lines, returning their
/// bytes for the caller to deliver. No sink is touched here.
pub(crate) fn interpret_output_line(
    line: &str,
    is_stderr: bool,
    effects: &Mutex<CommandEffects>,
    redactor: &SecretRedactor,
) -> OutputDisposition {
    if !is_stderr && let Some(cmd) = parse_workflow_command(line) {
        if let WorkflowCommand::AddMask(secret) = &cmd {
            redactor.register(secret);
        }
        if let Ok(mut guard) = effects.lock() {
            match cmd {
                WorkflowCommand::AddMask(secret) => guard.masks.push(secret),
                WorkflowCommand::AddPath(dir) => guard.paths.push(dir),
                WorkflowCommand::SetOutput { name, value } => {
                    guard.outputs.insert(name, value);
                }
                WorkflowCommand::SetEnv { name, value } => {
                    guard.env.insert(name, value);
                }
                WorkflowCommand::SetState { name, value } => {
                    guard.state.insert(name, value);
                }
            }
        }
        return OutputDisposition::Consumed;
    }

    OutputDisposition::Deliver(redactor.redact_text(line).into_bytes())
}

/// Processes a single output line (with or without trailing newline): intercepts
/// stdout `::command::` instructions and forwards all other lines after secret redaction.
pub fn process_output_line(
    line: &str,
    is_stderr: bool,
    effects: &Mutex<CommandEffects>,
    redactor: &SecretRedactor,
    sink: Option<&StreamSink>,
) {
    let OutputDisposition::Deliver(bytes) =
        interpret_output_line(line, is_stderr, effects, redactor)
    else {
        return;
    };
    if let Some(sink) = sink {
        if let Ok(mut guard) = sink.lock() {
            let _ = guard.write_all(&bytes);
            let _ = guard.flush();
        }
    } else if is_stderr {
        let mut handle = std::io::stderr().lock();
        let _ = handle.write_all(&bytes);
        let _ = handle.flush();
    } else {
        let mut handle = std::io::stdout().lock();
        let _ = handle.write_all(&bytes);
        let _ = handle.flush();
    }
}

/// Processes a buffered output byte slice line-by-line via [`process_output_line`].
pub fn process_output_bytes(
    bytes: &[u8],
    is_stderr: bool,
    effects: &Mutex<CommandEffects>,
    redactor: &SecretRedactor,
    sink: Option<&StreamSink>,
) {
    if bytes.is_empty() {
        return;
    }
    let text = String::from_utf8_lossy(bytes);
    for chunk in text.split_inclusive('\n') {
        process_output_line(chunk, is_stderr, effects, redactor, sink);
    }
}
