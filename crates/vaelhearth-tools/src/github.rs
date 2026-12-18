//! GitHub release discovery, mise-style asset selection, TOFU/lockfile verification,
//! and raw or archive binary installation.

use std::fs::File;
use std::io::{Read as _, Write as _};
use std::path::Path;
use std::time::Duration;

use globset::{Glob, GlobSet, GlobSetBuilder};
use neotales_ospm_archives::archive::{Format, InstallOptions, Selector, install_reader};
use neotales_ospm_archives::release::{Asset, AssetOptions, LinuxLibc, Target, select_asset};
use regex::Regex;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use vaelhearth_core::{Diagnostic, DiagnosticCategory, ToolDeclaration};

/// Discovered GitHub release tag and assets.
#[derive(Clone, Debug, Deserialize)]
pub struct GithubRelease {
    pub tag_name: String,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub assets: Vec<GithubAsset>,
}

/// One GitHub release asset entry.
#[derive(Clone, Debug, Deserialize)]
pub struct GithubAsset {
    pub name: String,
    pub browser_download_url: String,
    #[serde(default)]
    pub digest: Option<String>,
}

fn is_loopback_http(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|parsed| {
        parsed.scheme() == "http"
            && matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "::1"))
    })
}

fn ensure_safe_remote_url(url: &str) -> Result<(), Diagnostic> {
    if url.starts_with("https://") || is_loopback_http(url) {
        return Ok(());
    }
    Err(Diagnostic::new(
        DiagnosticCategory::Trust,
        "VH503",
        format!("refusing insecure remote URL {url}"),
    ))
}

fn build_http_client() -> Result<reqwest::blocking::Client, Diagnostic> {
    reqwest::blocking::Client::builder()
        .user_agent("vaelhearth-tools")
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Tool,
                "VH646",
                format!("failed to initialize HTTP client: {e}"),
            )
        })
}

fn send_get(
    client: &reqwest::blocking::Client,
    url: &str,
    accept: Option<&str>,
) -> Result<reqwest::blocking::Response, Diagnostic> {
    ensure_safe_remote_url(url)?;
    let mut req = client.get(url);
    if let Some(a) = accept {
        req = req.header(reqwest::header::ACCEPT, a);
    }
    if url.starts_with("https://")
        && let Ok(token) = std::env::var("GITHUB_TOKEN").or_else(|_| std::env::var("GH_TOKEN"))
        && !token.trim().is_empty()
    {
        req = req.bearer_auth(token.trim());
    }
    let resp = req.send().map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Tool,
            "VH646",
            format!("HTTP request to {url} failed: {e}"),
        )
    })?;
    if !resp.status().is_success() {
        return Err(Diagnostic::new(
            DiagnosticCategory::Tool,
            "VH646",
            format!("HTTP {} from {url}", resp.status()),
        ));
    }
    Ok(resp)
}

/// Fetches a GitHub release for `owner/repo` using `version`, `version_prefix`, `api_base`, and `prerelease`.
fn github_auth_token() -> Option<String> {
    std::env::var("GITHUB_TOKEN")
        .or_else(|_| std::env::var("GH_TOKEN"))
        .ok()
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
}

