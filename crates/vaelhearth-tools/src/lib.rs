//! Tool and runtime lifecycle management over `submodules/rs-ospm`,
//! including lockfiles (`vaelenv.lock`), receipt-gated installs, and `vael:tools`.

#![forbid(unsafe_code)]

use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use neotales_ospm_archive::{Format, InstallOptions, Selector, install_https, install_reader};
use neotales_ospm_release::Target;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use vaelhearth_core::{Diagnostic, DiagnosticCategory, Project, ToolDeclaration, ToolScope};
use vaelhearth_js::{ToolHostBridge, ToolInstallRequest, ToolStatusInfo};
use vaelhearth_policy::{Capability, CapabilityPolicy};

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

/// Persisted lockfile (`vaelenv.lock`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ToolLockfile {
    pub schema_version: u32,
    pub tools: Vec<LockedToolEntry>,
}

/// One locked tool entry recording exact version, target triple, URL, SHA-256, and binaries.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct LockedToolEntry {
    pub id: String,
    pub version: String,
    pub target: String,
    pub url: String,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub binaries: Vec<String>,
}

/// Receipt written atomically only after a tool's archive checksum & binary install succeed.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ToolReceipt {
    pub id: String,
    pub version: String,
    pub target: String,
    pub sha256: String,
    pub source: String,
    pub bin_dir: String,
    pub binaries: Vec<String>,
    pub pinned: bool,
    pub scope: ToolScope,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub projects: BTreeSet<String>,
}

/// Tool installation plan entry.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct PlannedTool {
    pub id: String,
    pub version: String,
    pub source: Option<String>,
    pub sha256: Option<String>,
    pub installed: bool,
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
    pub bin_dir: String,
    pub binaries: Vec<String>,
    pub pinned: bool,
    pub scope: ToolScope,
}

/// Status of a native runtime (`vh runtime list`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct RuntimeStatus {
    pub name: String,
    pub available: bool,
    pub path: Option<String>,
    pub managed: bool,
}

/// Manages declared and imperative tools with `rs-ospm` verification and receipts.
#[derive(Clone, Debug)]
pub struct ToolManager {
    project_root: PathBuf,
    data_home: PathBuf,
}

impl ToolManager {
    /// Creates a manager rooted at `project_root` using `data_home` (or [`default_data_home`]).
    #[must_use]
    pub fn new(project_root: impl Into<PathBuf>, data_home: Option<PathBuf>) -> Self {
        Self {
            project_root: project_root.into(),
            data_home: data_home.unwrap_or_else(default_data_home),
        }
    }

    fn tools_root(&self) -> PathBuf {
        self.data_home.join("tools")
    }

    fn tool_version_dir(&self, id: &str, version: &str) -> PathBuf {
        self.tools_root().join(id).join(version)
    }

