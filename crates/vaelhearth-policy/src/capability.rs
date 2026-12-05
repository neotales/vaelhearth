//! Capability model and authorization policy for tasks, tools, and vaults.

use std::collections::BTreeSet;
use std::fmt;

use serde::{Deserialize, Serialize};
use vaelhearth_core::{Diagnostic, DiagnosticCategory};

/// Capabilities an action or script can request.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Capability {
    Network,
    FsWrite,
    ToolInstall,
    VaultRead,
    VaultWrite,
    SshConnect,
    RemoteExec,
}

impl Capability {
    /// Parses a capability identifier from configuration.
    ///
    /// # Errors
    ///
    /// Returns a validation diagnostic if the capability name is unknown.
    pub fn parse(raw: &str) -> Result<Self, Diagnostic> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "network" => Ok(Self::Network),
            "fs-write" | "fs_write" => Ok(Self::FsWrite),
            "tool-install" | "tool_install" => Ok(Self::ToolInstall),
            "vault-read" | "vault_read" => Ok(Self::VaultRead),
            "vault-write" | "vault_write" => Ok(Self::VaultWrite),
            "ssh-connect" | "ssh_connect" => Ok(Self::SshConnect),
            "remote-exec" | "remote_exec" => Ok(Self::RemoteExec),
            other => Err(Diagnostic::new(
                DiagnosticCategory::Validation,
                "VH330",
                format!("unknown capability {other:?}"),
            )),
        }
    }
}

impl fmt::Display for Capability {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Network => f.write_str("network"),
            Self::FsWrite => f.write_str("fs-write"),
            Self::ToolInstall => f.write_str("tool-install"),
            Self::VaultRead => f.write_str("vault-read"),
            Self::VaultWrite => f.write_str("vault-write"),
            Self::SshConnect => f.write_str("ssh-connect"),
            Self::RemoteExec => f.write_str("remote-exec"),
        }
    }
}

/// Enforcement policy for capability checks.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum CapabilityPolicy {
    /// Local trusted mode: all declared capabilities are permitted.
    #[default]
    AllowAll,
    /// Restricted mode: only explicitly granted capabilities are allowed.
    Enforce(BTreeSet<Capability>),
}

impl CapabilityPolicy {
    /// Checks whether `capability` is granted for `subject`.
    ///
    /// # Errors
    ///
    /// Returns a trust diagnostic (`VH501`) if denied.
    pub fn require(&self, capability: Capability, subject: &str) -> Result<(), Diagnostic> {
        match self {
            Self::AllowAll => Ok(()),
            Self::Enforce(granted) if granted.contains(&capability) => Ok(()),
            Self::Enforce(_) => Err(Diagnostic::new(
                DiagnosticCategory::Trust,
                "VH501",
                format!("capability {capability} denied for {subject}"),
            )),
        }
    }
}
