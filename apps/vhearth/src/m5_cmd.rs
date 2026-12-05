//! Milestone 5 CLI handlers: `trust`, `inventory`, `remote`, and `ProjectInventoryBridge`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::Subcommand;
use serde::Serialize;
use vaelhearth_core::{Diagnostic, DiagnosticCategory, InventoryHost, Project};
use vaelhearth_js::{InventoryHostBridge, InventoryHostInfo};
use vaelhearth_policy::{Capability, CapabilityPolicy, SecretRedactor, TrustStore};
use vaelhearth_runtime::{clear_remotes, fetch_remote, inspect_remotes, load_project};
use vaelhearth_vaults::VaultManager;

use crate::OutputFormat;

#[derive(Debug, Subcommand)]
pub(crate) enum TrustCommands {
    /// Inspect persisted project trust status, capability grants, and SSH host grants
    Status { path: Option<PathBuf> },
    /// Grant full project trust, capabilities, and/or SSH hosts
    Add {
        path: Option<PathBuf>,
        #[arg(long = "cap")]
        caps: Vec<String>,
        #[arg(long = "host")]
        hosts: Vec<String>,
    },
    /// Revoke trust, capabilities, or SSH host grants from a project
    Remove {
        path: Option<PathBuf>,
        #[arg(long = "cap")]
        caps: Vec<String>,
        #[arg(long = "host")]
        hosts: Vec<String>,
        #[arg(long = "all")]
        all: bool,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum InventoryCommands {
    /// List inventory hosts and groups configured on the active project
    List {
        #[arg(long = "group")]
        group: Option<String>,
        #[arg(long = "tag")]
        tag: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum RemoteCommands {
    /// Inspect declared commit-pinned remotes and cache status
    Inspect,
    /// Fetch declared commit-pinned remotes into `$VAELHEARTH_CACHE_HOME/remote`
    Fetch { name: Option<String> },
    /// Install (alias for fetch) commit-pinned remotes
    Install { name: Option<String> },
    /// Re-verify and update commit-pinned remotes
    Update { name: Option<String> },
    /// Clear all cached remote module checkouts
    Clear,
}

#[derive(Debug, Serialize)]
struct InventoryListReport {
    schema_version: u32,
    hosts: Vec<InventoryHostSummary>,
    groups: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Serialize)]
struct InventoryHostSummary {
    name: String,
    host: String,
    port: u16,
    username: String,
    groups: Vec<String>,
    tags: Vec<String>,
}

/// Runtime inventory + trust + secret resolver bridge passed into `VaelJS` tasks/jobs.
pub(crate) struct ProjectInventoryBridge {
    project_root: PathBuf,
    project: Project,
    trust: TrustStore,
    strict: bool,
    vaults: Arc<VaultManager>,
    redactor: SecretRedactor,
}

impl ProjectInventoryBridge {
    #[must_use]
    pub(crate) fn new(
        project_root: PathBuf,
        project: Project,
        trust: TrustStore,
        strict: bool,
        vaults: Arc<VaultManager>,
        redactor: SecretRedactor,
    ) -> Arc<Self> {
        Arc::new(Self {
            project_root,
            project,
            trust,
            strict,
            vaults,
            redactor,
        })
    }

    fn effective_groups(&self, name: &str, h: &InventoryHost) -> Vec<String> {
        let mut set: BTreeSet<String> = h.groups.iter().cloned().collect();
        for (grp, members) in &self.project.inventory.groups {
            if members.iter().any(|m| m == name) {
                set.insert(grp.clone());
            }
        }
        set.into_iter().collect()
    }

    fn resolve_value_or_file(
        &self,
        raw: Option<&str>,
        allow_file: bool,
    ) -> Result<Option<String>, Diagnostic> {
        let Some(val) = raw else {
            return Ok(None);
        };
        if val.starts_with("nv://") {
            let resolved = self.vaults.get_uri(val, &self.redactor)?;
            return Ok(Some(resolved));
        }
        if allow_file && !val.contains('\n') && !val.starts_with("-----BEGIN ") {
            let candidate = if Path::new(val).is_absolute() {
                PathBuf::from(val)
            } else {
                self.project_root.join(val)
            };
            if candidate.is_file() {
                let text = std::fs::read_to_string(&candidate).map_err(|e| {
                    Diagnostic::new(
                        DiagnosticCategory::Runtime,
                        "VH631",
                        format!(
                            "failed to read inventory credential file {}: {e}",
                            candidate.display()
                        ),
                    )
                })?;
                if !text.is_empty() {
                    self.redactor.register(&text);
                }
                return Ok(Some(text));
            }
        }
        Ok(Some(val.to_owned()))
    }

    fn build_host_info(
        &self,
        name: &str,
        h: &InventoryHost,
    ) -> Result<InventoryHostInfo, Diagnostic> {
        Ok(InventoryHostInfo {
            name: name.to_owned(),
            host: h.host.clone(),
            port: h.port,
            username: h.username.clone(),
            password: self.resolve_value_or_file(h.password.as_deref(), false)?,
            private_key: self.resolve_value_or_file(h.private_key.as_deref(), true)?,
            passphrase: self.resolve_value_or_file(h.passphrase.as_deref(), false)?,
            known_hosts: self.resolve_value_or_file(h.known_hosts.as_deref(), true)?,
            host_key: h.host_key.clone(),
            agent: h.agent,
            groups: self.effective_groups(name, h),
            tags: h.tags.clone(),
            vars: h.vars.clone(),
        })
    }
}

impl InventoryHostBridge for ProjectInventoryBridge {
    fn hosts(&self, selector: Option<&str>) -> Result<Vec<InventoryHostInfo>, Diagnostic> {
        let mut out = Vec::new();
        for (name, h) in &self.project.inventory.hosts {
            let info = self.build_host_info(name, h)?;
            if matches_selector(&info, selector) {
                out.push(info);
            }
        }
        Ok(out)
    }

    fn host(&self, name: &str) -> Result<InventoryHostInfo, Diagnostic> {
        let h = self.project.inventory.hosts.get(name).ok_or_else(|| {
            Diagnostic::new(
                DiagnosticCategory::NotFound,
                "VH404",
                format!("inventory host {name:?} is not defined"),
            )
        })?;
        self.build_host_info(name, h)
    }

    fn groups(&self) -> Result<BTreeMap<String, Vec<String>>, Diagnostic> {
        let mut map = BTreeMap::new();
        for (g, list) in &self.project.inventory.groups {
            map.insert(g.clone(), list.clone());
        }
        for (name, h) in &self.project.inventory.hosts {
            for grp in &h.groups {
                let entry: &mut Vec<String> = map.entry(grp.clone()).or_default();
                if !entry.contains(name) {
                    entry.push(name.clone());
                }
            }
        }
        Ok(map)
    }

    fn authorize_ssh(&self, name: &str) -> Result<(), Diagnostic> {
        self.trust
            .check_ssh_host(&self.project_root, name, self.strict)
    }
}

fn matches_selector(info: &InventoryHostInfo, selector: Option<&str>) -> bool {
    let Some(sel) = selector.map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    if let Some(tag) = sel.strip_prefix('@') {
        return info.tags.iter().any(|t| t == tag);
    }
    if let Some(grp) = sel.strip_prefix("group:") {
        return info.groups.iter().any(|g| g == grp);
    }
    info.groups.iter().any(|g| g == sel) || info.tags.iter().any(|t| t == sel) || info.name == sel
}

pub(crate) fn handle_trust_cmd(
    explicit_project: Option<&Path>,
    cwd: &Path,
    strict: bool,
    format: OutputFormat,
    sub: TrustCommands,
) -> Result<i32, Diagnostic> {
    let store = TrustStore::new(None);
    match sub {
        TrustCommands::Status { path } => {
            let root = resolve_trust_root(path.as_deref(), explicit_project, cwd);
            let status = store.status(&root, strict)?;
            if format == OutputFormat::Json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&status).unwrap_or_default()
                );
            } else {
                println!(
                    "project: {}\nstore: {}\nstrict: {}\ntrusted: {}\ncapabilities: {}\nssh_hosts: {}",
                    status.project_root,
                    status.store_path,
                    status.strict_mode,
                    status.trusted,
                    status
                        .capabilities
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", "),
                    status.ssh_hosts.join(", ")
                );
            }
            Ok(0)
        }
        TrustCommands::Add { path, caps, hosts } => {
            let root = resolve_trust_root(path.as_deref(), explicit_project, cwd);
            let parsed_caps: Vec<Capability> = caps
                .iter()
                .map(|c| Capability::parse(c))
                .collect::<Result<_, _>>()?;
            let full = parsed_caps.is_empty() && hosts.is_empty();
            let entry = store.grant(&root, full, &parsed_caps, &hosts)?;
            if format == OutputFormat::Json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&entry).unwrap_or_default()
                );
            } else {
                println!("updated trust grants for {}", root.display());
            }
            Ok(0)
        }
        TrustCommands::Remove {
            path,
            caps,
            hosts,
            all,
        } => {
            let root = resolve_trust_root(path.as_deref(), explicit_project, cwd);
            let parsed_caps: Vec<Capability> = caps
                .iter()
                .map(|c| Capability::parse(c))
                .collect::<Result<_, _>>()?;
            store.revoke(&root, all, &parsed_caps, &hosts)?;
            if format == OutputFormat::Json {
                println!(
                    "{}",
                    serde_json::json!({ "project": root.display().to_string(), "revoked": true })
                );
            } else {
                println!("revoked trust grants for {}", root.display());
            }
            Ok(0)
        }
    }
}

