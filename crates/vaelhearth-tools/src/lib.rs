//! Tool and runtime lifecycle management over `submodules/rs-ospm`,
//! including lockfiles (`vaelenv.lock`), receipt-gated installs, multi-provider
//! resolution (`github`, `aqua`, `archive`, `cargo`, `go`, `default`, OS PMs),
//! 3-target placement (`project`, `user`, `host`), and multi-call `vh` shims.

#![forbid(unsafe_code)]

pub mod aqua;
pub mod github;
pub mod ospm_registry;
pub mod providers;
pub mod shims;
pub mod vaelget;

pub use ospm_registry::OspmRegistry;

use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use neotales_ospm_archives::release::Target;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use vael_mod_ospm::{
    OspmHostBridge, OspmOpOptions, ToolHostBridge, ToolInstallRequest, ToolStatusInfo,
};
use vaelhearth_core::{
    Diagnostic, DiagnosticCategory, Project, SourceSpan, ToolDeclaration, ToolProvider, ToolTarget,
};
use vaelhearth_policy::{Capability, CapabilityPolicy};

use crate::aqua::AquaPlan;
use crate::providers::{ProviderResolution, ResolvedProvider, resolve_provider};

struct AquaDownloadSpec {
    version: String,
    url: String,
    asset_name: String,
    format: String,
    binaries: Vec<String>,
    release_assets: Vec<github::GithubAsset>,
}

/// Default lockfile filename at project root.
pub const LOCKFILE_NAME: &str = "vaelenv.lock";

/// Supported managed native runtimes.
pub const KNOWN_RUNTIMES: &[&str] = &[
    "go", "node", "rust", "python", "uv", "deno", "zig", "dotnet", "odin",
];

/// Resolves the Vaelhearth data root (`VAELHEARTH_DATA_HOME` -> `XDG_DATA_HOME` -> `~/.local/share/vaelhearth`).
#[must_use]
pub fn default_data_home() -> PathBuf {
    std::env::var_os("VAELHEARTH_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_DATA_HOME").map(|p| PathBuf::from(p).join("vaelhearth")))
        .or_else(|| {
            std::env::var_os("HOME").map(|p| {
                PathBuf::from(p)
                    .join(".local")
                    .join("share")
                    .join("vaelhearth")
            })
        })
        .unwrap_or_else(|| std::env::temp_dir().join("vaelhearth-data"))
}

/// Strips a Windows verbatim-disk prefix (`\\?\C:\...`) back to a plain drive path (`C:\...`).
///
/// `std::fs::canonicalize` returns verbatim paths on Windows. Keeping that
/// prefix would leak `\\?\` into `data_home`, persisted receipts, and `PATH`
/// shims, where it is not valid user-facing syntax. Verbatim UNC paths
/// (`\\?\UNC\...`) are left unchanged.
#[cfg(windows)]
fn strip_verbatim_drive_prefix(path: PathBuf) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path;
    };
    let Some(rest) = text.strip_prefix(r"\\?\") else {
        return path;
    };
    let mut chars = rest.chars();
    let is_drive_path = matches!(chars.next(), Some(c) if c.is_ascii_alphabetic())
        && matches!(chars.next(), Some(':'));
    if is_drive_path && !rest.starts_with("UNC\\") {
        PathBuf::from(rest)
    } else {
        path
    }
}

/// Identity counterpart of the Windows verbatim-prefix stripping above.
#[cfg(not(windows))]
fn strip_verbatim_drive_prefix(path: PathBuf) -> PathBuf {
    path
}

/// Canonicalizes the deepest existing ancestor of `path` and re-appends any
/// non-existent trailing components.
///
/// This resolves OS-level prefix symlinks (`/var` -> `/private/var` on macOS,
/// `/tmp` -> `/private/tmp`) once at the `data_home` root, while keeping paths
/// created beneath it uncanonicalized so downstream symlink rejection inside
/// `data_home` remains fail-closed. Returns `path` unchanged if no ancestor
/// can be canonicalized.
///
/// On Windows, a verbatim-disk prefix returned by `std::fs::canonicalize`
/// (`\\?\C:\...`) is stripped back to a plain drive path (`C:\...`) via
/// [`strip_verbatim_drive_prefix`]; verbatim UNC prefixes are preserved.
fn canonicalize_existing_prefix(path: &Path) -> PathBuf {
    let mut pending: Vec<PathBuf> = Vec::new();
    let mut cursor = path;
    loop {
        if let Ok(canonical) = std::fs::canonicalize(cursor) {
            let mut result = strip_verbatim_drive_prefix(canonical);
            for component in pending.iter().rev() {
                result.push(component);
            }
            return result;
        }
        let Some(file_name) = cursor.file_name() else {
            return path.to_path_buf();
        };
        pending.push(PathBuf::from(file_name));
        let Some(parent) = cursor.parent() else {
            return path.to_path_buf();
        };
        cursor = parent;
    }
}

/// Persisted lockfile (`vaelenv.lock`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ToolLockfile {
    pub schema_version: u32,
    pub tools: Vec<LockedToolEntry>,
}

/// One locked tool entry recording exact version, provider, target triple, URL, SHA-256, and binaries.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct LockedToolEntry {
    pub id: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    pub target: String,
    pub url: String,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub binaries: Vec<String>,
}

/// Receipt written atomically only after tool verification and extraction succeed.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ToolReceipt {
    pub id: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    pub target_triple: Option<String>,
    pub sha256: String,
    pub source: String,
    pub bin_dir: String,
    pub binaries: Vec<String>,
    pub pinned: bool,
    #[serde(default, alias = "scope")]
    pub target: ToolTarget,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub projects: BTreeSet<String>,
}

/// Outcome of attempting to install one declared tool (including OS-based skips).
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum ToolInstallOutcome {
    Installed(ToolReceipt),
    Skipped {
        id: String,
        provider: String,
        reason: String,
    },
}

impl ToolInstallOutcome {
    /// Extracts the installed receipt if this outcome was not skipped.
    #[must_use]
    pub fn into_receipt(self) -> Option<ToolReceipt> {
        match self {
            Self::Installed(r) => Some(r),
            Self::Skipped { .. } => None,
        }
    }
}

/// Tool installation plan entry.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct PlannedTool {
    pub id: String,
    pub version: String,
    pub provider: String,
    pub install_target: Option<ToolTarget>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    pub installed: bool,
    pub skipped: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub target: String,
}

/// Verification result for one declared or locked tool.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ToolVerifyEntry {
    pub id: String,
    pub version: String,
    pub ok: bool,
    pub reason: String,
}

/// Summary of an installed receipted tool.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ToolListEntry {
    pub id: String,
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    pub target: ToolTarget,
    pub bin_dir: String,
    pub binaries: Vec<String>,
    pub pinned: bool,
}

/// Status of a native runtime (`vh runtime list`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct RuntimeStatus {
    pub name: String,
    pub available: bool,
    pub path: Option<String>,
    pub managed: bool,
}

/// Manages declared and imperative tools across `project`, `user`, and `host` targets.
#[derive(Clone, Debug)]
pub struct ToolManager {
    project_root: PathBuf,
    data_home: PathBuf,
}

impl ToolManager {
    /// Creates a manager rooted at `project_root` using `data_home` (or [`default_data_home`]).
    #[must_use]
    pub fn new(project_root: impl Into<PathBuf>, data_home: Option<PathBuf>) -> Self {
        let data_home = canonicalize_existing_prefix(&data_home.unwrap_or_else(default_data_home));
        Self {
            project_root: project_root.into(),
            data_home,
        }
    }

    /// Returns the configured data home directory.
    #[must_use]
    pub fn data_home(&self) -> &Path {
        &self.data_home
    }

    fn tools_root(&self) -> PathBuf {
        self.data_home.join("tools")
    }

    fn installs_root(&self) -> PathBuf {
        self.data_home.join("installs")
    }

    fn tool_version_dir(&self, provider: Option<&str>, id: &str, version: &str) -> PathBuf {
        let safe_id = safe_dir_segment(id);
        match provider {
            Some(p) => self.installs_root().join(p).join(safe_id).join(version),
            None => self.tools_root().join(safe_id).join(version),
        }
    }

    /// Returns the path to `vaelenv.lock` under the project root.
    #[must_use]
    pub fn lockfile_path(&self) -> PathBuf {
        self.project_root.join(LOCKFILE_NAME)
    }

