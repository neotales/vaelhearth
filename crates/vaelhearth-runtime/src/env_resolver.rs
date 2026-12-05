//! Ordered environment, dotenv, PATH, and secret-URI resolution using
//! `neotales-env` and `neotales-dotenv`.

use std::collections::BTreeMap;
use std::path::Path;

use indexmap::IndexMap;
use neotales_env::{Platform, append_path_platform, expand_with, prepend_path_platform};
use vaelhearth_core::{
    Diagnostic, DiagnosticCategory, DotenvImport, PathOperation, Project, SourceSpan,
};
use vaelhearth_policy::{SecretRedactor, should_redact_key};

/// Callback used in M3+ to resolve `nv://` secret references during env expansion.
pub type SecretResolverFn<'a> = &'a dyn Fn(&str) -> Result<String, Diagnostic>;

/// One resolved environment entry with full provenance and secret classification.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedEnvEntry {
    pub key: String,
    pub value: String,
    pub source: SourceSpan,
    pub secret: bool,
}

/// Effective resolved environment for a project/context/task.
#[derive(Clone, Debug, Default)]
pub struct ResolvedEnvironment {
    pub values: IndexMap<String, String>,
    pub entries: IndexMap<String, ResolvedEnvEntry>,
}

/// Returns the `neotales_env::Platform` matching the compiled host OS.
#[must_use]
pub const fn current_platform() -> Platform {
    Platform::host()
}

/// Resolves the project environment in strict precedence order:
/// 1. Parent process environment (UTF-8 keys)
/// 2. Project `dotenv` files matching `(os, context)`
/// 3. Project `env` declarations (with `neotales_env::expand_with` and optional `nv://` resolution)
/// 4. Project `path` operations matching `(os, context)`
/// 5. Tool bin directories prepended to `PATH`
/// 6. Task/job-level `dotenv` & `env`
/// 7. CLI `--dotenv` files & `--env KEY=VALUE` overrides (highest priority)
///
/// # Errors
///
/// Returns diagnostics if a required dotenv file is missing/invalid, expansion fails,
/// or a secret URI cannot be resolved.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn resolve_environment(
    project: &Project,
    project_root: &Path,
    host_os: &str,
    context: &str,
    extra_dotenvs: &[DotenvImport],
    extra_env: &IndexMap<String, String>,
    cli_dotenvs: &[String],
    cli_overrides: &BTreeMap<String, String>,
    tool_bin_dirs: &[String],
    redactor: &SecretRedactor,
    secret_resolver: Option<SecretResolverFn<'_>>,
) -> Result<ResolvedEnvironment, Diagnostic> {
    let mut values: IndexMap<String, String> = IndexMap::new();
    let mut entries: IndexMap<String, ResolvedEnvEntry> = IndexMap::new();
    let platform = current_platform();

    // 1. Parent process environment
    for (k, v) in std::env::vars() {
        let secret = should_redact_key(&k);
        if secret {
            redactor.register(&v);
        }
        entries.insert(
            k.clone(),
            ResolvedEnvEntry {
                key: k.clone(),
                value: v.clone(),
                source: SourceSpan::new("<process>", 0, 0),
                secret,
            },
        );
        values.insert(k, v);
    }

    // 2. Project dotenv imports
    for import in &project.dotenv {
        if !import.filter.matches(host_os, context) {
            continue;
        }
        apply_dotenv_file(project_root, import, &mut values, &mut entries, redactor)?;
    }

    // 3. Project env declarations
    for entry in &project.environment {
        let mut is_secret = entry.secret || should_redact_key(&entry.key);
        let raw_val = if entry.value.starts_with("nv://") {
            is_secret = true;
            if let Some(resolver) = secret_resolver {
                resolver(&entry.value)?
            } else {
                entry.value.clone()
            }
        } else {
            entry.value.clone()
        };
        let expanded = expand_value(&raw_val, &values, &entry.source)?;
        if is_secret {
            redactor.register(&expanded);
        }
        entries.insert(
            entry.key.clone(),
            ResolvedEnvEntry {
                key: entry.key.clone(),
                value: expanded.clone(),
                source: entry.source.clone(),
                secret: is_secret,
            },
        );
        values.insert(entry.key.clone(), expanded);
    }

    // 4. Project PATH operations
    for op in &project.path {
        if !op.filter().matches(host_os, context) {
            continue;
        }
        apply_path_op(op, project_root, platform, &mut values, &mut entries)?;
    }

    // 5. Activated tool bin directories (prepended so project tools win over global PATH)
    for bin_dir in tool_bin_dirs.iter().rev() {
        let current_path = values.get("PATH").map(String::as_str);
        let next = prepend_path_platform(current_path, std::slice::from_ref(bin_dir), platform);
        values.insert("PATH".to_owned(), next.clone());
        entries.insert(
            "PATH".to_owned(),
            ResolvedEnvEntry {
                key: "PATH".to_owned(),
                value: next,
                source: SourceSpan::new("<tools>", 0, 0),
                secret: false,
            },
        );
    }

    // 6. Task/job-level dotenv & env
    for import in extra_dotenvs {
        if !import.filter.matches(host_os, context) {
            continue;
        }
        apply_dotenv_file(project_root, import, &mut values, &mut entries, redactor)?;
    }
    for (k, raw) in extra_env {
        let mut is_secret = should_redact_key(k);
        let raw_val = if raw.starts_with("nv://") {
            is_secret = true;
            if let Some(resolver) = secret_resolver {
                resolver(raw)?
            } else {
                raw.clone()
            }
        } else {
            raw.clone()
        };
        let span = SourceSpan::new("<task>", 0, 0);
        let expanded = expand_value(&raw_val, &values, &span)?;
        if is_secret {
            redactor.register(&expanded);
        }
        entries.insert(
            k.clone(),
            ResolvedEnvEntry {
                key: k.clone(),
                value: expanded.clone(),
                source: span,
                secret: is_secret,
            },
        );
        values.insert(k.clone(), expanded);
    }

    // 7. CLI --dotenv & --env overrides (highest precedence)
    for path in cli_dotenvs {
        let import = DotenvImport {
            path: path.clone(),
            required: true,
            filter: vaelhearth_core::EntryFilter::always(),
            source: SourceSpan::new("<cli:--dotenv>", 0, 0),
        };
        apply_dotenv_file(project_root, &import, &mut values, &mut entries, redactor)?;
    }
    for (k, raw) in cli_overrides {
        let span = SourceSpan::new("<cli:--env>", 0, 0);
        let expanded = expand_value(raw, &values, &span)?;
        let secret = should_redact_key(k);
        if secret {
            redactor.register(&expanded);
        }
        entries.insert(
            k.clone(),
            ResolvedEnvEntry {
                key: k.clone(),
                value: expanded.clone(),
                source: span,
                secret,
            },
        );
        values.insert(k.clone(), expanded);
    }

    Ok(ResolvedEnvironment { values, entries })
}

