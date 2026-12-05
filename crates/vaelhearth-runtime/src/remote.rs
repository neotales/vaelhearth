//! Commit-pinned, content-addressed remote module and package cache.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use vaelhearth_core::{Diagnostic, DiagnosticCategory, Project, RemoteModuleSpec};
use vaelhearth_policy::{Capability, CapabilityPolicy};

/// Default remote module cache directory (`$VAELHEARTH_CACHE_HOME/remote`).
#[must_use]
pub fn remote_cache_dir() -> PathBuf {
    let base = std::env::var_os("VAELHEARTH_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_CACHE_HOME").map(|p| PathBuf::from(p).join("vaelhearth")))
        .or_else(|| {
            std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".cache").join("vaelhearth"))
        })
        .unwrap_or_else(|| std::env::temp_dir().join("vaelhearth-cache"));
    base.join("remote")
}

/// Receipt recorded after verifying a remote git checkout matches the pinned commit.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RemoteReceipt {
    pub name: String,
    pub url: String,
    pub commit: String,
    pub checkout_dir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subdir: Option<String>,
}

/// Summary status for one declared remote module.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct RemoteInspectEntry {
    pub name: String,
    pub url: String,
    pub commit: String,
    pub valid_pin: bool,
    pub cached: bool,
    pub checkout_dir: String,
}

/// Validates that `commit` is an immutable full SHA-1 (40 hex) or SHA-256 (64 hex) commit hash.
///
/// # Errors
///
/// Returns `VH380` when `commit` is not a full hex commit pin.
pub fn validate_commit_pin(commit: &str) -> Result<String, Diagnostic> {
    let trimmed = commit.trim();
    if (trimmed.len() == 40 || trimmed.len() == 64)
        && trimmed.chars().all(|c| c.is_ascii_hexdigit())
    {
        Ok(trimmed.to_ascii_lowercase())
    } else {
        Err(Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH380",
            format!(
                "remote commit pin {commit:?} must be a 40-char SHA-1 or 64-char SHA-256 hex hash (branch/tag refs are rejected)"
            ),
        ))
    }
}

/// Computes the deterministic cache directory for `name` and `commit`.
#[must_use]
pub fn remote_entry_dir(cache_root: Option<&Path>, name: &str, commit: &str) -> PathBuf {
    let root = cache_root.map_or_else(remote_cache_dir, Path::to_path_buf);
    let safe_name: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    root.join(safe_name)
        .join(commit.trim().to_ascii_lowercase())
}

/// Returns cache and pin validation status for all remotes declared on `project`.
#[must_use]
pub fn inspect_remotes(project: &Project, cache_root: Option<&Path>) -> Vec<RemoteInspectEntry> {
    project
        .remotes
        .iter()
        .map(|r| {
            let valid_pin = validate_commit_pin(&r.commit).is_ok();
            let dir = remote_entry_dir(cache_root, &r.name, &r.commit);
            let receipt_path = dir.join(".vaelhearth-remote-receipt.json");
            let cached = valid_pin && receipt_path.is_file();
            RemoteInspectEntry {
                name: r.name.clone(),
                url: r.url.clone(),
                commit: r.commit.clone(),
                valid_pin,
                cached,
                checkout_dir: dir.to_string_lossy().into_owned(),
            }
        })
        .collect()
}