    /// Reads the project lockfile if present.
    ///
    /// # Errors
    ///
    /// Returns a validation diagnostic if the lockfile exists and is malformed.
    pub fn read_lockfile(&self) -> Result<Option<ToolLockfile>, Diagnostic> {
        let path = self.lockfile_path();
        if !path.is_file() {
            return Ok(None);
        }
        let raw = std::fs::read_to_string(&path).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Tool,
                "VH640",
                format!("failed to read {}: {e}", path.display()),
            )
        })?;
        let lock: ToolLockfile = serde_json::from_str(&raw).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Validation,
                "VH340",
                format!("invalid lockfile {}: {e}", path.display()),
            )
        })?;
        Ok(Some(lock))
    }

    /// Reads a tool's receipt if present and valid across legacy `tools/` and `installs/` layouts.
    #[must_use]
    pub fn read_receipt(&self, id: &str, version: &str) -> Option<ToolReceipt> {
        self.all_receipts()
            .into_iter()
            .find(|r| r.id == id && r.version == version)
    }

    /// Lists all receipted installed tool versions across `$VAELHEARTH_DATA_HOME/tools`
    /// and `$VAELHEARTH_DATA_HOME/installs`.
    #[must_use]
    pub fn all_receipts(&self) -> Vec<ToolReceipt> {
        let mut out = Vec::new();
        collect_receipts_depth_two(&self.tools_root(), &mut out);
        if let Ok(providers) = std::fs::read_dir(self.installs_root()) {
            for p_entry in providers.flatten() {
                if p_entry.path().is_dir() {
                    collect_receipts_depth_two(&p_entry.path(), &mut out);
                }
            }
        }
        out.sort_by(|a, b| a.id.cmp(&b.id).then(a.version.cmp(&b.version)));
        out
    }

    /// Plans tool installations for `project` on the active host OS.
    #[must_use]
    pub fn plan(&self, project: &Project) -> Vec<PlannedTool> {
        let target_triple = Target::current().target_triple_hint();
        let host_os = std::env::consts::OS;
        project
            .tools
            .iter()
            .map(|t| match resolve_provider(t, host_os, None) {
                Ok(ProviderResolution::Skipped {
                    id,
                    provider,
                    reason,
                }) => PlannedTool {
                    id,
                    version: t.version.clone().unwrap_or_else(|| "latest".to_owned()),
                    provider,
                    install_target: t.target,
                    source: t.url.clone(),
                    sha256: t.sha256.clone(),
                    installed: false,
                    skipped: true,
                    reason: Some(reason),
                    target: target_triple.clone(),
                },
                Ok(ProviderResolution::Ready(res)) => {
                    let vpkg_status = if res.provider == ToolProvider::Vpkg {
                        let env_map: std::collections::BTreeMap<String, String> =
                            std::env::vars().collect();
                        crate::vaelget::inspect_vaelget_project_package(
                            &self.project_root,
                            &res.effective_id,
                            t.version.as_deref(),
                            &env_map,
                        )
                        .ok()
                        .flatten()
                    } else {
                        None
                    };
                    let version = t
                        .version
                        .clone()
                        .or_else(|| vpkg_status.as_ref().map(|s| s.version.clone()))
                        .unwrap_or_else(|| "latest".to_owned());
                    let installed = self.read_receipt(&t.id, &version).is_some()
                        || vpkg_status
                            .as_ref()
                            .is_some_and(|s| s.active && Path::new(&s.install_dir).is_dir());
                    PlannedTool {
                        id: t.id.clone(),
                        version,
                        provider: res.provider.as_str().to_owned(),
                        install_target: Some(res.target),
                        source: t.url.clone(),
                        sha256: t.sha256.clone(),
                        installed,
                        skipped: false,
                        reason: None,
                        target: target_triple.clone(),
                    }
                }
                Err(err) => PlannedTool {
                    id: t.id.clone(),
                    version: t.version.clone().unwrap_or_else(|| "latest".to_owned()),
                    provider: t.provider.clone().unwrap_or_else(|| "invalid".to_owned()),
                    install_target: t.target,
                    source: t.url.clone(),
                    sha256: t.sha256.clone(),
                    installed: false,
                    skipped: false,
                    reason: Some(err.message),
                    target: target_triple.clone(),
                },
            })
            .collect()
    }

    /// Resolves and writes `vaelenv.lock` for declared tools.
    ///
    /// # Errors
    ///
    /// Returns diagnostics if a tool fails provider resolution, release lookup, or checksum computation.
    pub fn lock(&self, project: &Project) -> Result<ToolLockfile, Diagnostic> {
        let target_triple = Target::current().target_triple_hint();
        let host_os = std::env::consts::OS;
        let host_target = Target::current();
        let mut entries = Vec::with_capacity(project.tools.len());

        for tool in &project.tools {
            let ProviderResolution::Ready(resolved) = resolve_provider(tool, host_os, None)? else {
                continue;
            };
            entries.push(self.build_lock_entry(tool, &resolved, &host_target, &target_triple)?);
        }

        let lockfile = ToolLockfile {
            schema_version: 1,
            tools: entries,
        };
        write_lockfile(&self.lockfile_path(), &lockfile)?;
        Ok(lockfile)
    }

    fn build_lock_entry(
        &self,
        tool: &ToolDeclaration,
        resolved: &ResolvedProvider,
        host_target: &Target,
        target_triple: &str,
    ) -> Result<LockedToolEntry, Diagnostic> {
        let default_bins = if tool.binaries.is_empty() {
            vec![default_binary_name(&resolved.effective_id)]
        } else {
            tool.binaries.clone()
        };

        match resolved.provider {
            ToolProvider::Archive => {
                self.lock_archive_entry(tool, resolved, target_triple, default_bins)
            }
            ToolProvider::Github | ToolProvider::Gitlab => {
                Self::lock_release_entry(tool, resolved, host_target, target_triple, default_bins)
            }
            ToolProvider::Aqua => {
                let (owner, repo) = resolved.repo.as_ref().ok_or_else(|| {
                    Diagnostic::new(
                        DiagnosticCategory::Validation,
                        "VH342",
                        format!("aqua tool {:?} requires `owner/repo`", tool.id),
                    )
                })?;
                let plan = aqua::resolve_aqua_plan(
                    &self.project_root,
                    owner,
                    repo,
                    tool.version.as_deref(),
                    host_target,
                    tool,
                )?;
                self.lock_aqua_plan(tool, plan, target_triple)
            }
            ToolProvider::Vpkg => {
                let env_map: std::collections::BTreeMap<String, String> =
                    std::env::vars().collect();
                let vpkg_status = crate::vaelget::inspect_vaelget_project_package(
                    &self.project_root,
                    &resolved.effective_id,
                    tool.version.as_deref(),
                    &env_map,
                )?;
                if let Some(pkg) = vpkg_status {
                    Ok(LockedToolEntry {
                        id: tool.id.clone(),
                        version: tool.version.clone().unwrap_or(pkg.version),
                        provider: Some("vpkg".to_owned()),
                        target: target_triple.to_owned(),
                        url: tool.url.clone().unwrap_or(pkg.source),
                        sha256: tool.sha256.clone().unwrap_or(pkg.manifest_sha256),
                        binaries: if pkg.binaries.is_empty() {
                            default_bins
                        } else {
                            pkg.binaries
                        },
                    })
                } else {
                    Ok(LockedToolEntry {
                        id: tool.id.clone(),
                        version: tool.version.clone().unwrap_or_else(|| "latest".to_owned()),
                        provider: Some("vpkg".to_owned()),
                        target: target_triple.to_owned(),
                        url: tool.url.clone().unwrap_or_default(),
                        sha256: tool.sha256.clone().unwrap_or_default(),
                        binaries: default_bins,
                    })
                }
            }
            other => Ok(LockedToolEntry {
                id: tool.id.clone(),
                version: tool.version.clone().unwrap_or_else(|| "latest".to_owned()),
                provider: Some(other.as_str().to_owned()),
                target: target_triple.to_owned(),
                url: tool.url.clone().unwrap_or_default(),
                sha256: tool.sha256.clone().unwrap_or_default(),
                binaries: default_bins,
            }),
        }
    }

    fn lock_archive_entry(
        &self,
        tool: &ToolDeclaration,
        resolved: &ResolvedProvider,
        target_triple: &str,
        binaries: Vec<String>,
    ) -> Result<LockedToolEntry, Diagnostic> {
        let version = tool.version.clone().ok_or_else(|| {
            Diagnostic::new(
                DiagnosticCategory::Tool,
                "VH641",
                format!("cannot lock tool {:?} without an explicit version", tool.id),
            )
        })?;
        let url = tool.url.clone().ok_or_else(|| {
            Diagnostic::new(
                DiagnosticCategory::Tool,
                "VH642",
                format!("cannot lock tool {:?} without an explicit url", tool.id),
            )
        })?;
        let sha256 = if let Some(hash) = &tool.sha256 {
            normalize_sha256(hash)?
        } else if url.starts_with("https://") || url.starts_with("http://") {
            let (_tmp, actual) = github::download_and_verify(
                &url,
                &tool.id,
                None,
                None,
                tool.checksum_asset.as_deref(),
            )?;
            actual
        } else {
            self.hash_local_source(&url)?
        };
        Ok(LockedToolEntry {
            id: tool.id.clone(),
            version,
            provider: Some(resolved.provider.as_str().to_owned()),
            target: target_triple.to_owned(),
            url,
            sha256,
            binaries,
        })
    }

    fn lock_release_entry(
        tool: &ToolDeclaration,
        resolved: &ResolvedProvider,
        host_target: &Target,
        target_triple: &str,
        binaries: Vec<String>,
    ) -> Result<LockedToolEntry, Diagnostic> {
        let rel = fetch_provider_release(tool, resolved)?;
        let asset = github::select_github_asset(&rel.assets, host_target, &rel.tag_name, tool)?;
        let sha256 = if let Some(h) = &tool.sha256 {
            normalize_sha256(h)?
        } else {
            let (_tmp, actual) = github::download_and_verify(
                &asset.browser_download_url,
                &asset.name,
                None,
                Some(&rel.assets),
                tool.checksum_asset.as_deref(),
            )?;
            actual
        };
        Ok(LockedToolEntry {
            id: tool.id.clone(),
            version: rel.tag_name,
            provider: Some(resolved.provider.as_str().to_owned()),
            target: target_triple.to_owned(),
            url: asset.browser_download_url.clone(),
            sha256,
            binaries,
        })
    }

    fn lock_aqua_plan(
        &self,
        tool: &ToolDeclaration,
        plan: AquaPlan,
        target_triple: &str,
    ) -> Result<LockedToolEntry, Diagnostic> {
        match plan {
            AquaPlan::GithubRelease {
                owner,
                repo,
                tag,
                asset_name,
                binaries,
                version_prefix,
                ..
            } => {
                let rel = github::fetch_release(
                    &owner,
                    &repo,
                    tag.as_deref(),
                    version_prefix.as_deref(),
                    tool.api_base.as_deref(),
                    tool.prerelease,
                )?;
                let asset = rel
                    .assets
                    .iter()
                    .find(|a| a.name == asset_name)
                    .ok_or_else(|| {
                        Diagnostic::new(
                            DiagnosticCategory::Tool,
                            "VH646",
                            format!(
                                "Aqua expected asset {asset_name:?} not found on release {}",
                                rel.tag_name
                            ),
                        )
                    })?;
                let sha256 = if let Some(h) = &tool.sha256 {
                    normalize_sha256(h)?
                } else {
                    let (_tmp, actual) = github::download_and_verify(
                        &asset.browser_download_url,
                        &asset.name,
                        None,
                        Some(&rel.assets),
                        tool.checksum_asset.as_deref(),
                    )?;
                    actual
                };
                Ok(LockedToolEntry {
                    id: tool.id.clone(),
                    version: rel.tag_name,
                    provider: Some("aqua".to_owned()),
                    target: target_triple.to_owned(),
                    url: asset.browser_download_url.clone(),
                    sha256,
                    binaries,
                })
            }
            AquaPlan::HttpUrl {
                url,
                asset_name,
                binaries,
                version,
                ..
            } => {
                let (_tmp, _path, sha256) = self.fetch_verified_payload(
                    &url,
                    &asset_name,
                    tool.sha256.as_deref(),
                    None,
                    tool.checksum_asset.as_deref(),
                )?;
                Ok(LockedToolEntry {
                    id: tool.id.clone(),
                    version: version.unwrap_or_else(|| "latest".to_owned()),
                    provider: Some("aqua".to_owned()),
                    target: target_triple.to_owned(),
                    url,
                    sha256,
                    binaries,
                })
            }
        }
    }

    /// Installs all tools declared in `project`.
    ///
    /// Skipped tools (e.g. Windows-only `choco` on Linux) return [`ToolInstallOutcome::Skipped`].
    /// When `locked` is `false`, TOFU-resolved hashes are recorded into `vaelenv.lock` when applicable.
    ///
    /// # Errors
    ///
    /// Returns diagnostics on policy refusal, missing lock entries, checksum mismatch, or installation failure.
    pub fn install(
        &self,
        project: &Project,
        locked: bool,
        policy: &CapabilityPolicy,
    ) -> Result<Vec<ToolInstallOutcome>, Diagnostic> {
        policy.require(Capability::ToolInstall, "vh tool install")?;
        let lockfile = if locked {
            Some(self.read_lockfile()?.ok_or_else(|| {
                Diagnostic::new(
                    DiagnosticCategory::NotFound,
                    "VH405",
                    format!(
                        "--locked requested but {} does not exist",
                        self.lockfile_path().display()
                    ),
                )
            })?)
        } else {
            self.read_lockfile().ok().flatten()
        };

        let mut outcomes = Vec::with_capacity(project.tools.len());
        let mut updated_entries = Vec::new();
        for tool in &project.tools {
            let effective = if let Some(lf) = lockfile.as_ref().filter(|_| locked) {
                let entry = lf.tools.iter().find(|e| e.id == tool.id).ok_or_else(|| {
                    Diagnostic::new(
                        DiagnosticCategory::Tool,
                        "VH643",
                        format!("tool {:?} missing from {LOCKFILE_NAME}", tool.id),
                    )
                })?;
                merge_locked_entry(tool, entry)
            } else {
                tool.clone()
            };
            let outcome = self.install_one(&effective, locked, policy)?;
            if !locked
                && let ToolInstallOutcome::Installed(ref receipt) = outcome
                && !receipt.sha256.is_empty()
                && (tool.sha256.is_none() || tool.url.is_none())
            {
                updated_entries.push(receipt.clone());
            }
            outcomes.push(outcome);
        }

        if !locked && !updated_entries.is_empty() {
            let _ = self.upsert_lock_receipts(&updated_entries);
        }
        Ok(outcomes)
    }

    fn upsert_lock_receipts(&self, receipts: &[ToolReceipt]) -> Result<(), Diagnostic> {
        let mut lock = self.read_lockfile()?.unwrap_or(ToolLockfile {
            schema_version: 1,
            tools: Vec::new(),
        });
        let triple = Target::current().target_triple_hint();
        for r in receipts {
            let entry = LockedToolEntry {
                id: r.id.clone(),
                version: r.version.clone(),
                provider: r.provider.clone(),
                target: r.target_triple.clone().unwrap_or_else(|| triple.clone()),
                url: r.source.clone(),
                sha256: r.sha256.clone(),
                binaries: r.binaries.clone(),
            };
            if let Some(pos) = lock.tools.iter().position(|e| e.id == r.id) {
                lock.tools[pos] = entry;
            } else {
                lock.tools.push(entry);
            }
        }
        write_lockfile(&self.lockfile_path(), &lock)
    }

    /// Installs a single tool declaration with target validation, OS skip, and SHA-256 verification.
    ///
    /// # Errors
    ///
    /// Returns diagnostics on policy denial, target validation (`VH345`), checksum mismatch (`VH646`),
    /// or extraction errors.
    pub fn install_one(
        &self,
        tool: &ToolDeclaration,
        locked: bool,
        policy: &CapabilityPolicy,
    ) -> Result<ToolInstallOutcome, Diagnostic> {
        policy.require(Capability::ToolInstall, &tool.id)?;
        let resolved = match resolve_provider(tool, std::env::consts::OS, None)? {
            ProviderResolution::Ready(r) => r,
            ProviderResolution::Skipped {
                id,
                provider,
                reason,
            } => {
                return Ok(ToolInstallOutcome::Skipped {
                    id,
                    provider,
                    reason,
                });
            }
        };

        let receipt = match resolved.provider {
            ToolProvider::Archive => self.install_archive_tool(tool, &resolved, locked)?,
            ToolProvider::Github | ToolProvider::Gitlab => {
                self.install_release_tool(tool, &resolved, locked)?
            }
            ToolProvider::Aqua => self.install_aqua_tool(tool, &resolved, locked)?,
            ToolProvider::Cargo => self.install_cargo_tool(tool, &resolved)?,
            ToolProvider::Go => self.install_go_tool(tool, &resolved)?,
            ToolProvider::Vpkg => self.install_vpkg_tool(tool, &resolved)?,
            other => self.install_ospm_tool(tool, other, &resolved)?,
        };
        Ok(ToolInstallOutcome::Installed(receipt))
    }

    fn reuse_existing_receipt(
        &self,
        tool: &ToolDeclaration,
        version: &str,
        expected_sha256: Option<&str>,
        target: ToolTarget,
    ) -> Result<Option<ToolReceipt>, Diagnostic> {
        let Some(mut existing) = self.read_receipt(&tool.id, version) else {
            return Ok(None);
        };
        if let Some(sha) = expected_sha256
            && existing.sha256 != sha
        {
            return Ok(None);
        }
        let bin_dir = Path::new(&existing.bin_dir);
        if !bin_dir.is_dir() {
            return Ok(None);
        }
        let mut changed = false;
        let project_key = canonical_project_key(&self.project_root);
        if target == ToolTarget::Project && existing.projects.insert(project_key) {
            changed = true;
        }
        if target != ToolTarget::Project && (!existing.pinned || existing.target != target) {
            existing.pinned = true;
            existing.target = target;
            changed = true;
        }
        if changed {
            self.write_receipt(&existing)?;
        }
        expose_target_binaries(bin_dir, &existing.binaries, target)?;
        Ok(Some(existing))
    }

    fn install_archive_tool(
        &self,
        tool: &ToolDeclaration,
        resolved: &ResolvedProvider,
        locked: bool,
    ) -> Result<ToolReceipt, Diagnostic> {
        let version = tool.version.clone().ok_or_else(|| {
            Diagnostic::new(
                DiagnosticCategory::Tool,
                "VH641",
                format!("tool {:?} requires a version", tool.id),
            )
        })?;
        let url = tool.url.clone().ok_or_else(|| {
            Diagnostic::new(
                DiagnosticCategory::Tool,
                "VH642",
                format!("tool {:?} requires a url or local archive path", tool.id),
            )
        })?;

        let explicit_sha = match &tool.sha256 {
            Some(s) => Some(normalize_sha256(s)?),
            None if locked => {
                return Err(Diagnostic::new(
                    DiagnosticCategory::Tool,
                    "VH644",
                    format!("locked install of {:?} requires explicit sha256", tool.id),
                ));
            }
            None => None,
        };

        let is_remote = url.starts_with("https://") || url.starts_with("http://");
        let sha_hint = match &explicit_sha {
            Some(s) => Some(s.clone()),
            None if !is_remote => Some(self.hash_local_source(&url)?),
            None => None,
        };
        if let Some(ref s) = sha_hint
            && let Some(r) =
                self.reuse_existing_receipt(tool, &version, Some(s), resolved.target)?
        {
            return Ok(r);
        }

        let default_bin = default_binary_name(&resolved.effective_id);
        let bins = if tool.binaries.is_empty() {
            vec![default_bin.clone()]
        } else {
            tool.binaries.clone()
        };

        let ver_dir = self.tool_version_dir(None, &tool.id, &version);
        let bin_dir = prepare_clean_bin_dir(&ver_dir)?;
        let (_tmp, payload_path, actual_sha) = self.fetch_verified_payload(
            &url,
            &url,
            explicit_sha.as_deref(),
            None,
            tool.checksum_asset.as_deref(),
        )?;
        let installed_bins = github::install_payload_to_bin(
            &payload_path,
            &url,
            tool.format.as_deref(),
            &bins,
            tool.bin_path.as_deref(),
            &bin_dir,
            &actual_sha,
            &default_bin,
        )?;

        expose_target_binaries(&bin_dir, &installed_bins, resolved.target)?;
        let receipt = build_receipt(
            tool,
            Some("archive"),
            &version,
            &actual_sha,
            &url,
            &bin_dir,
            installed_bins,
            resolved.target,
            &self.project_root,
        );
        self.write_receipt(&receipt)?;
        Ok(receipt)
    }

    fn expected_sha_for_install(
        tool: &ToolDeclaration,
        locked: bool,
    ) -> Result<Option<String>, Diagnostic> {
        if let Some(h) = &tool.sha256 {
            Ok(Some(normalize_sha256(h)?))
        } else if locked {
            Err(Diagnostic::new(
                DiagnosticCategory::Tool,
                "VH644",
                format!(
                    "locked install of {:?} requires sha256 in {LOCKFILE_NAME}",
                    tool.id
                ),
            ))
        } else {
            Ok(None)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn install_preverified_url(
        &self,
        tool: &ToolDeclaration,
        provider_name: &str,
        ver: &str,
        url: &str,
        sha: &str,
        bins: &[String],
        default_bin: &str,
        target: ToolTarget,
    ) -> Result<ToolReceipt, Diagnostic> {
        if let Some(r) = self.reuse_existing_receipt(tool, ver, Some(sha), target)? {
            return Ok(r);
        }
        let (_tmp, payload_path, actual) =
            self.fetch_verified_payload(url, url, Some(sha), None, tool.checksum_asset.as_deref())?;
        let bin_dir =
            prepare_clean_bin_dir(&self.tool_version_dir(Some(provider_name), &tool.id, ver))?;
        let installed = github::install_payload_to_bin(
            &payload_path,
            url,
            tool.format.as_deref(),
            bins,
            tool.bin_path.as_deref(),
            &bin_dir,
            &actual,
            default_bin,
        )?;
        expose_target_binaries(&bin_dir, &installed, target)?;
        let receipt = build_receipt(
            tool,
            Some(provider_name),
            ver,
            &actual,
            url,
            &bin_dir,
            installed,
            target,
            &self.project_root,
        );
        self.write_receipt(&receipt)?;
        Ok(receipt)
    }

    fn install_release_tool(
        &self,
        tool: &ToolDeclaration,
        resolved: &ResolvedProvider,
        locked: bool,
    ) -> Result<ToolReceipt, Diagnostic> {
        let provider_name = resolved.provider.as_str();
        let host_target = Target::current();
        let default_bin = default_binary_name(&resolved.effective_id);
        let bins = if tool.binaries.is_empty() {
            vec![default_bin.clone()]
        } else {
            tool.binaries.clone()
        };
        let expected_sha = Self::expected_sha_for_install(tool, locked)?;

        if let (Some(url), Some(ver), Some(sha)) = (&tool.url, &tool.version, &expected_sha) {
            return self.install_preverified_url(
                tool,
                provider_name,
                ver,
                url,
                sha,
                &bins,
                &default_bin,
                resolved.target,
            );
        }

        let release = fetch_provider_release(tool, resolved)?;
        let asset =
            github::select_github_asset(&release.assets, &host_target, &release.tag_name, tool)?;
        if let Some(r) = self.reuse_existing_receipt(
            tool,
            &release.tag_name,
            expected_sha.as_deref(),
            resolved.target,
        )? {
            return Ok(r);
        }

        let (tmp, actual) = github::download_and_verify(
            &asset.browser_download_url,
            &asset.name,
            expected_sha.as_deref(),
            Some(&release.assets),
            tool.checksum_asset.as_deref(),
        )?;
        let ver_dir = self.tool_version_dir(Some(provider_name), &tool.id, &release.tag_name);
        let bin_dir = prepare_clean_bin_dir(&ver_dir)?;
        let installed = github::install_payload_to_bin(
            tmp.path(),
            &asset.name,
            tool.format.as_deref(),
            &bins,
            tool.bin_path.as_deref(),
            &bin_dir,
            &actual,
            &default_bin,
        )?;
        expose_target_binaries(&bin_dir, &installed, resolved.target)?;
        let receipt = build_receipt(
            tool,
            Some(provider_name),
            &release.tag_name,
            &actual,
            &asset.browser_download_url,
            &bin_dir,
            installed,
            resolved.target,
            &self.project_root,
        );
        self.write_receipt(&receipt)?;
        Ok(receipt)
    }

    fn resolve_aqua_download(
        plan: AquaPlan,
        tool: &ToolDeclaration,
        expected_sha: Option<&str>,
    ) -> Result<AquaDownloadSpec, Diagnostic> {
        match plan {
            AquaPlan::GithubRelease {
                owner: ro,
                repo: rn,
                tag,
                asset_name,
                format,
                binaries,
                version_prefix,
            } => {
                if let (Some(u), Some(v), Some(_)) = (&tool.url, &tool.version, expected_sha) {
                    return Ok(AquaDownloadSpec {
                        version: v.clone(),
                        url: u.clone(),
                        asset_name,
                        format,
                        binaries,
                        release_assets: Vec::new(),
                    });
                }
                let rel = github::fetch_release(
                    &ro,
                    &rn,
                    tag.as_deref(),
                    version_prefix.as_deref(),
                    tool.api_base.as_deref(),
                    tool.prerelease,
                )?;
                let asset = rel
                    .assets
                    .iter()
                    .find(|a| a.name == asset_name)
                    .ok_or_else(|| {
                        Diagnostic::new(
                            DiagnosticCategory::Tool,
                            "VH646",
                            format!(
                                "Aqua expected asset {asset_name:?} not found on release {}",
                                rel.tag_name
                            ),
                        )
                    })?
                    .clone();
                Ok(AquaDownloadSpec {
                    version: rel.tag_name,
                    url: asset.browser_download_url,
                    asset_name: asset.name,
                    format,
                    binaries,
                    release_assets: rel.assets,
                })
            }
            AquaPlan::HttpUrl {
                url,
                asset_name,
                format,
                binaries,
                version,
            } => Ok(AquaDownloadSpec {
                version: version.unwrap_or_else(|| "latest".to_owned()),
                url,
                asset_name,
                format,
                binaries,
                release_assets: Vec::new(),
            }),
        }
    }

    fn install_aqua_tool(
        &self,
        tool: &ToolDeclaration,
        resolved: &ResolvedProvider,
        locked: bool,
    ) -> Result<ToolReceipt, Diagnostic> {
        let (owner, repo) = resolved.repo.as_ref().ok_or_else(|| {
            Diagnostic::new(
                DiagnosticCategory::Validation,
                "VH342",
                format!("aqua tool {:?} requires `owner/repo`", tool.id),
            )
        })?;
        let host_target = Target::current();
        let expected_sha = Self::expected_sha_for_install(tool, locked)?;
        let plan = aqua::resolve_aqua_plan(
            &self.project_root,
            owner,
            repo,
            tool.version.as_deref(),
            &host_target,
            tool,
        )?;
        let AquaDownloadSpec {
            version: ver,
            url: dl_url,
            asset_name,
            format: fmt,
            binaries: bins,
            release_assets,
        } = Self::resolve_aqua_download(plan, tool, expected_sha.as_deref())?;

        if let Some(r) =
            self.reuse_existing_receipt(tool, &ver, expected_sha.as_deref(), resolved.target)?
        {
            return Ok(r);
        }

        let assets_slice = (!release_assets.is_empty()).then_some(release_assets.as_slice());
        let (_tmp, payload_path, actual) = self.fetch_verified_payload(
            &dl_url,
            &asset_name,
            expected_sha.as_deref(),
            assets_slice,
            tool.checksum_asset.as_deref(),
        )?;
        let bin_dir = prepare_clean_bin_dir(&self.tool_version_dir(Some("aqua"), &tool.id, &ver))?;
        let installed = github::install_payload_to_bin(
            &payload_path,
            &asset_name,
            (!fmt.is_empty()).then_some(fmt.as_str()),
            &bins,
            tool.bin_path.as_deref(),
            &bin_dir,
            &actual,
            repo,
        )?;
        expose_target_binaries(&bin_dir, &installed, resolved.target)?;
        let receipt = build_receipt(
            tool,
            Some("aqua"),
            &ver,
            &actual,
            &dl_url,
            &bin_dir,
            installed,
            resolved.target,
            &self.project_root,
        );
        self.write_receipt(&receipt)?;
        Ok(receipt)
    }

    fn install_cargo_tool(
        &self,
        tool: &ToolDeclaration,
        resolved: &ResolvedProvider,
    ) -> Result<ToolReceipt, Diagnostic> {
        let ver = tool.version.clone().unwrap_or_else(|| "latest".to_owned());
        if let Some(r) = self.reuse_existing_receipt(tool, &ver, None, resolved.target)? {
            return Ok(r);
        }
        let ver_dir = self.tool_version_dir(Some("cargo"), &tool.id, &ver);
        let bin_dir = prepare_clean_bin_dir(&ver_dir)?;
        let mut cmd = neotales_exec::Command::new("cargo");
        cmd = cmd
            .arg("install")
            .arg("--root")
            .arg(&ver_dir)
            .arg(&resolved.effective_id);
        if ver != "latest" && ver != "*" {
            cmd = cmd.arg("--version").arg(&ver);
        }
        run_status_cmd(cmd, "cargo install")?;
        let bins = detect_installed_bins(&bin_dir, &tool.binaries, &resolved.effective_id);
        expose_target_binaries(&bin_dir, &bins, resolved.target)?;
        let receipt = build_receipt(
            tool,
            Some("cargo"),
            &ver,
            "",
            &format!("cargo:{}", resolved.effective_id),
            &bin_dir,
            bins,
            resolved.target,
            &self.project_root,
        );
        self.write_receipt(&receipt)?;
        Ok(receipt)
    }

    fn install_go_tool(
        &self,
        tool: &ToolDeclaration,
        resolved: &ResolvedProvider,
    ) -> Result<ToolReceipt, Diagnostic> {
        let ver = tool.version.clone().unwrap_or_else(|| "latest".to_owned());
        if let Some(r) = self.reuse_existing_receipt(tool, &ver, None, resolved.target)? {
            return Ok(r);
        }
        let ver_dir = self.tool_version_dir(Some("go"), &tool.id, &ver);
        let bin_dir = prepare_clean_bin_dir(&ver_dir)?;
        let pkg_spec = format!("{}@{ver}", resolved.effective_id);
        let cmd = neotales_exec::Command::new("go")
            .env("GOBIN", &bin_dir)
            .arg("install")
            .arg(&pkg_spec);
        run_status_cmd(cmd, "go install")?;
        let bins = detect_installed_bins(&bin_dir, &tool.binaries, &resolved.effective_id);
        expose_target_binaries(&bin_dir, &bins, resolved.target)?;
        let receipt = build_receipt(
            tool,
            Some("go"),
            &ver,
            "",
            &format!("go:{pkg_spec}"),
            &bin_dir,
            bins,
            resolved.target,
            &self.project_root,
        );
        self.write_receipt(&receipt)?;
        Ok(receipt)
    }

    fn install_vpkg_tool(
        &self,
        tool: &ToolDeclaration,
        resolved: &ResolvedProvider,
    ) -> Result<ToolReceipt, Diagnostic> {
        let env_map: std::collections::BTreeMap<String, String> = std::env::vars().collect();
        if let Some(pkg) = crate::vaelget::inspect_vaelget_project_package(
            &self.project_root,
            &resolved.effective_id,
            tool.version.as_deref(),
            &env_map,
        )? && pkg.active
            && Path::new(&pkg.install_dir).is_dir()
        {
            let bin_dir = Path::new(&pkg.install_dir).join("bin");
            let binaries = if pkg.binaries.is_empty() && !tool.binaries.is_empty() {
                tool.binaries.clone()
            } else {
                pkg.binaries
            };
            return Ok(build_receipt(
                tool,
                Some("vpkg"),
                &pkg.version,
                &pkg.manifest_sha256,
                &pkg.source,
                &bin_dir,
                binaries,
                resolved.target,
                &self.project_root,
            ));
        }
        Err(Diagnostic::new(
            DiagnosticCategory::Tool,
            "VH652",
            format!(
                "vpkg package {:?} is not installed in Vaelget project state; install it with `vget install`",
                tool.id
            ),
        ))
    }

    fn install_ospm_tool(
        &self,
        tool: &ToolDeclaration,
        provider: ToolProvider,
        resolved: &ResolvedProvider,
    ) -> Result<ToolReceipt, Diagnostic> {
        if provider == ToolProvider::WinInstaller {
            return Err(Diagnostic::new(
                DiagnosticCategory::Tool,
                "VH651",
                "provider `win-installer` cannot be resolved as an OSPM package manager",
            ));
        }
        let ver = tool.version.clone().unwrap_or_else(|| "latest".to_owned());
        let pkg_spec = if ver == "latest" || ver == "*" {
            resolved.effective_id.clone()
        } else {
            format!("{}@{ver}", resolved.effective_id)
        };
        let mut extra_args = Vec::new();
        if provider == ToolProvider::Winget {
            let scope_flag = match resolved.target {
                ToolTarget::Host => "machine",
                ToolTarget::User | ToolTarget::Project => "user",
            };
            extra_args.push("--scope".to_owned());
            extra_args.push(scope_flag.to_owned());
        }
        let opts = OspmOpOptions {
            version: tool.version.clone().filter(|v| v != "latest" && v != "*"),
            global: provider == ToolProvider::Flatpak && resolved.target == ToolTarget::Host,
            extra_args,
            ..OspmOpOptions::default()
        };
        OspmRegistry::new().install(provider.as_str(), &[pkg_spec], &opts)?;

        let ver_dir = self.tool_version_dir(Some(provider.as_str()), &tool.id, &ver);
        let bin_dir = prepare_clean_bin_dir(&ver_dir)?;
        let default_bin = default_binary_name(&resolved.effective_id);
        let bins = if tool.binaries.is_empty() {
            vec![default_bin]
        } else {
            tool.binaries.clone()
        };
        let receipt = build_receipt(
            tool,
            Some(provider.as_str()),
            &ver,
            "",
            &format!("{}:{}", provider.as_str(), resolved.effective_id),
            &bin_dir,
            bins,
            resolved.target,
            &self.project_root,
        );
        self.write_receipt(&receipt)?;
        Ok(receipt)
    }

    fn write_receipt(&self, receipt: &ToolReceipt) -> Result<(), Diagnostic> {
        let receipt_json = serde_json::to_string_pretty(receipt).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Internal,
                "VH702",
                format!("failed to serialize receipt: {e}"),
            )
        })?;
        let dir = match receipt.provider.as_deref() {
            Some("archive") | None => self.tool_version_dir(None, &receipt.id, &receipt.version),
            Some(p) => self.tool_version_dir(Some(p), &receipt.id, &receipt.version),
        };
        write_atomic(&dir.join("receipt.json"), receipt_json.as_bytes())
    }

    fn fetch_verified_payload(
        &self,
        url: &str,
        asset_name: &str,
        expected_sha256: Option<&str>,
        release_assets: Option<&[github::GithubAsset]>,
        checksum_asset: Option<&str>,
    ) -> Result<(Option<tempfile::NamedTempFile>, PathBuf, String), Diagnostic> {
        if url.starts_with("https://") || url.starts_with("http://") {
            let (tmp, actual) = github::download_and_verify(
                url,
                asset_name,
                expected_sha256,
                release_assets,
                checksum_asset,
            )?;
            let path = tmp.path().to_path_buf();
            return Ok((Some(tmp), path, actual));
        }
        let local_path = self.resolve_local_source(url)?;
        let actual = self.hash_local_source(url)?;
        if let Some(expected) = expected_sha256 {
            let norm = normalize_sha256(expected)?;
            if actual != norm {
                return Err(Diagnostic::new(
                    DiagnosticCategory::Tool,
                    "VH646",
                    format!("sha256 mismatch for {asset_name}: expected {norm}, got {actual}"),
                ));
            }
        }
        Ok((None, local_path, actual))
    }

    fn resolve_local_source(&self, source: &str) -> Result<PathBuf, Diagnostic> {
        if source.starts_with("http://") {
            return Err(Diagnostic::new(
                DiagnosticCategory::Trust,
                "VH503",
                format!("refusing insecure http:// tool source {source}"),
            ));
        }
        if let Some(rest) = source.strip_prefix("file://") {
            let parsed = url::Url::parse(source).map_err(|e| {
                Diagnostic::new(DiagnosticCategory::Validation, "VH341", e.to_string())
            })?;
            return parsed.to_file_path().map_err(|()| {
                Diagnostic::new(
                    DiagnosticCategory::Validation,
                    "VH341",
                    format!("invalid file:// URL {rest}"),
                )
            });
        }
        let p = Path::new(source);
        Ok(if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.project_root.join(p)
        })
    }

    fn hash_local_source(&self, source: &str) -> Result<String, Diagnostic> {
        if source.starts_with("https://") {
            return Err(Diagnostic::new(
                DiagnosticCategory::Tool,
                "VH644",
                format!("remote source {source} requires an explicit sha256"),
            ));
        }
        let path = self.resolve_local_source(source)?;
        let mut file = File::open(&path).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Tool,
                "VH647",
                format!("failed to read {} for hashing: {e}", path.display()),
            )
        })?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 32 * 1024];
        loop {
            let n = file
                .read(&mut buf)
                .map_err(|e| Diagnostic::new(DiagnosticCategory::Tool, "VH647", e.to_string()))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        Ok(hex::encode(hasher.finalize()))
    }

    /// Verifies all project-declared tools have valid receipts and binaries on disk.
    ///
    /// # Errors
    ///
    /// Returns a diagnostic if lockfile reading fails.
    pub fn verify(&self, project: &Project) -> Result<Vec<ToolVerifyEntry>, Diagnostic> {
        let lock = self.read_lockfile()?;
        let mut results = Vec::new();
        let host_os = std::env::consts::OS;
        for tool in &project.tools {
            let resolved = match resolve_provider(tool, host_os, None) {
                Ok(ProviderResolution::Skipped { .. }) => continue,
                Ok(ProviderResolution::Ready(r)) => Some(r),
                Err(_) => None,
            };
            let version = tool
                .version
                .clone()
                .or_else(|| {
                    lock.as_ref()
                        .and_then(|lf| lf.tools.iter().find(|e| e.id == tool.id))
                        .map(|e| e.version.clone())
                })
                .unwrap_or_else(|| "latest".to_owned());
            let Some(receipt) = self.read_receipt(&tool.id, &version) else {
                if let Some(ref res) = resolved
                    && res.provider == ToolProvider::Vpkg
                {
                    results.push(self.verify_vpkg_tool(tool, res, version));
                    continue;
                }
                results.push(ToolVerifyEntry {
                    id: tool.id.clone(),
                    version,
                    ok: false,
                    reason: "missing receipt".to_owned(),
                });
                continue;
            };
            if let Some(expected_sha) = &tool.sha256 {
                let norm = normalize_sha256(expected_sha)?;
                if receipt.sha256 != norm {
                    results.push(ToolVerifyEntry {
                        id: tool.id.clone(),
                        version,
                        ok: false,
                        reason: "receipt sha256 mismatch".to_owned(),
                    });
                    continue;
                }
            }
            let bin_dir = Path::new(&receipt.bin_dir);
            let missing_bin = receipt.binaries.iter().find(|b| !bin_dir.join(b).is_file());
            if let Some(bin) = missing_bin
                && receipt
                    .provider
                    .as_deref()
                    .is_none_or(|p| matches!(p, "archive" | "github" | "aqua" | "cargo" | "go"))
            {
                results.push(ToolVerifyEntry {
                    id: tool.id.clone(),
                    version,
                    ok: false,
                    reason: format!("missing binary {bin}"),
                });
            } else {
                results.push(ToolVerifyEntry {
                    id: tool.id.clone(),
                    version,
                    ok: true,
                    reason: "verified".to_owned(),
                });
            }
        }
        Ok(results)
    }

    fn verify_vpkg_tool(
        &self,
        tool: &ToolDeclaration,
        resolved: &ResolvedProvider,
        version: String,
    ) -> ToolVerifyEntry {
        let env_map: std::collections::BTreeMap<String, String> = std::env::vars().collect();
        match crate::vaelget::inspect_vaelget_project_package(
            &self.project_root,
            &resolved.effective_id,
            tool.version.as_deref(),
            &env_map,
        ) {
            Ok(Some(pkg)) if pkg.active && Path::new(&pkg.install_dir).is_dir() => {
                ToolVerifyEntry {
                    id: tool.id.clone(),
                    version: pkg.version,
                    ok: true,
                    reason: "verified (vaelget)".to_owned(),
                }
            }
            Ok(Some(pkg)) => ToolVerifyEntry {
                id: tool.id.clone(),
                version: pkg.version,
                ok: false,
                reason: "inactive or missing vaelget install directory".to_owned(),
            },
            Ok(None) => ToolVerifyEntry {
                id: tool.id.clone(),
                version,
                ok: false,
                reason: "not installed in vaelget state".to_owned(),
            },
            Err(err) => ToolVerifyEntry {
                id: tool.id.clone(),
                version,
                ok: false,
                reason: err.message,
            },
        }
    }

    /// Lists receipted tools (project-matched or all installed).
    #[must_use]
    pub fn list(&self) -> Vec<ToolListEntry> {
        self.all_receipts()
            .into_iter()
            .map(|r| ToolListEntry {
                id: r.id,
                version: r.version,
                provider: r.provider,
                target: r.target,
                bin_dir: r.bin_dir,
                binaries: r.binaries,
                pinned: r.pinned,
            })
            .collect()
    }

    /// Resolves `binary` from receipted tools first, then host `PATH` (stripping shims dir).
    #[must_use]
    pub fn which(&self, project: &Project, binary: &str) -> Option<PathBuf> {
        shims::resolve_binary_for_cwd(
            Some(&self.project_root),
            Some(project),
            &self.data_home,
            binary,
        )
    }

    /// Returns the installation root directory for `id` if any receipted version exists.
    #[must_use]
    pub fn where_tool(&self, id: &str) -> Option<PathBuf> {
        let receipt = self.all_receipts().into_iter().find(|r| r.id == id)?;
        match receipt.provider.as_deref() {
            Some("archive") | None => {
                Some(self.tool_version_dir(None, &receipt.id, &receipt.version))
            }
            Some(p) => Some(self.tool_version_dir(Some(p), &receipt.id, &receipt.version)),
        }
    }

    /// Returns bin directories of receipted tools active for `project` (plus `User`/`Host`/pinned receipts).
    #[must_use]
    pub fn activated_bin_dirs(&self, project: &Project) -> Vec<String> {
        let mut dirs = Vec::new();
        let mut seen = BTreeSet::new();
        let receipts = self.all_receipts();

        for tool in &project.tools {
            let matched = if let Some(ver) = &tool.version {
                receipts
                    .iter()
                    .find(|r| r.id == tool.id && &r.version == ver)
            } else {
                receipts.iter().rev().find(|r| r.id == tool.id)
            };
            if let Some(r) = matched
                && seen.insert(r.bin_dir.clone())
            {
                dirs.push(r.bin_dir.clone());
            }
        }
        let project_key = canonical_project_key(&self.project_root);
        for r in &receipts {
            if (r.pinned || r.target != ToolTarget::Project || r.projects.contains(&project_key))
                && seen.insert(r.bin_dir.clone())
            {
                dirs.push(r.bin_dir.clone());
            }
        }
        dirs
    }

    /// Removes one version or all versions of tool `id`.
    ///
    /// # Errors
    ///
    /// Returns diagnostics if removal fails.
    pub fn remove(&self, id: &str, version: Option<&str>) -> Result<usize, Diagnostic> {
        let mut removed = 0usize;
        let matching: Vec<ToolReceipt> = self
            .all_receipts()
            .into_iter()
            .filter(|r| r.id == id && version.is_none_or(|v| r.version == v))
            .collect();
        for r in matching {
            let dir = match r.provider.as_deref() {
                Some("archive") | None => self.tool_version_dir(None, &r.id, &r.version),
                Some(p) => self.tool_version_dir(Some(p), &r.id, &r.version),
            };
            if dir.exists() {
                std::fs::remove_dir_all(&dir).map_err(|e| {
                    Diagnostic::new(DiagnosticCategory::Tool, "VH648", e.to_string())
                })?;
                removed += 1;
            }
        }
        if removed == 0 && version.is_none() {
            let legacy = self.tools_root().join(safe_dir_segment(id));
            if legacy.exists() {
                std::fs::remove_dir_all(&legacy).map_err(|e| {
                    Diagnostic::new(DiagnosticCategory::Tool, "VH648", e.to_string())
                })?;
                removed = 1;
            }
        }
        Ok(removed)
    }

    /// Pins or unpins a receipted tool version.
    ///
    /// # Errors
    ///
    /// Returns `NotFound` if no receipt exists.
    pub fn set_pinned(
        &self,
        id: &str,
        version: Option<&str>,
        pinned: bool,
    ) -> Result<(), Diagnostic> {
        let receipts: Vec<ToolReceipt> = self
            .all_receipts()
            .into_iter()
            .filter(|r| r.id == id && version.is_none_or(|v| r.version == v))
            .collect();
        if receipts.is_empty() {
            return Err(Diagnostic::new(
                DiagnosticCategory::NotFound,
                "VH404",
                format!("no installed receipt found for tool {id:?}"),
            ));
        }
        for mut r in receipts {
            r.pinned = pinned;
            self.write_receipt(&r)?;
        }
        Ok(())
    }

    /// Removes unreferenced or incomplete (receiptless) tool directories.
    ///
    /// # Errors
    ///
    /// Returns diagnostics on I/O errors.
    pub fn cleanup(&self, project: &Project) -> Result<usize, Diagnostic> {
        let mut removed = cleanup_versions_under(&self.tools_root(), project, self)?;
        if let Ok(providers) = std::fs::read_dir(self.installs_root()) {
            for p_entry in providers.flatten() {
                if p_entry.path().is_dir() {
                    removed += cleanup_versions_under(&p_entry.path(), project, self)?;
                }
            }
        }
        Ok(removed)
    }

    /// Purges all installed tools and shims from the data home.
    ///
    /// # Errors
    ///
    /// Returns diagnostics on I/O errors.
    pub fn purge(&self) -> Result<usize, Diagnostic> {
        let count = self.all_receipts().len();
        for dir in [
            self.tools_root(),
            self.installs_root(),
            shims::shims_dir(&self.data_home),
        ] {
            if dir.exists() {
                std::fs::remove_dir_all(&dir).map_err(|e| {
                    Diagnostic::new(DiagnosticCategory::Tool, "VH648", e.to_string())
                })?;
            }
        }
        Ok(count)
    }
}

