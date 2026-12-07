//! Opt-in `npm:` and `gh:` / `github:` external module resolution and loading
//! backed by `vaeljs-npm` and `vaeljs-remote`.
//!
//! Security and isolation invariants:
//! - Both `npm:` and `gh:`/`github:` are **disabled by default** and must be
//!   explicitly enabled via CLI flag, environment variable, or config.
//! - `node:*` compatibility modules remain disabled in Vaelhearth to preserve
//!   capability boundaries, per-task environment isolation, and secret redaction.
//! - Zero `node_modules` directories and zero package install/lifecycle scripts
//!   are ever executed.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use url::Url;
use vaeljs_module_policy::{ModuleFormat, is_path_specifier, module_format};
use vaeljs_npm::{
    CasStore, DEFAULT_REGISTRY_ORIGIN, LOCKFILE_NAME, Lockfile, MAX_DISCOVERY_DEPTH, NpmLimits,
    NpmReferrerResolution, NpmRootRequest, NpmSpecifier, NpmrcConfig, PackageName,
    ProjectPackageResolver, ProjectResolution, RemoteNpmRegistry, ResolvedNpmGraph, ResolverError,
    TargetPlatform, VersionConstraint, resolve_requests_with_lockfile_and_npmrc,
    split_bare_package_specifier,
};
use vaeljs_remote::{Cache as RemoteCache, RemoteClient, RemoteOptions, RemoteTransport};

/// Canonical explanation surfaced whenever `node:*` imports are attempted.
pub const NODE_DISABLED_REASON: &str = "node:* compatibility modules are disabled in Vaelhearth to preserve capability and isolation boundaries; use vael:* modules or pure-ESM packages";

/// Policy controlling opt-in `npm:` and `gh:`/`github:` external JS/TS module loading.
#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct JsModulePolicy {
    pub allow_npm: bool,
    pub allow_github: bool,
    pub offline: bool,
    pub frozen_lockfile: bool,
    pub remote_cache_dir: Option<PathBuf>,
    pub npm_cache_dir: Option<PathBuf>,
    pub npm_registry_origin: Option<String>,
}

struct LockfileSlot {
    lock_path: PathBuf,
    persist_on_change: bool,
    lockfile: Lockfile,
}

#[derive(Default)]
struct NpmState {
    graph: Option<ResolvedNpmGraph>,
    projects: BTreeMap<PathBuf, Option<ProjectPackageResolver>>,
    lockfiles: BTreeMap<PathBuf, LockfileSlot>,
    npmrcs: BTreeMap<PathBuf, NpmrcConfig>,
}

/// Shared state managing opt-in remote (`gh:`/`github:`) and `npm:` modules for one runtime.
pub(crate) struct ExternalModuleState {
    policy: JsModulePolicy,
    project_root: PathBuf,
    remote_client: Option<RemoteClient>,
    remote_cache: Option<RemoteCache>,
    prefetched_https: RefCell<BTreeMap<String, String>>,
    redirect_aliases: RefCell<BTreeMap<String, String>>,
    loaded_https_urls: RefCell<BTreeSet<String>>,
    npm: RefCell<NpmState>,
    loaded_external_modules: Rc<RefCell<BTreeSet<String>>>,
}

impl ExternalModuleState {
    #[must_use]
    pub(crate) fn new(
        policy: JsModulePolicy,
        project_root: PathBuf,
        remote_transport: Option<Arc<dyn RemoteTransport>>,
        loaded_external_modules: Rc<RefCell<BTreeSet<String>>>,
    ) -> Self {
        let mut remote_opts = RemoteOptions::new();
        let remote_cache = if let Some(dir) = &policy.remote_cache_dir {
            remote_opts = remote_opts.with_cache_dir(dir);
            Some(RemoteCache::new(dir))
        } else {
            RemoteCache::default_dir().map(RemoteCache::new)
        };

        let remote_client = if let Some(transport) = remote_transport {
            Some(RemoteClient::with_transport(remote_opts, transport))
        } else if !policy.offline && (policy.allow_github || policy.allow_npm) {
            Some(RemoteClient::new(remote_opts))
        } else {
            None
        };

        Self {
            policy,
            project_root,
            remote_client,
            remote_cache,
            prefetched_https: RefCell::new(BTreeMap::new()),
            redirect_aliases: RefCell::new(BTreeMap::new()),
            loaded_https_urls: RefCell::new(BTreeSet::new()),
            npm: RefCell::new(NpmState::default()),
            loaded_external_modules,
        }
    }

