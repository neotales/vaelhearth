//! Machine-owned trust store (`trust.toml`) with per-project capability and SSH host grants.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use vaelhearth_core::{Diagnostic, DiagnosticCategory};

use crate::capability::{Capability, CapabilityPolicy};

/// Default state directory housing `trust.toml`.
#[must_use]
pub fn default_state_home() -> PathBuf {
    std::env::var_os("VAELHEARTH_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_STATE_HOME").map(|p| PathBuf::from(p).join("vaelhearth")))
        .or_else(|| {
            std::env::var_os("HOME").map(|p| {
                PathBuf::from(p)
                    .join(".local")
                    .join("state")
                    .join("vaelhearth")
            })
        })
        .unwrap_or_else(|| std::env::temp_dir().join("vaelhearth-state"))
}

/// Persisted trust grants for one canonical project directory.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ProjectTrust {
    #[serde(default)]
    pub trusted: bool,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub capabilities: BTreeSet<Capability>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub ssh_hosts: BTreeSet<String>,
}

/// Trust status report matching `docs/schemas/trust-status-v1.schema.json`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct TrustStatusReport {
    pub schema_version: u32,
    pub store_path: String,
    pub project_root: String,
    pub strict_mode: bool,
    pub trusted: bool,
    pub capabilities: Vec<Capability>,
    pub ssh_hosts: Vec<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
struct TrustDocument {
    #[serde(default)]
    projects: BTreeMap<String, ProjectTrust>,
}

/// Machine-owned trust store backed by `<state_home>/trust.toml`.
#[derive(Clone, Debug)]
pub struct TrustStore {
    path: PathBuf,
}

impl TrustStore {
    /// Opens a trust store backed by `state_home` (or [`default_state_home`] when `None`).
    #[must_use]
    pub fn new(state_home: Option<PathBuf>) -> Self {
        let base = state_home.unwrap_or_else(default_state_home);
        Self {
            path: base.join("trust.toml"),
        }
    }