fn cleanup_versions_under(
    base: &Path,
    project: &Project,
    _mgr: &ToolManager,
) -> Result<usize, Diagnostic> {
    let mut removed = 0usize;
    let Ok(ids) = std::fs::read_dir(base) else {
        return Ok(0);
    };
    for id_entry in ids.flatten() {
        let id_path = id_entry.path();
        if !id_path.is_dir() {
            continue;
        }
        let Ok(versions) = std::fs::read_dir(&id_path) else {
            continue;
        };
        for ver_entry in versions.flatten() {
            let ver_path = ver_entry.path();
            if !ver_path.is_dir() {
                continue;
            }
            let receipt_path = ver_path.join("receipt.json");
            let receipt = std::fs::read_to_string(receipt_path)
                .ok()
                .and_then(|raw| serde_json::from_str::<ToolReceipt>(&raw).ok());
            let referenced = receipt.as_ref().is_some_and(|r| {
                r.pinned
                    || r.target != ToolTarget::Project
                    || project.tools.iter().any(|t| {
                        t.id == r.id && t.version.as_deref().is_none_or(|v| v == r.version)
                    })
            });
            if !referenced {
                std::fs::remove_dir_all(&ver_path).map_err(|e| {
                    Diagnostic::new(DiagnosticCategory::Tool, "VH648", e.to_string())
                })?;
                removed += 1;
            }
        }
    }
    Ok(removed)
}

