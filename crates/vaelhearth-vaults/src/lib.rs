//! Encrypted secret vault management over `submodules/rs-vaults`,
//! `nv://` reference resolution with automatic secret redaction,
//! and the `vael:vaults` host bridge.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use neotales_age::AgeIdentity;
use neotales_vaults::{Registry, Resource};
use neotales_vaults_age_json::{AgeJsonDriver, Config as AgeJsonConfig};
use neotales_vaults_age_sqlite::{AgeSqliteDriver, Config as AgeSqliteConfig};
use neotales_vaults_core::{Error as VaultError, ErrorKind, RemoveOptions, SecretValue, VaultUri};
use serde::Serialize;
use vael_mod_vaults::VaultHostBridge;
use vaelhearth_core::{Diagnostic, DiagnosticCategory, Project, VaultDeclaration};
use vaelhearth_policy::{Capability, CapabilityPolicy, SecretRedactor};

/// Metadata describing a configured project vault.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct VaultInfo {
    pub name: String,
    pub driver: String,
    pub path: Option<String>,
}

/// Live health and key count status for a configured project vault.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct VaultStatusEntry {
    pub name: String,
    pub driver: String,
    pub ready: bool,
    pub key_count: Option<usize>,
    pub error: Option<String>,
}

/// Manages project-configured encrypted vaults via `rs-vaults`.
pub struct VaultManager {
    registry: Registry,
    declarations: Vec<VaultInfo>,
}

impl VaultManager {
    /// Initializes all vaults declared on `project`, resolving relative paths from `project_root`.
    ///
    /// # Errors
    ///
    /// Returns diagnostics when a declared vault driver is unknown or misconfigured.
    pub fn from_project(project_root: &Path, project: &Project) -> Result<Self, Diagnostic> {
        let mut registry = Registry::new();
        let mut declarations = Vec::with_capacity(project.vaults.len());

        for decl in &project.vaults {
            let driver_key = decl.driver.to_ascii_lowercase();
            let resolved_path = match driver_key.as_str() {
                "age-json" | "age_json" => {
                    let (path, recipients, identities) = resolve_age_config(project_root, decl)?;
                    let driver = AgeJsonDriver::new(AgeJsonConfig {
                        vault: decl.name.clone(),
                        path: path.clone(),
                        recipients,
                        identities,
                    })
                    .map_err(|e| map_vault_err(&decl.name, &e))?;
                    registry
                        .register_driver(&decl.name, Arc::new(driver))
                        .map_err(|e| map_vault_err(&decl.name, &e))?;
                    Some(path.to_string_lossy().into_owned())
                }
                "age-sqlite" | "age_sqlite" | "sqlite" => {
                    let (path, recipients, identities) = resolve_age_config(project_root, decl)?;
                    let driver = AgeSqliteDriver::new(AgeSqliteConfig {
                        vault: decl.name.clone(),
                        path: path.clone(),
                        recipients,
                        identities,
                    })
                    .map_err(|e| map_vault_err(&decl.name, &e))?;
                    registry
                        .register_driver(&decl.name, Arc::new(driver))
                        .map_err(|e| map_vault_err(&decl.name, &e))?;
                    Some(path.to_string_lossy().into_owned())
                }
                other => {
                    return Err(Diagnostic::new(
                        DiagnosticCategory::Validation,
                        "VH351",
                        format!(
                            "unsupported vault driver {other:?} on vault {:?}",
                            decl.name
                        ),
                    ));
                }
            };

            declarations.push(VaultInfo {
                name: decl.name.clone(),
                driver: decl.driver.clone(),
                path: resolved_path,
            });
        }

        Ok(Self {
            registry,
            declarations,
        })
    }

    /// Returns declared vaults configured on the project.
    #[must_use]
    pub fn list_vaults(&self) -> &[VaultInfo] {
        &self.declarations
    }