    pub(crate) fn is_allow_npm(&self) -> bool {
        self.policy.allow_npm
    }

    /// Attempts to resolve an import specifier if it targets an external scheme
    /// (`gh:`, `github:`, `npm:`), originates from an external referrer (`https://` or `npm://`),
    /// or is a bare/`#imports` project dependency when `allow_npm` is enabled.
    ///
    /// Returns `Ok(None)` when the resolver should continue with built-in / local file handling.
    pub(crate) fn try_resolve(&self, base: &str, name: &str) -> Result<Option<String>, String> {
        if let Some((scheme, _)) = base.split_once(':') {
            if scheme.eq_ignore_ascii_case("npm") {
                return self.resolve_from_npm_referrer(base, name);
            }
            if scheme.eq_ignore_ascii_case("https") {
                return self.resolve_from_https_referrer(base, name);
            }
        }

        if let Some(gh_url_res) = vaeljs_remote::github_url(name) {
            if !self.policy.allow_github {
                return Err(
                    "GitHub remote module loading is disabled; enable via --allow-github, VAELHEARTH_ALLOW_GITHUB=1, or `vh config set --global js.allow_github true`"
                        .to_owned(),
                );
            }
            let url = gh_url_res?;
            return self.fetch_and_prepare_github_url(&url).map(Some);
        }

        if name
            .get(..4)
            .is_some_and(|s| s.eq_ignore_ascii_case("npm:"))
        {
            if !self.policy.allow_npm {
                return Err(
                    "npm module loading is disabled; enable via --allow-npm, VAELHEARTH_ALLOW_NPM=1, or `vh config set --global js.allow_npm true`"
                        .to_owned(),
                );
            }
            return self.resolve_npm_specifier(name, base).map(Some);
        }

        if !is_path_specifier(name) && !name.contains(':') && self.policy.allow_npm {
            return self.resolve_project_bare_specifier(name, base);
        }

        Ok(None)
    }

    /// Loads source code if `name` is an external `https://` or `npm://` module URL.
    pub(crate) fn try_load(&self, name: &str) -> Result<Option<String>, String> {
        if name.starts_with("npm://") {
            let url = Url::parse(name).map_err(|e| format!("invalid npm module URL: {e}"))?;
            let loaded = self.load_npm_module(&url)?;
            let raw = String::from_utf8(loaded.bytes)
                .map_err(|e| format!("npm module `{url}` is not valid UTF-8: {e}"))?;
            let js = match loaded.format {
                ModuleFormat::JavaScript => raw,
                ModuleFormat::TypeScript => {
                    vaeljs_module_policy::typescript::strip(&loaded.url, raw)?
                }
            };
            self.loaded_external_modules
                .borrow_mut()
                .insert(name.to_owned());
            return Ok(Some(js));
        }

        if name.starts_with("https://") {
            if let Some(src) = self.prefetched_https.borrow_mut().remove(name) {
                self.loaded_https_urls.borrow_mut().insert(name.to_owned());
                self.loaded_external_modules
                    .borrow_mut()
                    .insert(name.to_owned());
                return Ok(Some(src));
            }
            if let Ok(url) = Url::parse(name) {
                let prepared = self.fetch_raw_https_js(&url)?;
                self.loaded_https_urls.borrow_mut().insert(name.to_owned());
                self.loaded_external_modules
                    .borrow_mut()
                    .insert(name.to_owned());
                return Ok(Some(prepared.1));
            }
        }

        Ok(None)
    }