fn collect_receipts_depth_two(base: &Path, out: &mut Vec<ToolReceipt>) {
    let Ok(ids) = std::fs::read_dir(base) else {
        return;
    };
    for id_entry in ids.flatten() {
        if !id_entry.path().is_dir() {
            continue;
        }
        let Ok(versions) = std::fs::read_dir(id_entry.path()) else {
            continue;
        };
        for ver_entry in versions.flatten() {
            let receipt_file = ver_entry.path().join("receipt.json");
            if let Ok(raw) = std::fs::read_to_string(receipt_file)
                && let Ok(receipt) = serde_json::from_str::<ToolReceipt>(&raw)
            {
                out.push(receipt);
            }
        }
    }
}

fn merge_locked_entry(tool: &ToolDeclaration, entry: &LockedToolEntry) -> ToolDeclaration {
    ToolDeclaration {
        id: entry.id.clone(),
        version: Some(entry.version.clone()),
        provider: tool.provider.clone().or_else(|| entry.provider.clone()),
        url: if entry.url.is_empty() {
            tool.url.clone()
        } else {
            Some(entry.url.clone())
        },
        sha256: if entry.sha256.is_empty() {
            tool.sha256.clone()
        } else {
            Some(entry.sha256.clone())
        },
        binaries: if entry.binaries.is_empty() {
            tool.binaries.clone()
        } else {
            entry.binaries.clone()
        },
        ..tool.clone()
    }
}

