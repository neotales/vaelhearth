//! Project loading, local overlay composition, and content-addressed
//! `.vaelenv.ts` declarative evaluation caching.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use vaelhearth_config::{
    ConfigFormat, DiscoveredProject, discover_local_overlay, discover_project_entry,
    merge_projects, parse_static_file, resolve_explicit_entry,
};
use vaelhearth_core::{DEFAULT_CONTEXT, Diagnostic, DiagnosticCategory, FORMAT_VERSION, Project};
use vaelhearth_js::{JsModulePolicy, VaelJsOptions, eval_config_file};

use crate::module_policy::{JsModulePolicyOverrides, resolve_js_module_policy};

/// A fully loaded and composed project manifest ready for planning or execution.
#[derive(Clone, Debug)]
pub struct LoadedProject {
    pub discovered: DiscoveredProject,
    pub project: Project,
    pub cache_hit: bool,
}

/// Revision of the JS evaluator's ingestion semantics baked into cached
/// evaluations.
///
/// Cache validity depends on more than the project format version and
/// input hashes: when evaluator semantics change (e.g. the portable
/// `vael:env` ingestion rules), evaluations cached by older semantics
/// must never be served again for unchanged inputs. Bump this whenever
/// `eval_config_file` semantics change incompatibly. Revision 1 is the
/// first revisioned semantics (portable `vael:env` adapter); manifests
/// written before this field existed deserialize as revision 0 and are
/// always invalid, and the cache file key also derives from the
/// revision so pre-revision cache files are not even looked up.
pub(crate) const EVAL_SEMANTICS_REVISION: u32 = 1;

#[derive(Serialize, Deserialize)]
struct CachedEvalManifest {
    schema_version: u32,
    /// Evaluator semantics revision; absent in pre-revision manifests.
    #[serde(default)]
    evaluator_revision: u32,
    os: String,
    arch: String,
    context: String,
    #[serde(default)]
    allow_npm: bool,
    #[serde(default)]
    allow_github: bool,
    inputs: BTreeMap<String, String>,
    project: Project,
}

/// Returns the root directory for `.vaelenv.ts` static evaluation caches.
#[must_use]
pub fn eval_cache_dir() -> PathBuf {
    let base = std::env::var_os("VAELHEARTH_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_CACHE_HOME").map(|p| PathBuf::from(p).join("vaelhearth")))
        .or_else(|| {
            std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".cache").join("vaelhearth"))
        })
        .unwrap_or_else(|| std::env::temp_dir().join("vaelhearth-cache"));
    base.join("eval")
}

/// Summary of cached `.vaelenv.ts` evaluation files.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct EvalCacheStatus {
    pub dir: String,
    pub entries: usize,
    pub total_bytes: u64,
}

/// Returns count and size of cached `.vaelenv.ts` manifests.
#[must_use]
pub fn eval_cache_status(cache_dir: Option<&Path>) -> EvalCacheStatus {
    let dir = cache_dir.map_or_else(eval_cache_dir, Path::to_path_buf);
    let mut entries = 0usize;
    let mut total_bytes = 0u64;
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for item in rd.flatten() {
            let path = item.path();
            if path.extension().and_then(|e| e.to_str()) == Some("json") {
                entries += 1;
                if let Ok(meta) = item.metadata() {
                    total_bytes += meta.len();
                }
            }
        }
    }
    EvalCacheStatus {
        dir: dir.to_string_lossy().into_owned(),
        entries,
        total_bytes,
    }
}