fn resolve_trust_root(path: Option<&Path>, explicit: Option<&Path>, cwd: &Path) -> PathBuf {
    let target = path.or(explicit);
    match load_project(target, cwd, None, false, None) {
        Ok(loaded) => loaded.discovered.root,
        Err(_) => target.map_or_else(
            || cwd.to_path_buf(),
            |p| {
                if p.is_dir() {
                    p.to_path_buf()
                } else {
                    p.parent().unwrap_or(cwd).to_path_buf()
                }
            },
        ),
    }
}

pub(crate) fn handle_inventory_cmd(
    explicit_project: Option<&Path>,
    cwd: &Path,
    active_ctx: &str,
    use_cache: bool,
    format: OutputFormat,
    sub: InventoryCommands,
) -> Result<i32, Diagnostic> {
    let InventoryCommands::List { group, tag } = sub;
    let loaded = load_project(explicit_project, cwd, Some(active_ctx), use_cache, None)?;
    let mut hosts = Vec::new();
    for (name, h) in &loaded.project.inventory.hosts {
        let mut eff_groups: BTreeSet<String> = h.groups.iter().cloned().collect();
        for (grp, members) in &loaded.project.inventory.groups {
            if members.iter().any(|m| m == name) {
                eff_groups.insert(grp.clone());
            }
        }
        let groups_vec: Vec<String> = eff_groups.into_iter().collect();
        if let Some(g) = group.as_deref()
            && !groups_vec.iter().any(|x| x == g)
        {
            continue;
        }
        if let Some(t) = tag.as_deref()
            && !h.tags.iter().any(|x| x == t)
        {
            continue;
        }
        hosts.push(InventoryHostSummary {
            name: name.clone(),
            host: h.host.clone(),
            port: h.port,
            username: h.username.clone(),
            groups: groups_vec,
            tags: h.tags.clone(),
        });
    }
    let report = InventoryListReport {
        schema_version: 1,
        hosts,
        groups: loaded
            .project
            .inventory
            .groups
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    };
    if format == OutputFormat::Json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).unwrap_or_default()
        );
    } else {
        for h in &report.hosts {
            println!("{:<16} {}:{} (user={})", h.name, h.host, h.port, h.username);
        }
    }
    Ok(0)
}

