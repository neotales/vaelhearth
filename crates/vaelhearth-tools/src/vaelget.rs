//! In-process Vaelget shared store (`~/.local/share/vael/` / `$VAEL_DATA_HOME`)
//! and trusted project `state.sqlite` environment resolver.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use vaelget_config::{PlatformEnvBases, PlatformRoots};
use vaelget_core::{CoreError, InstallScope, PackageId, TargetOs};
use vaelget_env::{ResolvedEnv, resolve_project_env_with_env, verify_no_symlinks_from_anchor};
use vaelhearth_core::{Diagnostic, DiagnosticCategory};

/// Returns the compiled [`TargetOs`] matching the active host platform.
#[must_use]
pub const fn current_target_os() -> TargetOs {
    if cfg!(windows) {
        TargetOs::Windows
    } else if cfg!(target_os = "macos") {
        TargetOs::Macos
    } else {
        TargetOs::Linux
    }
}

/// Active or installed Vaelget package status read from project `state.sqlite`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VaelgetPackageStatus {
    pub id: String,
    pub version: String,
    pub source: String,
    pub manifest_sha256: String,
    pub install_dir: String,
    pub binaries: Vec<String>,
    pub active: bool,
}

struct ProjectStateDb {
    os: TargetOs,
    bases: PlatformEnvBases,
    abs_root: PathBuf,
    db_path: PathBuf,
    store: vaelget_state::StateStore,
}

fn open_project_state_db(
    project_root: &Path,
    base_env: &BTreeMap<String, String>,
) -> Result<Option<ProjectStateDb>, Diagnostic> {
    let os = current_target_os();
    let bases = platform_env_bases_from_map(base_env);

    let vael_data_home = match PlatformRoots::vael_data_home(os, &bases, None) {
        Ok(dir) => dir,
        Err(err) => {
            if bases.vael_data_home.is_none()
                && bases.xdg_data_home.is_none()
                && bases.home.is_none()
                && bases.user_profile.is_none()
                && bases.local_app_data.is_none()
            {
                return Ok(None);
            }
            return Err(map_core_error(DiagnosticCategory::Tool, "VH650", &err));
        }
    };

    let abs_root = if project_root.is_absolute() {
        project_root.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|err| {
                Diagnostic::new(
                    DiagnosticCategory::Tool,
                    "VH650",
                    format!("failed to resolve current directory: {err}"),
                )
            })?
            .join(project_root)
    };

    let db_path = PlatformRoots::vaelget_state_db_path_with_project(
        InstallScope::Project,
        os,
        &bases,
        None,
        Some(&abs_root),
    )
    .map_err(|err| map_core_error(DiagnosticCategory::Tool, "VH650", &err))?;

    verify_no_symlinks_from_anchor(&vael_data_home, &db_path)
        .map_err(|err| map_core_error(DiagnosticCategory::Trust, "VH504", &err))?;

    match std::fs::symlink_metadata(&db_path) {
        Ok(meta) => {
            if !meta.file_type().is_file() {
                return Err(Diagnostic::new(
                    DiagnosticCategory::Trust,
                    "VH504",
                    format!(
                        "refusing non-regular Vaelget state database at {}",
                        db_path.display()
                    ),
                ));
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(None);
        }
        Err(err) => {
            return Err(Diagnostic::new(
                DiagnosticCategory::Tool,
                "VH650",
                format!("failed to inspect {}: {err}", db_path.display()),
            ));
        }
    }

    let store = vaelget_state::StateStore::open_read_only(&db_path).map_err(|err| {
        Diagnostic::new(
            DiagnosticCategory::Tool,
            "VH650",
            format!("failed to open {}: {err}", db_path.display()),
        )
    })?;

    Ok(Some(ProjectStateDb {
        os,
        bases,
        abs_root,
        db_path,
        store,
    }))
}