    /// Returns registered vault names sorted alphabetically.
    #[must_use]
    pub fn vault_names(&self) -> Vec<String> {
        self.registry
            .vault_names()
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    /// Probes each declared vault and returns readiness + secret key counts.
    #[must_use]
    pub fn status(&self) -> Vec<VaultStatusEntry> {
        self.declarations
            .iter()
            .map(|info| match self.keys(&info.name, None) {
                Ok(keys) => VaultStatusEntry {
                    name: info.name.clone(),
                    driver: info.driver.clone(),
                    ready: true,
                    key_count: Some(keys.len()),
                    error: None,
                },
                Err(err) => VaultStatusEntry {
                    name: info.name.clone(),
                    driver: info.driver.clone(),
                    ready: false,
                    key_count: None,
                    error: Some(err.message),
                },
            })
            .collect()
    }

    /// Lists secret keys in `vault`, optionally filtered by `prefix`.
    ///
    /// # Errors
    ///
    /// Returns diagnostics if the vault is missing or listing fails.
    pub fn keys(&self, vault: &str, prefix: Option<&str>) -> Result<Vec<String>, Diagnostic> {
        let client = self
            .registry
            .client(vault)
            .map_err(|e| map_vault_err(vault, &e))?;
        let mut names = client
            .list_secrets(vault)
            .map_err(|e| map_vault_err(vault, &e))?;
        if let Some(pfx) = prefix {
            names.retain(|n| n.starts_with(pfx));
        }
        names.sort();
        Ok(names)
    }

    /// Resolves one `nv://` URI, registering the plaintext secret into `redactor`.
    ///
    /// # Errors
    ///
    /// Returns diagnostics if the URI is invalid, missing, or cannot be decrypted.
    pub fn get_uri(&self, uri: &str, redactor: &SecretRedactor) -> Result<String, Diagnostic> {
        let canonical = canonicalize_nv_uri(uri)?;
        let res = self
            .registry
            .get_uri(&canonical)
            .map_err(|e| map_vault_err(&canonical, &e))?;
        extract_and_redact(res, &canonical, redactor)
    }

    /// Resolves multiple `nv://` URIs cleanly, registering all secret values into `redactor`.
    ///
    /// # Errors
    ///
    /// Returns diagnostics if any URI cannot be resolved.
    pub fn get_many_uris(
        &self,
        uris: &[String],
        redactor: &SecretRedactor,
    ) -> Result<BTreeMap<String, String>, Diagnostic> {
        let mut canonical_pairs = Vec::with_capacity(uris.len());
        let mut canonical_vec = Vec::with_capacity(uris.len());
        for raw in uris {
            let can = canonicalize_nv_uri(raw)?;
            canonical_vec.push(can.clone());
            canonical_pairs.push((raw.clone(), can));
        }
        let mut fetched = self
            .registry
            .get_many_uris(&canonical_vec)
            .map_err(|e| map_vault_err("vaults", &e))?;
        let mut out = BTreeMap::new();
        for (raw, can) in canonical_pairs {
            if let Some(res) = fetched.remove(&can) {
                let val = extract_and_redact(res, &can, redactor)?;
                out.insert(raw, val);
            }
        }
        Ok(out)
    }

    /// Reads secret `key` from `vault` and registers its value into `redactor`.
    ///
    /// # Errors
    ///
    /// Returns diagnostics if the vault or key does not exist or cannot be decrypted.
    pub fn get(
        &self,
        vault: &str,
        key: &str,
        redactor: &SecretRedactor,
    ) -> Result<String, Diagnostic> {
        let client = self
            .registry
            .client(vault)
            .map_err(|e| map_vault_err(vault, &e))?;
        let resp = client.get(vault, key).map_err(|e| map_vault_err(key, &e))?;
        let val = decode_secret_utf8(resp.value.expose(), key)?;
        redactor.register(&val);
        Ok(val)
    }

    /// Writes `value` to secret `key` inside `vault`.
    ///
    /// # Errors
    ///
    /// Returns diagnostics if the vault does not exist or write fails.
    pub fn set(&self, vault: &str, key: &str, value: &str) -> Result<(), Diagnostic> {
        let client = self
            .registry
            .client(vault)
            .map_err(|e| map_vault_err(vault, &e))?;
        client
            .set_secret(vault, key, &SecretValue::new(value.as_bytes().to_vec()))
            .map(|_| ())
            .map_err(|e| map_vault_err(key, &e))
    }

    /// Writes `value` to an `nv://` URI.
    ///
    /// # Errors
    ///
    /// Returns diagnostics on invalid URI or write failure.
    pub fn set_uri(&self, uri: &str, value: &str) -> Result<(), Diagnostic> {
        let parsed = parse_canonical_uri(uri)?;
        self.set(&parsed.vault, &parsed.name, value)
    }

    /// Removes secret `key` from `vault`.
    ///
    /// # Errors
    ///
    /// Returns diagnostics if removal fails.
    pub fn remove(&self, vault: &str, key: &str) -> Result<(), Diagnostic> {
        let client = self
            .registry
            .client(vault)
            .map_err(|e| map_vault_err(vault, &e))?;
        client
            .remove_secret(vault, key, &RemoveOptions::default())
            .map_err(|e| map_vault_err(key, &e))
    }

    /// Removes a secret referenced by an `nv://` URI.
    ///
    /// # Errors
    ///
    /// Returns diagnostics on invalid URI or removal failure.
    pub fn remove_uri(&self, uri: &str) -> Result<(), Diagnostic> {
        let parsed = parse_canonical_uri(uri)?;
        self.remove(&parsed.vault, &parsed.name)
    }
}

/// Host bridge exposing `vael:vaults` into `VaelJS` tasks with policy & redaction checks.
pub struct VaultBridgeImpl {
    manager: Arc<VaultManager>,
    redactor: SecretRedactor,
    policy: CapabilityPolicy,
}

impl VaultBridgeImpl {
    /// Creates an `Arc<Self>` ready to pass into `ExecutionOptions::vault_bridge`.
    #[must_use]
    pub fn new(
        manager: Arc<VaultManager>,
        redactor: SecretRedactor,
        policy: CapabilityPolicy,
    ) -> Arc<Self> {
        Arc::new(Self {
            manager,
            redactor,
            policy,
        })
    }
}

impl VaultHostBridge for VaultBridgeImpl {
    fn get(&self, uri: &str) -> Result<String, Diagnostic> {
        self.policy.require(Capability::VaultRead, uri)?;
        self.manager.get_uri(uri, &self.redactor)
    }