pub(crate) fn handle_remote_cmd(
    explicit_project: Option<&Path>,
    cwd: &Path,
    active_ctx: &str,
    use_cache: bool,
    format: OutputFormat,
    strict: bool,
    sub: RemoteCommands,
) -> Result<i32, Diagnostic> {
    match sub {
        RemoteCommands::Clear => {
            let removed = clear_remotes(None)?;
            if format == OutputFormat::Json {
                println!("{}", serde_json::json!({ "removed": removed }));
            } else {
                println!("cleared {removed} cached remote(s)");
            }
            Ok(0)
        }
        RemoteCommands::Inspect => {
            let loaded = load_project(explicit_project, cwd, Some(active_ctx), use_cache, None)?;
            let entries = inspect_remotes(&loaded.project, None);
            if format == OutputFormat::Json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&entries).unwrap_or_default()
                );
            } else {
                for e in &entries {
                    let state = if e.cached { "cached" } else { "missing" };
                    println!("{} @ {} [{}]", e.name, e.commit, state);
                }
            }
            Ok(0)
        }
        RemoteCommands::Fetch { name }
        | RemoteCommands::Install { name }
        | RemoteCommands::Update { name } => {
            let loaded = load_project(explicit_project, cwd, Some(active_ctx), use_cache, None)?;
            let policy = TrustStore::new(None).policy_for(&loaded.discovered.root, strict)?;
            let selected: Vec<_> = loaded
                .project
                .remotes
                .iter()
                .filter(|r| name.as_deref().is_none_or(|n| n == r.name))
                .collect();
            if let Some(req) = &name
                && selected.is_empty()
            {
                return Err(Diagnostic::new(
                    DiagnosticCategory::NotFound,
                    "VH404",
                    format!("remote module {req:?} is not declared on this project"),
                ));
            }
            let mut receipts = Vec::with_capacity(selected.len());
            for spec in selected {
                receipts.push(fetch_remote(spec, &policy, None)?);
            }
            if format == OutputFormat::Json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&receipts).unwrap_or_default()
                );
            } else {
                for r in &receipts {
                    println!("fetched {}@{} -> {}", r.name, r.commit, r.checkout_dir);
                }
            }
            Ok(0)
        }
    }
}

/// Evaluates whether `--strict-trust` mode is enabled via CLI flag or `VAELHEARTH_STRICT_TRUST`.
#[must_use]
pub(crate) fn is_strict_trust(flag: bool) -> bool {
    flag || std::env::var("VAELHEARTH_STRICT_TRUST")
        .is_ok_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"))
}

#[allow(dead_code)]
fn _policy_unused_guard(_p: &CapabilityPolicy) {}