///
/// # Errors
///
/// Returns diagnostics on HTTP failures, invalid URLs, or missing releases.
pub fn fetch_release(
    owner: &str,
    repo: &str,
    version: Option<&str>,
    version_prefix: Option<&str>,
    api_base: Option<&str>,
    prerelease: bool,
) -> Result<GithubRelease, Diagnostic> {
    let base = api_base
        .unwrap_or("https://api.github.com")
        .trim_end_matches('/');
    ensure_safe_remote_url(base)?;
    let client = build_http_client()?;
    let ver = version.map(str::trim).filter(|v| !v.is_empty());

    if ver.is_none() || matches!(ver, Some("latest" | "*")) {
        if !prerelease
            && base.starts_with("https://")
            && github_auth_token().is_none()
            && let Ok(gh) =
                neotales_ospm_archives::github::Github::with_api_base(&format!("{base}/"))
            && let Ok(rel) = gh.release(owner, repo, None)
        {
            return Ok(from_rs_ospm_release(rel));
        }
        if !prerelease {
            let latest_url = format!("{base}/repos/{owner}/{repo}/releases/latest");
            if let Ok(resp) = send_get(&client, &latest_url, Some("application/vnd.github+json")) {
                return resp.json::<GithubRelease>().map_err(|e| map_json_err(&e));
            }
        }
        let list_url = format!("{base}/repos/{owner}/{repo}/releases?per_page=20");
        let list: Vec<GithubRelease> =
            send_get(&client, &list_url, Some("application/vnd.github+json"))?
                .json()
                .map_err(|e| map_json_err(&e))?;
        return list
            .into_iter()
            .find(|r| !r.draft && (prerelease || !r.prerelease))
            .ok_or_else(|| {
                Diagnostic::new(
                    DiagnosticCategory::NotFound,
                    "VH404",
                    format!("no matching release found for {owner}/{repo}"),
                )
            });
    }

    let wanted = ver.unwrap_or_default();
    if base.starts_with("https://")
        && github_auth_token().is_none()
        && let Ok(gh) = neotales_ospm_archives::github::Github::with_api_base(&format!("{base}/"))
        && let Ok(rel) = gh.release(owner, repo, Some(wanted))
    {
        return Ok(from_rs_ospm_release(rel));
    }
    let tag_url = format!("{base}/repos/{owner}/{repo}/releases/tags/{wanted}");
    if let Ok(resp) = send_get(&client, &tag_url, Some("application/vnd.github+json")) {
        return resp.json::<GithubRelease>().map_err(|e| map_json_err(&e));
    }
    let prefix = version_prefix.unwrap_or("v");
    if !wanted.starts_with(prefix) {
        let prefixed_url = format!("{base}/repos/{owner}/{repo}/releases/tags/{prefix}{wanted}");
        let resp = send_get(&client, &prefixed_url, Some("application/vnd.github+json"))?;
        return resp.json::<GithubRelease>().map_err(|e| map_json_err(&e));
    }
    Err(Diagnostic::new(
        DiagnosticCategory::NotFound,
        "VH404",
        format!("release tag {wanted:?} not found on {owner}/{repo}"),
    ))
}

/// Fetches a GitLab release for `project` (`"group/project"` or numeric ID).
///
/// # Errors
///
/// Returns diagnostics on invalid URLs, HTTP failures, or missing releases.
pub fn fetch_gitlab_release(
    project: &str,
    version: Option<&str>,
    version_prefix: Option<&str>,
    api_base: Option<&str>,
) -> Result<GithubRelease, Diagnostic> {
    let base = api_base.unwrap_or("https://gitlab.com/api/v4/");
    ensure_safe_remote_url(base)?;
    let gl = neotales_ospm_archives::gitlab::Gitlab::with_api_base(base).map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Tool,
            "VH646",
            format!("GitLab client error: {e}"),
        )
    })?;
    let ver = version
        .map(str::trim)
        .filter(|v| !v.is_empty() && *v != "latest" && *v != "*");
    let rel = match ver {
        None => gl.release(project, None),
        Some(wanted) => match gl.release(project, Some(wanted)) {
            Ok(rel) => Ok(rel),
            Err(first_err) => {
                let prefix = version_prefix.unwrap_or("v");
                if wanted.starts_with(prefix) {
                    Err(first_err)
                } else {
                    gl.release(project, Some(&format!("{prefix}{wanted}")))
                }
            }
        },
    }
    .map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Tool,
            "VH646",
            format!("GitLab release fetch failed for {project}: {e}"),
        )
    })?;
    Ok(from_gitlab_release(rel))
}

fn from_gitlab_release(rel: neotales_ospm_archives::gitlab::Release) -> GithubRelease {
    GithubRelease {
        tag_name: rel.tag_name,
        prerelease: false,
        draft: false,
        assets: rel
            .assets
            .links
            .into_iter()
            .map(|a| GithubAsset {
                name: a.name,
                browser_download_url: a.url,
                digest: None,
            })
            .collect(),
    }
}