    fn get_many(&self, uris: &[String]) -> Result<BTreeMap<String, String>, Diagnostic> {
        self.policy
            .require(Capability::VaultRead, "vael:vaults.getMany")?;
        self.manager.get_many_uris(uris, &self.redactor)
    }

    fn set(&self, uri: &str, value: &str) -> Result<(), Diagnostic> {
        self.policy.require(Capability::VaultWrite, uri)?;
        self.redactor.register(value);
        self.manager.set_uri(uri, value)
    }

    fn remove(&self, uri: &str) -> Result<(), Diagnostic> {
        self.policy.require(Capability::VaultWrite, uri)?;
        self.manager.remove_uri(uri)
    }

    fn list(&self, vault: &str, prefix: Option<&str>) -> Result<Vec<String>, Diagnostic> {
        self.policy.require(Capability::VaultRead, vault)?;
        self.manager.keys(vault, prefix)
    }

    fn vaults(&self) -> Result<Vec<String>, Diagnostic> {
        Ok(self.manager.vault_names())
    }
}

/// Canonicalizes `nv://<vault>/<key>` shorthand into `nv://<vault>/secrets/<key>`.
///
/// # Errors
///
/// Returns a validation diagnostic if `uri` does not begin with `nv://` or has too few segments.
pub fn canonicalize_nv_uri(uri: &str) -> Result<String, Diagnostic> {
    let rest = uri.strip_prefix("nv://").ok_or_else(|| {
        Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH352",
            format!("invalid vault URI {uri:?}: expected nv:// scheme"),
        )
    })?;
    let (path, query) = match rest.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (rest, None),
    };
    let segments: Vec<&str> = path.split('/').collect();
    if segments.len() == 2 && !segments[0].is_empty() && !segments[1].is_empty() {
        let mut out = format!("nv://{}/secrets/{}", segments[0], segments[1]);
        if let Some(q) = query {
            out.push('?');
            out.push_str(q);
        }
        return Ok(out);
    }
    Ok(uri.to_owned())
}

