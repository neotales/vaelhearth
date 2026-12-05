//! Export normalized projects to static YAML, JSON, TOML, or `.vaelenv` manifests.

use indexmap::IndexMap;
use serde::Serialize;
use vaelhearth_core::{
    Diagnostic, DiagnosticCategory, DotenvImport, PathOperation, Project, RemoteModuleSpec,
    ToolDeclaration, VaultDeclaration, WorkspaceConfig,
};

/// Output formats supported by `vh export` and static `.vaelenv.ts` caching.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExportFormat {
    Yaml,
    Json,
    Toml,
    Dotenv,
}

impl ExportFormat {
    /// Parses an export format name.
    ///
    /// # Errors
    ///
    /// Returns a usage diagnostic if unknown.
    pub fn parse(raw: &str) -> Result<Self, Diagnostic> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "yaml" | "yml" => Ok(Self::Yaml),
            "json" => Ok(Self::Json),
            "toml" => Ok(Self::Toml),
            "dotenv" | "env" | "vaelenv" => Ok(Self::Dotenv),
            other => Err(Diagnostic::new(
                DiagnosticCategory::Usage,
                "VH201",
                format!(
                    "unsupported export format {other:?}; expected yaml, json, toml, or dotenv"
                ),
            )),
        }
    }
}

fn slice_is_empty<T>(s: &&[T]) -> bool {
    s.is_empty()
}

#[derive(Serialize)]
struct ExportManifest<'a> {
    format_version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    context: &'a Option<String>,
    #[serde(skip_serializing_if = "IndexMap::is_empty")]
    env: IndexMap<&'a str, ExportEnvValue<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    dotenv: Vec<ExportDotenv<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    path: Vec<ExportPath<'a>>,
    #[serde(skip_serializing_if = "slice_is_empty")]
    tools: &'a [ToolDeclaration],
    #[serde(skip_serializing_if = "slice_is_empty")]
    vaults: &'a [VaultDeclaration],
    #[serde(skip_serializing_if = "slice_is_empty")]
    remotes: &'a [RemoteModuleSpec],
    #[serde(skip_serializing_if = "IndexMap::is_empty")]
    tasks: IndexMap<&'a str, ExportTask<'a>>,
    #[serde(skip_serializing_if = "IndexMap::is_empty")]
    jobs: IndexMap<&'a str, ExportJob<'a>>,
    #[serde(skip_serializing_if = "is_workspace_empty")]
    workspace: &'a WorkspaceConfig,
}

fn is_workspace_empty(ws: &WorkspaceConfig) -> bool {
    ws.members.is_empty() && ws.exclude.is_empty()
}

#[derive(Serialize)]
#[serde(untagged)]
enum ExportEnvValue<'a> {
    Scalar(&'a str),
    Secret { value: &'a str, secret: bool },
}

#[derive(Serialize)]
struct ExportDotenv<'a> {
    path: &'a str,
    required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    os: &'a Option<String>,
    #[serde(skip_serializing_if = "slice_is_empty")]
    contexts: &'a [String],
}

#[derive(Serialize)]
struct ExportPath<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    prepend: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    append: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    os: &'a Option<String>,
    #[serde(skip_serializing_if = "slice_is_empty")]
    contexts: &'a [String],
}

#[derive(Serialize)]
struct ExportTask<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    description: &'a Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    uses: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    run: Option<&'a str>,
    #[serde(skip_serializing_if = "slice_is_empty")]
    needs: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    extends: &'a Option<String>,
    #[serde(skip_serializing_if = "is_false")]
    template: bool,
    #[serde(rename = "if", skip_serializing_if = "Option::is_none")]
    if_condition: &'a Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    force: &'a Option<String>,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Serialize)]
struct ExportJob<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    description: &'a Option<String>,
    #[serde(skip_serializing_if = "slice_is_empty")]
    needs: &'a [String],
    steps: Vec<ExportStep<'a>>,
}