fn from_rs_ospm_release(rel: neotales_ospm_archives::github::Release) -> GithubRelease {
    GithubRelease {
        tag_name: rel.tag_name,
        prerelease: false,
        draft: false,
        assets: rel
            .assets
            .into_iter()
            .map(|a| GithubAsset {
                name: a.name,
                browser_download_url: a.browser_download_url,
                digest: a.digest,
            })
            .collect(),
    }
}

fn map_json_err(err: &reqwest::Error) -> Diagnostic {
    Diagnostic::new(
        DiagnosticCategory::Tool,
        "VH646",
        format!("failed to decode GitHub API JSON: {err}"),
    )
}

fn compile_glob_set(patterns: &[String]) -> Result<Option<GlobSet>, Diagnostic> {
    if patterns.is_empty() {
        return Ok(None);
    }
    let mut builder = GlobSetBuilder::new();
    for raw in patterns {
        let g = Glob::new(raw).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Validation,
                "VH342",
                format!("invalid asset glob {raw:?}: {e}"),
            )
        })?;
        builder.add(g);
    }
    builder.build().map(Some).map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH342",
            format!("failed to build glob matcher: {e}"),
        )
    })
}

fn is_metadata_asset(name_lower: &str) -> bool {
    [
        ".sig",
        ".asc",
        ".minisig",
        ".sbom",
        ".spdx",
        ".sha256",
        ".sha512",
        ".sha1",
        ".md5",
        ".txt",
        ".json",
        ".pem",
        ".pub",
        ".att",
        ".intoto.jsonl",
    ]
    .iter()
    .any(|ext| name_lower.ends_with(ext))
        || name_lower.contains("checksum")
}

fn render_mise_template(tmpl: &str, target: &Target, tag: &str, tool: &ToolDeclaration) -> String {
    let mapped_os = tool
        .os_mapping
        .get(&target.os)
        .map_or(target.os.as_str(), String::as_str);
    let mapped_arch = tool
        .arch_mapping
        .get(&target.arch)
        .map_or(target.arch.as_str(), String::as_str);
    let clean_ver = tag
        .strip_prefix(tool.version_prefix.as_deref().unwrap_or("v"))
        .unwrap_or(tag);
    let ext = tool.format.as_deref().filter(|f| *f != "raw").map_or_else(
        || {
            if target.os == "windows" {
                ".exe".into()
            } else {
                String::new()
            }
        },
        |f| format!(".{f}"),
    );

    tmpl.replace("{os}", mapped_os)
        .replace("{arch}", mapped_arch)
        .replace("{version}", clean_ver)
        .replace("{tag}", tag)
        .replace("{ext}", &ext)
}

/// Selects a single matching GitHub asset using mise-style patterns, globs, libc, and `rs-ospm`.
///
/// # Errors
///
/// Returns validation/tool diagnostics if no unique asset matches.
pub fn select_github_asset<'a>(
    assets: &'a [GithubAsset],
    target: &Target,
    tag: &str,
    tool: &ToolDeclaration,
) -> Result<&'a GithubAsset, Diagnostic> {
    let inc = compile_glob_set(&tool.include)?;
    let exc = compile_glob_set(&tool.exclude)?;
    let target_key = format!("{}/{}", target.os, target.arch);
    let tmpl = tool
        .target_templates
        .get(&target_key)
        .or(tool.asset_pattern.as_ref())
        .map(|raw| render_mise_template(raw, target, tag, tool));

    let candidates: Vec<&GithubAsset> = assets
        .iter()
        .filter(|a| inc.as_ref().is_none_or(|g| g.is_match(&a.name)))
        .filter(|a| exc.as_ref().is_none_or(|g| !g.is_match(&a.name)))
        .filter(|a| tmpl.is_some() || !is_metadata_asset(&a.name.to_ascii_lowercase()))
        .collect();

    if let Some(pattern) = tmpl {
        if let Some(exact) = candidates.iter().copied().find(|a| a.name == pattern) {
            return Ok(exact);
        }
        let g = Glob::new(&pattern)
            .map_err(|e| Diagnostic::new(DiagnosticCategory::Validation, "VH342", e.to_string()))?
            .compile_matcher();
        let matched: Vec<&GithubAsset> = candidates
            .into_iter()
            .filter(|a| g.is_match(&a.name))
            .collect();
        return pick_unique_candidate(matched, target, tool);
    }

    let ospm_assets: Vec<Asset> = candidates
        .iter()
        .map(|a| Asset {
            name: a.name.clone(),
            url: a.browser_download_url.clone(),
        })
        .collect();
    let mut opts = AssetOptions::default();
    opts.target_templates.clone_from(&tool.target_templates);
    opts.os_mapping.clone_from(&tool.os_mapping);
    opts.arch_mapping.clone_from(&tool.arch_mapping);

    if let Ok(sel) = select_asset(&ospm_assets, target, tag, &opts)
        && let Some(found) = candidates.iter().copied().find(|a| a.name == sel.name)
    {
        return Ok(found);
    }

    let narrowed = narrow_by_target_tokens(&candidates, target, tool);
    pick_unique_candidate(narrowed, target, tool)
}