fn parse_canonical_uri(uri: &str) -> Result<VaultUri, Diagnostic> {
    let canonical = canonicalize_nv_uri(uri)?;
    canonical
        .parse::<VaultUri>()
        .map_err(|e| map_vault_err(uri, &e))
}

fn resolve_age_config(
    project_root: &Path,
    decl: &VaultDeclaration,
) -> Result<(PathBuf, Vec<String>, Vec<SecretValue>), Diagnostic> {
    let raw_path = decl.path.as_deref().ok_or_else(|| {
        Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH353",
            format!("vault {:?} requires a `path`", decl.name),
        )
    })?;
    let path = resolve_project_path(project_root, raw_path);
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Runtime,
                "VH651",
                format!("failed to create vault directory {}: {e}", parent.display()),
            )
        })?;
    }

    let raw_identity = decl.identity.as_deref().ok_or_else(|| {
        Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH354",
            format!("vault {:?} requires an `identity`", decl.name),
        )
    })?;
    let identity_str = resolve_key_material(project_root, raw_identity, "AGE-SECRET-KEY-")?;
    let parsed_identity = AgeIdentity::from_private_key(&identity_str).map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH355",
            format!("invalid age identity for vault {:?}: {e}", decl.name),
        )
    })?;

    let recipient_str = if let Some(raw_rec) = decl.recipient.as_deref() {
        resolve_key_material(project_root, raw_rec, "age1")?
    } else {
        parsed_identity
            .recipient()
            .and_then(|r| r.to_public_key())
            .map_err(|e| {
                Diagnostic::new(
                    DiagnosticCategory::Validation,
                    "VH356",
                    format!(
                        "failed to derive public recipient from identity on vault {:?}: {e}",
                        decl.name
                    ),
                )
            })?
    };

    Ok((
        path,
        vec![recipient_str],
        vec![SecretValue::new(identity_str.into_bytes())],
    ))
}

fn resolve_project_path(project_root: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        project_root.join(p)
    }
}

fn resolve_key_material(
    project_root: &Path,
    spec: &str,
    expected_prefix: &str,
) -> Result<String, Diagnostic> {
    let trimmed = spec.trim();
    if trimmed.starts_with(expected_prefix) {
        return Ok(trimmed.to_owned());
    }
    if let Some(var_name) = trimmed.strip_prefix("env:") {
        let val = std::env::var(var_name).map_err(|_| {
            Diagnostic::new(
                DiagnosticCategory::NotFound,
                "VH405",
                format!("environment variable {var_name:?} required by vault is unset"),
            )
        })?;
        return extract_line_with_prefix(&val, expected_prefix).ok_or_else(|| {
            Diagnostic::new(
                DiagnosticCategory::Validation,
                "VH355",
                format!("env var {var_name:?} did not contain valid key material"),
            )
        });
    }
    let candidate = resolve_project_path(project_root, trimmed);
    let content = std::fs::read_to_string(&candidate).map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::NotFound,
            "VH406",
            format!("failed to read vault key file {}: {e}", candidate.display()),
        )
    })?;
    extract_line_with_prefix(&content, expected_prefix).ok_or_else(|| {
        Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH355",
            format!(
                "file {} did not contain key material starting with {expected_prefix:?}",
                candidate.display()
            ),
        )
    })
}