    fn receipt_path(&self, id: &str, version: &str) -> PathBuf {
        self.tool_version_dir(id, version).join("receipt.json")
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

    /// Reads a tool's receipt if present and valid.
    #[must_use]
    pub fn read_receipt(&self, id: &str, version: &str) -> Option<ToolReceipt> {
        let path = self.receipt_path(id, version);
        let raw = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(&raw).ok()
    }

    /// Lists all receipted installed tool versions across the data home.
    #[must_use]
    pub fn all_receipts(&self) -> Vec<ToolReceipt> {
        let mut out = Vec::new();
        let root = self.tools_root();
        let Ok(ids) = std::fs::read_dir(&root) else {
            return out;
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
        out.sort_by(|a, b| a.id.cmp(&b.id).then(a.version.cmp(&b.version)));
        out
    }

    /// Plans tool installations for `project`.
    #[must_use]
    pub fn plan(&self, project: &Project) -> Vec<PlannedTool> {
        let target = Target::current().target_triple_hint();
        project
            .tools
            .iter()
            .map(|t| {
                let version = t.version.clone().unwrap_or_else(|| "latest".to_owned());
                let installed = self.read_receipt(&t.id, &version).is_some();
                PlannedTool {
                    id: t.id.clone(),
                    version,
                    source: t.url.clone(),
                    sha256: t.sha256.clone(),
                    installed,
                    target: target.clone(),
                }
            })
            .collect()
    }

    /// Resolves and writes `vaelenv.lock` for declared tools.
    ///
    /// # Errors
    ///
    /// Returns diagnostics if a tool has no version/source or digest cannot be computed.
    pub fn lock(&self, project: &Project) -> Result<ToolLockfile, Diagnostic> {
        let target = Target::current().target_triple_hint();
        let mut entries = Vec::with_capacity(project.tools.len());
        for tool in &project.tools {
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
            } else {
                self.hash_local_source(&url)?
            };
            let binaries = if tool.binaries.is_empty() {
                vec![tool.id.clone()]
            } else {
                tool.binaries.clone()
            };
            entries.push(LockedToolEntry {
                id: tool.id.clone(),
                version,
                target: target.clone(),
                url,
                sha256,
                binaries,
            });
        }
        let lockfile = ToolLockfile {
            schema_version: 1,
            tools: entries,
        };
        let json = serde_json::to_string_pretty(&lockfile).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Internal,
                "VH702",
                format!("failed to serialize lockfile: {e}"),
            )
        })?;
        write_atomic(&self.lockfile_path(), json.as_bytes())?;
        Ok(lockfile)
    }

    /// Installs all tools declared in `project`.
    ///
    /// # Errors
    ///
    /// Returns diagnostics on policy refusal, missing lock entries, checksum mismatch, or extraction failure.
    pub fn install(
        &self,
        project: &Project,
        locked: bool,
        policy: &CapabilityPolicy,
    ) -> Result<Vec<ToolReceipt>, Diagnostic> {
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
            None
        };

        let mut installed = Vec::new();
        for tool in &project.tools {
            let effective = if let Some(lf) = &lockfile {
                let entry = lf.tools.iter().find(|e| e.id == tool.id).ok_or_else(|| {
                    Diagnostic::new(
                        DiagnosticCategory::Tool,
                        "VH643",
                        format!("tool {:?} missing from {LOCKFILE_NAME}", tool.id),
                    )
                })?;
                ToolDeclaration {
                    id: entry.id.clone(),
                    version: Some(entry.version.clone()),
                    provider: tool.provider.clone(),
                    url: Some(entry.url.clone()),
                    sha256: Some(entry.sha256.clone()),
                    binaries: entry.binaries.clone(),
                    scope: tool.scope,
                    source: tool.source.clone(),
                }
            } else {
                tool.clone()
            };
            installed.push(self.install_one(&effective, locked, policy)?);
        }
        Ok(installed)
    }

    /// Installs a single tool declaration with mandatory SHA-256 verification and receipt write.
    ///
    /// # Errors
    ///
    /// Returns diagnostics on policy denial, checksum mismatch, or archive errors.
    pub fn install_one(
        &self,
        tool: &ToolDeclaration,
        locked: bool,
        policy: &CapabilityPolicy,
    ) -> Result<ToolReceipt, Diagnostic> {
        policy.require(Capability::ToolInstall, &tool.id)?;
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
        let sha256 = match &tool.sha256 {
            Some(s) => normalize_sha256(s)?,
            None if !locked => self.hash_local_source(&url)?,
            None => {
                return Err(Diagnostic::new(
                    DiagnosticCategory::Tool,
                    "VH644",
                    format!("locked install of {:?} requires explicit sha256", tool.id),
                ));
            }
        };

        let project_key = canonical_project_key(&self.project_root);
        if let Some(mut existing) = self.read_receipt(&tool.id, &version)
            && existing.sha256 == sha256
            && Path::new(&existing.bin_dir).is_dir()
        {
            let mut changed = false;
            if tool.scope == ToolScope::Project && existing.projects.insert(project_key) {
                changed = true;
            }
            if tool.scope == ToolScope::Global && !existing.pinned {
                existing.pinned = true;
                changed = true;
            }
            if changed {
                self.write_receipt(&existing)?;
            }
            return Ok(existing);
        }

        let target = Target::current().target_triple_hint();
        let ver_dir = self.tool_version_dir(&tool.id, &version);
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

        let binaries = if tool.binaries.is_empty() {
            vec![tool.id.clone()]
        } else {
            tool.binaries.clone()
        };

        let format = infer_archive_format(&url)?;
        for bin_name in &binaries {
            let pattern = format!("**/{bin_name}*");
            let mut opts = InstallOptions::new(format, Selector::Glob(pattern), &bin_dir, &sha256);
            opts.rename = Some(bin_name.clone());
            self.install_binary_from_source(&url, &opts)?;
        }

        let mut projects = BTreeSet::new();
        if tool.scope == ToolScope::Project {
            projects.insert(project_key);
        }
        let receipt = ToolReceipt {
            id: tool.id.clone(),
            version: version.clone(),
            target,
            sha256,
            source: url,
            bin_dir: bin_dir.to_string_lossy().into_owned(),
            binaries,
            pinned: tool.scope == ToolScope::Global,
            scope: tool.scope,
            projects,
        };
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
        write_atomic(
            &self.receipt_path(&receipt.id, &receipt.version),
            receipt_json.as_bytes(),
        )
    }

    fn install_binary_from_source(
        &self,
        source: &str,
        opts: &InstallOptions,
    ) -> Result<PathBuf, Diagnostic> {
        if source.starts_with("https://") {
            return install_https(source, opts).map_err(|e| {
                Diagnostic::new(
                    DiagnosticCategory::Tool,
                    "VH646",
                    format!("failed to install archive from {source}: {e}"),
                )
            });
        }
        let path = self.resolve_local_source(source)?;
        let file = File::open(&path).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Tool,
                "VH647",
                format!("failed to open archive {}: {e}", path.display()),
            )
        })?;
        install_reader(file, opts).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Tool,
                "VH646",
                format!("failed to install from {}: {e}", path.display()),
            )
        })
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
        for tool in &project.tools {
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
            if let Some(bin) = missing_bin {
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

    /// Lists receipted tools (project-matched or all installed).
    #[must_use]
    pub fn list(&self) -> Vec<ToolListEntry> {
        self.all_receipts()
            .into_iter()
            .map(|r| ToolListEntry {
                id: r.id,
                version: r.version,
                bin_dir: r.bin_dir,
                binaries: r.binaries,
                pinned: r.pinned,
                scope: r.scope,
            })
            .collect()
    }

    /// Resolves `binary` from receipted tools first, then host `PATH`.
    #[must_use]
    pub fn which(&self, project: &Project, binary: &str) -> Option<PathBuf> {
        for dir in self.activated_bin_dirs(project) {
            let candidate = Path::new(&dir).join(binary);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        neotales_exec::which(binary)
    }

    /// Returns the installation root directory for `id` if any receipted version exists.
    #[must_use]
    pub fn where_tool(&self, id: &str) -> Option<PathBuf> {
        let receipt = self.all_receipts().into_iter().find(|r| r.id == id)?;
        Some(self.tool_version_dir(&receipt.id, &receipt.version))
    }

    /// Returns bin directories of receipted tools active for `project` (plus pinned globals).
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
            if (r.pinned || r.projects.contains(&project_key)) && seen.insert(r.bin_dir.clone()) {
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
        if let Some(ver) = version {
            let dir = self.tool_version_dir(id, ver);
            if dir.exists() {
                std::fs::remove_dir_all(&dir).map_err(|e| {
                    Diagnostic::new(DiagnosticCategory::Tool, "VH648", e.to_string())
                })?;
                removed = 1;
            }
        } else {
            let dir = self.tools_root().join(id);
            if dir.exists() {
                std::fs::remove_dir_all(&dir).map_err(|e| {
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
            let json = serde_json::to_string_pretty(&r).map_err(|e| {
                Diagnostic::new(DiagnosticCategory::Internal, "VH702", e.to_string())
            })?;
            write_atomic(&self.receipt_path(&r.id, &r.version), json.as_bytes())?;
        }
        Ok(())
    }

    /// Removes unreferenced or incomplete (receiptless) tool directories.
    ///
    /// # Errors
    ///
    /// Returns diagnostics on I/O errors.
    pub fn cleanup(&self, project: &Project) -> Result<usize, Diagnostic> {
        let mut removed = 0usize;
        let root = self.tools_root();
        let Ok(ids) = std::fs::read_dir(&root) else {
            return Ok(0);
        };
        for id_entry in ids.flatten() {
            let id_path = id_entry.path();
            if !id_path.is_dir() {
                continue;
            }
            let id_name = id_entry.file_name().to_string_lossy().into_owned();
            let Ok(versions) = std::fs::read_dir(&id_path) else {
                continue;
            };
            for ver_entry in versions.flatten() {
                let ver_path = ver_entry.path();
                if !ver_path.is_dir() {
                    continue;
                }
                let ver_name = ver_entry.file_name().to_string_lossy().into_owned();
                let receipt = self.read_receipt(&id_name, &ver_name);
                let referenced = receipt.as_ref().is_some_and(|r| {
                    r.pinned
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

    /// Purges all installed tools from the data home.
    ///
    /// # Errors
    ///
    /// Returns diagnostics on I/O errors.
    pub fn purge(&self) -> Result<usize, Diagnostic> {
        let root = self.tools_root();
        if !root.exists() {
            return Ok(0);
        }
        let count = self.all_receipts().len();
        std::fs::remove_dir_all(&root)
            .map_err(|e| Diagnostic::new(DiagnosticCategory::Tool, "VH648", e.to_string()))?;
        Ok(count)
    }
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

    fn resolve_request(&self, spec: ToolInstallRequest) -> ToolDeclaration {
        let declared = self.project.tools.iter().find(|t| t.id == spec.id);
        ToolDeclaration {
            id: spec.id,
            version: spec
                .version
                .or_else(|| declared.and_then(|d| d.version.clone())),
            provider: spec
                .provider
                .or_else(|| declared.and_then(|d| d.provider.clone())),
            url: spec.url.or_else(|| declared.and_then(|d| d.url.clone())),
            sha256: spec
                .sha256
                .or_else(|| declared.and_then(|d| d.sha256.clone())),
            binaries: if spec.binaries.is_empty() {
                declared.map_or_default(|d| d.binaries.clone())
            } else {
                spec.binaries
            },
            scope: declared.map_or(ToolScope::Project, |d| d.scope),
            source: declared.map_or_else(Default::default, |d| d.source.clone()),
        }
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
        let decl = self.resolve_request(spec);
        let receipt = self.manager.install_one(&decl, locked, &self.policy)?;
        Ok(ToolStatusInfo {
            id: receipt.id,
            version: Some(receipt.version),
            installed: true,
            bin_dir: Some(receipt.bin_dir),
            binaries: receipt.binaries,
        })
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

fn infer_archive_format(source: &str) -> Result<Format, Diagnostic> {
    let lower = source.to_ascii_lowercase();
    let ext_is = |ext: &str| {
        Path::new(&lower)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case(ext))
    };
    if lower.ends_with(".tar.gz") || ext_is("tgz") {
        Ok(Format::TarGz)
    } else if ext_is("zip") {
        Ok(Format::Zip)
    } else if lower.ends_with(".tar.xz") || ext_is("txz") {
        Ok(Format::TarXz)
    } else if lower.ends_with(".tar.bz2") || ext_is("tbz2") {
        Ok(Format::TarBz2)
    } else if ext_is("tar") {
        Ok(Format::Tar)
    } else {
        Err(Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH342",
            format!("cannot infer archive format from {source:?}"),
        ))
    }
}

fn normalize_sha256(raw: &str) -> Result<String, Diagnostic> {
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

fn write_atomic(dest: &Path, bytes: &[u8]) -> Result<(), Diagnostic> {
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
        // Before install, no receipt -> not visible
        assert_eq!(mgr.list(), [] as [ToolListEntry; 0]);

        let lock = mgr.lock(&project).unwrap();
        assert_eq!(lock.tools.len(), 1);

        let receipts = mgr
            .install(&project, true, &CapabilityPolicy::AllowAll)
            .unwrap();
        assert_eq!(receipts.len(), 1);
        assert_eq!(mgr.list().len(), 1);

        let verify = mgr.verify(&project).unwrap();
        assert!(verify[0].ok);
        assert!(mgr.which(&project, "mytool").is_some());

        // Checksum mismatch fails closed
        let mut bad = project.tools[0].clone();
        bad.version = Some("1.0.1".into());
        bad.sha256 = Some("0".repeat(64));
        let err = mgr
            .install_one(&bad, true, &CapabilityPolicy::AllowAll)
            .unwrap_err();
        assert_eq!(err.code, "VH646");
        // Failed install leaves no receipt
        assert!(mgr.read_receipt("mytool", "1.0.1").is_none());
    }
}
