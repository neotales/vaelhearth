//! Tool provider resolution, OS compatibility checks, `default` OS manager detection,
//! and 3-target (`project`, `user`, `host`) policy validation.

use vaelhearth_core::{
    Diagnostic, Project, ToolDeclaration, ToolProvider, ToolTarget, tool_matches_os_list,
};

use crate::ospm_registry::OspmRegistry;
use vael_mod_ospm::OspmHostBridge;

/// Outcome of resolving a tool declaration on the current host OS.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ProviderResolution {
    Ready(ResolvedProvider),
    Skipped {
        id: String,
        provider: String,
        reason: String,
    },
}

/// Concrete provider, target scope, and canonical identifier for a runnable tool spec.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedProvider {
    pub provider: ToolProvider,
    pub effective_id: String,
    pub target: ToolTarget,
    pub repo: Option<(String, String)>,
}

/// Resolves `provider`, OS compatibility, `default` OS package manager, and [`ToolTarget`].
///
/// # Errors
///
/// Returns `VH344` for unknown provider strings or `VH345` when an explicit `target`
/// is incompatible with the resolved provider.
pub fn resolve_provider(
    tool: &ToolDeclaration,
    host_os: &str,
    path_env: Option<&str>,
) -> Result<ProviderResolution, Diagnostic> {
    let (shorthand_provider, raw_id) = ToolProvider::parse_shorthand_id(&tool.id);
    let requested = match tool.provider.as_deref() {
        Some(raw) => ToolProvider::parse(raw)?,
        None => match shorthand_provider {
            Some(p) => p,
            None if tool.url.is_some() => ToolProvider::Archive,
            None if tool.registry_path.is_some() => ToolProvider::Aqua,
            None if tool.repo.is_some() || raw_id.contains('/') => ToolProvider::Github,
            None => ToolProvider::Default,
        },
    };

    if !tool_matches_os_list(&tool.os, host_os) {
        return Ok(ProviderResolution::Skipped {
            id: tool.id.clone(),
            provider: requested.as_str().to_owned(),
            reason: format!("declared `os` filter excludes `{host_os}`"),
        });
    }

    if !requested.is_supported_on_os(host_os) {
        return Ok(ProviderResolution::Skipped {
            id: tool.id.clone(),
            provider: requested.as_str().to_owned(),
            reason: format!(
                "provider `{}` is not supported on `{host_os}`",
                requested.as_str()
            ),
        });
    }

    let concrete = if requested == ToolProvider::Default {
        resolve_default_os_provider(host_os, path_env)?
    } else {
        requested
    };

    if !concrete.is_supported_on_os(host_os) {
        return Ok(ProviderResolution::Skipped {
            id: tool.id.clone(),
            provider: concrete.as_str().to_owned(),
            reason: format!(
                "provider `{}` is not supported on `{host_os}`",
                concrete.as_str()
            ),
        });
    }

    let target = concrete.resolve_target(tool.target)?;
    let repo_spec = tool.repo.as_deref().unwrap_or(&raw_id);
    let repo = parse_owner_repo(repo_spec);

    Ok(ProviderResolution::Ready(ResolvedProvider {
        provider: concrete,
        effective_id: raw_id,
        target,
        repo,
    }))
}

/// Resolves the `default` OS package manager for `host_os`, honoring `VAELHEARTH_DEFAULT_OSPM`.
///
/// # Errors
///
/// Returns `VH344` if `VAELHEARTH_DEFAULT_OSPM` names an unknown provider.
pub fn resolve_default_os_provider(
    host_os: &str,
    path_env: Option<&str>,
) -> Result<ToolProvider, Diagnostic> {
    if let Ok(override_raw) = std::env::var("VAELHEARTH_DEFAULT_OSPM")
        && !override_raw.trim().is_empty()
    {
        return ToolProvider::parse(&override_raw);
    }

    let candidates: &[ToolProvider] = match host_os {
        "windows" => &[
            ToolProvider::Winget,
            ToolProvider::Choco,
            ToolProvider::Scoop,
        ],
        "macos" => &[ToolProvider::Brew, ToolProvider::Macports],
        "freebsd" => &[ToolProvider::FreebsdPorts],
        _ => &[
            ToolProvider::Apt,
            ToolProvider::Dnf,
            ToolProvider::Pacman,
            ToolProvider::Apk,
            ToolProvider::Zypper,
            ToolProvider::Yum,
        ],
    };

    let registry = OspmRegistry::new();
    for &cand in candidates {
        if let Ok(Some(info)) = registry.manager_info(cand.as_str(), path_env)
            && info.available
        {
            return Ok(cand);
        }
    }
    Ok(candidates[0])
}

/// Parses an `"owner/repo"` pair cleanly.
#[must_use]
pub fn parse_owner_repo(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim().trim_matches('/');
    let (owner, repo) = trimmed.split_once('/')?;
    let owner = owner.trim();
    let repo = repo.split('/').next().unwrap_or("").trim();
    if owner.is_empty() || repo.is_empty() {
        return None;
    }
    Some((owner.to_owned(), repo.to_owned()))
}

/// Helper checking whether a project references any declared `ToolDeclaration`.
#[must_use]
pub fn tool_matches_project(project: &Project, id: &str) -> bool {
    project.tools.iter().any(|t| t.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_os_mismatch_and_rejects_incompatible_targets() {
        let choco_win = ToolDeclaration {
            id: "git".to_owned(),
            provider: Some("choco".to_owned()),
            ..ToolDeclaration::default()
        };
        match resolve_provider(&choco_win, "linux", None).unwrap() {
            ProviderResolution::Skipped { provider, .. } => assert_eq!(provider, "choco"),
            ProviderResolution::Ready(_) => panic!("choco must skip on linux"),
        }

        let bad_target = ToolDeclaration {
            id: "git".to_owned(),
            provider: Some("choco".to_owned()),
            target: Some(ToolTarget::Project),
            ..ToolDeclaration::default()
        };
        let err = resolve_provider(&bad_target, "windows", None).unwrap_err();
        assert_eq!(err.code, "VH345");

        let gh = ToolDeclaration {
            id: "github:BurntSushi/ripgrep".to_owned(),
            ..ToolDeclaration::default()
        };
        match resolve_provider(&gh, "linux", None).unwrap() {
            ProviderResolution::Ready(r) => {
                assert_eq!(r.provider, ToolProvider::Github);
                assert_eq!(r.target, ToolTarget::Project);
                assert_eq!(r.repo, Some(("BurntSushi".into(), "ripgrep".into())));
            }
            ProviderResolution::Skipped { .. } => panic!("github must run on linux"),
        }

        let vpkg = ToolDeclaration {
            id: "ripgrep".to_owned(),
            version: Some("14.1.0".to_owned()),
            provider: Some("vpkg".to_owned()),
            ..ToolDeclaration::default()
        };
        for os in ["linux", "macos", "windows"] {
            match resolve_provider(&vpkg, os, None).unwrap() {
                ProviderResolution::Ready(r) => {
                    assert_eq!(r.provider, ToolProvider::Vpkg);
                    assert_eq!(r.target, ToolTarget::Project);
                }
                ProviderResolution::Skipped { .. } => panic!("vpkg must run on {os}"),
            }
        }
    }
}