fn write_lockfile(path: &Path, lockfile: &ToolLockfile) -> Result<(), Diagnostic> {
    let json = serde_json::to_string_pretty(lockfile).map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Internal,
            "VH702",
            format!("failed to serialize lockfile: {e}"),
        )
    })?;
    write_atomic(path, json.as_bytes())
}

fn prepare_clean_bin_dir(ver_dir: &Path) -> Result<PathBuf, Diagnostic> {
    let bin_dir = ver_dir.join("bin");
    if bin_dir.exists() {
        std::fs::remove_dir_all(&bin_dir).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Tool,
                "VH645",
                format!(
                    "failed to clean staging directory {}: {e}",
                    bin_dir.display()
                ),
            )
        })?;
    }
    std::fs::create_dir_all(&bin_dir).map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Tool,
            "VH645",
            format!("failed to create {}: {e}", bin_dir.display()),
        )
    })?;
    Ok(bin_dir)
}

#[allow(clippy::too_many_arguments)]
fn build_receipt(
    tool: &ToolDeclaration,
    provider: Option<&str>,
    version: &str,
    sha256: &str,
    source: &str,
    bin_dir: &Path,
    binaries: Vec<String>,
    target: ToolTarget,
    project_root: &Path,
) -> ToolReceipt {
    let mut projects = BTreeSet::new();
    if target == ToolTarget::Project {
        projects.insert(canonical_project_key(project_root));
    }
    ToolReceipt {
        id: tool.id.clone(),
        version: version.to_owned(),
        provider: provider.map(str::to_owned),
        target_triple: Some(Target::current().target_triple_hint()),
        sha256: sha256.to_owned(),
        source: source.to_owned(),
        bin_dir: bin_dir.to_string_lossy().into_owned(),
        binaries,
        pinned: target != ToolTarget::Project,
        target,
        projects,
    }
}