fn narrow_by_target_tokens<'a>(
    candidates: &[&'a GithubAsset],
    target: &Target,
    tool: &ToolDeclaration,
) -> Vec<&'a GithubAsset> {
    let os_tokens: &[&str] = match target.os.as_str() {
        "linux" => &["linux"],
        "windows" => &["windows", "win"],
        "macos" => &["darwin", "macos", "osx"],
        _ => &[],
    };
    let arch_tokens: &[&str] = match target.arch.as_str() {
        "x86_64" => &["x86_64", "amd64", "x64"],
        "aarch64" => &["aarch64", "arm64"],
        "x86" => &["386", "i386", "i686", "x86"],
        "arm" => &["arm", "armv7", "armv7l"],
        _ => &[],
    };
    let mut hits: Vec<&GithubAsset> = candidates
        .iter()
        .copied()
        .filter(|a| {
            let low = a.name.to_ascii_lowercase();
            let os_ok = os_tokens.is_empty() || os_tokens.iter().any(|t| low.contains(t));
            let arch_ok = arch_tokens.is_empty() || arch_tokens.iter().any(|t| low.contains(t));
            let fmt_ok = tool.format.as_deref().is_none_or(|fmt| {
                fmt == "raw" || fmt == "binary" || low.ends_with(&format!(".{fmt}"))
            });
            os_ok && arch_ok && fmt_ok
        })
        .collect();

    if hits.len() > 1 && target.os == "linux" {
        let want_libc = tool
            .libc
            .as_deref()
            .and_then(|l| match l {
                "gnu" | "musl" => Some(l),
                "auto" => target.host_libc().env_suffix(),
                _ => None,
            })
            .or_else(|| match target.host_libc() {
                LinuxLibc::Glibc => Some("gnu"),
                LinuxLibc::Musl => Some("musl"),
                _ => None,
            });
        if let Some(tag_libc) = want_libc {
            let by_libc: Vec<&GithubAsset> = hits
                .iter()
                .copied()
                .filter(|a| a.name.to_ascii_lowercase().contains(tag_libc))
                .collect();
            if !by_libc.is_empty() {
                hits = by_libc;
            }
        }
    }
    hits
}

fn pick_unique_candidate<'a>(
    mut hits: Vec<&'a GithubAsset>,
    target: &Target,
    tool: &ToolDeclaration,
) -> Result<&'a GithubAsset, Diagnostic> {
    if hits.len() == 1 {
        return Ok(hits[0]);
    }
    if hits.len() > 1 && tool.format.as_deref() != Some("raw") {
        let archives: Vec<&GithubAsset> = hits
            .iter()
            .copied()
            .filter(|a| crate::infer_archive_format(&a.name).is_ok())
            .collect();
        if archives.len() == 1 {
            return Ok(archives[0]);
        }
        if !archives.is_empty() {
            hits = archives;
        }
    }
    if hits.is_empty() {
        return Err(Diagnostic::new(
            DiagnosticCategory::Tool,
            "VH646",
            format!(
                "no matching release asset for `{}` ({}/{})",
                tool.id, target.os, target.arch
            ),
        ));
    }
    let names: Vec<&str> = hits.iter().map(|a| a.name.as_str()).collect();
    Err(Diagnostic::new(
        DiagnosticCategory::Tool,
        "VH646",
        format!(
            "multiple release assets matched `{}`: {}; narrow with `assetPattern`, `include`, `exclude`, or `libc`",
            tool.id,
            names.join(", ")
        ),
    ))
}

