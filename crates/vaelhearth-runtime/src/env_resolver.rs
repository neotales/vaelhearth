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
pub type SecretResolverFn<'a> = &'a (dyn Fn(&str) -> Result<String, Diagnostic> + Sync);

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
#[allow(clippy::too_many_arguments)]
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
    resolve_environment_with_managed_env(
        project,
        project_root,
        host_os,
        context,
        extra_dotenvs,
        extra_env,
        cli_dotenvs,
        cli_overrides,
        tool_bin_dirs,
        redactor,
        secret_resolver,
        &BTreeMap::new(),
    )
}

/// Resolves the project environment with an explicit Vaelget managed environment layer
/// inserted strictly after the host process environment and before project `dotenv` / `[env]`:
/// 1. Parent process environment (UTF-8 keys)
/// 2. Active Vaelget package `env_ops` (non-`PATH`)
/// 3. Project `dotenv` files matching `(os, context)`
/// 4. Project `env` declarations (with `neotales_env::expand_with` and optional `nv://` resolution)
/// 5. Project `path` operations matching `(os, context)`
/// 6. Tool / Vaelget bin directories prepended to `PATH`
/// 7. Task/job-level `dotenv` & `env`
/// 8. CLI `--dotenv` files & `--env KEY=VALUE` overrides (highest priority)
///
/// # Errors
///
/// Returns diagnostics if a required dotenv file is missing/invalid, expansion fails,
/// or a secret URI cannot be resolved.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn resolve_environment_with_managed_env(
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
    managed_env_overrides: &BTreeMap<String, String>,
) -> Result<ResolvedEnvironment, Diagnostic> {
    let host_env: Vec<(String, String)> = std::env::vars().collect();
    resolve_environment_with_host_and_platform(
        project,
        project_root,
        host_os,
        context,
        extra_dotenvs,
        extra_env,
        cli_dotenvs,
        cli_overrides,
        tool_bin_dirs,
        redactor,
        secret_resolver,
        managed_env_overrides,
        &host_env,
        current_platform(),
    )
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn resolve_environment_with_host_and_platform(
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
    managed_env_overrides: &BTreeMap<String, String>,
    host_env: &[(String, String)],
    platform: Platform,
) -> Result<ResolvedEnvironment, Diagnostic> {
    let mut values: IndexMap<String, String> = IndexMap::new();
    let mut entries: IndexMap<String, ResolvedEnvEntry> = IndexMap::new();
    let case_insensitive = platform == Platform::Windows;

    // 1. Parent process environment
    for (raw_k, v) in host_env {
        let secret = should_redact_key(raw_k);
        if secret {
            redactor.register(v);
        }
        insert_resolved_var(
            &mut values,
            &mut entries,
            raw_k,
            v.clone(),
            SourceSpan::new("<process>", 0, 0),
            secret,
            case_insensitive,
        );
    }

    // 1.5. Active Vaelget package env_ops (non-PATH)
    for (raw_k, v) in managed_env_overrides {
        if raw_k.eq_ignore_ascii_case("PATH") {
            continue;
        }
        let secret = should_redact_key(raw_k);
        if secret {
            redactor.register(v);
        }
        insert_resolved_var(
            &mut values,
            &mut entries,
            raw_k,
            v.clone(),
            SourceSpan::new("<vaelget>", 0, 0),
            secret,
            case_insensitive,
        );
    }

    // 2. Project dotenv imports
    for import in &project.dotenv {
        if !import.filter.matches(host_os, context) {
            continue;
        }
        apply_dotenv_file(
            project_root,
            import,
            &mut values,
            &mut entries,
            redactor,
            case_insensitive,
        )?;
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
        let expanded = expand_value(&raw_val, &values, &entry.source, case_insensitive)?;
        if is_secret {
            redactor.register(&expanded);
        }
        insert_resolved_var(
            &mut values,
            &mut entries,
            &entry.key,
            expanded,
            entry.source.clone(),
            is_secret,
            case_insensitive,
        );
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
        let current_path = existing_path_value(&values);
        let next = prepend_path_platform(
            current_path.as_deref(),
            std::slice::from_ref(bin_dir),
            platform,
        );
        set_path_value(
            &mut values,
            &mut entries,
            next,
            SourceSpan::new("<tools>", 0, 0),
        );
    }

    // 6. Task/job-level dotenv & env
    for import in extra_dotenvs {
        if !import.filter.matches(host_os, context) {
            continue;
        }
        apply_dotenv_file(
            project_root,
            import,
            &mut values,
            &mut entries,
            redactor,
            case_insensitive,
        )?;
    }
    for (raw_k, raw) in extra_env {
        let mut is_secret = should_redact_key(raw_k);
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
        let expanded = expand_value(&raw_val, &values, &span, case_insensitive)?;
        if is_secret {
            redactor.register(&expanded);
        }
        insert_resolved_var(
            &mut values,
            &mut entries,
            raw_k,
            expanded,
            span,
            is_secret,
            case_insensitive,
        );
    }

    // 7. CLI --dotenv & --env overrides (highest precedence)
    for path in cli_dotenvs {
        let import = DotenvImport {
            path: path.clone(),
            required: true,
            filter: vaelhearth_core::EntryFilter::always(),
            source: SourceSpan::new("<cli:--dotenv>", 0, 0),
        };
        apply_dotenv_file(
            project_root,
            &import,
            &mut values,
            &mut entries,
            redactor,
            case_insensitive,
        )?;
    }
    for (raw_k, raw) in cli_overrides {
        let span = SourceSpan::new("<cli:--env>", 0, 0);
        let expanded = expand_value(raw, &values, &span, case_insensitive)?;
        let secret = should_redact_key(raw_k);
        if secret {
            redactor.register(&expanded);
        }
        insert_resolved_var(
            &mut values,
            &mut entries,
            raw_k,
            expanded,
            span,
            secret,
            case_insensitive,
        );
    }

    Ok(ResolvedEnvironment { values, entries })
}

fn apply_dotenv_file(
    project_root: &Path,
    import: &DotenvImport,
    values: &mut IndexMap<String, String>,
    entries: &mut IndexMap<String, ResolvedEnvEntry>,
    redactor: &SecretRedactor,
    case_insensitive: bool,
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
        insert_resolved_var(
            values,
            entries,
            &assignment.key,
            assignment.value.clone(),
            SourceSpan::new(file_display.clone(), assignment.span.line, 1),
            secret,
            case_insensitive,
        );
    }
    Ok(())
}