fn expose_target_binaries(
    bin_dir: &Path,
    binaries: &[String],
    target: ToolTarget,
) -> Result<(), Diagnostic> {
    let dest_root = match target {
        ToolTarget::Project => return Ok(()),
        ToolTarget::User => shims::default_user_bin_dir(),
        ToolTarget::Host => shims::default_host_bin_dir(),
    };
    std::fs::create_dir_all(&dest_root).map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Tool,
            "VH649",
            format!(
                "failed to create target bin dir {}: {e}",
                dest_root.display()
            ),
        )
    })?;
    for bin in binaries {
        let Some(src) = shims::find_bin_in_dir(bin_dir, bin) else {
            continue;
        };
        let dest_name = src.file_name().unwrap_or_else(|| std::ffi::OsStr::new(bin));
        let dest = dest_root.join(dest_name);
        if dest.exists() || dest.symlink_metadata().is_ok() {
            let _ = std::fs::remove_file(&dest);
        }
        #[cfg(unix)]
        {
            if std::os::unix::fs::symlink(&src, &dest).is_err() {
                std::fs::copy(&src, &dest).map_err(|e| {
                    Diagnostic::new(
                        DiagnosticCategory::Tool,
                        "VH649",
                        format!("failed to link binary {}: {e}", dest.display()),
                    )
                })?;
            }
        }
        #[cfg(not(unix))]
        {
            std::fs::copy(&src, &dest).map_err(|e| {
                Diagnostic::new(
                    DiagnosticCategory::Tool,
                    "VH649",
                    format!("failed to copy binary {}: {e}", dest.display()),
                )
            })?;
        }
    }
    Ok(())
}