/// Downloads `url` into a verified temporary file, returning `(temp_file, computed_sha256)`.
///
/// Verification priority:
/// 1. `expected_sha256` (from `tool.sha256` or locked `vaelenv.lock`)
/// 2. Matching checksum asset on `release_assets` (matching `checksum_asset` or `*checksum*` / `*.sha256`)
/// 3. TOFU when unlocked and no checksum asset is configured (returns computed SHA-256 to lock)
///
/// # Errors
///
/// Returns `VH646` on download errors or SHA-256 verification mismatches.
pub fn download_and_verify(
    url: &str,
    asset_name: &str,
    expected_sha256: Option<&str>,
    release_assets: Option<&[GithubAsset]>,
    checksum_asset: Option<&str>,
) -> Result<(NamedTempFile, String), Diagnostic> {
    let client = build_http_client()?;
    let mut resp = send_get(&client, url, None)?;
    let mut tmp = NamedTempFile::new().map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Tool,
            "VH649",
            format!("failed to create download temp file: {e}"),
        )
    })?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 32 * 1024];
    loop {
        let n = resp.read(&mut buf).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Tool,
                "VH646",
                format!("download stream error from {url}: {e}"),
            )
        })?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        tmp.write_all(&buf[..n]).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Tool,
                "VH649",
                format!("failed to write temp download: {e}"),
            )
        })?;
    }
    tmp.flush().map_err(|e| {
        Diagnostic::new(
            DiagnosticCategory::Tool,
            "VH649",
            format!("failed to flush temp download: {e}"),
        )
    })?;
    let actual = hex::encode(hasher.finalize());

    if let Some(expected) = expected_sha256 {
        let norm = crate::normalize_sha256(expected)?;
        if actual != norm {
            return Err(Diagnostic::new(
                DiagnosticCategory::Tool,
                "VH646",
                format!("sha256 mismatch for {asset_name}: expected {norm}, got {actual}"),
            ));
        }
        return Ok((tmp, actual));
    }

    if let Some(assets) = release_assets
        && let Some(sum_asset) = find_checksum_asset(assets, asset_name, checksum_asset)
    {
        let body = send_get(&client, &sum_asset.browser_download_url, None)?
            .text()
            .map_err(|e| {
                Diagnostic::new(
                    DiagnosticCategory::Tool,
                    "VH646",
                    format!("failed to read checksum asset {}: {e}", sum_asset.name),
                )
            })?;
        if let Some(found) = extract_sha256_for_asset(&body, asset_name)
            && actual != found
        {
            return Err(Diagnostic::new(
                DiagnosticCategory::Tool,
                "VH646",
                format!(
                    "upstream checksum {} mismatch for {asset_name}: expected {found}, got {actual}",
                    sum_asset.name
                ),
            ));
        }
    }

    Ok((tmp, actual))
}

fn find_checksum_asset<'a>(
    assets: &'a [GithubAsset],
    asset_name: &str,
    hint: Option<&str>,
) -> Option<&'a GithubAsset> {
    if let Some(h) = hint {
        return assets.iter().find(|a| a.name == h);
    }
    let exact_sha = format!("{asset_name}.sha256");
    if let Some(a) = assets.iter().find(|a| a.name == exact_sha) {
        return Some(a);
    }
    assets.iter().find(|a| {
        let low = a.name.to_ascii_lowercase();
        low.contains("checksums") || low.contains("sha256sums") || low.ends_with(".sha256")
    })
}

/// Parses a `.sha256` / `checksums.txt` body for a 64-hex digest matching `asset_name`.
#[must_use]
pub fn extract_sha256_for_asset(text: &str, asset_name: &str) -> Option<String> {
    let hex_re = Regex::new(r"(?i)\b([0-9a-f]{64})\b").ok()?;
    let mut sole_digest = None;
    let mut count = 0usize;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(cap) = hex_re.captures(trimmed) {
            let digest = cap.get(1)?.as_str().to_ascii_lowercase();
            count += 1;
            if sole_digest.is_none() {
                sole_digest = Some(digest.clone());
            }
            if trimmed.contains(asset_name) {
                return Some(digest);
            }
        }
    }
    if count == 1 { sole_digest } else { None }
}