fn lookup_value<'a>(
    values: &'a IndexMap<String, String>,
    key: &str,
    case_insensitive: bool,
) -> Option<&'a str> {
    if let Some(val) = values.get(key) {
        return Some(val.as_str());
    }
    if case_insensitive {
        return values
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str());
    }
    None
}

fn insert_resolved_var(
    values: &mut IndexMap<String, String>,
    entries: &mut IndexMap<String, ResolvedEnvEntry>,
    raw_key: &str,
    value: String,
    source: SourceSpan,
    secret: bool,
    case_insensitive: bool,
) {
    let mut key = normalize_key(raw_key, case_insensitive);
    if case_insensitive
        && let Some(existing_key) = values
            .keys()
            .find(|existing| existing.eq_ignore_ascii_case(&key))
            .cloned()
    {
        key = existing_key;
    }
    entries.insert(
        key.clone(),
        ResolvedEnvEntry {
            key: key.clone(),
            value: value.clone(),
            source,
            secret,
        },
    );
    values.insert(key, value);
}

fn expand_value(
    raw: &str,
    env: &IndexMap<String, String>,
    span: &SourceSpan,
    case_insensitive: bool,
) -> Result<String, Diagnostic> {
    expand_with(raw, |key| lookup_value(env, key, case_insensitive)).map_err(|err| {
        Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH122",
            format!("environment interpolation failed: {err}"),
        )
        .at(span.clone())
    })
}