/// Inspects Vaelget's project-scoped `state.sqlite` for an installed package matching `id`
/// (and optional `expected_version`).
///
/// Returns `Ok(None)` when no Vaelget state database exists or the package is not recorded.
///
/// # Errors
///
/// Returns a [`Diagnostic`] if symlink verification fails or `state.sqlite` is corrupt.
pub fn inspect_vaelget_project_package(
    project_root: &Path,
    id: &str,
    expected_version: Option<&str>,
    base_env: &BTreeMap<String, String>,
) -> Result<Option<VaelgetPackageStatus>, Diagnostic> {
    let Some(db) = open_project_state_db(project_root, base_env)? else {
        return Ok(None);
    };
    let Ok(package_id) = PackageId::new(id) else {
        return Ok(None);
    };
    let map_err = |err: CoreError| {
        Diagnostic::new(
            DiagnosticCategory::Tool,
            "VH650",
            format!(
                "failed to query installed_versions in {}: {err}",
                db.db_path.display()
            ),
        )
    };
    let want_ver = expected_version.filter(|v| *v != "latest" && *v != "*");
    let version = if let Some(want) = want_ver {
        db.store
            .get_version(&package_id, want, InstallScope::Project)
            .map_err(map_err)?
    } else {
        let versions = db
            .store
            .list_versions(Some(&package_id), Some(InstallScope::Project))
            .map_err(map_err)?;
        versions
            .iter()
            .rfind(|v| v.active)
            .or_else(|| versions.last())
            .cloned()
    };
    Ok(version.map(|v| VaelgetPackageStatus {
        id: v.id,
        version: v.version,
        source: v.source,
        manifest_sha256: v.manifest_sha256,
        install_dir: v.install_dir,
        binaries: v.bins,
        active: v.active,
    }))
}

/// Resolves Vaelget's active project-scoped `PATH` additions and managed environment
/// variable operations from `<vael_data_home>/projects/<key>/state.sqlite` against `base_env`.
///
/// Trust boundary:
/// - If `<vael_data_home>` or `<vael_data_home>/projects/<key>/state.sqlite` does not exist,
///   returns an empty [`ResolvedEnv`] (zero packages/variables activated).
/// - Fails closed on any symlink or reparse point from `<vael_data_home>` down to `state.sqlite`
///   or any active `<version_dir>/{bin,env}` directory, malformed metadata, or blocked env key.
///
/// # Errors
///
/// Returns a [`Diagnostic`] if symlink verification fails, `state.sqlite` is unreadable or
/// corrupt, or Vaelget environment resolution rejects tampered/blocked metadata.
pub fn resolve_vaelget_project_env(
    project_root: &Path,
    base_env: &BTreeMap<String, String>,
) -> Result<ResolvedEnv, Diagnostic> {
    let Some(db) = open_project_state_db(project_root, base_env)? else {
        return Ok(ResolvedEnv::default());
    };

    resolve_project_env_with_env(
        &db.store,
        db.os,
        &db.bases,
        None,
        Some(&db.abs_root),
        base_env,
    )
    .map_err(|err| map_core_error(DiagnosticCategory::Trust, "VH504", &err))
}

fn map_core_error(category: DiagnosticCategory, code: &str, err: &CoreError) -> Diagnostic {
    Diagnostic::new(category, code, err.to_string())
}

fn lookup_env<'a>(base_env: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    if let Some(val) = base_env.get(key) {
        return Some(val.as_str());
    }
    if cfg!(windows) {
        return base_env
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str());
    }
    None
}

fn non_empty_path(base_env: &BTreeMap<String, String>, key: &str) -> Option<PathBuf> {
    lookup_env(base_env, key)
        .filter(|val| !val.is_empty())
        .map(PathBuf::from)
}

fn abs_env_path(base_env: &BTreeMap<String, String>, key: &str) -> Option<PathBuf> {
    non_empty_path(base_env, key).filter(|p| p.is_absolute())
}

fn abs_env_path_list(base_env: &BTreeMap<String, String>, key: &str) -> Option<Vec<PathBuf>> {
    let raw = lookup_env(base_env, key)?;
    let list: Vec<PathBuf> = std::env::split_paths(raw)
        .filter(|p| !p.as_os_str().is_empty() && p.is_absolute())
        .collect();
    (!list.is_empty()).then_some(list)
}