fn run_status_cmd(cmd: neotales_exec::Command, label: &str) -> Result<(), Diagnostic> {
    let out = cmd.output().map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Tool,
            "VH646",
            format!("{label} failed to launch: {e}"),
        )
    })?;
    if out.is_ok() {
        return Ok(());
    }
    let err = out.error_text();
    let msg = if err.trim().is_empty() {
        out.text()
    } else {
        err
    };
    Err(Diagnostic::new(
        DiagnosticCategory::Tool,
        "VH646",
        format!("{label} exited {}: {}", out.code, msg.trim()),
    ))
}

fn detect_installed_bins(bin_dir: &Path, configured: &[String], fallback_id: &str) -> Vec<String> {
    if !configured.is_empty() {
        return configured.to_vec();
    }
    let mut found = Vec::new();
    if let Ok(entries) = std::fs::read_dir(bin_dir) {
        for entry in entries.flatten() {
            if entry.path().is_file() {
                found.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
    }
    found.sort();
    if found.is_empty() {
        found.push(default_binary_name(fallback_id));
    }
    found
}

fn safe_dir_segment(id: &str) -> String {
    id.trim()
        .replace([':', '/', '\\'], "__")
        .trim_matches('.')
        .to_owned()
}

fn default_binary_name(id_or_repo: &str) -> String {
    let stripped = id_or_repo
        .rsplit_once('/')
        .map_or(id_or_repo, |(_, name)| name);
    stripped
        .split_once(':')
        .map_or(stripped, |(_, name)| name)
        .to_owned()
}

/// Manages native runtime inspection (`vh runtime list|where`).
#[derive(Clone, Debug)]
pub struct RuntimeManager {
    tools: ToolManager,
}

impl RuntimeManager {
    /// Creates a runtime manager backed by `tools`.
    #[must_use]
    pub const fn new(tools: ToolManager) -> Self {
        Self { tools }
    }

    /// Lists all known runtimes and their availability.
    #[must_use]
    pub fn list(&self) -> Vec<RuntimeStatus> {
        let receipts = self.tools.all_receipts();
        KNOWN_RUNTIMES
            .iter()
            .map(|&name| {
                let bin = match name {
                    "rust" => "rustc",
                    "python" => "python3",
                    other => other,
                };
                if let Some(r) = receipts.iter().find(|r| r.id == name) {
                    RuntimeStatus {
                        name: name.to_owned(),
                        available: true,
                        path: Some(r.bin_dir.clone()),
                        managed: true,
                    }
                } else {
                    let found = neotales_exec::which(bin).or_else(|| {
                        (bin == "python3")
                            .then(|| neotales_exec::which("python"))
                            .flatten()
                    });
                    RuntimeStatus {
                        name: name.to_owned(),
                        available: found.is_some(),
                        path: found.map(|p| p.to_string_lossy().into_owned()),
                        managed: false,
                    }
                }
            })
            .collect()
    }

    /// Returns the path for a named runtime if installed.
    #[must_use]
    pub fn where_runtime(&self, name: &str) -> Option<String> {
        self.list()
            .into_iter()
            .find(|r| r.name == name)
            .and_then(|r| r.path)
    }
}

/// `vael:tools` host bridge implementation backed by [`ToolManager`].
pub struct ToolBridgeImpl {
    manager: ToolManager,
    project: Project,
    policy: CapabilityPolicy,
}

impl ToolBridgeImpl {
    /// Creates a new `vael:tools` bridge for the active project and policy.
    #[must_use]
    pub fn new(manager: ToolManager, project: Project, policy: CapabilityPolicy) -> Arc<Self> {
        Arc::new(Self {
            manager,
            project,
            policy,
        })
    }

    fn resolve_request(&self, spec: ToolInstallRequest) -> Result<ToolDeclaration, Diagnostic> {
        let declared = self.project.tools.iter().find(|t| t.id == spec.id);
        let parsed_target = spec.target.as_deref().map(ToolTarget::parse).transpose()?;
        Ok(ToolDeclaration {
            id: spec.id,
            version: spec
                .version
                .or_else(|| declared.and_then(|d| d.version.clone())),
            provider: spec
                .provider
                .or_else(|| declared.and_then(|d| d.provider.clone())),
            target: parsed_target.or_else(|| declared.and_then(|d| d.target)),
            os: if spec.os.is_empty() {
                declared.map_or_default(|d| d.os.clone())
            } else {
                spec.os
            },
            repo: spec.repo.or_else(|| declared.and_then(|d| d.repo.clone())),
            api_base: spec
                .api_base
                .or_else(|| declared.and_then(|d| d.api_base.clone())),
            asset_pattern: spec
                .asset_pattern
                .or_else(|| declared.and_then(|d| d.asset_pattern.clone())),
            target_templates: if spec.target_templates.is_empty() {
                declared.map_or_default(|d| d.target_templates.clone())
            } else {
                spec.target_templates
            },
            os_mapping: if spec.os_mapping.is_empty() {
                declared.map_or_default(|d| d.os_mapping.clone())
            } else {
                spec.os_mapping
            },
            arch_mapping: if spec.arch_mapping.is_empty() {
                declared.map_or_default(|d| d.arch_mapping.clone())
            } else {
                spec.arch_mapping
            },
            include: if spec.include.is_empty() {
                declared.map_or_default(|d| d.include.clone())
            } else {
                spec.include
            },
            exclude: if spec.exclude.is_empty() {
                declared.map_or_default(|d| d.exclude.clone())
            } else {
                spec.exclude
            },
            libc: spec.libc.or_else(|| declared.and_then(|d| d.libc.clone())),
            version_prefix: spec
                .version_prefix
                .or_else(|| declared.and_then(|d| d.version_prefix.clone())),
            prerelease: spec.prerelease || declared.is_some_and(|d| d.prerelease),
            format: spec
                .format
                .or_else(|| declared.and_then(|d| d.format.clone())),
            strip_components: spec
                .strip_components
                .or_else(|| declared.and_then(|d| d.strip_components)),
            bin_path: spec
                .bin_path
                .or_else(|| declared.and_then(|d| d.bin_path.clone())),
            registry_path: spec
                .registry_path
                .or_else(|| declared.and_then(|d| d.registry_path.clone())),
            registry_ref: spec
                .registry_ref
                .or_else(|| declared.and_then(|d| d.registry_ref.clone())),
            url: spec.url.or_else(|| declared.and_then(|d| d.url.clone())),
            sha256: spec
                .sha256
                .or_else(|| declared.and_then(|d| d.sha256.clone())),
            checksum_asset: spec
                .checksum_asset
                .or_else(|| declared.and_then(|d| d.checksum_asset.clone())),
            binaries: if spec.binaries.is_empty() {
                declared.map_or_default(|d| d.binaries.clone())
            } else {
                spec.binaries
            },
            source: declared.map_or_else(SourceSpan::default, |d| d.source.clone()),
        })
    }
}

impl ToolHostBridge for ToolBridgeImpl {
    fn list_tools(&self) -> Result<Vec<ToolStatusInfo>, Diagnostic> {
        let receipts = self.manager.all_receipts();
        let mut out = Vec::new();
        let mut seen = BTreeSet::new();
        for t in &self.project.tools {
            seen.insert(t.id.clone());
            let r = receipts
                .iter()
                .find(|r| r.id == t.id && t.version.as_deref().is_none_or(|v| v == r.version));
            out.push(ToolStatusInfo {
                id: t.id.clone(),
                version: r.map(|r| r.version.clone()).or_else(|| t.version.clone()),
                installed: r.is_some(),
                skipped: false,
                reason: None,
                provider: r
                    .and_then(|r| r.provider.clone())
                    .or_else(|| t.provider.clone()),
                target: Some(
                    r.map_or_else(
                        || t.target.map_or("project", ToolTarget::as_str),
                        |r| r.target.as_str(),
                    )
                    .to_owned(),
                ),
                bin_dir: r.map(|r| r.bin_dir.clone()),
                binaries: r.map_or_else(|| t.binaries.clone(), |r| r.binaries.clone()),
            });
        }
        for r in receipts {
            if seen.insert(r.id.clone()) {
                out.push(ToolStatusInfo {
                    id: r.id,
                    version: Some(r.version),
                    installed: true,
                    skipped: false,
                    reason: None,
                    provider: r.provider,
                    target: Some(r.target.as_str().to_owned()),
                    bin_dir: Some(r.bin_dir),
                    binaries: r.binaries,
                });
            }
        }
        Ok(out)
    }

    fn which_tool(&self, binary: &str) -> Result<Option<String>, Diagnostic> {
        Ok(self
            .manager
            .which(&self.project, binary)
            .map(|p| p.to_string_lossy().into_owned()))
    }

    fn tool_path(&self, id: &str) -> Result<Option<String>, Diagnostic> {
        Ok(self
            .manager
            .where_tool(id)
            .map(|p| p.to_string_lossy().into_owned()))
    }

    fn install_tool(&self, spec: ToolInstallRequest) -> Result<ToolStatusInfo, Diagnostic> {
        let locked = spec.locked;
        let decl = self.resolve_request(spec)?;
        match self.manager.install_one(&decl, locked, &self.policy)? {
            ToolInstallOutcome::Installed(receipt) => Ok(ToolStatusInfo {
                id: receipt.id,
                version: Some(receipt.version),
                installed: true,
                skipped: false,
                reason: None,
                provider: receipt.provider,
                target: Some(receipt.target.as_str().to_owned()),
                bin_dir: Some(receipt.bin_dir),
                binaries: receipt.binaries,
            }),
            ToolInstallOutcome::Skipped {
                id,
                provider,
                reason,
            } => Ok(ToolStatusInfo {
                id,
                version: decl.version,
                installed: false,
                skipped: true,
                reason: Some(reason),
                provider: Some(provider),
                target: decl.target.map(|t| t.as_str().to_owned()),
                bin_dir: None,
                binaries: decl.binaries,
            }),
        }
    }

    fn ensure_tool(&self, spec: ToolInstallRequest) -> Result<ToolStatusInfo, Diagnostic> {
        self.install_tool(spec)
    }
}

fn canonical_project_key(root: &Path) -> String {
    std::fs::canonicalize(root)
        .unwrap_or_else(|_| root.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

pub(crate) fn infer_archive_format(
    source: &str,
) -> Result<neotales_ospm_archives::archive::Format, Diagnostic> {
    let lower = source.to_ascii_lowercase();
    let ext_is = |ext: &str| {
        Path::new(&lower)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case(ext))
    };
    if lower.ends_with(".tar.gz") || ext_is("tgz") {
        Ok(neotales_ospm_archives::archive::Format::TarGz)
    } else if ext_is("zip") {
        Ok(neotales_ospm_archives::archive::Format::Zip)
    } else if lower.ends_with(".tar.xz") || ext_is("txz") {
        Ok(neotales_ospm_archives::archive::Format::TarXz)
    } else if lower.ends_with(".tar.bz2") || ext_is("tbz2") {
        Ok(neotales_ospm_archives::archive::Format::TarBz2)
    } else if ext_is("tar") {
        Ok(neotales_ospm_archives::archive::Format::Tar)
    } else {
        Err(Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH342",
            format!("cannot infer archive format from {source:?}"),
        ))
    }
}

fn fetch_provider_release(
    tool: &ToolDeclaration,
    resolved: &ResolvedProvider,
) -> Result<github::GithubRelease, Diagnostic> {
    if resolved.provider == ToolProvider::Gitlab {
        let project = tool.repo.as_deref().unwrap_or(&resolved.effective_id);
        return github::fetch_gitlab_release(
            project,
            tool.version.as_deref(),
            tool.version_prefix.as_deref(),
            tool.api_base.as_deref(),
        );
    }
    let (owner, repo) = resolved.repo.as_ref().ok_or_else(|| {
        Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH342",
            format!("github tool {:?} requires `owner/repo`", tool.id),
        )
    })?;
    github::fetch_release(
        owner,
        repo,
        tool.version.as_deref(),
        tool.version_prefix.as_deref(),
        tool.api_base.as_deref(),
        tool.prerelease,
    )
}

pub(crate) fn normalize_sha256(raw: &str) -> Result<String, Diagnostic> {
    let hex_str = raw.strip_prefix("sha256:").unwrap_or(raw).trim();
    if hex_str.len() != 64 || !hex_str.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH343",
            "sha256 must be 64 hexadecimal characters",
        ));
    }
    Ok(hex_str.to_ascii_lowercase())
}

