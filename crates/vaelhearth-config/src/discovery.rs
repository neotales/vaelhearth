//! Project entry point and bounded local overlay discovery.

use std::path::{Path, PathBuf};

use vaelhearth_core::{Diagnostic, DiagnosticCategory};

/// Supported entry point configuration formats.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConfigFormat {
    ScriptTs,
    ScriptJs,
    Yaml,
    Toml,
    Json,
    Jsonc,
    Dotenv,
}

impl ConfigFormat {
    /// Returns whether this format requires `VaelJS` evaluation.
    #[must_use]
    pub const fn is_script(self) -> bool {
        matches!(self, Self::ScriptTs | Self::ScriptJs)
    }

    /// Determines format from a recognized file name or extension.
    ///
    /// # Errors
    ///
    /// Returns a validation diagnostic if the file name/extension is not recognized.
    pub fn from_path(path: &Path) -> Result<Self, Diagnostic> {
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name == ".vaelenv" || name == ".vaelenv.local" {
            return Ok(Self::Dotenv);
        }
        match path.extension().and_then(|e| e.to_str()) {
            Some("ts" | "mts") => Ok(Self::ScriptTs),
            Some("js" | "mjs") => Ok(Self::ScriptJs),
            Some("yaml" | "yml") => Ok(Self::Yaml),
            Some("toml") => Ok(Self::Toml),
            Some("json") => Ok(Self::Json),
            Some("jsonc") => Ok(Self::Jsonc),
            _ => Err(Diagnostic::new(
                DiagnosticCategory::Validation,
                "VH101",
                format!(
                    "unrecognized Vaelhearth configuration format: {}",
                    path.display()
                ),
            )),
        }
    }
}

/// Ordered entry point filenames in a project directory (highest precedence first).
pub const ENTRY_FILENAMES: &[&str] = &[
    "vaelenv.ts",
    ".vaelenv.ts",
    "vaelenv.mts",
    ".vaelenv.mts",
    "vaelenv.js",
    ".vaelenv.js",
    "vaelenv.yaml",
    "vaelenv.yml",
    ".vaelenv.yaml",
    ".vaelenv.yml",
    "vaelenv.toml",
    ".vaelenv.toml",
    "vaelenv.json",
    "vaelenv.jsonc",
    ".vaelenv.json",
    ".vaelenv.jsonc",
    ".vaelenv",
];

const LOCAL_OVERLAY_FILENAMES: &[&str] = &[
    ".vaelenv.local.yaml",
    ".vaelenv.local.yml",
    ".vaelenv.local.toml",
    ".vaelenv.local.json",
    ".vaelenv.local.jsonc",
    ".vaelenv.local",
];

/// A discovered project root and its primary entry point file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscoveredProject {
    pub root: PathBuf,
    pub entry: PathBuf,
    pub format: ConfigFormat,
}

/// Resolves an explicit file or directory path passed via `--project` or `VAELHEARTH_PROJECT`.
///
/// # Errors
///
/// Returns `NotFound` or `Validation` diagnostics if no entry point is found.
pub fn resolve_explicit_entry(path: &Path) -> Result<DiscoveredProject, Diagnostic> {
    if path.is_file() {
        let format = ConfigFormat::from_path(path)?;
        let root = path
            .parent()
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
        return Ok(DiscoveredProject {
            root,
            entry: path.to_path_buf(),
            format,
        });
    }
    if path.is_dir() {
        if let Some(found) = find_entry_in_dir(path)? {
            return Ok(found);
        }
        return Err(Diagnostic::new(
            DiagnosticCategory::NotFound,
            "VH401",
            format!("no Vaelhearth configuration found in {}", path.display()),
        ));
    }
    Err(Diagnostic::new(
        DiagnosticCategory::NotFound,
        "VH401",
        format!("project path does not exist: {}", path.display()),
    ))
}

/// Discovers a project entry point by walking upward from `start_dir`.
///
/// # Errors
///
/// Returns `NotFound` if no ancestor directory contains a recognized entry point.
pub fn discover_project_entry(start_dir: &Path) -> Result<DiscoveredProject, Diagnostic> {
    let mut current = if start_dir.is_file() {
        start_dir
            .parent()
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
    } else {
        start_dir.to_path_buf()
    };

    loop {
        if let Some(found) = find_entry_in_dir(&current)? {
            return Ok(found);
        }
        if !current.pop() {
            break;
        }
    }

    Err(Diagnostic::new(
        DiagnosticCategory::NotFound,
        "VH401",
        format!(
            "no Vaelhearth entry point found from {} (looked for .vaelenv, vaelenv.yaml, vaelenv.toml, vaelenv.json, .vaelenv.ts, vaelenv.ts)",
            start_dir.display()
        ),
    ))
}

fn find_entry_in_dir(dir: &Path) -> Result<Option<DiscoveredProject>, Diagnostic> {
    for filename in ENTRY_FILENAMES {
        let candidate = dir.join(filename);
        if candidate.is_file() {
            let format = ConfigFormat::from_path(&candidate)?;
            return Ok(Some(DiscoveredProject {
                root: dir.to_path_buf(),
                entry: candidate,
                format,
            }));
        }
    }
    Ok(None)
}

/// Discovers a bounded local private overlay inside `project_root`, refusing symlinks escaping root.
///
/// # Errors
///
/// Returns a validation diagnostic if a local overlay traverses outside `project_root`.
pub fn discover_local_overlay(project_root: &Path) -> Result<Option<PathBuf>, Diagnostic> {
    let canonical_root = std::fs::canonicalize(project_root).map_err(|err| {
        Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH102",
            format!(
                "failed to resolve project root {}: {err}",
                project_root.display()
            ),
        )
    })?;
    for filename in LOCAL_OVERLAY_FILENAMES {
        let candidate = project_root.join(filename);
        if candidate.exists() {
            let canonical = std::fs::canonicalize(&candidate).map_err(|err| {
                Diagnostic::new(
                    DiagnosticCategory::Validation,
                    "VH103",
                    format!(
                        "failed to resolve local overlay {}: {err}",
                        candidate.display()
                    ),
                )
            })?;
            if !canonical.starts_with(&canonical_root) {
                return Err(Diagnostic::new(
                    DiagnosticCategory::Trust,
                    "VH502",
                    format!(
                        "local overlay {} resolves outside project root {}",
                        candidate.display(),
                        project_root.display()
                    ),
                ));
            }
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}
