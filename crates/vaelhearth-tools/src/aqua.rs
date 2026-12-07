//! Aqua registry recipe resolver (`registryPath` or cached `aquaproj/aqua-registry`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use neotales_ospm_archives::release::Target;
use serde::Deserialize;
use vaelhearth_core::{Diagnostic, DiagnosticCategory, ToolDeclaration};

const DEFAULT_AQUA_REGISTRY_BASE: &str = "https://raw.githubusercontent.com/aquaproj/aqua-registry";

#[derive(Debug, Deserialize)]
struct AquaRegistryFile {
    #[serde(default)]
    packages: Vec<AquaRecipe>,
}

#[derive(Clone, Debug, Deserialize)]
struct AquaRecipe {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    repo_owner: String,
    #[serde(default)]
    repo_name: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    asset: String,
    #[serde(default)]
    format: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    replacements: BTreeMap<String, String>,
    #[serde(default)]
    format_overrides: Vec<AquaFormatOverride>,
    #[serde(default)]
    overrides: Vec<AquaOverride>,
    #[serde(default)]
    files: Vec<AquaFile>,
    #[serde(default)]
    version_prefix: Option<String>,
    #[serde(default)]
    append_ext: Option<bool>,
    #[serde(default)]
    complete_windows_ext: Option<bool>,
    #[serde(default)]
    windows_ext: Option<String>,
    #[serde(default)]
    rosetta2: bool,
    #[serde(default)]
    windows_arm_emulation: bool,
    #[serde(default)]
    version_overrides: Vec<AquaVersionOverride>,
}

#[derive(Clone, Debug, Deserialize)]
struct AquaFormatOverride {
    goos: String,
    format: String,
}

#[derive(Clone, Debug, Deserialize)]
struct AquaOverride {
    #[serde(default)]
    goos: Option<String>,
    #[serde(default)]
    goarch: Option<String>,
    #[serde(default)]
    asset: Option<String>,
    #[serde(default)]
    format: Option<String>,
    #[serde(default)]
    replacements: Option<BTreeMap<String, String>>,
    #[serde(default)]
    files: Option<Vec<AquaFile>>,
    #[serde(default)]
    append_ext: Option<bool>,
    #[serde(default)]
    complete_windows_ext: Option<bool>,
    #[serde(default)]
    windows_ext: Option<String>,
    #[serde(default)]
    url: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct AquaFile {
    name: String,
    #[serde(default)]
    src: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
struct AquaVersionOverride {
    #[serde(default)]
    version_constraint: Option<String>,
    #[serde(default)]
    asset: Option<String>,
    #[serde(default)]
    format: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    replacements: Option<BTreeMap<String, String>>,
    #[serde(default)]
    overrides: Option<Vec<AquaOverride>>,
    #[serde(default)]
    format_overrides: Option<Vec<AquaFormatOverride>>,
    #[serde(default)]
    files: Option<Vec<AquaFile>>,
}

/// Resolved Aqua asset source ready for download, checksum verification, and extraction.
#[derive(Clone, Debug)]
pub enum AquaPlan {
    GithubRelease {
        owner: String,
        repo: String,
        tag: Option<String>,
        asset_name: String,
        format: String,
        binaries: Vec<String>,
        version_prefix: Option<String>,
    },
    HttpUrl {
        url: String,
        asset_name: String,
        format: String,
        binaries: Vec<String>,
        version: Option<String>,
    },
}

fn cache_home() -> PathBuf {
    std::env::var_os("VAELHEARTH_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_CACHE_HOME").map(|p| PathBuf::from(p).join("vaelhearth")))
        .or_else(|| {
            std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".cache").join("vaelhearth"))
        })
        .unwrap_or_else(|| std::env::temp_dir().join("vaelhearth-cache"))
}