#[derive(Serialize)]
struct ExportStep<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    name: &'a Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    task: &'a Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    uses: &'a Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    run: &'a Option<String>,
}

fn build_export_manifest(project: &Project) -> ExportManifest<'_> {
    let mut env = IndexMap::new();
    for entry in &project.environment {
        let val = if entry.secret {
            ExportEnvValue::Secret {
                value: "[REDACTED]",
                secret: true,
            }
        } else {
            ExportEnvValue::Scalar(&entry.value)
        };
        env.insert(entry.key.as_str(), val);
    }

    let dotenv = project
        .dotenv
        .iter()
        .map(|d: &DotenvImport| ExportDotenv {
            path: &d.path,
            required: d.required,
            os: &d.filter.os,
            contexts: &d.filter.contexts,
        })
        .collect();

    let path = project
        .path
        .iter()
        .map(|op| match op {
            PathOperation::Prepend { path, filter, .. } => ExportPath {
                prepend: Some(path.as_str()),
                append: None,
                os: &filter.os,
                contexts: &filter.contexts,
            },
            PathOperation::Append { path, filter, .. } => ExportPath {
                prepend: None,
                append: Some(path.as_str()),
                os: &filter.os,
                contexts: &filter.contexts,
            },
        })
        .collect();

    let mut tasks = IndexMap::new();
    for (k, t) in &project.tasks {
        let uses = t.action.as_ref().and_then(|a| a.uses.as_deref());
        let run = t.action.as_ref().and_then(|a| a.run.as_deref());
        tasks.insert(
            k.as_str(),
            ExportTask {
                description: &t.description,
                uses,
                run,
                needs: &t.needs,
                extends: &t.extends,
                template: t.template,
                if_condition: &t.if_condition,
                force: &t.force,
            },
        );
    }

    let mut jobs = IndexMap::new();
    for (k, j) in &project.jobs {
        let steps = j
            .steps
            .iter()
            .map(|s| ExportStep {
                name: &s.name,
                task: &s.task,
                uses: &s.uses,
                run: &s.run,
            })
            .collect();
        jobs.insert(
            k.as_str(),
            ExportJob {
                description: &j.description,
                needs: &j.needs,
                steps,
            },
        );
    }

    ExportManifest {
        format_version: project.format_version,
        context: &project.context,
        env,
        dotenv,
        path,
        tools: &project.tools,
        vaults: &project.vaults,
        remotes: &project.remotes,
        tasks,
        jobs,
        workspace: &project.workspace,
    }
}

/// Serializes `project` into a static YAML, JSON, TOML, or `.vaelenv` manifest.
///
/// # Errors
///
/// Returns an internal diagnostic if serialization fails.
pub fn export_project(project: &Project, format: ExportFormat) -> Result<String, Diagnostic> {
    if format == ExportFormat::Dotenv {
        let mut doc = neotales_dotenv::Document::new();
        for entry in &project.environment {
            if !entry.secret {
                doc.set(&entry.key, &entry.value);
            }
        }
        return Ok(doc.to_string());
    }

    let manifest = build_export_manifest(project);

    match format {
        ExportFormat::Yaml => serde_yaml::to_string(&manifest).map_err(|err| {
            Diagnostic::new(
                DiagnosticCategory::Internal,
                "VH701",
                format!("failed to serialize YAML export: {err}"),
            )
        }),
        ExportFormat::Json => serde_json::to_string_pretty(&manifest).map_err(|err| {
            Diagnostic::new(
                DiagnosticCategory::Internal,
                "VH701",
                format!("failed to serialize JSON export: {err}"),
            )
        }),
        ExportFormat::Toml => toml::to_string_pretty(&manifest).map_err(|err| {
            Diagnostic::new(
                DiagnosticCategory::Internal,
                "VH701",
                format!("failed to serialize TOML export: {err}"),
            )
        }),
        ExportFormat::Dotenv => unreachable!(),
    }
}
