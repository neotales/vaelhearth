//! Project entry point and bounded local overlay discovery.
//!
//! Discovery probes candidates only; it never authorizes reading or
//! executing a file. The ordered search table, link policy (file links
//! followed, as before), explicit-path resolution and the private
//! `.local` overlay handling all stay Vaelhearth-owned. The shared
//! `vaelenv` crate supplies the validated ordered-table probing: its
//! `probe_regular_file_following_links` matches the previous `is_file`
//! behaviour for hits, and a non-`NotFound` probe error stops the
//! search instead of being silently skipped (the deliberate change
//! documented in the host-adapter contract; surfaced as VH102).
//!
//! Compatibility note (VH102): before shared discovery, metadata
//! failures were silently skipped for every spelling. Now a probe
//! error fails discovery consistently for absolute and relative
//! directories alike — relative inputs are absolutized lexically
//! against the current directory for probing only, while returned
//! `root`/`entry` paths keep the caller's original spelling exactly.
//! Only if the current directory itself cannot be determined does
//! search fall back to the pre-adapter `is_file` scan.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use vaelenv::{EntryNames, Format as VaelFormat, probe_regular_file_following_links};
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

/// Maps a shared-discovery format onto Vaelhearth's config format.
///
/// Vaelhearth's table has no VTS/VJS entries (those stay out until a
/// documented opt-in with loader tests) and no portable auto-discovery
/// of MJS (MJS stays explicit-file only via [`ConfigFormat::from_path`]).
const fn config_format(format: VaelFormat) -> ConfigFormat {
    match format {
        // VTS/VJS are not present in the Vaelhearth table below; they are
        // grouped here only so the mapping stays exhaustive and total.
        VaelFormat::Ts | VaelFormat::Mts | VaelFormat::Vts => ConfigFormat::ScriptTs,
        VaelFormat::Js | VaelFormat::Mjs | VaelFormat::Vjs => ConfigFormat::ScriptJs,
        VaelFormat::Yaml | VaelFormat::Yml => ConfigFormat::Yaml,
        VaelFormat::Toml => ConfigFormat::Toml,
        VaelFormat::Json => ConfigFormat::Json,
        VaelFormat::Jsonc => ConfigFormat::Jsonc,
        VaelFormat::Dotenv => ConfigFormat::Dotenv,
    }
}

/// The Vaelhearth discovery table as a validated shared [`EntryNames`].
///
/// The names and order are exactly [`ENTRY_FILENAMES`]: TS, MTS, JS,
/// YAML/YML (visible pair first), TOML, JSON/JSONC, then bare
/// `.vaelenv`. Pinned by tests against [`ENTRY_FILENAMES`].
fn hearth_entry_names() -> &'static EntryNames {
    static NAMES: OnceLock<EntryNames> = OnceLock::new();
    NAMES.get_or_init(|| {
        EntryNames::new([
            ("vaelenv.ts", VaelFormat::Ts),
            (".vaelenv.ts", VaelFormat::Ts),
            ("vaelenv.mts", VaelFormat::Mts),
            (".vaelenv.mts", VaelFormat::Mts),
            ("vaelenv.js", VaelFormat::Js),
            (".vaelenv.js", VaelFormat::Js),
            ("vaelenv.yaml", VaelFormat::Yaml),
            ("vaelenv.yml", VaelFormat::Yml),
            (".vaelenv.yaml", VaelFormat::Yaml),
            (".vaelenv.yml", VaelFormat::Yml),
            ("vaelenv.toml", VaelFormat::Toml),
            (".vaelenv.toml", VaelFormat::Toml),
            ("vaelenv.json", VaelFormat::Json),
            ("vaelenv.jsonc", VaelFormat::Jsonc),
            (".vaelenv.json", VaelFormat::Json),
            (".vaelenv.jsonc", VaelFormat::Jsonc),
            (".vaelenv", VaelFormat::Dotenv),
        ])
        .expect("static Vaelhearth entry table is valid")
    })
}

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