fn load_recipe_yaml(
    project_root: &Path,
    owner: &str,
    repo: &str,
    registry_path: Option<&str>,
    registry_ref: Option<&str>,
) -> Result<String, Diagnostic> {
    if let Some(raw_path) = registry_path {
        let p = Path::new(raw_path);
        let abs = if p.is_absolute() {
            p.to_path_buf()
        } else {
            project_root.join(p)
        };
        let target_file = if abs.is_dir() {
            abs.join("pkgs")
                .join(owner)
                .join(repo)
                .join("registry.yaml")
        } else {
            abs
        };
        return std::fs::read_to_string(&target_file).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::NotFound,
                "VH404",
                format!(
                    "failed to read Aqua registry {}: {e}",
                    target_file.display()
                ),
            )
        });
    }

    let git_ref = registry_ref.unwrap_or("main");
    let cached = cache_home()
        .join("aqua-registry")
        .join(git_ref)
        .join("pkgs")
        .join(owner)
        .join(repo)
        .join("registry.yaml");
    if cached.is_file() {
        return std::fs::read_to_string(&cached).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Tool,
                "VH647",
                format!(
                    "failed to read cached Aqua recipe {}: {e}",
                    cached.display()
                ),
            )
        });
    }

    let base = std::env::var("VAELHEARTH_AQUA_REGISTRY_BASE")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_AQUA_REGISTRY_BASE.to_owned());
    let url = format!(
        "{}/{}/pkgs/{owner}/{repo}/registry.yaml",
        base.trim_end_matches('/'),
        git_ref
    );
    let client = reqwest::blocking::Client::builder()
        .user_agent("vaelhearth-tools")
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| Diagnostic::new(DiagnosticCategory::Tool, "VH646", e.to_string()))?;
    let resp = client.get(&url).send().map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Tool,
            "VH646",
            format!("failed to fetch Aqua recipe {url}: {e}"),
        )
    })?;
    if !resp.status().is_success() {
        return Err(Diagnostic::new(
            DiagnosticCategory::NotFound,
            "VH404",
            format!(
                "Aqua recipe fetch returned HTTP {} for {url}",
                resp.status()
            ),
        ));
    }
    let body = resp
        .text()
        .map_err(|e| Diagnostic::new(DiagnosticCategory::Tool, "VH646", e.to_string()))?;
    let _ = crate::write_atomic(&cached, body.as_bytes());
    Ok(body)
}