fn apply_dotenv_file(
    project_root: &Path,
    import: &DotenvImport,
    values: &mut IndexMap<String, String>,
    entries: &mut IndexMap<String, ResolvedEnvEntry>,
    redactor: &SecretRedactor,
) -> Result<(), Diagnostic> {
    let target = if Path::new(&import.path).is_absolute() {
        std::path::PathBuf::from(&import.path)
    } else {
        project_root.join(&import.path)
    };
    if !target.exists() {
        if import.required {
            return Err(Diagnostic::new(
                DiagnosticCategory::NotFound,
                "VH402",
                format!("required dotenv file not found: {}", target.display()),
            )
            .at(import.source.clone()));
        }
        return Ok(());
    }
    let content = std::fs::read_to_string(&target).map_err(|err| {
        Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH120",
            format!("failed to read dotenv file {}: {err}", target.display()),
        )
        .at(import.source.clone())
    })?;
    let doc = neotales_dotenv::parse(&content);
    if let Some((msg, span)) = doc.first_invalid() {
        return Err(Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH121",
            format!("invalid dotenv syntax in {}: {msg}", target.display()),
        )
        .at(SourceSpan::new(target.display().to_string(), span.line, 1)));
    }
    let file_display = target.display().to_string();
    for assignment in doc.assignments() {
        let secret = should_redact_key(&assignment.key);
        if secret {
            redactor.register(&assignment.value);
        }
        entries.insert(
            assignment.key.clone(),
            ResolvedEnvEntry {
                key: assignment.key.clone(),
                value: assignment.value.clone(),
                source: SourceSpan::new(file_display.clone(), assignment.span.line, 1),
                secret,
            },
        );
        values.insert(assignment.key.clone(), assignment.value.clone());
    }
    Ok(())
}

fn expand_value(
    raw: &str,
    env: &IndexMap<String, String>,
    span: &SourceSpan,
) -> Result<String, Diagnostic> {
    expand_with(raw, |key| env.get(key).map(String::as_str)).map_err(|err| {
        Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH122",
            format!("environment interpolation failed: {err}"),
        )
        .at(span.clone())
    })
}

fn apply_path_op(
    op: &PathOperation,
    project_root: &Path,
    platform: Platform,
    values: &mut IndexMap<String, String>,
    entries: &mut IndexMap<String, ResolvedEnvEntry>,
) -> Result<(), Diagnostic> {
    let raw_segment = op.value();
    let span = match op {
        PathOperation::Prepend { source, .. } | PathOperation::Append { source, .. } => source,
    };
    let expanded = expand_value(raw_segment, values, span)?;
    let resolved_path = if Path::new(&expanded).is_absolute() {
        expanded
    } else {
        project_root.join(&expanded).to_string_lossy().into_owned()
    };
    let current = values.get("PATH").map(String::as_str);
    let entry_list = [resolved_path];
    let updated = match op {
        PathOperation::Prepend { .. } => prepend_path_platform(current, &entry_list, platform),
        PathOperation::Append { .. } => append_path_platform(current, &entry_list, platform),
    };
    values.insert("PATH".to_owned(), updated.clone());
    entries.insert(
        "PATH".to_owned(),
        ResolvedEnvEntry {
            key: "PATH".to_owned(),
            value: updated,
            source: span.clone(),
            secret: false,
        },
    );
    Ok(())
}