fn extract_line_with_prefix(raw: &str, prefix: &str) -> Option<String> {
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if t.starts_with(prefix) {
            return Some(t.to_owned());
        }
    }
    None
}

fn extract_and_redact(
    res: Resource,
    label: &str,
    redactor: &SecretRedactor,
) -> Result<String, Diagnostic> {
    match res {
        Resource::Secret(resp) => {
            let val = decode_secret_utf8(resp.value.expose(), label)?;
            redactor.register(&val);
            Ok(val)
        }
        Resource::Certificate(_) | Resource::Key(_) => Err(Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH357",
            format!("vault resource {label:?} is not a secret value"),
        )),
    }
}

fn decode_secret_utf8(bytes: &[u8], label: &str) -> Result<String, Diagnostic> {
    std::str::from_utf8(bytes).map(str::to_owned).map_err(|_| {
        Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH358",
            format!("secret {label:?} is not valid UTF-8"),
        )
    })
}

fn map_vault_err(context: &str, err: &VaultError) -> Diagnostic {
    let (cat, code) = match err.kind {
        ErrorKind::InvalidInput => (DiagnosticCategory::Validation, "VH350"),
        ErrorKind::NotFound => (DiagnosticCategory::NotFound, "VH404"),
        ErrorKind::Authentication | ErrorKind::PermissionDenied => {
            (DiagnosticCategory::Trust, "VH504")
        }
        ErrorKind::Unsupported | ErrorKind::Transient | ErrorKind::Provider => {
            (DiagnosticCategory::Runtime, "VH650")
        }
    };
    Diagnostic::new(cat, code, format!("vault {context}: {err}"))
}

#[cfg(test)]
mod tests {
    use neotales_age::AgeKey;
    use vaelhearth_core::{FORMAT_VERSION, VaultDeclaration};

    use super::*;

    #[test]
    fn age_json_and_age_sqlite_roundtrip_with_redactor() {
        let dir = tempfile::tempdir().unwrap();
        let key = AgeKey::generate().unwrap();
        let key_file = dir.path().join("identity.txt");
        std::fs::write(&key_file, format!("{}\n", key.private_key())).unwrap();

        let mut project = Project {
            format_version: FORMAT_VERSION,
            ..Project::default()
        };
        project.vaults.push(VaultDeclaration {
            name: "dev".into(),
            driver: "age-json".into(),
            path: Some("vaults/dev.json".into()),
            identity: Some("identity.txt".into()),
            ..VaultDeclaration::default()
        });
        project.vaults.push(VaultDeclaration {
            name: "db".into(),
            driver: "age-sqlite".into(),
            path: Some("vaults/db.sqlite".into()),
            identity: Some(key.private_key().to_owned()),
            recipient: Some(key.public_key().to_owned()),
            ..VaultDeclaration::default()
        });

        let mgr = VaultManager::from_project(dir.path(), &project).unwrap();
        mgr.set("dev", "API_TOKEN", "topsecret-json").unwrap();
        mgr.set("db", "DB_PASS", "topsecret-sqlite").unwrap();

        let redactor = SecretRedactor::new();
        assert_eq!(
            mgr.get("dev", "API_TOKEN", &redactor).unwrap(),
            "topsecret-json"
        );
        assert_eq!(
            mgr.get_uri("nv://dev/API_TOKEN", &redactor).unwrap(),
            "topsecret-json"
        );
        assert_eq!(
            mgr.get_uri("nv://db/secrets/DB_PASS", &redactor).unwrap(),
            "topsecret-sqlite"
        );
        assert_eq!(mgr.keys("dev", Some("API_")).unwrap(), vec!["API_TOKEN"]);
        assert!(
            redactor
                .redact_text("val=topsecret-json")
                .contains("[REDACTED]")
        );
        assert!(
            redactor
                .redact_text("val=topsecret-sqlite")
                .contains("[REDACTED]")
        );

        mgr.remove("dev", "API_TOKEN").unwrap();
        assert!(mgr.get("dev", "API_TOKEN", &redactor).is_err());
    }
}