/// Resolves an Aqua recipe for `(owner, repo)` and optional version/tag into an [`AquaPlan`].
///
/// # Errors
///
/// Returns diagnostics if the recipe cannot be found, parsed, or rendered for the host target.
#[allow(clippy::too_many_lines)]
pub fn resolve_aqua_plan(
    project_root: &Path,
    owner: &str,
    repo: &str,
    version: Option<&str>,
    target: &Target,
    tool: &ToolDeclaration,
) -> Result<AquaPlan, Diagnostic> {
    let raw = load_recipe_yaml(
        project_root,
        owner,
        repo,
        tool.registry_path.as_deref(),
        tool.registry_ref.as_deref(),
    )?;
    let reg: AquaRegistryFile = serde_yaml::from_str(&raw).map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH342",
            format!("invalid Aqua registry YAML for {owner}/{repo}: {e}"),
        )
    })?;

    let mut recipe = reg
        .packages
        .into_iter()
        .find(|p| p.repo_owner == owner && p.repo_name == repo)
        .ok_or_else(|| {
            Diagnostic::new(
                DiagnosticCategory::NotFound,
                "VH404",
                format!("package {owner}/{repo} not found in Aqua registry"),
            )
        })?;

    let goos = match target.os.as_str() {
        "macos" => "darwin",
        other => other,
    };
    let goarch = match target.arch.as_str() {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "x86" => "386",
        other => other,
    };

    if let Some(vo) = recipe
        .version_overrides
        .clone()
        .into_iter()
        .find(|v| v.version_constraint.as_deref() == Some("true"))
    {
        if let Some(a) = vo.asset {
            recipe.asset = a;
        }
        if let Some(f) = vo.format {
            recipe.format = f;
        }
        if let Some(u) = vo.url {
            recipe.url = Some(u);
        }
        if let Some(r) = vo.replacements {
            recipe.replacements.extend(r);
        }
        if let Some(fo) = vo.format_overrides {
            recipe.format_overrides = fo;
        }
        if let Some(ov) = vo.overrides {
            recipe.overrides = ov;
        }
        if let Some(files) = vo.files {
            recipe.files = files;
        }
    }

    let mut format = recipe.format.clone();
    for fo in &recipe.format_overrides {
        if fo.goos == goos {
            format.clone_from(&fo.format);
        }
    }
    for ov in &recipe.overrides {
        let os_ok = ov.goos.as_deref().is_none_or(|o| o == goos);
        let arch_ok = ov.goarch.as_deref().is_none_or(|a| a == goarch);
        if os_ok && arch_ok {
            if let Some(a) = &ov.asset {
                recipe.asset.clone_from(a);
            }
            if let Some(f) = &ov.format {
                format.clone_from(f);
            }
            if let Some(u) = &ov.url {
                recipe.url = Some(u.clone());
            }
            if let Some(r) = &ov.replacements {
                recipe.replacements.extend(r.clone());
            }
            if let Some(files) = &ov.files {
                recipe.files.clone_from(files);
            }
            if let Some(ext) = ov.append_ext {
                recipe.append_ext = Some(ext);
            }
            if let Some(cw) = ov.complete_windows_ext {
                recipe.complete_windows_ext = Some(cw);
            }
            if let Some(we) = &ov.windows_ext {
                recipe.windows_ext = Some(we.clone());
            }
        }
    }

    let eff_arch = if (recipe.rosetta2 && goos == "darwin" && goarch == "arm64")
        || (recipe.windows_arm_emulation && goos == "windows" && goarch == "arm64")
    {
        "amd64"
    } else {
        goarch
    };
    let os_rendered = recipe.replacements.get(goos).map_or(goos, String::as_str);
    let arch_rendered = recipe
        .replacements
        .get(eff_arch)
        .map_or(eff_arch, String::as_str);

    let effective_ver = if recipe.kind == "github_release" {
        match version.filter(|v| !v.is_empty() && *v != "latest" && *v != "*") {
            Some(v) => v.to_owned(),
            None => {
                crate::github::fetch_release(
                    owner,
                    repo,
                    None,
                    recipe
                        .version_prefix
                        .as_deref()
                        .or(tool.version_prefix.as_deref()),
                    tool.api_base.as_deref(),
                    tool.prerelease,
                )?
                .tag_name
            }
        }
    } else {
        version.unwrap_or("latest").to_owned()
    };

    let prefix = recipe
        .version_prefix
        .as_deref()
        .or(tool.version_prefix.as_deref())
        .unwrap_or("v");
    let semver = effective_ver.strip_prefix(prefix).unwrap_or(&effective_ver);
    let rendered_asset = render_aqua_template(
        &recipe.asset,
        os_rendered,
        arch_rendered,
        goos,
        goarch,
        &effective_ver,
        semver,
        &format,
    );
    let mut final_asset = rendered_asset;
    if recipe.append_ext.unwrap_or(true) && !format.is_empty() && format != "raw" {
        let suffix = format!(".{format}");
        if !final_asset.ends_with(&suffix) {
            final_asset.push_str(&suffix);
        }
    }
    if goos == "windows"
        && recipe.complete_windows_ext.unwrap_or(true)
        && !Path::new(&final_asset)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
        && format == "raw"
    {
        let wext = recipe.windows_ext.as_deref().unwrap_or(".exe");
        final_asset.push_str(wext);
    }

    let binaries: Vec<String> = if !tool.binaries.is_empty() {
        tool.binaries.clone()
    } else if !recipe.files.is_empty() {
        recipe
            .files
            .iter()
            .map(|f| match &f.src {
                Some(src) if src != &f.name => {
                    let rendered_src = render_aqua_template(
                        src,
                        os_rendered,
                        arch_rendered,
                        goos,
                        goarch,
                        &effective_ver,
                        semver,
                        &format,
                    );
                    format!("{rendered_src}:{}", f.name)
                }
                _ => f.name.clone(),
            })
            .collect()
    } else {
        vec![recipe.name.unwrap_or_else(|| repo.to_owned())]
    };

    if recipe.kind == "http" {
        let raw_url = recipe.url.ok_or_else(|| {
            Diagnostic::new(
                DiagnosticCategory::Validation,
                "VH342",
                format!("Aqua `http` recipe for {owner}/{repo} is missing `url`"),
            )
        })?;
        let rendered_url = render_aqua_template(
            &raw_url,
            os_rendered,
            arch_rendered,
            goos,
            goarch,
            &effective_ver,
            semver,
            &format,
        );
        return Ok(AquaPlan::HttpUrl {
            url: rendered_url,
            asset_name: final_asset,
            format,
            binaries,
            version: Some(effective_ver),
        });
    }

    Ok(AquaPlan::GithubRelease {
        owner: owner.to_owned(),
        repo: repo.to_owned(),
        tag: Some(effective_ver),
        asset_name: final_asset,
        format,
        binaries,
        version_prefix: recipe.version_prefix,
    })
}