fn platform_env_bases_from_map(base_env: &BTreeMap<String, String>) -> PlatformEnvBases {
    PlatformEnvBases {
        vael_data_home: abs_env_path(base_env, "VAEL_DATA_HOME"),
        home: abs_env_path(base_env, "HOME").or_else(|| non_empty_path(base_env, "HOME")),
        xdg_data_home: abs_env_path(base_env, "XDG_DATA_HOME"),
        xdg_config_home: abs_env_path(base_env, "XDG_CONFIG_HOME"),
        xdg_cache_home: abs_env_path(base_env, "XDG_CACHE_HOME"),
        xdg_state_home: abs_env_path(base_env, "XDG_STATE_HOME"),
        xdg_runtime_dir: abs_env_path(base_env, "XDG_RUNTIME_DIR"),
        xdg_desktop_dir: abs_env_path(base_env, "XDG_DESKTOP_DIR"),
        xdg_data_dirs: abs_env_path_list(base_env, "XDG_DATA_DIRS"),
        xdg_config_dirs: abs_env_path_list(base_env, "XDG_CONFIG_DIRS"),
        local_app_data: non_empty_path(base_env, "LOCALAPPDATA"),
        app_data: non_empty_path(base_env, "APPDATA"),
        program_data: non_empty_path(base_env, "PROGRAMDATA"),
        user_profile: non_empty_path(base_env, "USERPROFILE"),
        windir: non_empty_path(base_env, "WINDIR")
            .or_else(|| non_empty_path(base_env, "SYSTEMROOT")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vaelget_config::project_storage_key;

    struct TestVersionSpec<'a> {
        id: &'a str,
        version: &'a str,
        active: bool,
        bins: &'a [&'a str],
        env_records: serde_json::Value,
    }

    fn setup_project_store(
        vael_data_home: &Path,
        project_root: &Path,
        versions: &[TestVersionSpec<'_>],
    ) {
        use vaelget_core::{InstallJournal, InstalledVersion};

        let key = project_storage_key(project_root).unwrap();
        let project_state_dir = vael_data_home.join("projects").join(&key);
        std::fs::create_dir_all(&project_state_dir).unwrap();
        let db_path = project_state_dir.join("state.sqlite");
        let mut store = vaelget_state::StateStore::open(&db_path).unwrap();

        for ver in versions {
            let package_id = PackageId::new(ver.id).unwrap();
            let install_dir = vael_data_home
                .join("installs")
                .join("vpkg")
                .join(package_id.scope())
                .join(package_id.name())
                .join(ver.version);
            let bin_dir = install_dir.join("bin");
            let app_bin_dir = install_dir.join("app").join("bin");
            let env_dir = install_dir.join("env");
            std::fs::create_dir_all(&bin_dir).unwrap();
            std::fs::create_dir_all(&app_bin_dir).unwrap();
            std::fs::create_dir_all(&env_dir).unwrap();
            std::fs::write(
                env_dir.join(format!("vaelget-{}.json", package_id.file_slug())),
                serde_json::to_vec_pretty(&ver.env_records).unwrap(),
            )
            .unwrap();

            InstallJournal::record_version(
                &mut store,
                &InstalledVersion {
                    id: ver.id.to_owned(),
                    version: ver.version.to_owned(),
                    scope: InstallScope::Project,
                    kind: "package".to_owned(),
                    source: "local".to_owned(),
                    manifest_sha256: "deadbeef".to_owned(),
                    install_dir: install_dir.to_string_lossy().into_owned(),
                    bins: ver.bins.iter().map(|b| (*b).to_owned()).collect(),
                    active: ver.active,
                    installed_at: "1700000000".to_owned(),
                },
                &[],
            )
            .unwrap();
        }
    }

    #[test]
    fn missing_state_db_returns_empty_env() {
        let vael_home = tempfile::tempdir().unwrap();
        let proj = tempfile::tempdir().unwrap();
        let base_env = BTreeMap::from([(
            "VAEL_DATA_HOME".to_owned(),
            vael_home.path().to_string_lossy().into_owned(),
        )]);

        let resolved = resolve_vaelget_project_env(proj.path(), &base_env).unwrap();
        assert_eq!(resolved.path_entries, Vec::<PathBuf>::new());
        assert_eq!(resolved.env_ops.len(), 0);
        assert_eq!(resolved.env, BTreeMap::new());
    }

    #[test]
    fn resolves_active_project_versions_env_ops_and_path_entries() {
        let vael_home = tempfile::tempdir().unwrap();
        let proj = tempfile::tempdir().unwrap();
        let inactive_dir_env = serde_json::json!([
            { "key": "SHOULD_NOT_LOAD", "value": "inactive" }
        ]);
        let active_install = vael_home.path().join("installs/vpkg/adoptium/jdk/21.0.0");
        let active_env = serde_json::json!([
            { "path": active_install.join("app/bin").to_string_lossy().as_ref() },
            { "key": "JAVA_HOME", "root_env": "JDK_ROOT_HINT", "op": "set" },
            { "key": "JAVA_HOME", "value": "/fallback/jdk", "op": "default" },
            { "key": "SKIP_WHITESPACE_ROOT", "root_env": "WS_ENV", "rel_path": "sub", "op": "set" },
            { "key": "SYS_JOINED", "root_system": true, "rel_path": "opt/sdk", "op": "set" },
            { "key": "PKG_CONFIG_PATH", "value": "/vpkg/lib/pkgconfig", "op": "prepend_path" },
            { "key": "MANPATH", "value": "/vpkg/share/man", "op": "append_path" },
            { "key": "EXISTING_DEFAULT", "value": "should_not_overwrite", "op": "default" },
            { "key": "PROJECT_CACHE", "value": format!("{}/.cache", proj.path().display()), "op": "set" },
            { "key": "OVERRIDE_ME", "value": "from_vpkg", "op": "set" }
        ]);

        setup_project_store(
            vael_home.path(),
            proj.path(),
            &[
                TestVersionSpec {
                    id: "adoptium/jdk",
                    version: "17.0.0",
                    active: false,
                    bins: &["java"],
                    env_records: inactive_dir_env,
                },
                TestVersionSpec {
                    id: "adoptium/jdk",
                    version: "21.0.0",
                    active: true,
                    bins: &["java"],
                    env_records: active_env,
                },
            ],
        );

        let base_env = BTreeMap::from([
            (
                "VAEL_DATA_HOME".to_owned(),
                vael_home.path().to_string_lossy().into_owned(),
            ),
            ("PKG_CONFIG_PATH".to_owned(), "/host/pkgconfig".to_owned()),
            ("MANPATH".to_owned(), "/host/man".to_owned()),
            ("WS_ENV".to_owned(), "   \t  ".to_owned()),
            ("EXISTING_DEFAULT".to_owned(), "keep_me".to_owned()),
            ("OVERRIDE_ME".to_owned(), "host_val".to_owned()),
        ]);

        let resolved = resolve_vaelget_project_env(proj.path(), &base_env).unwrap();
        assert!(resolved.path_entries.contains(&active_install.join("bin")));
        assert!(
            resolved
                .path_entries
                .contains(&active_install.join("app/bin"))
        );

        let delta = resolved.apply_to_env(&base_env, current_target_os());
        assert_eq!(
            delta.get("JAVA_HOME").map(String::as_str),
            Some("/fallback/jdk")
        );
        let sep = if cfg!(windows) { ";" } else { ":" };
        assert_eq!(
            delta.get("PKG_CONFIG_PATH").map(String::as_str),
            Some(format!("/vpkg/lib/pkgconfig{sep}/host/pkgconfig").as_str())
        );
        assert_eq!(
            delta.get("MANPATH").map(String::as_str),
            Some(format!("/host/man{sep}/vpkg/share/man").as_str())
        );
        assert!(!delta.contains_key("SKIP_WHITESPACE_ROOT"));
        assert!(delta.contains_key("SYS_JOINED"));
        assert!(!delta.contains_key("EXISTING_DEFAULT"));
        assert!(!delta.contains_key("SHOULD_NOT_LOAD"));
        assert_eq!(
            delta.get("OVERRIDE_ME").map(String::as_str),
            Some("from_vpkg")
        );
        assert_eq!(
            delta.get("PROJECT_CACHE").map(String::as_str),
            Some(format!("{}/.cache", proj.path().display()).as_str())
        );
    }

    #[test]
    fn rejects_blocked_env_key_and_symlinked_state_db() {
        let vael_home = tempfile::tempdir().unwrap();
        let proj = tempfile::tempdir().unwrap();
        setup_project_store(
            vael_home.path(),
            proj.path(),
            &[TestVersionSpec {
                id: "evil/pkg",
                version: "1.0.0",
                active: true,
                bins: &[],
                env_records: serde_json::json!([
                    { "key": "LD_PRELOAD", "value": "/tmp/evil.so", "op": "set" }
                ]),
            }],
        );
        let base_env = BTreeMap::from([(
            "VAEL_DATA_HOME".to_owned(),
            vael_home.path().to_string_lossy().into_owned(),
        )]);
        let err = resolve_vaelget_project_env(proj.path(), &base_env)
            .expect_err("blocked env key LD_PRELOAD must fail closed");
        assert_eq!(err.category, DiagnosticCategory::Trust);

        #[cfg(unix)]
        {
            let vael_home2 = tempfile::tempdir().unwrap();
            let proj2 = tempfile::tempdir().unwrap();
            let key = project_storage_key(proj2.path()).unwrap();
            let state_dir = vael_home2.path().join("projects").join(&key);
            std::fs::create_dir_all(&state_dir).unwrap();
            let outside_db = vael_home.path().join("outside.sqlite");
            std::fs::write(&outside_db, b"").unwrap();
            std::os::unix::fs::symlink(&outside_db, state_dir.join("state.sqlite")).unwrap();
            let base2 = BTreeMap::from([(
                "VAEL_DATA_HOME".to_owned(),
                vael_home2.path().to_string_lossy().into_owned(),
            )]);
            let sym_err = resolve_vaelget_project_env(proj2.path(), &base2)
                .expect_err("symlinked state.sqlite must fail closed");
            assert_eq!(sym_err.code, "VH504");
        }
    }
}