/// Removes all cached `.vaelenv.ts` evaluation entries.
///
/// # Errors
///
/// Returns a runtime diagnostic if deletion fails.
pub fn clear_eval_cache(cache_dir: Option<&Path>) -> Result<usize, Diagnostic> {
    let dir = cache_dir.map_or_else(eval_cache_dir, Path::to_path_buf);
    if !dir.exists() {
        return Ok(0);
    }
    let mut removed = 0usize;
    let rd = std::fs::read_dir(&dir).map_err(|err| {
        Diagnostic::new(
            DiagnosticCategory::Runtime,
            "VH620",
            format!("failed to read cache directory {}: {err}", dir.display()),
        )
    })?;
    for item in rd.flatten() {
        let path = item.path();
        if path.extension().and_then(|e| e.to_str()) == Some("json") {
            std::fs::remove_file(&path).map_err(|err| {
                Diagnostic::new(
                    DiagnosticCategory::Runtime,
                    "VH620",
                    format!("failed to remove cache entry {}: {err}", path.display()),
                )
            })?;
            removed += 1;
        }
    }
    Ok(removed)
}

/// Discovers, loads (using static cache for `.vaelenv.ts` when valid), and merges local overlays.
///
/// # Errors
///
/// Returns diagnostics on missing projects, parse/JS evaluation failures, or overlay traversal errors.
pub fn load_project(
    explicit_path: Option<&Path>,
    start_dir: &Path,
    context: Option<&str>,
    use_cache: bool,
    cache_dir_override: Option<&Path>,
) -> Result<LoadedProject, Diagnostic> {
    load_project_with_policy(
        explicit_path,
        start_dir,
        context,
        use_cache,
        cache_dir_override,
        None,
    )
}

/// Discovers, loads, and merges local overlays while applying explicit JS module policy overrides.
///
/// # Errors
///
/// Returns diagnostics on missing projects, parse/JS evaluation failures, or overlay traversal errors.
pub fn load_project_with_policy(
    explicit_path: Option<&Path>,
    start_dir: &Path,
    context: Option<&str>,
    use_cache: bool,
    cache_dir_override: Option<&Path>,
    policy_overrides: Option<&JsModulePolicyOverrides>,
) -> Result<LoadedProject, Diagnostic> {
    let env_project = std::env::var_os("VAELHEARTH_PROJECT").map(PathBuf::from);
    let discovered = if let Some(path) = explicit_path {
        resolve_explicit_entry(path)?
    } else if let Some(path) = env_project.as_deref() {
        resolve_explicit_entry(path)?
    } else {
        discover_project_entry(start_dir)?
    };

    let active_ctx = context
        .map(str::to_owned)
        .or_else(|| std::env::var("VAELHEARTH_CONTEXT").ok())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_CONTEXT.to_owned());

    let module_policy = resolve_js_module_policy(
        Some(&discovered.root),
        policy_overrides.unwrap_or(&JsModulePolicyOverrides::default()),
    );

    let (mut project, cache_hit) = match discovered.format {
        ConfigFormat::ScriptTs | ConfigFormat::ScriptJs => load_ts_with_cache(
            &discovered,
            &active_ctx,
            use_cache,
            cache_dir_override,
            &module_policy,
        )?,
        _ => (parse_static_file(&discovered.entry)?, false),
    };

    if let Some(overlay_path) = discover_local_overlay(&discovered.root)? {
        let overlay = parse_static_file(&overlay_path)?;
        project = merge_projects(project, overlay);
    }

    Ok(LoadedProject {
        discovered,
        project,
        cache_hit,
    })
}