fn normalize_key(key: &str, case_insensitive: bool) -> String {
    if case_insensitive && key.eq_ignore_ascii_case("PATH") {
        "PATH".to_owned()
    } else {
        key.to_owned()
    }
}

fn existing_path_value(values: &IndexMap<String, String>) -> Option<String> {
    values
        .get("PATH")
        .or_else(|| {
            values
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("PATH"))
                .map(|(_, v)| v)
        })
        .cloned()
}

fn set_path_value(
    values: &mut IndexMap<String, String>,
    entries: &mut IndexMap<String, ResolvedEnvEntry>,
    updated: String,
    source: SourceSpan,
) {
    let stale_keys: Vec<String> = values
        .keys()
        .filter(|k| *k != "PATH" && k.eq_ignore_ascii_case("PATH"))
        .cloned()
        .collect();
    for k in stale_keys {
        values.shift_remove(&k);
        entries.shift_remove(&k);
    }
    values.insert("PATH".to_owned(), updated.clone());
    entries.insert(
        "PATH".to_owned(),
        ResolvedEnvEntry {
            key: "PATH".to_owned(),
            value: updated,
            source,
            secret: false,
        },
    );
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
    let expanded = expand_value(raw_segment, values, span, platform == Platform::Windows)?;
    let resolved_path = if Path::new(&expanded).is_absolute() {
        expanded
    } else {
        project_root.join(&expanded).to_string_lossy().into_owned()
    };
    let current = existing_path_value(values);
    let entry_list = [resolved_path];
    let updated = match op {
        PathOperation::Prepend { .. } => {
            prepend_path_platform(current.as_deref(), &entry_list, platform)
        }
        PathOperation::Append { .. } => {
            append_path_platform(current.as_deref(), &entry_list, platform)
        }
    };
    set_path_value(values, entries, updated, span.clone());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_path_op_preserves_mixed_case_path_without_duplicates() {
        let mut values = IndexMap::new();
        values.insert("Path".to_owned(), r"C:\Windows\System32".to_owned());
        let mut entries = IndexMap::new();
        entries.insert(
            "Path".to_owned(),
            ResolvedEnvEntry {
                key: "Path".to_owned(),
                value: r"C:\Windows\System32".to_owned(),
                source: SourceSpan::new("<process>", 0, 0),
                secret: false,
            },
        );
        let added = if cfg!(windows) {
            r"C:\tools\bin"
        } else {
            "/opt/tools/bin"
        };
        let op = PathOperation::Prepend {
            path: added.to_owned(),
            filter: vaelhearth_core::EntryFilter::always(),
            source: SourceSpan::new("vaelenv.yaml", 1, 1),
        };
        apply_path_op(
            &op,
            Path::new("."),
            Platform::Windows,
            &mut values,
            &mut entries,
        )
        .unwrap();

        let expected = format!(r"{added};C:\Windows\System32");
        assert!(!values.contains_key("Path"));
        assert!(!entries.contains_key("Path"));
        assert_eq!(
            values.get("PATH").map(String::as_str),
            Some(expected.as_str())
        );
    }

    #[test]
    fn resolve_environment_with_managed_env_respects_precedence() {
        let dir = tempfile::tempdir().unwrap();
        let dotenv_path = dir.path().join(".env");
        std::fs::write(&dotenv_path, "DOTENV_WINS=from_dotenv\n").unwrap();

        let project = Project {
            dotenv: vec![DotenvImport {
                path: ".env".to_owned(),
                required: true,
                filter: vaelhearth_core::EntryFilter::always(),
                source: SourceSpan::new("vaelenv.yaml", 1, 1),
            }],
            environment: vec![
                vaelhearth_core::EnvironmentEntry {
                    key: "OVERRIDE_ME".to_owned(),
                    value: "from_project".to_owned(),
                    source: SourceSpan::new("vaelenv.yaml", 2, 1),
                    secret: false,
                },
                vaelhearth_core::EnvironmentEntry {
                    key: "EXPANDED".to_owned(),
                    value: "$MANAGED_TOOL/bin".to_owned(),
                    source: SourceSpan::new("vaelenv.yaml", 3, 1),
                    secret: false,
                },
            ],
            ..Project::default()
        };

        let managed = BTreeMap::from([
            ("MANAGED_TOOL".to_owned(), "/opt/vpkg/tool".to_owned()),
            ("OVERRIDE_ME".to_owned(), "from_vaelget".to_owned()),
            ("DOTENV_WINS".to_owned(), "from_vaelget".to_owned()),
            ("PATH".to_owned(), "/should/be/ignored".to_owned()),
        ]);

        let redactor = SecretRedactor::new();
        let resolved = resolve_environment_with_managed_env(
            &project,
            dir.path(),
            std::env::consts::OS,
            "default",
            &[],
            &IndexMap::new(),
            &[],
            &BTreeMap::new(),
            &["/opt/vpkg/tool/bin".to_owned()],
            &redactor,
            None,
            &managed,
        )
        .unwrap();

        assert_eq!(
            resolved.values.get("MANAGED_TOOL").map(String::as_str),
            Some("/opt/vpkg/tool")
        );
        assert_eq!(
            resolved.values.get("OVERRIDE_ME").map(String::as_str),
            Some("from_project")
        );
        assert_eq!(
            resolved.values.get("DOTENV_WINS").map(String::as_str),
            Some("from_dotenv")
        );
        assert_eq!(
            resolved.values.get("EXPANDED").map(String::as_str),
            Some("/opt/vpkg/tool/bin")
        );
        assert!(
            resolved
                .values
                .get("PATH")
                .is_some_and(|p| p.starts_with("/opt/vpkg/tool/bin"))
        );
    }

    #[test]
    fn windows_case_insensitive_precedence_and_expansion_without_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let project = Project {
            environment: vec![
                vaelhearth_core::EnvironmentEntry {
                    key: "JAVA_HOME".to_owned(),
                    value: r"C:\proj\jdk".to_owned(),
                    source: SourceSpan::new("vaelenv.yaml", 1, 1),
                    secret: false,
                },
                vaelhearth_core::EnvironmentEntry {
                    key: "DERIVED_JAVA".to_owned(),
                    value: "$JAVA_HOME/bin".to_owned(),
                    source: SourceSpan::new("vaelenv.yaml", 2, 1),
                    secret: false,
                },
                vaelhearth_core::EnvironmentEntry {
                    key: "FROM_HOST_MIXED".to_owned(),
                    value: "$MIXED_VAR/sub".to_owned(),
                    source: SourceSpan::new("vaelenv.yaml", 3, 1),
                    secret: false,
                },
            ],
            ..Project::default()
        };

        let host_env = vec![
            ("Java_Home".to_owned(), r"C:\host\java".to_owned()),
            ("Mixed_Var".to_owned(), r"C:\host\mixed".to_owned()),
        ];
        let managed = BTreeMap::from([("Java_Home".to_owned(), r"C:\vpkg\jdk".to_owned())]);

        let redactor = SecretRedactor::new();
        let resolved = resolve_environment_with_host_and_platform(
            &project,
            dir.path(),
            "windows",
            "default",
            &[],
            &IndexMap::new(),
            &[],
            &BTreeMap::new(),
            &[],
            &redactor,
            None,
            &managed,
            &host_env,
            Platform::Windows,
        )
        .unwrap();

        assert_eq!(
            resolved.values.get("Java_Home").map(String::as_str),
            Some(r"C:\proj\jdk")
        );
        assert!(!resolved.values.contains_key("JAVA_HOME"));
        assert!(!resolved.entries.contains_key("JAVA_HOME"));
        assert_eq!(
            resolved.values.get("DERIVED_JAVA").map(String::as_str),
            Some(r"C:\proj\jdk/bin")
        );
        assert_eq!(
            resolved.values.get("FROM_HOST_MIXED").map(String::as_str),
            Some(r"C:\host\mixed/sub")
        );
    }
}