/// Installs binaries from either a verified single-file (`format == "raw"`) or archive file.
///
/// Supports `"src:dest"` rename specs and optional `bin_path` prefixing inside archives.
///
/// # Errors
///
/// Returns `VH646` if extraction fails or the format cannot be inferred.
#[allow(clippy::too_many_arguments)]
pub fn install_payload_to_bin(
    payload_path: &Path,
    asset_name: &str,
    format_override: Option<&str>,
    binaries: &[String],
    bin_path: Option<&str>,
    dest_bin_dir: &Path,
    sha256: &str,
    default_bin_name: &str,
) -> Result<Vec<String>, Diagnostic> {
    let effective_bins: Vec<String> = if binaries.is_empty() {
        vec![default_bin_name.to_owned()]
    } else {
        binaries.to_vec()
    };

    let explicit_raw = matches!(format_override, Some("raw" | "binary"));
    let inferred_fmt = format_override.filter(|_| !explicit_raw).map_or_else(
        || crate::infer_archive_format(asset_name).ok(),
        |f| parse_format_name(f).ok(),
    );

    let Some(format) = inferred_fmt else {
        let dest_name = effective_bins[0]
            .split_once(':')
            .map_or(effective_bins[0].as_str(), |(_, d)| d);
        let dest = dest_bin_dir.join(dest_name);
        std::fs::copy(payload_path, &dest).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Tool,
                "VH646",
                format!("failed to install raw binary {}: {e}", dest.display()),
            )
        })?;
        ensure_executable(&dest)?;
        return Ok(vec![dest_name.to_owned()]);
    };

    let mut installed_names = Vec::with_capacity(effective_bins.len());
    for entry in &effective_bins {
        let owned_dest: String;
        let mut explicit_dest = false;
        let (src_spec, dest_name): (&str, &str) = if let Some((s, d)) = entry.split_once(':') {
            explicit_dest = true;
            (s.trim(), d.trim())
        } else {
            owned_dest = Path::new(entry)
                .file_name()
                .map_or_else(|| entry.clone(), |s| s.to_string_lossy().into_owned());
            (entry.as_str(), owned_dest.as_str())
        };
        let selector = build_archive_selector(src_spec, bin_path);
        let mut opts = InstallOptions::new(format, selector, dest_bin_dir, sha256);
        // Windows implicit bare-name destinations omit the rename entirely:
        // for a literal (non-wildcard) spec with an extensionless destination,
        // the selector regex `(^|/)name(\.exe)?$` already constrains the
        // selected member basename to `name` or `name.exe`, and rs-ospm
        // returns that basename unchanged as the destination (its exe-suffix
        // normalization is identity on Windows), so a bare `greeter` archive
        // member `greeter.exe` installs callable as `greeter.exe` instead of
        // extensionless `greeter`. Explicit `src:dest` destinations are always
        // exact, as are explicit extensions, wildcards, and every non-Windows
        // destination. Receipts recorded before this change keep their old
        // (extensionless) binary names and installed files until the tool is
        // reinstalled (remove + install or a version bump); they are not
        // silently migrated — reinstall is the supported repair.
        let implicit_bare_dest = !explicit_dest
            && !src_spec.contains('*')
            && !src_spec.contains('?')
            && Path::new(dest_name).extension().is_none();
        opts.rename = if cfg!(windows) && implicit_bare_dest {
            None
        } else {
            Some(dest_name.to_owned())
        };
        let file = File::open(payload_path).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Tool,
                "VH647",
                format!("failed to open {}: {e}", payload_path.display()),
            )
        })?;
        let out_path = install_reader(file, &opts).map_err(|e| {
            Diagnostic::new(
                DiagnosticCategory::Tool,
                "VH646",
                format!("failed to extract binary {src_spec:?} from {asset_name}: {e}"),
            )
        })?;
        ensure_executable(&out_path)?;
        installed_names.push(out_path.file_name().map_or_else(
            || dest_name.to_owned(),
            |s| s.to_string_lossy().into_owned(),
        ));
    }
    Ok(installed_names)
}