fn load_ts_with_cache(
    discovered: &DiscoveredProject,
    active_ctx: &str,
    use_cache: bool,
    cache_dir_override: Option<&Path>,
    module_policy: &JsModulePolicy,
) -> Result<(Project, bool), Diagnostic> {
    let cache_dir = cache_dir_override.map_or_else(eval_cache_dir, Path::to_path_buf);
    let cache_file = cache_path_for_entry(&cache_dir, &discovered.entry, active_ctx, module_policy);

    if use_cache
        && cache_file.is_file()
        && let Ok(raw) = std::fs::read_to_string(&cache_file)
        && let Ok(cached) = serde_json::from_str::<CachedEvalManifest>(&raw)
        && is_cache_valid(&cached, active_ctx, module_policy)
    {
        return Ok((cached.project, true));
    }

    let mut js_opts = VaelJsOptions::new(&discovered.root);
    active_ctx.clone_into(&mut js_opts.active_context);
    js_opts.module_policy = module_policy.clone();
    let evaluated = eval_config_file(&discovered.entry, js_opts)?;

    if use_cache
        && evaluated.loaded_external_modules.is_empty()
        && let Ok(inputs) = hash_files(evaluated.loaded_files.iter().map(PathBuf::as_path))
    {
        let record = CachedEvalManifest {
            schema_version: FORMAT_VERSION,
            evaluator_revision: EVAL_SEMANTICS_REVISION,
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            context: active_ctx.to_owned(),
            allow_npm: module_policy.allow_npm,
            allow_github: module_policy.allow_github,
            inputs,
            project: evaluated.project.clone(),
        };
        if std::fs::create_dir_all(&cache_dir).is_ok()
            && let Ok(json) = serde_json::to_string_pretty(&record)
        {
            let _ = std::fs::write(&cache_file, json);
        }
    }

    Ok((evaluated.project, false))
}

fn cache_path_for_entry(
    cache_dir: &Path,
    entry: &Path,
    active_ctx: &str,
    module_policy: &JsModulePolicy,
) -> PathBuf {
    let canon = std::fs::canonicalize(entry).unwrap_or_else(|_| entry.to_path_buf());
    let mut hasher = Sha256::new();
    hasher.update(canon.to_string_lossy().as_bytes());
    hasher.update(b"|");
    hasher.update(std::env::consts::OS.as_bytes());
    hasher.update(b"|");
    hasher.update(std::env::consts::ARCH.as_bytes());
    hasher.update(b"|");
    hasher.update(active_ctx.as_bytes());
    hasher.update(b"|");
    hasher.update(EVAL_SEMANTICS_REVISION.to_le_bytes());
    hasher.update(b"|");
    hasher.update([
        u8::from(module_policy.allow_npm),
        u8::from(module_policy.allow_github),
    ]);
    let key = hex::encode(hasher.finalize());
    cache_dir.join(format!("{key}.json"))
}

fn hash_files<'a>(
    paths: impl Iterator<Item = &'a Path>,
) -> std::io::Result<BTreeMap<String, String>> {
    let mut out = BTreeMap::new();
    for p in paths {
        let bytes = std::fs::read(p)?;
        let digest = hex::encode(Sha256::digest(&bytes));
        out.insert(p.to_string_lossy().into_owned(), digest);
    }
    Ok(out)
}