    /// Returns the filesystem path to `trust.toml`.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Loads `trust.toml` from disk, returning empty trust if absent.
    fn load_doc(&self) -> Result<TrustDocument, Diagnostic> {
        if !self.path.is_file() {
            return Ok(TrustDocument::default());
        }
        let raw = std::fs::read_to_string(&self.path).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Trust,
                "VH510",
                format!("failed to read trust store {}: {e}", self.path.display()),
            )
        })?;
        if raw.trim().is_empty() {
            return Ok(TrustDocument::default());
        }
        toml::from_str(&raw).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Trust,
                "VH511",
                format!("malformed trust store {}: {e}", self.path.display()),
            )
        })
    }

    fn save_doc(&self, doc: &TrustDocument) -> Result<(), Diagnostic> {
        if let Some(parent) = self.path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| {
                Diagnostic::new(
                    DiagnosticCategory::Trust,
                    "VH512",
                    format!(
                        "failed to create trust store directory {}: {e}",
                        parent.display()
                    ),
                )
            })?;
        }
        let rendered = toml::to_string_pretty(doc).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Internal,
                "VH702",
                format!("failed to serialize trust store: {e}"),
            )
        })?;
        let parent = self.path.parent().unwrap_or_else(|| Path::new("."));
        let tmp = parent.join(format!(".trust.toml.tmp-{}", std::process::id()));
        std::fs::write(&tmp, rendered.as_bytes()).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Trust,
                "VH512",
                format!("failed to write temp trust store {}: {e}", tmp.display()),
            )
        })?;
        std::fs::rename(&tmp, &self.path).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            Diagnostic::new(
                DiagnosticCategory::Trust,
                "VH512",
                format!("failed to commit trust store {}: {e}", self.path.display()),
            )
        })
    }

    /// Queries trust status for `project_root`.
    ///
    /// # Errors
    ///
    /// Returns diagnostics if the trust file exists and is malformed.
    pub fn status(
        &self,
        project_root: &Path,
        strict: bool,
    ) -> Result<TrustStatusReport, Diagnostic> {
        let doc = self.load_doc()?;
        let key = canonical_key(project_root);
        let entry = doc.projects.get(&key).cloned().unwrap_or_default();
        Ok(TrustStatusReport {
            schema_version: 1,
            store_path: self.path.to_string_lossy().into_owned(),
            project_root: key,
            strict_mode: strict,
            trusted: entry.trusted,
            capabilities: entry.capabilities.into_iter().collect(),
            ssh_hosts: entry.ssh_hosts.into_iter().collect(),
        })
    }

    /// Grants full project trust, individual capabilities, and/or SSH host grants for `project_root`.
    ///
    /// # Errors
    ///
    /// Returns diagnostics if saving fails.
    pub fn grant(
        &self,
        project_root: &Path,
        full_trust: bool,
        caps: &[Capability],
        ssh_hosts: &[String],
    ) -> Result<ProjectTrust, Diagnostic> {
        let mut doc = self.load_doc()?;
        let key = canonical_key(project_root);
        let entry = doc.projects.entry(key).or_default();
        if full_trust {
            entry.trusted = true;
        }
        for &cap in caps {
            entry.capabilities.insert(cap);
        }
        for host in ssh_hosts {
            entry.ssh_hosts.insert(host.clone());
            // Granting an SSH host implicitly authorizes SshConnect and RemoteExec in strict mode.
            entry.capabilities.insert(Capability::SshConnect);
            entry.capabilities.insert(Capability::RemoteExec);
        }
        let updated = entry.clone();
        self.save_doc(&doc)?;
        Ok(updated)
    }

    /// Revokes trust, capabilities, or SSH host grants for `project_root`.
    ///
    /// # Errors
    ///
    /// Returns diagnostics if reading or saving fails.
    pub fn revoke(
        &self,
        project_root: &Path,
        revoke_all: bool,
        caps: &[Capability],
        ssh_hosts: &[String],
    ) -> Result<(), Diagnostic> {
        let mut doc = self.load_doc()?;
        let key = canonical_key(project_root);
        if revoke_all {
            doc.projects.remove(&key);
        } else if let Some(entry) = doc.projects.get_mut(&key) {
            if caps.is_empty() && ssh_hosts.is_empty() {
                entry.trusted = false;
            }
            for &cap in caps {
                entry.capabilities.remove(&cap);
            }
            for host in ssh_hosts {
                entry.ssh_hosts.remove(host);
            }
            if !entry.trusted && entry.capabilities.is_empty() && entry.ssh_hosts.is_empty() {
                doc.projects.remove(&key);
            }
        }
        self.save_doc(&doc)
    }

    /// Computes effective [`CapabilityPolicy`] for `project_root`.
    ///
    /// # Errors
    ///
    /// Returns diagnostics if the trust store cannot be read.
    pub fn policy_for(
        &self,
        project_root: &Path,
        strict: bool,
    ) -> Result<CapabilityPolicy, Diagnostic> {
        if !strict {
            return Ok(CapabilityPolicy::AllowAll);
        }
        let doc = self.load_doc()?;
        let key = canonical_key(project_root);
        let Some(entry) = doc.projects.get(&key) else {
            return Ok(CapabilityPolicy::Enforce(BTreeSet::new()));
        };
        if entry.trusted {
            Ok(CapabilityPolicy::AllowAll)
        } else {
            Ok(CapabilityPolicy::Enforce(entry.capabilities.clone()))
        }
    }

    /// Validates per-host SSH authorization, distinguishing completely ungranted inventory
    /// (`VH502`) from newly added or ungranted individual hosts (`VH503`).
    ///
    /// # Errors
    ///
    /// Returns `VH502` or `VH503` when denied under strict trust mode.
    pub fn check_ssh_host(
        &self,
        project_root: &Path,
        host_name: &str,
        strict: bool,
    ) -> Result<(), Diagnostic> {
        if !strict {
            return Ok(());
        }
        let doc = self.load_doc()?;
        let key = canonical_key(project_root);
        let entry = doc.projects.get(&key);
        match entry {
            Some(e) if e.trusted || e.ssh_hosts.contains(host_name) => Ok(()),
            Some(e) if !e.ssh_hosts.is_empty() => Err(Diagnostic::new(
                DiagnosticCategory::Trust,
                "VH503",
                format!(
                    "SSH connection to newly added or ungranted host {host_name:?} denied (run `vh trust add --host {host_name}`)"
                ),
            )),
            _ => Err(Diagnostic::new(
                DiagnosticCategory::Trust,
                "VH502",
                format!(
                    "SSH connection to {host_name:?} denied: project {key} has no granted inventory hosts (run `vh trust add --host {host_name}`)"
                ),
            )),
        }
    }
}

fn canonical_key(project_root: &Path) -> String {
    std::fs::canonicalize(project_root)
        .unwrap_or_else(|_| project_root.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_ungranted_inventory_from_newly_added_ungranted_host() {
        let state = tempfile::tempdir().unwrap();
        let proj = tempfile::tempdir().unwrap();
        let store = TrustStore::new(Some(state.path().to_path_buf()));

        // Strict mode before any grant -> VH502
        let err1 = store
            .check_ssh_host(proj.path(), "alpha", true)
            .unwrap_err();
        assert_eq!(err1.code, "VH502");
        assert_eq!(
            store.policy_for(proj.path(), true).unwrap(),
            CapabilityPolicy::Enforce(BTreeSet::new())
        );

        // Non-strict permits by default
        store.check_ssh_host(proj.path(), "alpha", false).unwrap();

        // Grant host alpha -> alpha passes, newly added host beta -> VH503
        store
            .grant(proj.path(), false, &[], &["alpha".to_owned()])
            .unwrap();
        store.check_ssh_host(proj.path(), "alpha", true).unwrap();
        let err2 = store.check_ssh_host(proj.path(), "beta", true).unwrap_err();
        assert_eq!(err2.code, "VH503");

        // Revoke alpha -> returns to VH502
        store
            .revoke(proj.path(), false, &[], &["alpha".to_owned()])
            .unwrap();
        let err3 = store
            .check_ssh_host(proj.path(), "alpha", true)
            .unwrap_err();
        assert_eq!(err3.code, "VH502");
    }
}