/// Fetches and verifies one commit-pinned remote repository into the content-addressed cache.
///
/// # Errors
///
/// Returns diagnostics on policy denial, invalid commit pin, git failure, or commit mismatch.
pub fn fetch_remote(
    spec: &RemoteModuleSpec,
    policy: &CapabilityPolicy,
    cache_root: Option<&Path>,
) -> Result<RemoteReceipt, Diagnostic> {
    policy.require(Capability::Network, &spec.url)?;
    let pinned = validate_commit_pin(&spec.commit)?;
    let dest = remote_entry_dir(cache_root, &spec.name, &pinned);
    let receipt_path = dest.join(".vaelhearth-remote-receipt.json");

    if receipt_path.is_file()
        && let Ok(raw) = std::fs::read_to_string(&receipt_path)
        && let Ok(existing) = serde_json::from_str::<RemoteReceipt>(&raw)
        && existing.commit == pinned
        && existing.url == spec.url
    {
        return Ok(existing);
    }

    if dest.exists() {
        std::fs::remove_dir_all(&dest).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Runtime,
                "VH660",
                format!("failed to clean stale remote dir {}: {e}", dest.display()),
            )
        })?;
    }
    std::fs::create_dir_all(&dest).map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Runtime,
            "VH660",
            format!("failed to create remote cache dir {}: {e}", dest.display()),
        )
    })?;

    run_git(&dest, &["init", "--quiet"])?;
    run_git(
        &dest,
        &["fetch", "--quiet", "--depth", "1", &spec.url, &pinned],
    )?;
    run_git(&dest, &["checkout", "--quiet", "--detach", "FETCH_HEAD"])?;
    let head = run_git_capture(&dest, &["rev-parse", "HEAD"])?;
    if !head.trim().eq_ignore_ascii_case(&pinned) {
        let _ = std::fs::remove_dir_all(&dest);
        return Err(Diagnostic::new(
            DiagnosticCategory::Trust,
            "VH520",
            format!(
                "remote {:?} resolved HEAD {} != pinned commit {}",
                spec.name,
                head.trim(),
                pinned
            ),
        ));
    }

    let receipt = RemoteReceipt {
        name: spec.name.clone(),
        url: spec.url.clone(),
        commit: pinned,
        checkout_dir: dest.to_string_lossy().into_owned(),
        subdir: spec.subdir.clone(),
    };
    let json = serde_json::to_string_pretty(&receipt).map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Internal,
            "VH702",
            format!("failed to serialize remote receipt: {e}"),
        )
    })?;
    std::fs::write(&receipt_path, json).map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Runtime,
            "VH661",
            format!(
                "failed to write remote receipt {}: {e}",
                receipt_path.display()
            ),
        )
    })?;
    Ok(receipt)
}

/// Clears all cached remote modules and returns the number of top-level remote caches removed.
///
/// # Errors
///
/// Returns a runtime diagnostic if cleanup fails.
pub fn clear_remotes(cache_root: Option<&Path>) -> Result<usize, Diagnostic> {
    let root = cache_root.map_or_else(remote_cache_dir, Path::to_path_buf);
    if !root.exists() {
        return Ok(0);
    }
    let mut removed = 0usize;
    let rd = std::fs::read_dir(&root).map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Runtime,
            "VH662",
            format!("failed to read remote cache dir {}: {e}", root.display()),
        )
    })?;
    for entry in rd.flatten() {
        let path = entry.path();
        if path.is_dir() {
            std::fs::remove_dir_all(&path).map_err(|e| {
                Diagnostic::new(
                    DiagnosticCategory::Runtime,
                    "VH662",
                    format!("failed to remove cached remote {}: {e}", path.display()),
                )
            })?;
            removed += 1;
        }
    }
    Ok(removed)
}

fn run_git(cwd: &Path, args: &[&str]) -> Result<(), Diagnostic> {
    run_git_capture(cwd, args).map(|_| ())
}

fn run_git_capture(cwd: &Path, args: &[&str]) -> Result<String, Diagnostic> {
    let out = neotales_exec::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Runtime,
                "VH663",
                format!("failed to run git {}: {e}", args.join(" ")),
            )
        })?;
    if out.code != 0 {
        return Err(Diagnostic::new(
            DiagnosticCategory::Runtime,
            "VH663",
            format!(
                "git {} failed (code {}): {}",
                args.join(" "),
                out.code,
                String::from_utf8_lossy(&out.stderr).trim()
            ),
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}