fn build_archive_selector(src_spec: &str, bin_path: Option<&str>) -> Selector {
    if src_spec.contains('*') || src_spec.contains('?') {
        return Selector::Glob(if let Some(bp) = bin_path {
            format!("**/{}/{src_spec}", bp.trim_matches('/'))
        } else {
            format!("**/{src_spec}")
        });
    }
    if let Some(bp) = bin_path {
        let clean = format!(
            "{}/{}",
            bp.trim_matches('/'),
            src_spec.trim_start_matches('/')
        );
        return Selector::Regex(format!(r"(^|/){}(\.exe)?$", regex::escape(&clean)));
    }
    Selector::Regex(format!(
        r"(^|/){}(\.exe)?$",
        regex::escape(src_spec.trim_start_matches('/'))
    ))
}

fn parse_format_name(raw: &str) -> Result<Format, Diagnostic> {
    match raw.trim().to_ascii_lowercase().trim_start_matches('.') {
        "tar.gz" | "tgz" => Ok(Format::TarGz),
        "zip" => Ok(Format::Zip),
        "tar.xz" | "txz" => Ok(Format::TarXz),
        "tar.bz2" | "tbz2" => Ok(Format::TarBz2),
        "tar" => Ok(Format::Tar),
        other => Err(Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH342",
            format!("unsupported archive format {other:?}"),
        )),
    }
}

#[cfg(unix)]
fn ensure_executable(path: &Path) -> Result<(), Diagnostic> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = std::fs::metadata(path)
        .map_err(|e| Diagnostic::new(DiagnosticCategory::Tool, "VH649", e.to_string()))?
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms)
        .map_err(|e| Diagnostic::new(DiagnosticCategory::Tool, "VH649", e.to_string()))
}

#[allow(clippy::unnecessary_wraps)]
#[cfg(not(unix))]
fn ensure_executable(_path: &Path) -> Result<(), Diagnostic> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(name: &str) -> GithubAsset {
        GithubAsset {
            name: name.to_owned(),
            browser_download_url: format!("https://example.com/{name}"),
            digest: None,
        }
    }

    #[test]
    fn selects_mise_style_templates_globs_and_excludes() {
        let assets = vec![
            mk("ripgrep-14.1.0-x86_64-unknown-linux-musl.tar.gz"),
            mk("ripgrep-14.1.0-x86_64-unknown-linux-gnu.tar.gz"),
            mk("ripgrep-14.1.0-x86_64-unknown-linux-musl.tar.gz.sha256"),
            mk("ripgrep-14.1.0-aarch64-apple-darwin.tar.gz"),
        ];
        let target = Target::new("linux", "x86_64");
        let mut tool = ToolDeclaration {
            id: "ripgrep".into(),
            libc: Some("musl".into()),
            ..ToolDeclaration::default()
        };
        let picked = select_github_asset(&assets, &target, "v14.1.0", &tool).unwrap();
        assert_eq!(
            picked.name,
            "ripgrep-14.1.0-x86_64-unknown-linux-musl.tar.gz"
        );

        tool.libc = None;
        tool.exclude = vec!["*musl*".into()];
        let picked_gnu = select_github_asset(&assets, &target, "v14.1.0", &tool).unwrap();
        assert_eq!(
            picked_gnu.name,
            "ripgrep-14.1.0-x86_64-unknown-linux-gnu.tar.gz"
        );

        tool.exclude.clear();
        tool.asset_pattern = Some("ripgrep-{version}-{arch}-apple-darwin.tar.gz".into());
        let mac = Target::new("macos", "aarch64");
        let picked_mac = select_github_asset(&assets, &mac, "v14.1.0", &tool).unwrap();
        assert_eq!(
            picked_mac.name,
            "ripgrep-14.1.0-aarch64-apple-darwin.tar.gz"
        );
    }

    #[test]
    fn parses_checksums_file_for_matching_asset() {
        let sum = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  foo.tar.gz\n\
                   aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  bar.tar.gz\n";
        assert_eq!(
            extract_sha256_for_asset(sum, "foo.tar.gz").as_deref(),
            Some("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")
        );
    }
}