#[allow(clippy::too_many_arguments)]
fn render_aqua_template(
    tmpl: &str,
    os: &str,
    arch: &str,
    goos: &str,
    goarch: &str,
    version: &str,
    semver: &str,
    format: &str,
) -> String {
    let trimmed_v = version.strip_prefix('v').unwrap_or(version);
    tmpl.replace("{{.OS}}", os)
        .replace("{{ .OS }}", os)
        .replace("{{.Arch}}", arch)
        .replace("{{ .Arch }}", arch)
        .replace("{{.GOOS}}", goos)
        .replace("{{ .GOOS }}", goos)
        .replace("{{.GOARCH}}", goarch)
        .replace("{{ .GOARCH }}", goarch)
        .replace("{{.Version}}", version)
        .replace("{{ .Version }}", version)
        .replace("{{trimV .Version}}", trimmed_v)
        .replace("{{ trimV .Version }}", trimmed_v)
        .replace("{{.SemVer}}", semver)
        .replace("{{ .SemVer }}", semver)
        .replace("{{.Format}}", format)
        .replace("{{ .Format }}", format)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_local_aqua_registry_with_replacements_and_overrides() {
        let dir = tempfile::tempdir().unwrap();
        let pkg_dir = dir.path().join("pkgs/cli/cli");
        std::fs::create_dir_all(&pkg_dir).unwrap();
        std::fs::write(
            pkg_dir.join("registry.yaml"),
            r"
packages:
  - type: github_release
    repo_owner: cli
    repo_name: cli
    asset: gh_{{trimV .Version}}_{{.OS}}_{{.Arch}}.{{.Format}}
    format: tar.gz
    replacements:
      darwin: macOS
    format_overrides:
      - goos: windows
        format: zip
    files:
      - name: gh
        src: gh_{{trimV .Version}}_{{.OS}}_{{.Arch}}/bin/gh
",
        )
        .unwrap();

        let tool = ToolDeclaration {
            id: "aqua:cli/cli".into(),
            version: Some("v2.50.0".into()),
            registry_path: Some(dir.path().to_string_lossy().into_owned()),
            ..ToolDeclaration::default()
        };
        let linux = Target {
            os: "linux".into(),
            arch: "x86_64".into(),
        };
        let AquaPlan::GithubRelease {
            asset_name,
            format,
            binaries,
            ..
        } = resolve_aqua_plan(dir.path(), "cli", "cli", Some("v2.50.0"), &linux, &tool).unwrap()
        else {
            panic!("expected github_release plan");
        };
        assert_eq!(asset_name, "gh_2.50.0_linux_amd64.tar.gz");
        assert_eq!(format, "tar.gz");
        assert_eq!(binaries, vec!["gh_2.50.0_linux_amd64/bin/gh:gh"]);

        let win = Target {
            os: "windows".into(),
            arch: "aarch64".into(),
        };
        let AquaPlan::GithubRelease {
            asset_name: win_asset,
            format: win_fmt,
            ..
        } = resolve_aqua_plan(dir.path(), "cli", "cli", Some("v2.50.0"), &win, &tool).unwrap()
        else {
            panic!("expected github_release plan");
        };
        assert_eq!(win_asset, "gh_2.50.0_windows_arm64.zip");
        assert_eq!(win_fmt, "zip");
    }
}
