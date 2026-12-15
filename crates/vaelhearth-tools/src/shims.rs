//! Multi-call `vh` shims (`$VAELHEARTH_DATA_HOME/shims`) and cwd-aware resolution.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use vaelhearth_core::{Diagnostic, DiagnosticCategory, Project, ToolTarget};

use crate::{ToolManager, ToolReceipt};

/// Returns the managed shims directory under `data_home`.
#[must_use]
pub fn shims_dir(data_home: &Path) -> PathBuf {
    data_home.join("shims")
}

/// Returns the user-scoped bin directory (`VAELHEARTH_USER_BIN` or `~/.local/bin`).
#[must_use]
pub fn default_user_bin_dir() -> PathBuf {
    if let Ok(override_dir) = std::env::var("VAELHEARTH_USER_BIN")
        && !override_dir.trim().is_empty()
    {
        return PathBuf::from(override_dir);
    }
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map_or_else(
                || std::env::temp_dir().join("vaelhearth-user-bin"),
                |h| PathBuf::from(h).join(".local").join("bin"),
            )
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME").map_or_else(
            || std::env::temp_dir().join("vaelhearth-user-bin"),
            |h| PathBuf::from(h).join(".local").join("bin"),
        )
    }
}

/// Returns the host-scoped bin directory (`VAELHEARTH_HOST_BIN` or system bin dir).
#[must_use]
pub fn default_host_bin_dir() -> PathBuf {
    if let Ok(override_dir) = std::env::var("VAELHEARTH_HOST_BIN")
        && !override_dir.trim().is_empty()
    {
        return PathBuf::from(override_dir);
    }
    #[cfg(windows)]
    {
        std::env::var_os("ProgramFiles").map_or_else(
            || PathBuf::from(r"C:\Program Files\vaelhearth\bin"),
            |p| PathBuf::from(p).join("vaelhearth").join("bin"),
        )
    }
    #[cfg(not(windows))]
    {
        PathBuf::from("/usr/local/bin")
    }
}

/// Removes `dir` entries from a platform `PATH` string so shims never recurse into themselves.
#[must_use]
pub fn strip_dir_from_path(path_env: &str, dir: &Path) -> String {
    let norm_target = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let kept: Vec<PathBuf> = std::env::split_paths(path_env)
        .filter(|entry| {
            let norm = std::fs::canonicalize(entry).unwrap_or_else(|_| entry.clone());
            norm != norm_target && entry != dir
        })
        .collect();
    std::env::join_paths(kept).map_or_else(
        |_| path_env.to_owned(),
        |s| s.to_string_lossy().into_owned(),
    )
}

/// Rebuilds multi-call shims in `data_home/shims` for every receipted binary.
///
/// On Unix, each shim is a symlink to `vh_exe` (multi-call `argv[0]` dispatch).
/// On Windows, each shim is a `<bin>.cmd` wrapper invoking `"<vh_exe>" tool exec -- <bin> %*`.
///
/// # Errors
///
/// Returns diagnostics if the shims directory or shim files cannot be written.
pub fn reshim(
    data_home: &Path,
    vh_exe: &Path,
    receipts: &[ToolReceipt],
) -> Result<Vec<PathBuf>, Diagnostic> {
    let dir = shims_dir(data_home);
    std::fs::create_dir_all(&dir).map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Tool,
            "VH649",
            format!("failed to create shims dir {}: {e}", dir.display()),
        )
    })?;

    let mut desired = BTreeSet::new();
    for r in receipts {
        for bin in &r.binaries {
            let safe = Path::new(bin)
                .file_name()
                .map_or_else(|| bin.clone(), |s| s.to_string_lossy().into_owned());
            if !safe.is_empty() {
                desired.insert(safe);
            }
        }
    }

    let expected_names: BTreeSet<String> = desired.iter().map(|b| shim_filename(b)).collect();

    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !expected_names.contains(&name) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    let mut written = Vec::with_capacity(desired.len());
    for bin in desired {
        let dest = dir.join(shim_filename(&bin));
        write_shim_entry(&dest, vh_exe, &bin)?;
        written.push(dest);
    }
    Ok(written)
}