    fn resolve_from_https_referrer(
        &self,
        base: &str,
        name: &str,
    ) -> Result<Option<String>, String> {
        if name
            .get(..5)
            .is_some_and(|s| s.eq_ignore_ascii_case("vael:"))
        {
            return Ok(None);
        }
        if name
            .get(..5)
            .is_some_and(|s| s.eq_ignore_ascii_case("node:"))
        {
            return Err(NODE_DISABLED_REASON.to_owned());
        }
        if !self.policy.allow_github {
            return Err("GitHub remote module loading is disabled (--no-github)".to_owned());
        }
        if name.starts_with("./") || name.starts_with("../") || name.starts_with('/') {
            let base_url =
                Url::parse(base).map_err(|e| format!("invalid remote referrer URL: {e}"))?;
            let joined = base_url
                .join(name)
                .map_err(|e| format!("invalid relative import `{name}`: {e}"))?;
            return self.fetch_and_prepare_github_url(&joined).map(Some);
        }
        if let Some(gh) = vaeljs_remote::github_url(name) {
            return self.fetch_and_prepare_github_url(&gh?).map(Some);
        }
        if name
            .get(..4)
            .is_some_and(|s| s.eq_ignore_ascii_case("npm:"))
        {
            if !self.policy.allow_npm {
                return Err(
                    "npm module loading is disabled; enable via --allow-npm or VAELHEARTH_ALLOW_NPM=1"
                        .to_owned(),
                );
            }
            let entry_ref = self.project_root.join(".vaelenv.ts");
            return self
                .resolve_npm_specifier(name, &entry_ref.to_string_lossy())
                .map(Some);
        }
        Err(format!(
            "remote module cannot import unsupported specifier `{name}`"
        ))
    }

    fn resolve_from_npm_referrer(&self, base: &str, name: &str) -> Result<Option<String>, String> {
        if !self.policy.allow_npm {
            return Err("npm module loading is disabled (--no-npm)".to_owned());
        }
        let referrer_url = Url::parse(base).map_err(|e| e.to_string())?;
        let state = self.npm.borrow();
        let graph = state
            .graph
            .as_ref()
            .ok_or_else(|| format!("npm module `{referrer_url}` is not in the resolved graph"))?;
        match graph
            .resolve_from_npm_referrer(&referrer_url, name)
            .map_err(|e| e.to_string())?
        {
            NpmReferrerResolution::NpmUrl(url) => Ok(Some(url.to_string())),
            NpmReferrerResolution::VaelBuiltin(_) => Ok(None),
            NpmReferrerResolution::NodeBuiltin(_) => Err(NODE_DISABLED_REASON.to_owned()),
        }
    }

    fn fetch_and_prepare_github_url(&self, url: &Url) -> Result<String, String> {
        if let Some(aliased) = self.redirect_aliases.borrow().get(url.as_str()).cloned() {
            return Ok(aliased);
        }
        if self.loaded_https_urls.borrow().contains(url.as_str()) {
            return Ok(url.to_string());
        }
        let (final_url, source) = self.fetch_raw_https_js(url)?;
        if final_url != url.as_str() {
            self.redirect_aliases
                .borrow_mut()
                .insert(url.to_string(), final_url.clone());
        }
        if !self.loaded_https_urls.borrow().contains(&final_url) {
            self.prefetched_https
                .borrow_mut()
                .insert(final_url.clone(), source);
        }
        Ok(final_url)
    }

    fn fetch_raw_https_js(&self, url: &Url) -> Result<(String, String), String> {
        vaeljs_remote::validate_url(url).map_err(|e| e.to_string())?;
        if url.host_str() != Some("raw.githubusercontent.com") {
            return Err(format!(
                "remote HTTPS imports only allow GitHub raw content (`gh:`/`github:` -> raw.githubusercontent.com), got {:?}",
                vaeljs_remote::display_url(url)
            ));
        }
        let (final_url, bytes) = if let Some(client) = &self.remote_client {
            let fetched = client.fetch(url).map_err(|e| e.to_string())?;
            (fetched.final_url, fetched.body)
        } else if let Some(cache) = &self.remote_cache {
            let cached = cache
                .load_offline(url)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| {
                    format!(
                        "GitHub module `{}` is not in offline cache",
                        vaeljs_remote::display_url(url)
                    )
                })?;
            (cached.final_url, cached.body)
        } else {
            return Err(
                "remote GitHub module client is unavailable in offline mode without cache"
                    .to_owned(),
            );
        };