fn is_cache_valid(
    cached: &CachedEvalManifest,
    active_ctx: &str,
    module_policy: &JsModulePolicy,
) -> bool {
    if cached.schema_version != FORMAT_VERSION
        || cached.evaluator_revision != EVAL_SEMANTICS_REVISION
        || cached.os != std::env::consts::OS
        || cached.arch != std::env::consts::ARCH
        || cached.context != active_ctx
        || cached.allow_npm != module_policy.allow_npm
        || cached.allow_github != module_policy.allow_github
        || cached.inputs.is_empty()
    {
        return false;
    }
    for (path_str, expected_hash) in &cached.inputs {
        let Ok(bytes) = std::fs::read(path_str) else {
            return false;
        };
        let actual = hex::encode(Sha256::digest(&bytes));
        if &actual != expected_hash {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use vaelhearth_core::{EnvironmentEntry, SourceSpan};

    fn stale_project() -> Project {
        Project {
            format_version: FORMAT_VERSION,
            environment: vec![
                EnvironmentEntry {
                    key: "CURRENT".to_owned(),
                    value: "stale-cached".to_owned(),
                    source: SourceSpan::new("vaelenv.ts", 1, 1),
                    secret: false,
                },
                EnvironmentEntry {
                    key: "STALE_ONLY".to_owned(),
                    value: "must-not-serve".to_owned(),
                    source: SourceSpan::new("vaelenv.ts", 1, 1),
                    secret: false,
                },
            ],
            ..Project::default()
        }
    }

    #[test]
    fn pre_revision_manifest_deserializes_as_revision_zero_and_is_invalid() {
        // A manifest written before evaluator_revision existed has no
        // such field; it must deserialize (serde default) and be rejected.
        let dir = tempfile::tempdir().unwrap();
        let entry = dir.path().join("vaelenv.ts");
        std::fs::write(&entry, "export default { env: { CURRENT: \"fresh\" } };\n").unwrap();
        let canonical = std::fs::canonicalize(&entry).unwrap();
        let inputs = hash_files(std::iter::once(canonical.as_path())).unwrap();
        let policy =
            resolve_js_module_policy(Some(dir.path()), &JsModulePolicyOverrides::default());

        let old_style = serde_json::json!({
            "schema_version": FORMAT_VERSION,
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "context": "default",
            "allow_npm": policy.allow_npm,
            "allow_github": policy.allow_github,
            "inputs": inputs,
            "project": stale_project(),
        })
        .to_string();
        let cached: CachedEvalManifest = serde_json::from_str(&old_style).unwrap();
        assert_eq!(cached.evaluator_revision, 0);
        assert!(!is_cache_valid(&cached, "default", &policy));
    }

    #[test]
    fn old_revision_cache_is_not_served_after_upgrade() {
        // Upgrade regression: a cache record from pre-revision evaluator
        // semantics (revision 0) with otherwise-valid inputs/schema/
        // policy must be bypassed; the project is re-evaluated and the
        // cache rewritten at the current revision.
        let dir = tempfile::tempdir().unwrap();
        let cache_dir = tempfile::tempdir().unwrap();
        let entry = dir.path().join("vaelenv.ts");
        std::fs::write(&entry, "export default { env: { CURRENT: \"fresh\" } };\n").unwrap();

        let policy =
            resolve_js_module_policy(Some(dir.path()), &JsModulePolicyOverrides::default());
        let canonical = std::fs::canonicalize(&entry).unwrap();
        let inputs = hash_files(std::iter::once(canonical.as_path())).unwrap();
        let stale = CachedEvalManifest {
            schema_version: FORMAT_VERSION,
            evaluator_revision: 0,
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            context: "default".to_owned(),
            allow_npm: policy.allow_npm,
            allow_github: policy.allow_github,
            inputs,
            project: stale_project(),
        };
        let cache_file = cache_path_for_entry(cache_dir.path(), &entry, "default", &policy);
        std::fs::write(&cache_file, serde_json::to_string_pretty(&stale).unwrap()).unwrap();

        let loaded = load_project(
            Some(&entry),
            dir.path(),
            Some("default"),
            true,
            Some(cache_dir.path()),
        )
        .expect("project must re-evaluate when the cached revision is stale");
        assert!(!loaded.cache_hit);
        let current = loaded
            .project
            .environment
            .iter()
            .find(|e| e.key == "CURRENT")
            .expect("current env present");
        assert_eq!(current.value, "fresh");
        assert!(
            loaded
                .project
                .environment
                .iter()
                .all(|e| e.key != "STALE_ONLY"),
            "stale cached project must never be served after upgrade"
        );

        // The rewritten record is at the current revision and now hits.
        let rewritten: CachedEvalManifest =
            serde_json::from_str(&std::fs::read_to_string(&cache_file).unwrap()).unwrap();
        assert_eq!(rewritten.evaluator_revision, EVAL_SEMANTICS_REVISION);
        let reloaded = load_project(
            Some(&entry),
            dir.path(),
            Some("default"),
            true,
            Some(cache_dir.path()),
        )
        .expect("project must load from the rewritten cache");
        assert!(reloaded.cache_hit);
    }
}