/// Lexically absolutizes `dir` against `cwd` for shared probing.
///
/// Absolute inputs pass through unchanged; relative inputs are joined
/// onto `cwd` without canonicalization or `.`/`..` normalization, so
/// probing observes exactly the directory the caller named. Callers
/// keep their original spelling for returned paths (see
/// [`find_entry_in_dir`]).
fn lexically_absolute(dir: &Path, cwd: &Path) -> PathBuf {
    if dir.is_absolute() {
        dir.to_path_buf()
    } else {
        cwd.join(dir)
    }
}

fn find_entry_in_dir(dir: &Path) -> Result<Option<DiscoveredProject>, Diagnostic> {
    find_entry_in_dir_with_probe(dir, &probe_regular_file_following_links)
}

/// [`find_entry_in_dir`] with an injectable candidate probe.
///
/// The seam exists so permission-denied probe handling can be tested
/// deterministically: chmod-based denial is not reliable when tests
/// run as root, whereas a probe returning `PermissionDenied` exercises
/// exactly the same shared-discovery error mapping (VH102). The
/// deleted-current-directory fallback still uses the legacy `is_file`
/// scan and does not consult the probe.
fn find_entry_in_dir_with_probe(
    dir: &Path,
    probe: &dyn Fn(&Path) -> std::io::Result<bool>,
) -> Result<Option<DiscoveredProject>, Diagnostic> {
    // Shared discovery requires an absolute directory. Relative inputs
    // are absolutized lexically for probing so probe-error behaviour
    // (VH102) is identical for every spelling, while the returned
    // root/entry keep the caller's spelling byte-for-byte.
    let probe_dir = if dir.is_absolute() {
        dir.to_path_buf()
    } else if let Ok(cwd) = std::env::current_dir() {
        lexically_absolute(dir, &cwd)
    } else {
        // The current directory is unknowable (e.g. deleted cwd):
        // fall back to the pre-adapter lexical `is_file` scan, which
        // resolves candidates against the same cwd at the OS level.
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
        return Ok(None);
    };
    match hearth_entry_names().in_dir(&probe_dir, |candidate| probe(candidate)) {
        Ok(Some(entry)) => {
            // Rebuild the hit in the caller's spelling: for absolute
            // inputs `dir` already equals the probed root; for
            // relative inputs this preserves the exact legacy paths.
            let basename = entry.path.file_name().unwrap_or_default();
            Ok(Some(DiscoveredProject {
                root: dir.to_path_buf(),
                entry: dir.join(basename),
                format: config_format(entry.format),
            }))
        }
        Ok(None) => Ok(None),
        Err(error) => Err(Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH102",
            error.to_string(),
        )),
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_table_matches_entry_filenames_in_order() {
        let names = hearth_entry_names();
        let shared: Vec<&str> = names
            .entries()
            .iter()
            .map(vaelenv::EntrySpec::basename)
            .collect();
        assert_eq!(shared, ENTRY_FILENAMES);
        // Formats travel with the basename, including bare `.vaelenv`.
        assert_eq!(
            names.classify(Path::new("p/.vaelenv")),
            Some(vaelenv::Format::Dotenv)
        );
        assert_eq!(names.classify(Path::new("p/other.toml")), None);
    }

    #[test]
    fn discovery_keeps_order_visible_yaml_before_toml_and_bare_last() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".vaelenv"), "A=1\n").unwrap();
        std::fs::write(dir.path().join("vaelenv.toml"), "").unwrap();
        std::fs::write(dir.path().join(".vaelenv.yaml"), "").unwrap();
        std::fs::write(dir.path().join("vaelenv.yml"), "").unwrap();
        let found = find_entry_in_dir(dir.path()).unwrap().expect("entry");
        assert_eq!(found.entry, dir.path().join("vaelenv.yml"));
        assert_eq!(found.format, ConfigFormat::Yaml);

        std::fs::write(dir.path().join("vaelenv.ts"), "").unwrap();
        let found = find_entry_in_dir(dir.path()).unwrap().expect("entry");
        assert_eq!(found.entry, dir.path().join("vaelenv.ts"));
        assert_eq!(found.format, ConfigFormat::ScriptTs);
    }

    #[test]
    fn discovery_climbs_nearest_first_and_explicit_dir_never_climbs() {
        let dir = tempfile::tempdir().unwrap();
        let child = dir.path().join("child");
        std::fs::create_dir(&child).unwrap();
        std::fs::write(dir.path().join(".vaelenv"), "A=1\n").unwrap();
        let found = discover_project_entry(&child).unwrap();
        assert_eq!(found.root, dir.path());
        assert_eq!(found.format, ConfigFormat::Dotenv);

        let err = resolve_explicit_entry(&child).unwrap_err();
        assert_eq!(err.code, "VH401");
    }

    #[test]
    fn explicit_mjs_file_is_not_auto_discovered_but_resolves_explicitly() {
        let dir = tempfile::tempdir().unwrap();
        let mjs = dir.path().join("custom.mjs");
        std::fs::write(&mjs, "").unwrap();
        assert!(find_entry_in_dir(dir.path()).unwrap().is_none());
        let found = resolve_explicit_entry(&mjs).unwrap();
        assert_eq!(found.format, ConfigFormat::ScriptJs);
    }

    #[cfg(unix)]
    #[test]
    fn discovery_follows_file_links() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("elsewhere.toml");
        std::fs::write(&target, "").unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join("vaelenv.toml")).unwrap();
        let found = find_entry_in_dir(dir.path()).unwrap().expect("entry");
        assert_eq!(found.entry, dir.path().join("vaelenv.toml"));
        assert_eq!(found.format, ConfigFormat::Toml);
    }

    #[test]
    fn denied_probe_maps_to_vh102_deterministically() {
        use std::cell::RefCell;
        use std::io;

        // Deterministic permission-denied coverage without chmod: an
        // injectable probe returning PermissionDenied for the first
        // candidate must stop the search and surface VH102 naming the
        // candidate, exactly like a real denied probe. Works as root.
        let dir = tempfile::tempdir().unwrap();
        let probed: RefCell<Vec<String>> = RefCell::new(Vec::new());
        let err = find_entry_in_dir_with_probe(dir.path(), &|path: &Path| {
            probed.borrow_mut().push(
                path.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
            );
            if path.file_name() == Some(std::ffi::OsStr::new("vaelenv.ts")) {
                Err(io::Error::from(io::ErrorKind::PermissionDenied))
            } else {
                Ok(false)
            }
        })
        .unwrap_err();
        assert_eq!(err.code, "VH102");
        assert_eq!(err.category, DiagnosticCategory::Validation);
        assert!(
            err.message.contains("vaelenv.ts"),
            "VH102 must name the denied candidate: {}",
            err.message
        );
        // Search stopped at the denied candidate: nothing later probed.
        assert_eq!(probed.borrow().as_slice(), ["vaelenv.ts".to_owned()]);
    }

    #[test]
    fn notfound_probe_error_continues_search() {
        use std::io;

        // A NotFound-kind probe error is "not eligible", not a failure:
        // search continues to later candidates in table order.
        let dir = tempfile::tempdir().unwrap();
        let found = find_entry_in_dir_with_probe(dir.path(), &|path: &Path| match path
            .file_name()
            .and_then(|n| n.to_str())
        {
            Some("vaelenv.ts") => Err(io::Error::from(io::ErrorKind::NotFound)),
            Some("vaelenv.mts") => Ok(true),
            _ => Ok(false),
        })
        .unwrap()
        .expect("mts candidate must be found after NotFound probe");
        assert_eq!(found.entry, dir.path().join("vaelenv.mts"));
        assert_eq!(found.format, ConfigFormat::ScriptTs);
    }

    #[cfg(unix)]
    #[test]
    fn discovery_probe_error_on_link_loop_is_not_silently_skipped() {
        // Deliberate shared-discovery change: a non-NotFound probe error
        // (here a symlink loop) stops the search with VH102 instead of
        // the previous silent skip. Missing files still skip quietly.
        let dir = tempfile::tempdir().unwrap();
        let loop_path = dir.path().join("vaelenv.toml");
        std::os::unix::fs::symlink(&loop_path, &loop_path).unwrap();
        let err = find_entry_in_dir(dir.path()).unwrap_err();
        assert_eq!(err.code, "VH102");
    }

    #[test]
    fn relative_dir_scan_misses_quietly() {
        // Relative misses are still quiet (no absolute-path error): the
        // directory is absolutized lexically for probing only.
        assert!(
            find_entry_in_dir(Path::new("definitely-missing-vaelhearth-dir"))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn lexically_absolute_joins_relative_and_keeps_absolute() {
        assert_eq!(
            lexically_absolute(Path::new("a/../b"), Path::new("/cwd")),
            PathBuf::from("/cwd/a/../b")
        );
        assert_eq!(
            lexically_absolute(Path::new("/already/abs"), Path::new("/cwd")),
            PathBuf::from("/already/abs")
        );
    }

    /// Serializes the two cwd-dependent tests below; other discovery
    /// tests use absolute temp paths and are unaffected by cwd.
    static CWD_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn with_cwd<R>(dir: &Path, f: impl FnOnce() -> R) -> R {
        let _guard = CWD_LOCK.lock().unwrap();
        let orig = std::env::current_dir().unwrap();
        std::env::set_current_dir(dir).unwrap();
        let result = f();
        std::env::set_current_dir(orig).unwrap();
        result
    }

    #[test]
    fn relative_dir_hit_preserves_caller_spelling() {
        let dir = tempfile::tempdir().unwrap();
        let proj = dir.path().join("proj");
        std::fs::create_dir(&proj).unwrap();
        std::fs::write(proj.join("vaelenv.toml"), "").unwrap();
        let found = with_cwd(dir.path(), || {
            find_entry_in_dir(Path::new("proj"))
                .unwrap()
                .expect("entry")
        });
        assert_eq!(found.root, PathBuf::from("proj"));
        assert_eq!(found.entry, PathBuf::from("proj/vaelenv.toml"));
        assert_eq!(found.format, ConfigFormat::Toml);
    }

    #[cfg(unix)]
    #[test]
    fn relative_dir_probe_error_matches_absolute_vh102() {
        // Same spelling-independent error behaviour as the absolute
        // link-loop case: VH102, never a silent skip.
        let dir = tempfile::tempdir().unwrap();
        let proj = dir.path().join("proj");
        std::fs::create_dir(&proj).unwrap();
        let loop_path = proj.join("vaelenv.toml");
        std::os::unix::fs::symlink(&loop_path, &loop_path).unwrap();
        let err = with_cwd(dir.path(), || {
            find_entry_in_dir(Path::new("proj")).unwrap_err()
        });
        assert_eq!(err.code, "VH102");
    }

    #[test]
    fn local_overlay_plain_inside_and_missing() {
        let dir = tempfile::tempdir().unwrap();
        assert!(discover_local_overlay(dir.path()).unwrap().is_none());
        let overlay = dir.path().join(".vaelenv.local.toml");
        std::fs::write(&overlay, "").unwrap();
        assert_eq!(discover_local_overlay(dir.path()).unwrap(), Some(overlay));
    }

    #[cfg(unix)]
    #[test]
    fn local_overlay_symlink_inside_root_is_accepted() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real-overlay.toml");
        std::fs::write(&real, "").unwrap();
        let link = dir.path().join(".vaelenv.local.toml");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(discover_local_overlay(dir.path()).unwrap(), Some(link));
    }

    #[cfg(unix)]
    #[test]
    fn local_overlay_escaping_symlink_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("secret.toml");
        std::fs::write(&secret, "").unwrap();
        std::os::unix::fs::symlink(&secret, dir.path().join(".vaelenv.local.yaml")).unwrap();
        let err = discover_local_overlay(dir.path()).unwrap_err();
        assert_eq!(err.code, "VH502");
        assert_eq!(err.category, DiagnosticCategory::Trust);
    }
}