        let raw = String::from_utf8(bytes)
            .map_err(|e| format!("remote module `{final_url}` is not valid UTF-8: {e}"))?;
        let fmt = module_format(Path::new(final_url.path()))?;
        let js = match fmt {
            ModuleFormat::JavaScript => raw,
            ModuleFormat::TypeScript => vaeljs_module_policy::typescript::strip(&final_url, raw)?,
        };
        Ok((final_url.to_string(), js))
    }

    fn resolve_npm_specifier(&self, specifier_str: &str, base: &str) -> Result<String, String> {
        let spec = NpmSpecifier::parse(specifier_str).map_err(|e| e.to_string())?;
        let req = NpmRootRequest::from_specifier(&spec).map_err(|e| e.to_string())?;
        let referrer_dir = local_referrer_dir(base, &self.project_root);
        let project = self.discover_project_for_dir(&referrer_dir)?;
        let project_dir = project.as_ref().map(|p| p.root_dir().to_path_buf());
        let lock_dir = self.ensure_lockfile_slot(&referrer_dir, project_dir.as_deref())?;

        self.ensure_npm_request_resolved(&req, &referrer_dir, &lock_dir, project.as_ref())?;
        let state = self.npm.borrow();
        let graph = state
            .graph
            .as_ref()
            .ok_or_else(|| "internal error: npm graph not initialized".to_owned())?;
        graph
            .resolve_root_specifier(&spec)
            .map(|url| url.to_string())
            .map_err(|e| e.to_string())
    }

    fn resolve_project_bare_specifier(
        &self,
        specifier: &str,
        base: &str,
    ) -> Result<Option<String>, String> {
        let referrer_dir = local_referrer_dir(base, &self.project_root);
        let Some(project) = self.discover_project_for_dir(&referrer_dir)? else {
            return Ok(None);
        };
        if let Some(local_res) = project
            .resolve_local_specifier(specifier)
            .map_err(|e| e.to_string())?
        {
            return match local_res {
                ProjectResolution::NotIntercepted => Ok(None),
                ProjectResolution::LocalFile { path, .. } => {
                    let canon = std::fs::canonicalize(&path)
                        .map_err(|e| format!("cannot resolve {}: {e}", path.display()))?;
                    Ok(Some(canon.to_string_lossy().into_owned()))
                }
                ProjectResolution::NpmModule(url) => Ok(Some(url.to_string())),
            };
        }

        let target_name = if specifier.starts_with('#') {
            return Ok(None);
        } else {
            split_bare_package_specifier(specifier)
                .map_err(|e| e.to_string())?
                .0
        };
        let Some((range_str, optional)) = project.dependency_constraint(&target_name) else {
            return Ok(None);
        };
        let constraint = VersionConstraint::parse(range_str).map_err(|e| e.to_string())?;
        let req = NpmRootRequest {
            name: target_name,
            constraint,
            optional,
        };
        let lock_dir = self.ensure_lockfile_slot(&referrer_dir, Some(project.root_dir()))?;
        self.ensure_npm_request_resolved(&req, &referrer_dir, &lock_dir, Some(&project))?;
        let state = self.npm.borrow();
        let graph = state
            .graph
            .as_ref()
            .ok_or_else(|| "internal error: npm graph not initialized".to_owned())?;
        match project
            .resolve_specifier(specifier, graph)
            .map_err(|e| e.to_string())?
        {
            ProjectResolution::NotIntercepted => Ok(None),
            ProjectResolution::NpmModule(url) => Ok(Some(url.to_string())),
            ProjectResolution::LocalFile { path, .. } => {
                let canon = std::fs::canonicalize(&path)
                    .map_err(|e| format!("cannot resolve {}: {e}", path.display()))?;
                Ok(Some(canon.to_string_lossy().into_owned()))
            }
        }
    }

    fn load_npm_module(&self, url: &Url) -> Result<vaeljs_npm::LoadedNpmModule, String> {
        let state = self.npm.borrow();
        let graph = state
            .graph
            .as_ref()
            .ok_or_else(|| format!("npm module `{url}` is not in the resolved graph"))?;
        graph.load_module_verified(url).map_err(|e| e.to_string())
    }

    fn discover_project_for_dir(
        &self,
        dir: &Path,
    ) -> Result<Option<ProjectPackageResolver>, String> {
        let Ok(canon) = std::fs::canonicalize(dir) else {
            return Ok(None);
        };
        if let Some(cached) = self.npm.borrow().projects.get(&canon) {
            return Ok(cached.clone());
        }
        let discovered = ProjectPackageResolver::discover(&canon).map_err(|e| e.to_string())?;
        self.npm
            .borrow_mut()
            .projects
            .insert(canon, discovered.clone());
        Ok(discovered)
    }

    fn ensure_lockfile_slot(
        &self,
        referrer_dir: &Path,
        project_dir: Option<&Path>,
    ) -> Result<PathBuf, String> {
        let lock_dir = project_dir.map_or_else(
            || {
                find_existing_file_dir(referrer_dir, LOCKFILE_NAME)
                    .unwrap_or_else(|| self.project_root.clone())
            },
            Path::to_path_buf,
        );
        if self.npm.borrow().lockfiles.contains_key(&lock_dir) {
            return Ok(lock_dir);
        }
        let lock_path = lock_dir.join(LOCKFILE_NAME);
        let slot = if std::fs::symlink_metadata(&lock_path).is_ok() {
            let lockfile = Lockfile::read_from_path(&lock_path).map_err(|e| e.to_string())?;
            LockfileSlot {
                lock_path,
                persist_on_change: true,
                lockfile,
            }
        } else if self.policy.frozen_lockfile {
            return Err(format!(
                "{LOCKFILE_NAME} not found at `{}` (required by --frozen-lockfile)",
                lock_path.display()
            ));
        } else {
            LockfileSlot {
                lock_path,
                persist_on_change: true,
                lockfile: Lockfile::new(),
            }
        };
        self.npm
            .borrow_mut()
            .lockfiles
            .insert(lock_dir.clone(), slot);
        Ok(lock_dir)
    }

    fn load_npmrc_for_dir(&self, project_dir: Option<&Path>) -> Result<NpmrcConfig, String> {
        let key = project_dir
            .map_or_default(|d| std::fs::canonicalize(d).unwrap_or_else(|_| d.to_path_buf()));
        if let Some(cached) = self.npm.borrow().npmrcs.get(&key) {
            return Ok(cached.clone());
        }
        let home_dir = std::env::var_os("HOME")
            .filter(|val| !val.is_empty())
            .map(PathBuf::from);
        let config = NpmrcConfig::load_for_project_with_options(
            project_dir.map(|_| key.as_path()),
            home_dir.as_deref(),
            &|name| std::env::var(name).ok(),
            false,
        )
        .map_err(|e| e.to_string())?;
        self.npm.borrow_mut().npmrcs.insert(key, config.clone());
        Ok(config)
    }

    fn cas_store(&self) -> Result<CasStore, String> {
        let root = self
            .policy
            .npm_cache_dir
            .clone()
            .or_else(|| self.policy.remote_cache_dir.clone())
            .or_else(|| RemoteOptions::new().cache_dir().map(Path::to_path_buf))
            .ok_or_else(|| {
                "no npm CAS cache directory is configured; set VAELHEARTH_CACHE_HOME, XDG_CACHE_HOME, or HOME"
                    .to_owned()
            })?;
        Ok(CasStore::new(root))
    }

    fn ensure_npm_request_resolved(
        &self,
        req: &NpmRootRequest,
        referrer_dir: &Path,
        lock_dir: &Path,
        project: Option<&ProjectPackageResolver>,
    ) -> Result<(), String> {
        let constraint_str = req.constraint.to_string();
        if self
            .npm
            .borrow()
            .graph
            .as_ref()
            .is_some_and(|g| g.root_instance_id(&req.name, &constraint_str).is_some())
        {
            return Ok(());
        }

        let npmrc_dir = project
            .map(|p| p.root_dir().to_path_buf())
            .or_else(|| find_existing_file_dir(referrer_dir, ".npmrc"))
            .unwrap_or_else(|| self.project_root.clone());
        let npmrc = self.load_npmrc_for_dir(Some(&npmrc_dir))?;
        let origin_overridden = self.policy.npm_registry_origin.is_some();
        let effective_origin = self.policy.npm_registry_origin.clone().unwrap_or_else(|| {
            if npmrc.has_explicit_default_registry() {
                npmrc.default_registry_origin().to_owned()
            } else {
                DEFAULT_REGISTRY_ORIGIN.to_owned()
            }
        });

        let cas = self.cas_store()?;
        let registry = if self.policy.offline {
            None
        } else {
            self.remote_client.as_ref().map(|client| {
                RemoteNpmRegistry::with_client_and_npmrc(
                    &effective_origin,
                    client.clone(),
                    npmrc.clone(),
                    origin_overridden,
                )
            })
        };
        let registry_ref = registry.as_ref().map(|r| r as &dyn vaeljs_npm::NpmRegistry);

        let mut requests = vec![req.clone()];
        let (sub_graph, modified) = self.run_npm_resolution_loop(
            req,
            &mut requests,
            project,
            lock_dir,
            &cas,
            registry_ref,
            &effective_origin,
            &npmrc,
            origin_overridden,
        )?;

        if modified && !self.policy.frozen_lockfile && !self.policy.offline {
            let state = self.npm.borrow();
            if let Some(slot) = state.lockfiles.get(lock_dir)
                && slot.persist_on_change
            {
                slot.lockfile
                    .write_atomic(&slot.lock_path)
                    .map_err(|e| e.to_string())?;
            }
        }

        let mut state = self.npm.borrow_mut();
        match state.graph.as_mut() {
            Some(existing) => existing.merge(sub_graph),
            None => state.graph = Some(sub_graph),
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn run_npm_resolution_loop(
        &self,
        req: &NpmRootRequest,
        requests: &mut Vec<NpmRootRequest>,
        project: Option<&ProjectPackageResolver>,
        lock_dir: &Path,
        cas: &CasStore,
        registry_ref: Option<&dyn vaeljs_npm::NpmRegistry>,
        effective_origin: &str,
        npmrc: &NpmrcConfig,
        origin_overridden: bool,
    ) -> Result<(ResolvedNpmGraph, bool), String> {
        let mut seen_peers = BTreeSet::from([req.name.clone()]);
        let max_attempts = 1 + project.map_or(0, |p| p.package_json().dependencies.len());
        let mut state = self.npm.borrow_mut();
        let slot = state
            .lockfiles
            .get_mut(lock_dir)
            .ok_or_else(|| "internal error: missing npm lockfile slot".to_owned())?;
        loop {
            match resolve_requests_with_lockfile_and_npmrc(
                requests,
                &mut slot.lockfile,
                cas,
                registry_ref,
                effective_origin,
                self.policy.frozen_lockfile,
                self.policy.offline,
                NpmLimits::default(),
                &TargetPlatform::current(),
                Some(npmrc),
                origin_overridden,
            ) {
                Ok(res) => return Ok(res),
                Err(ResolverError::MissingPeerDependency { ref peer, .. })
                    if requests.len() < max_attempts =>
                {
                    let Some(proj) = project else {
                        return Err(format!(
                            "package `{}` requires peer `{peer}`, which is missing",
                            req.name
                        ));
                    };
                    let peer_name = PackageName::parse(peer).map_err(|e| e.to_string())?;
                    if !seen_peers.insert(peer_name.clone()) {
                        return Err(format!("missing peer dependency `{peer}`"));
                    }
                    let Some((range_str, optional)) = proj.dependency_constraint(&peer_name) else {
                        return Err(format!(
                            "package `{}` requires peer `{peer}`, which is not declared in package.json",
                            req.name
                        ));
                    };
                    let constraint =
                        VersionConstraint::parse(range_str).map_err(|e| e.to_string())?;
                    requests.push(NpmRootRequest {
                        name: peer_name,
                        constraint,
                        optional,
                    });
                }
                Err(err) => return Err(err.to_string()),
            }
        }
    }
}

fn local_referrer_dir(referrer: &str, fallback_root: &Path) -> PathBuf {
    if referrer.is_empty() {
        return fallback_root.to_path_buf();
    }
    let path = if let Ok(url) = Url::parse(referrer) {
        if url.scheme() == "file" {
            url.to_file_path()
                .unwrap_or_else(|()| fallback_root.to_path_buf())
        } else {
            return fallback_root.to_path_buf();
        }
    } else {
        PathBuf::from(referrer)
    };
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map_or_else(|| fallback_root.to_path_buf(), Path::to_path_buf)
}

fn find_existing_file_dir(start_dir: &Path, file_name: &str) -> Option<PathBuf> {
    let mut current = std::fs::canonicalize(start_dir).ok()?;
    for _ in 0..MAX_DISCOVERY_DEPTH {
        if std::fs::symlink_metadata(current.join(file_name)).is_ok() {
            return Some(current);
        }
        if !current.pop() {
            break;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use vaeljs_npm::TreeFileEntry;

    use super::*;
    use crate::{VaelJsOptions, run_inline_script};

    fn seed_offline_npm_package(
        project_root: &Path,
        cas_root: &Path,
        pkg_name: &str,
        version: &str,
        files_map: &[(&str, &[u8])],
    ) {
        let cas = CasStore::new(cas_root);
        cas.ensure_layout().unwrap();
        let mut files = BTreeMap::new();
        for (rel, bytes) in files_map {
            let digest = cas.write_verified(bytes).unwrap();
            files.insert(
                (*rel).to_owned(),
                TreeFileEntry {
                    sha256: digest.sha256,
                    size: digest.size,
                },
            );
        }
        // 64 zero bytes base64-encoded = 86 'A's + "==".
        let integrity = format!("sha512-{}==", "A".repeat(86));
        let tree = vaeljs_npm::PackageTree {
            version: 1,
            integrity: integrity.clone(),
            files,
            skipped_native: Vec::new(),
            has_binding_gyp: false,
            tree_sha256: String::new(),
        };
        let tree_bytes = serde_json::to_vec(&tree).unwrap();
        let tree_sha = vaeljs_npm::sha256_hex(&tree_bytes);
        let trees_dir = cas.npm_origin_dir(DEFAULT_REGISTRY_ORIGIN).join("trees");
        std::fs::create_dir_all(&trees_dir).unwrap();
        let tree_path = trees_dir.join(format!("sha512-{}.tree", "00".repeat(64)));
        std::fs::write(&tree_path, &tree_bytes).unwrap();

        let key = format!("{pkg_name}@{version}");
        let mut lockfile = Lockfile::new();
        lockfile.specifiers.insert(key.clone(), key.clone());
        lockfile.packages.insert(
            key,
            vaeljs_npm::LockedPackage {
                version: version.to_owned(),
                integrity,
                tree_sha256: Some(tree_sha),
                tarball_url: format!(
                    "{DEFAULT_REGISTRY_ORIGIN}/{pkg_name}/-/{pkg_name}-{version}.tgz"
                ),
                dependencies: BTreeMap::new(),
            },
        );
        lockfile
            .write_atomic(&project_root.join(LOCKFILE_NAME))
            .unwrap();
    }

    #[test]
    fn github_imports_require_opt_in_and_strip_typescript_offline() {
        struct MockGithubTransport;

        impl vaeljs_remote::RemoteTransport for MockGithubTransport {
            fn get(
                &self,
                req: &vaeljs_remote::RemoteRequest<'_>,
            ) -> Result<vaeljs_remote::RemoteResponse, String> {
                let (status, body) = match req.url.as_str() {
                    "https://raw.githubusercontent.com/acme/tasks/v1.0.0/mod.ts" => (
                        200,
                        b"import { greet } from \"./helper.ts\";\nexport function runMsg(who: string): string { return greet(who); }\n".to_vec(),
                    ),
                    "https://raw.githubusercontent.com/acme/tasks/v1.0.0/helper.ts" => (
                        200,
                        b"export function greet(name: string): string { return `hi:${name}`; }\n".to_vec(),
                    ),
                    other => (404, format!("missing {other}").into_bytes()),
                };
                Ok(vaeljs_remote::RemoteResponse {
                    status,
                    location: None,
                    declared_length: Some(body.len() as u64),
                    etag: None,
                    last_modified: None,
                    cache_control: None,
                    date: None,
                    age: None,
                    body: Box::new(std::io::Cursor::new(body)),
                })
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let transport: Arc<dyn RemoteTransport> = Arc::new(MockGithubTransport);

        let script = r#"
import { runMsg } from "gh:acme/tasks@v1.0.0/mod.ts";
import { setOutput } from "vael:tasks";
setOutput("msg", runMsg("vael"));
"#;

        let denied = run_inline_script(
            "gh_denied",
            script,
            dir.path(),
            VaelJsOptions::new(dir.path()),
        )
        .unwrap_err();
        assert_eq!(denied.code, "VH603");
        assert!(denied.message.contains("--allow-github"), "{denied:?}");

        let mut opts = VaelJsOptions::new(dir.path());
        opts.module_policy = JsModulePolicy {
            allow_github: true,
            remote_cache_dir: Some(dir.path().join("remote-cache")),
            ..JsModulePolicy::default()
        };
        opts.remote_transport = Some(transport);

        let out = run_inline_script("gh_ok", script, dir.path(), opts).unwrap();
        assert_eq!(out.outputs.get("msg").map(String::as_str), Some("hi:vael"));
        assert!(
            out.loaded_external_modules
                .contains("https://raw.githubusercontent.com/acme/tasks/v1.0.0/mod.ts")
        );
    }

    #[test]
    fn npm_imports_require_opt_in_work_from_offline_cas_and_reject_node() {
        let dir = tempfile::tempdir().unwrap();
        let cas_dir = dir.path().join("cas");

        seed_offline_npm_package(
            dir.path(),
            &cas_dir,
            "acme-helper",
            "1.0.0",
            &[
                (
                    "package.json",
                    br#"{"name":"acme-helper","version":"1.0.0","type":"module","exports":"./index.js"}"#,
                ),
                ("index.js", b"export function answer() { return 'from-cas'; }\n"),
            ],
        );

        let script = r#"
import { answer } from "npm:acme-helper@1.0.0";
import { setOutput } from "vael:tasks";
setOutput("ans", answer());
"#;

        let denied = run_inline_script(
            "npm_denied",
            script,
            dir.path(),
            VaelJsOptions::new(dir.path()),
        )
        .unwrap_err();
        assert_eq!(denied.code, "VH603");
        assert!(denied.message.contains("--allow-npm"), "{denied:?}");

        let mut opts = VaelJsOptions::new(dir.path());
        opts.module_policy = JsModulePolicy {
            allow_npm: true,
            offline: true,
            frozen_lockfile: true,
            npm_cache_dir: Some(cas_dir.clone()),
            ..JsModulePolicy::default()
        };
        let out = run_inline_script("npm_ok", script, dir.path(), opts).unwrap();
        assert_eq!(out.outputs.get("ans").map(String::as_str), Some("from-cas"));
        assert!(
            out.loaded_external_modules
                .iter()
                .any(|u| u.starts_with("npm://"))
        );

        let bad_dir = tempfile::tempdir().unwrap();
        seed_offline_npm_package(
            bad_dir.path(),
            &cas_dir,
            "node-user",
            "1.0.0",
            &[
                (
                    "package.json",
                    br#"{"name":"node-user","version":"1.0.0","type":"module","exports":"./index.js"}"#,
                ),
                (
                    "index.js",
                    b"import fs from 'node:fs';\nexport const x = Boolean(fs);\n",
                ),
            ],
        );
        let mut node_opts = VaelJsOptions::new(bad_dir.path());
        node_opts.module_policy = JsModulePolicy {
            allow_npm: true,
            offline: true,
            npm_cache_dir: Some(cas_dir),
            ..JsModulePolicy::default()
        };
        let node_err = run_inline_script(
            "npm_node",
            "import { x } from 'npm:node-user@1.0.0'; console.log(x);",
            bad_dir.path(),
            node_opts,
        )
        .unwrap_err();
        assert_eq!(node_err.code, "VH603");
        assert!(
            node_err
                .message
                .contains("node:* compatibility modules are disabled"),
            "{node_err:?}"
        );
    }
}