pub(crate) fn write_atomic(dest: &Path, bytes: &[u8]) -> Result<(), Diagnostic> {
    let parent = dest.parent().ok_or_else(|| {
        Diagnostic::new(
            DiagnosticCategory::Internal,
            "VH703",
            "destination has no parent",
        )
    })?;
    std::fs::create_dir_all(parent).map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Tool,
            "VH649",
            format!("failed to create {}: {e}", parent.display()),
        )
    })?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent).map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Tool,
            "VH649",
            format!("failed to create temp file: {e}"),
        )
    })?;
    std::io::Write::write_all(&mut tmp, bytes).map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Tool,
            "VH649",
            format!("failed to write temp file: {e}"),
        )
    })?;
    tmp.persist(dest).map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Tool,
            "VH649",
            format!("failed to persist {}: {}", dest.display(), e.error),
        )
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;

    fn make_tar_gz(dir: &Path, bin_name: &str, script: &str) -> (PathBuf, String) {
        let archive_path = dir.join(format!("{bin_name}.tar.gz"));
        let file = File::create(&archive_path).unwrap();
        let gz = GzEncoder::new(file, Compression::default());
        let mut tar = tar::Builder::new(gz);
        let mut header = tar::Header::new_gnu();
        let bytes = script.as_bytes();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o755);
        header.set_cksum();
        tar.append_data(&mut header, format!("bin/{bin_name}"), bytes)
            .unwrap();
        tar.into_inner().unwrap().finish().unwrap();

        let digest = hex::encode(Sha256::digest(std::fs::read(&archive_path).unwrap()));
        (archive_path, digest)
    }

    #[test]
    fn lock_install_verify_and_receipt_isolation() {
        let dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let (archive, sha) = make_tar_gz(dir.path(), "mytool", "#!/bin/sh\necho mytool-ok\n");

        let mut project = Project {
            format_version: 1,
            ..Project::default()
        };
        project.tools.push(ToolDeclaration {
            id: "mytool".into(),
            version: Some("1.0.0".into()),
            url: Some(archive.to_string_lossy().into_owned()),
            sha256: Some(sha),
            binaries: vec!["mytool".into()],
            ..ToolDeclaration::default()
        });

        let mgr = ToolManager::new(dir.path(), Some(data.path().to_path_buf()));
        assert_eq!(mgr.list(), [] as [ToolListEntry; 0]);

        let lock = mgr.lock(&project).unwrap();
        assert_eq!(lock.tools.len(), 1);

        let outcomes = mgr
            .install(&project, true, &CapabilityPolicy::AllowAll)
            .unwrap();
        assert_eq!(outcomes.len(), 1);
        assert_eq!(mgr.list().len(), 1);

        let verify = mgr.verify(&project).unwrap();
        assert!(verify[0].ok);
        assert!(mgr.which(&project, "mytool").is_some());

        let mut bad = project.tools[0].clone();
        bad.version = Some("1.0.1".into());
        bad.sha256 = Some("0".repeat(64));
        let err = mgr
            .install_one(&bad, true, &CapabilityPolicy::AllowAll)
            .unwrap_err();
        assert_eq!(err.code, "VH646");
        assert!(mgr.read_receipt("mytool", "1.0.1").is_none());
    }

    #[test]
    fn canonicalize_existing_prefix_handles_existing_and_missing() {
        let dir = tempfile::tempdir().unwrap();
        // `std::fs::canonicalize` returns a verbatim `\\?\C:\...` path on
        // Windows; `canonicalize_existing_prefix` strips that prefix, so the
        // expected value must be stripped the same way (identity on Unix).
        let expected = strip_verbatim_drive_prefix(std::fs::canonicalize(dir.path()).unwrap());
        assert_eq!(canonicalize_existing_prefix(dir.path()), expected);
        let nested = dir.path().join("missing").join("child");
        assert_eq!(
            canonicalize_existing_prefix(&nested),
            expected.join("missing").join("child")
        );
        #[cfg(windows)]
        {
            assert_eq!(
                strip_verbatim_drive_prefix(PathBuf::from(r"\\?\C:\Temp\x")),
                PathBuf::from(r"C:\Temp\x")
            );
            assert_eq!(
                strip_verbatim_drive_prefix(PathBuf::from(r"\\?\UNC\server\share\x")),
                PathBuf::from(r"\\?\UNC\server\share\x")
            );
            assert!(
                !canonicalize_existing_prefix(dir.path())
                    .to_string_lossy()
                    .starts_with(r"\\?\")
            );
        }
    }
}