/// Resolves the target executable for a shim or `vh tool exec` invocation based on `cwd` and
/// optional loaded project manifest, without recursing into `shims_dir`.
#[must_use]
pub fn resolve_binary_for_cwd(
    project_root: Option<&Path>,
    project: Option<&Project>,
    data_home: &Path,
    binary: &str,
) -> Option<PathBuf> {
    let root = project_root.map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let mgr = ToolManager::new(&root, Some(data_home.to_path_buf()));

    if let Some(proj) = project {
        for dir in mgr.activated_bin_dirs(proj) {
            if let Some(found) = find_bin_in_dir(Path::new(&dir), binary) {
                return Some(found);
            }
        }
    } else {
        for r in mgr.all_receipts() {
            if (r.pinned || r.target != ToolTarget::Project)
                && let Some(found) = find_bin_in_dir(Path::new(&r.bin_dir), binary)
            {
                return Some(found);
            }
        }
    }

    if let Some(found) = find_bin_in_dir(&default_user_bin_dir(), binary) {
        return Some(found);
    }

    if let Ok(raw_path) = std::env::var("PATH") {
        let cleaned = strip_dir_from_path(&raw_path, &shims_dir(data_home));
        for dir in std::env::split_paths(&cleaned) {
            if let Some(found) = find_bin_in_dir(&dir, binary) {
                return Some(found);
            }
        }
    }
    None
}

/// Finds `binary` inside `dir`, probing `.exe`, `.cmd`, and `.bat` extensions on Windows when
/// `binary` does not already carry one of those extensions.
#[must_use]
pub fn find_bin_in_dir(dir: &Path, binary: &str) -> Option<PathBuf> {
    let candidate = dir.join(binary);
    if candidate.is_file() {
        return Some(candidate);
    }
    #[cfg(windows)]
    {
        if Path::new(binary).extension().is_none_or(|ext| {
            !(ext.eq_ignore_ascii_case("exe")
                || ext.eq_ignore_ascii_case("cmd")
                || ext.eq_ignore_ascii_case("bat"))
        }) {
            for ext in ["exe", "cmd", "bat"] {
                let with_ext = dir.join(format!("{binary}.{ext}"));
                if with_ext.is_file() {
                    return Some(with_ext);
                }
            }
        }
    }
    None
}

fn shim_filename(binary: &str) -> String {
    #[cfg(windows)]
    {
        let lower = binary.to_ascii_lowercase();
        let stem = lower.strip_suffix(".exe").unwrap_or(binary);
        format!("{stem}.cmd")
    }
    #[cfg(not(windows))]
    {
        binary.to_owned()
    }
}

#[cfg(unix)]
fn write_shim_entry(dest: &Path, vh_exe: &Path, _binary: &str) -> Result<(), Diagnostic> {
    if dest.exists() || dest.symlink_metadata().is_ok() {
        let _ = std::fs::remove_file(dest);
    }
    std::os::unix::fs::symlink(vh_exe, dest).map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Tool,
            "VH649",
            format!("failed to create symlink shim {}: {e}", dest.display()),
        )
    })
}

#[cfg(not(unix))]
fn write_shim_entry(dest: &Path, vh_exe: &Path, binary: &str) -> Result<(), Diagnostic> {
    let body = format!(
        "@echo off\r\n\"{}\" tool exec -- {} %*\r\n",
        vh_exe.display(),
        binary
    );
    crate::write_atomic(dest, body.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_path_removes_shims_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let shims = shims_dir(tmp.path());
        let other = tmp.path().join("other-bin");
        std::fs::create_dir_all(&shims).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let joined = std::env::join_paths([shims.clone(), other.clone()])
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let stripped = strip_dir_from_path(&joined, &shims);
        let parts: Vec<PathBuf> = std::env::split_paths(&stripped).collect();
        assert!(!parts.contains(&shims));
        assert!(parts.contains(&other));
    }
}
