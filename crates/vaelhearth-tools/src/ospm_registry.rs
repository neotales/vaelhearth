//! `OspmRegistry` implementing [`vael_mod_ospm::OspmHostBridge`] over `rs-ospm`
//! consolidated backends (`apt`, `pacman`, `dnf`, `yum`, `flatpak`, `aur`,
//! `brew`, `macports`, `freebsd-ports`, `choco`, `winget`, `scoop`, `cargo`, `go`,
//! `pnpm`, `bun`, `npm`, `deno`, `uv`, `dotnet`, `gem`, `composer`, `cabal`,
//! `jbang`, `luarocks`, `mint`, `mix`, `rv`) and CLI drivers (`apk`, `zypper`,
//! `pipx`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use neotales_ospm_core::{
    ActionOptions, Install, IsInstalled, List, Package, PackageName, Pin, QueryOptions, Remove,
    Search, Update, UpdateSources,
};
use neotales_ospm_lang_tools::{
    bun::{Bun, PackageName as BunName, PackageSpec as BunSpec},
    cabal::Cabal,
    cargo::Cargo as CargoOspm,
    composer::{Composer, ComposerPackage},
    deno::{
        Deno, ExecutableName as DenoExecName, GlobalTool as DenoGlobalTool,
        RegistryPackage as DenoRegistryPkg, ScriptSource as DenoScriptSource,
    },
    dotnet::DotnetTool,
    gem::Gem,
    go::{Go, GoCommand},
    jbang::{Jbang, JbangAppRef},
    luarocks::LuaRocks,
    mint::{Mint, MintPackage},
    mix::MixEscript,
    npm::{Npm, NpmPackage},
    pnpm::{
        PackageName as PnpmName, PackageSpec as PnpmSpec, Pnpm, SearchOptions as PnpmSearchOptions,
    },
    rv::RvTool,
    uv::UvTool,
};
use neotales_ospm_linux::{
    apt_cli::Apt,
    aur::Aur,
    dnf_cli::Dnf,
    flatpak_cli::{Flatpak, FlatpakScope},
    pacman_cli::Pacman,
    yum_cli::Yum,
};
use neotales_ospm_unix::{
    brew::{Brew, CaskToken, FormulaName},
    freebsd_ports::{FreeBsdPorts, PortOrigin},
    macports_cli::MacPorts,
};
use neotales_ospm_windows::{
    chocolatey_cli::Chocolatey,
    scoop_cli::{Scoop, ScoopScope},
    winget_cli::{Winget, WingetScope},
};
use vael_mod_ospm::{
    OspmHostBridge, OspmManagerInfo, OspmOpOptions, OspmOpResult, OspmPackageInfo,
};
use vaelhearth_core::{Diagnostic, DiagnosticCategory};

/// Static descriptor for a registered package manager backend.
#[derive(Clone, Copy)]
struct BackendSpec {
    name: &'static str,
    aliases: &'static [&'static str],
    kind: &'static str,
    executable: &'static str,
    capabilities: &'static [&'static str],
}

const BACKENDS: &[BackendSpec] = &[
    BackendSpec {
        name: "apt",
        aliases: &["apt-get"],
        kind: "os",
        executable: "apt-get",
        capabilities: &[
            "install",
            "remove",
            "update",
            "isInstalled",
            "list",
            "search",
            "updateSources",
            "pin",
            "unpin",
        ],
    },
    BackendSpec {
        name: "pacman",
        aliases: &[],
        kind: "os",
        executable: "pacman",
        capabilities: &[
            "install",
            "remove",
            "update",
            "isInstalled",
            "list",
            "search",
            "updateSources",
        ],
    },
    BackendSpec {
        name: "dnf",
        aliases: &["dnf5"],
        kind: "os",
        executable: "dnf",
        capabilities: &[
            "install",
            "remove",
            "update",
            "isInstalled",
            "list",
            "search",
            "updateSources",
        ],
    },
    BackendSpec {
        name: "yum",
        aliases: &[],
        kind: "os",
        executable: "yum",
        capabilities: &[
            "install",
            "remove",
            "update",
            "isInstalled",
            "list",
            "search",
            "updateSources",
        ],
    },
    BackendSpec {
        name: "apk",
        aliases: &[],
        kind: "os",
        executable: "apk",
        capabilities: &[
            "install",
            "remove",
            "update",
            "isInstalled",
            "list",
            "search",
            "updateSources",
        ],
    },
    BackendSpec {
        name: "zypper",
        aliases: &[],
        kind: "os",
        executable: "zypper",
        capabilities: &[
            "install",
            "remove",
            "update",
            "isInstalled",
            "list",
            "search",
            "updateSources",
        ],
    },
    BackendSpec {
        name: "flatpak",
        aliases: &[],
        kind: "os",
        executable: "flatpak",
        capabilities: &[
            "install",
            "remove",
            "update",
            "isInstalled",
            "list",
            "search",
            "updateSources",
        ],
    },
    BackendSpec {
        name: "aur",
        aliases: &[],
        kind: "os",
        executable: "pacman",
        capabilities: &["remove", "isInstalled", "list", "search"],
    },
    BackendSpec {
        name: "brew",
        aliases: &["homebrew"],
        kind: "os",
        executable: "brew",
        capabilities: &[
            "install",
            "remove",
            "update",
            "isInstalled",
            "list",
            "search",
        ],
    },
    BackendSpec {
        name: "macports",
        aliases: &["port"],
        kind: "os",
        executable: "port",
        capabilities: &[
            "install",
            "remove",
            "update",
            "isInstalled",
            "list",
            "search",
            "updateSources",
        ],
    },
    BackendSpec {
        name: "freebsd-ports",
        aliases: &["ports", "freebsdports"],
        kind: "os",
        executable: "make",
        capabilities: &["install", "remove", "isInstalled", "list", "search"],
    },
    BackendSpec {
        name: "choco",
        aliases: &["chocolatey"],
        kind: "os",
        executable: "choco",
        capabilities: &[
            "install",
            "remove",
            "update",
            "isInstalled",
            "list",
            "search",
        ],
    },
    BackendSpec {
        name: "winget",
        aliases: &[],
        kind: "os",
        executable: "winget",
        capabilities: &[
            "install",
            "remove",
            "update",
            "isInstalled",
            "list",
            "search",
            "updateSources",
        ],
    },
    BackendSpec {
        name: "scoop",
        aliases: &[],
        kind: "os",
        executable: "scoop",
        capabilities: &[
            "install",
            "remove",
            "update",
            "isInstalled",
            "list",
            "search",
        ],
    },
    BackendSpec {
        name: "cargo",
        aliases: &[],
        kind: "lang",
        executable: "cargo",
        capabilities: &["install", "remove", "isInstalled", "list", "search"],
    },
    BackendSpec {
        name: "go",
        aliases: &["golang"],
        kind: "lang",
        executable: "go",
        capabilities: &["install"],
    },
    BackendSpec {
        name: "pnpm",
        aliases: &[],
        kind: "lang",
        executable: "pnpm",
        capabilities: &["install", "remove", "isInstalled", "list", "search"],
    },
    BackendSpec {
        name: "bun",
        aliases: &[],
        kind: "lang",
        executable: "bun",
        capabilities: &["install", "remove", "isInstalled", "list"],
    },
    BackendSpec {
        name: "npm",
        aliases: &[],
        kind: "lang",
        executable: "npm",
        capabilities: &[
            "install",
            "remove",
            "update",
            "isInstalled",
            "list",
            "search",
        ],
    },
    BackendSpec {
        name: "deno",
        aliases: &[],
        kind: "lang",
        executable: "deno",
        capabilities: &["install", "remove", "isInstalled", "list"],
    },
    BackendSpec {
        name: "uv",
        aliases: &[],
        kind: "lang",
        executable: "uv",
        capabilities: &["install", "remove", "update", "isInstalled", "list"],
    },
    BackendSpec {
        name: "pipx",
        aliases: &[],
        kind: "lang",
        executable: "pipx",
        capabilities: &["install", "remove", "update", "isInstalled", "list"],
    },
    BackendSpec {
        name: "dotnet",
        aliases: &["dotnet-tool"],
        kind: "lang",
        executable: "dotnet",
        capabilities: &[
            "install",
            "remove",
            "update",
            "isInstalled",
            "list",
            "search",
        ],
    },
    BackendSpec {
        name: "gem",
        aliases: &["rubygems"],
        kind: "lang",
        executable: "gem",
        capabilities: &[
            "install",
            "remove",
            "update",
            "isInstalled",
            "list",
            "search",
        ],
    },
    BackendSpec {
        name: "composer",
        aliases: &[],
        kind: "lang",
        executable: "composer",
        capabilities: &[
            "install",
            "remove",
            "update",
            "isInstalled",
            "list",
            "search",
        ],
    },
    BackendSpec {
        name: "cabal",
        aliases: &[],
        kind: "lang",
        executable: "cabal",
        capabilities: &["install", "isInstalled", "list", "search", "updateSources"],
    },
    BackendSpec {
        name: "jbang",
        aliases: &[],
        kind: "lang",
        executable: "jbang",
        capabilities: &["install", "remove", "isInstalled", "list"],
    },
    BackendSpec {
        name: "luarocks",
        aliases: &[],
        kind: "lang",
        executable: "luarocks",
        capabilities: &["install", "remove", "isInstalled", "list", "search"],
    },
    BackendSpec {
        name: "mint",
        aliases: &[],
        kind: "lang",
        executable: "mint",
        capabilities: &["install", "remove", "isInstalled", "list"],
    },
    BackendSpec {
        name: "mix",
        aliases: &["mix-escript"],
        kind: "lang",
        executable: "mix",
        capabilities: &["install", "remove", "isInstalled", "list"],
    },
    BackendSpec {
        name: "rv",
        aliases: &[],
        kind: "lang",
        executable: "rv",
        capabilities: &["install", "remove", "isInstalled", "list"],
    },
];

/// Registry of OS and global language package managers exposed to `vael:ospm`.
#[derive(Clone, Debug, Default)]
pub struct OspmRegistry;

impl OspmRegistry {
    /// Creates a new registry probing executables dynamically against active task `PATH`.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

fn find_spec(name: &str) -> Option<&'static BackendSpec> {
    let lower = name.trim().to_ascii_lowercase();
    BACKENDS
        .iter()
        .find(|s| s.name == lower || s.aliases.contains(&lower.as_str()))
}

fn resolve_executable(bin: &str, path_env: Option<&str>) -> Option<PathBuf> {
    if let Some(paths) = path_env {
        for dir in std::env::split_paths(paths) {
            if let Some(found) = crate::shims::find_bin_in_dir(&dir, bin) {
                return Some(found);
            }
        }
    }
    neotales_exec::which(bin)
}

fn manager_is_available(spec: &BackendSpec, exe: Option<&Path>, path_env: Option<&str>) -> bool {
    let Some(_) = exe else {
        return false;
    };
    if spec.name == "freebsd-ports" {
        return resolve_executable("pkg", path_env).is_some();
    }
    true
}

fn require_exe(spec: &BackendSpec, path_env: Option<&str>) -> Result<PathBuf, Diagnostic> {
    resolve_executable(spec.executable, path_env).ok_or_else(|| {
        Diagnostic::new(
            DiagnosticCategory::Tool,
            "VH650",
            format!(
                "package manager {:?} (`{}`) was not found on PATH",
                spec.name, spec.executable
            ),
        )
    })
}

fn parse_pkg_spec(raw: &str, explicit_version: Option<&str>) -> (String, Option<String>) {
    let trimmed = raw.trim();
    let (name, inline_ver) = match trimmed.rfind('@') {
        Some(idx) if idx > 0 => (&trimmed[..idx], Some(&trimmed[idx + 1..])),
        _ => (trimmed, None),
    };
    let ver = explicit_version
        .or(inline_ver)
        .map(str::trim)
        .filter(|v| !v.is_empty() && !v.eq_ignore_ascii_case("latest"))
        .map(str::to_owned);
    (name.to_owned(), ver)
}

fn map_ospm_err(manager: &str, op: &str, err: impl std::fmt::Display) -> Diagnostic {
    Diagnostic::new(
        DiagnosticCategory::Tool,
        "VH651",
        format!("ospm `{manager}` {op} failed: {err}"),
    )
}

fn pkg_name(name: &str) -> Result<PackageName, Diagnostic> {
    PackageName::new(name)
        .map_err(|e| Diagnostic::new(DiagnosticCategory::Usage, "VH206", e.to_string()))
}

fn map_packages(pkgs: Vec<Package>) -> Vec<OspmPackageInfo> {
    pkgs.into_iter()
        .map(|p| OspmPackageInfo {
            name: p.name,
            version: p.version,
            metadata: p.metadata,
        })
        .collect()
}

fn query_options(opts: &OspmOpOptions) -> QueryOptions {
    let mut query = QueryOptions::default();
    query.version.clone_from(&opts.version);
    query.flags.clone_from(&opts.extra_args);
    query
}

fn action_options(version: Option<&str>, extra_args: &[String]) -> ActionOptions {
    let mut action = ActionOptions::new().with_flags(extra_args.iter().cloned());
    if let Some(v) = version {
        action = action.with_version(v);
    }
    action
}

fn npm_pkg(raw: &str, explicit_version: Option<&str>) -> Result<NpmPackage, Diagnostic> {
    let (name, ver) = parse_pkg_spec(raw, explicit_version);
    match ver {
        Some(v) => NpmPackage::versioned(name, v),
        None => NpmPackage::new(name),
    }
    .map_err(|e| Diagnostic::new(DiagnosticCategory::Usage, "VH206", e.to_string()))
}

fn extract_flag_and_rest(extra_args: &[String], flag: &str) -> (Option<String>, Vec<String>) {
    let mut found = None;
    let mut rest = Vec::with_capacity(extra_args.len());
    let eq_prefix = format!("{flag}=");
    let mut iter = extra_args.iter();
    while let Some(arg) = iter.next() {
        if let Some(inline) = arg.strip_prefix(&eq_prefix) {
            found = Some(inline.to_owned());
        } else if arg == flag {
            if let Some(val) = iter.next() {
                found = Some(val.clone());
            }
        } else {
            rest.push(arg.clone());
        }
    }
    (found, rest)
}

fn make_deno(exe: &Path, opts: &OspmOpOptions) -> (Deno, Vec<String>) {
    let (root, rest) = extract_flag_and_rest(&opts.extra_args, "--root");
    let mut deno = Deno::with_executable(exe);
    if let Some(r) = root {
        deno = deno.with_install_root(r);
    }
    (deno, rest)
}

fn infer_deno_exec_name(raw: &str) -> &str {
    let stripped = raw
        .strip_prefix("jsr:")
        .or_else(|| raw.strip_prefix("npm:"))
        .unwrap_or(raw)
        .split(['?', '#'])
        .next()
        .unwrap_or(raw);
    let last = stripped.rsplit(['/', '\\']).next().unwrap_or(stripped);
    let no_ver = match last.rfind('@') {
        Some(idx) if idx > 0 => &last[..idx],
        _ => last,
    };
    no_ver
        .strip_suffix(".ts")
        .or_else(|| no_ver.strip_suffix(".mts"))
        .or_else(|| no_ver.strip_suffix(".js"))
        .or_else(|| no_ver.strip_suffix(".mjs"))
        .unwrap_or(no_ver)
}

fn deno_global_tool(
    raw: &str,
    explicit_version: Option<&str>,
    explicit_name: Option<&str>,
) -> Result<Option<DenoGlobalTool>, Diagnostic> {
    let trimmed = raw.trim();
    let exec_name = explicit_name.unwrap_or_else(|| infer_deno_exec_name(trimmed));
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        let script = DenoScriptSource::url(trimmed)
            .map_err(|e| Diagnostic::new(DiagnosticCategory::Usage, "VH206", e.to_string()))?;
        return DenoGlobalTool::script(exec_name, script)
            .map(Some)
            .map_err(|e| Diagnostic::new(DiagnosticCategory::Usage, "VH206", e.to_string()));
    }
    if let Some(spec) = trimmed.strip_prefix("jsr:") {
        let (pkg, ver) = parse_pkg_spec(spec, explicit_version);
        let Some(v) = ver else {
            return Ok(None);
        };
        let reg = DenoRegistryPkg::jsr(pkg, v)
            .map_err(|e| Diagnostic::new(DiagnosticCategory::Usage, "VH206", e.to_string()))?;
        return DenoGlobalTool::package(exec_name, reg)
            .map(Some)
            .map_err(|e| Diagnostic::new(DiagnosticCategory::Usage, "VH206", e.to_string()));
    }
    if let Some(spec) = trimmed.strip_prefix("npm:") {
        let (pkg, ver) = parse_pkg_spec(spec, explicit_version);
        let Some(v) = ver else {
            return Ok(None);
        };
        let reg = DenoRegistryPkg::npm(pkg, v)
            .map_err(|e| Diagnostic::new(DiagnosticCategory::Usage, "VH206", e.to_string()))?;
        return DenoGlobalTool::package(exec_name, reg)
            .map(Some)
            .map_err(|e| Diagnostic::new(DiagnosticCategory::Usage, "VH206", e.to_string()));
    }
    if Path::new(trimmed).extension().is_some_and(|ext| {
        ext.eq_ignore_ascii_case("ts")
            || ext.eq_ignore_ascii_case("mts")
            || ext.eq_ignore_ascii_case("js")
            || ext.eq_ignore_ascii_case("mjs")
    }) || trimmed.contains('/')
        || trimmed.contains('\\')
    {
        let script = DenoScriptSource::path(trimmed)
            .map_err(|e| Diagnostic::new(DiagnosticCategory::Usage, "VH206", e.to_string()))?;
        return DenoGlobalTool::script(exec_name, script)
            .map(Some)
            .map_err(|e| Diagnostic::new(DiagnosticCategory::Usage, "VH206", e.to_string()));
    }
    Ok(None)
}

fn deno_exec_name(raw: &str) -> Result<DenoExecName, Diagnostic> {
    let inferred = infer_deno_exec_name(raw.trim());
    DenoExecName::new(inferred)
        .map_err(|e| Diagnostic::new(DiagnosticCategory::Usage, "VH206", e.to_string()))
}

fn list_deno_packages(deno: &Deno, query: &str) -> Result<Vec<OspmPackageInfo>, Diagnostic> {
    let bin_dir = deno
        .bin_directory()
        .map_err(|e| map_ospm_err("deno", "list", e))?;
    let Ok(entries) = std::fs::read_dir(&bin_dir) else {
        return Ok(Vec::new());
    };
    let q_lower = query.trim().to_ascii_lowercase();
    let mut pkgs = Vec::new();
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let raw_name = entry.file_name().to_string_lossy().into_owned();
        let name = if cfg!(windows) {
            raw_name
                .strip_suffix(".cmd")
                .or_else(|| raw_name.strip_suffix(".CMD"))
                .or_else(|| raw_name.strip_suffix(".exe"))
                .or_else(|| raw_name.strip_suffix(".EXE"))
                .unwrap_or(&raw_name)
                .to_owned()
        } else {
            raw_name
        };
        if !name.is_empty() && (q_lower.is_empty() || name.to_ascii_lowercase().contains(&q_lower))
        {
            pkgs.push(OspmPackageInfo {
                name,
                version: String::new(),
                metadata: BTreeMap::new(),
            });
        }
    }
    pkgs.sort_by(|a, b| a.name.cmp(&b.name));
    pkgs.dedup_by(|a, b| a.name == b.name);
    Ok(pkgs)
}

fn ok_result(manager: &str, op: &str, packages: &[String]) -> OspmOpResult {
    OspmOpResult {
        ok: true,
        manager: manager.to_owned(),
        operation: op.to_owned(),
        packages: packages.to_vec(),
        message: None,
    }
}

fn run_cli_status(
    exe: &Path,
    args: &[&str],
    extra: &[String],
    path_env: Option<&str>,
    manager: &str,
    op: &str,
) -> Result<(), Diagnostic> {
    let mut cmd = neotales_exec::Command::new(exe).args(args).args(extra);
    if let Some(p) = path_env {
        cmd = cmd.env("PATH", p);
    }
    let out = cmd.output().map_err(|e| map_ospm_err(manager, op, e))?;
    if out.is_ok() {
        return Ok(());
    }
    let stderr = out.error_text();
    let stdout = out.text();
    let msg = if stderr.trim().is_empty() {
        stdout.trim()
    } else {
        stderr.trim()
    };
    Err(map_ospm_err(
        manager,
        op,
        format!("exit {}: {msg}", out.code),
    ))
}

fn run_cli_capture(
    exe: &Path,
    args: &[&str],
    extra: &[String],
    path_env: Option<&str>,
    manager: &str,
    op: &str,
) -> Result<neotales_exec::Output, Diagnostic> {
    let mut cmd = neotales_exec::Command::new(exe).args(args).args(extra);
    if let Some(p) = path_env {
        cmd = cmd.env("PATH", p);
    }
    cmd.output().map_err(|e| map_ospm_err(manager, op, e))
}

fn make_apt(exe: PathBuf, path_env: Option<&str>) -> Apt {
    let cache =
        resolve_executable("apt-cache", path_env).unwrap_or_else(|| PathBuf::from("apt-cache"));
    let dpkg =
        resolve_executable("dpkg-query", path_env).unwrap_or_else(|| PathBuf::from("dpkg-query"));
    let mark =
        resolve_executable("apt-mark", path_env).unwrap_or_else(|| PathBuf::from("apt-mark"));
    Apt::with_executable(exe).with_tools(cache, dpkg, mark)
}

fn make_freebsd_ports(exe: PathBuf, path_env: Option<&str>) -> FreeBsdPorts {
    let pkg = resolve_executable("pkg", path_env).unwrap_or_else(|| PathBuf::from("pkg"));
    FreeBsdPorts::new()
        .with_executables(exe, pkg)
        .with_batch(true)
}

fn make_winget(exe: &Path, opts: &OspmOpOptions) -> (Winget, Vec<String>) {
    let mut scope = opts.global.then_some(WingetScope::Machine);
    let (scope_val, rest) = extract_flag_and_rest(&opts.extra_args, "--scope");
    if let Some(v) = scope_val {
        if v.eq_ignore_ascii_case("machine") {
            scope = Some(WingetScope::Machine);
        } else if v.eq_ignore_ascii_case("user") {
            scope = Some(WingetScope::User);
        }
    }
    let wg = Winget::with_executable(exe)
        .with_scope(scope)
        .with_accept_agreements(true)
        .with_disable_interactivity(true);
    (wg, rest)
}

fn make_scoop(exe: &Path, opts: &OspmOpOptions) -> Scoop {
    let scope = if opts.global {
        ScoopScope::Global
    } else {
        ScoopScope::User
    };
    Scoop::with_executable(exe).with_scope(scope)
}

fn make_flatpak(exe: &Path, opts: &OspmOpOptions) -> Flatpak {
    let scope = if opts.global {
        FlatpakScope::System
    } else {
        FlatpakScope::User
    };
    Flatpak::with_executable(exe)
        .with_scope(scope)
        .with_noninteractive(true)
}

fn composer_pkg(raw: &str, ver: Option<&str>) -> Result<ComposerPackage, Diagnostic> {
    let (base, parsed_ver) = parse_pkg_spec(raw, ver);
    let spec = match parsed_ver {
        Some(v) if !base.contains(':') => format!("{base}:{v}"),
        _ => base,
    };
    ComposerPackage::new(spec)
        .map_err(|e| Diagnostic::new(DiagnosticCategory::Usage, "VH206", e.to_string()))
}

fn mint_pkg(raw: &str, opts: &OspmOpOptions) -> Result<MintPackage, Diagnostic> {
    let trimmed = raw.trim();
    let spec = match opts.version.as_deref() {
        Some(v) if !trimmed.contains('@') && !v.eq_ignore_ascii_case("latest") => {
            format!("{trimmed}@{v}")
        }
        _ => trimmed.to_owned(),
    };
    MintPackage::new(spec)
        .map_err(|e| Diagnostic::new(DiagnosticCategory::Usage, "VH206", e.to_string()))
}

fn install_os_pkg(
    manager: &str,
    exe: &Path,
    name: &str,
    ver: Option<&str>,
    opts: &OspmOpOptions,
) -> Result<(), Diagnostic> {
    let path_env = opts.path_env.as_deref();
    let act = action_options(ver, &opts.extra_args);
    match manager {
        "apt" => make_apt(exe.to_path_buf(), path_env)
            .install_with_options(&pkg_name(name)?, &act)
            .map_err(|e| map_ospm_err("apt", "install", e)),
        "pacman" => Pacman::with_executable(exe)
            .install_with_options(&pkg_name(name)?, &act)
            .map_err(|e| map_ospm_err("pacman", "install", e)),
        "dnf" => Dnf::with_executable(exe)
            .with_assume_yes(true)
            .install_with_options(&pkg_name(name)?, &act)
            .map_err(|e| map_ospm_err("dnf", "install", e)),
        "yum" => Yum::with_executable(exe)
            .with_assume_yes(true)
            .install_with_options(&pkg_name(name)?, &act)
            .map_err(|e| map_ospm_err("yum", "install", e)),
        "flatpak" => make_flatpak(exe, opts)
            .install_with_options(&pkg_name(name)?, &act)
            .map_err(|e| map_ospm_err("flatpak", "install", e)),
        "aur" => Err(map_ospm_err(
            "aur",
            "install",
            "aur does not automatically build or install PKGBUILDs",
        )),
        "brew" => {
            let brew = Brew::with_executable(exe);
            if opts.cask {
                let tok = CaskToken::new(name).map_err(|e| map_ospm_err("brew", "install", e))?;
                brew.install_cask(&tok)
            } else {
                let f = FormulaName::new(name).map_err(|e| map_ospm_err("brew", "install", e))?;
                brew.install_formula(&f)
            }
            .map_err(|e| map_ospm_err("brew", "install", e))
        }
        "macports" => MacPorts::with_executable(exe)
            .install_with_options(&pkg_name(name)?, &act)
            .map_err(|e| map_ospm_err("macports", "install", e)),
        "freebsd-ports" => {
            let origin = PortOrigin::new(name)
                .map_err(|e| Diagnostic::new(DiagnosticCategory::Usage, "VH206", e.to_string()))?;
            make_freebsd_ports(exe.to_path_buf(), path_env)
                .install(&origin)
                .map_err(|e| map_ospm_err("freebsd-ports", "install", e))
        }
        "choco" => {
            if ver.is_none() && opts.extra_args.is_empty() {
                Chocolatey::with_executable(exe)
                    .with_assume_yes(true)
                    .install_with_options(&pkg_name(name)?, &act)
                    .map_err(|e| map_ospm_err("choco", "install", e))
            } else {
                install_single_cli_pkg("choco", exe, name, ver, &opts.extra_args, path_env)
            }
        }
        "winget" => {
            let (wg, rest) = make_winget(exe, opts);
            wg.install_with_options(&pkg_name(name)?, &action_options(ver, &rest))
                .map_err(|e| map_ospm_err("winget", "install", e))
        }
        "scoop" => make_scoop(exe, opts)
            .install_with_options(&pkg_name(name)?, &act)
            .map_err(|e| map_ospm_err("scoop", "install", e)),
        cli => install_single_cli_pkg(cli, exe, name, ver, &opts.extra_args, path_env),
    }
}

fn install_lang_pkg(
    manager: &str,
    exe: &Path,
    raw: &str,
    opts: &OspmOpOptions,
) -> Result<(), Diagnostic> {
    let (name, ver) = parse_pkg_spec(raw, opts.version.as_deref());
    let path_env = opts.path_env.as_deref();
    let act = action_options(ver.as_deref(), &opts.extra_args);
    match manager {
        "cargo" => CargoOspm::with_executable(exe)
            .install_with_options(&pkg_name(&name)?, &act)
            .map_err(|e| map_ospm_err("cargo", "install", e)),
        "go" => {
            if let Some(v) = &ver {
                let gc = GoCommand::new(&name, v).map_err(|e| map_ospm_err("go", "install", e))?;
                Go::with_executable(exe)
                    .install(&gc)
                    .map_err(|e| map_ospm_err("go", "install", e))
            } else {
                let arg = format!("{name}@latest");
                run_cli_status(
                    exe,
                    &["install", &arg],
                    &opts.extra_args,
                    path_env,
                    "go",
                    "install",
                )
            }
        }
        "pnpm" => {
            let pspec = match ver {
                Some(ref v) => PnpmSpec::exact(&name, v),
                None => PnpmSpec::new(&name),
            }
            .map_err(|e| map_ospm_err("pnpm", "install", e))?;
            Pnpm::with_executable(exe)
                .add_global(&pspec)
                .map_err(|e| map_ospm_err("pnpm", "install", e))
        }
        "bun" => {
            let bspec = match ver {
                Some(ref v) => BunSpec::exact(&name, v),
                None => BunSpec::new(&name),
            }
            .map_err(|e| map_ospm_err("bun", "install", e))?;
            Bun::with_executable(exe)
                .add_global(&bspec)
                .map_err(|e| map_ospm_err("bun", "install", e))
        }
        "npm" => {
            let pkg = npm_pkg(raw, opts.version.as_deref())?;
            Npm::with_executable(exe)
                .install_package_with_flags(&pkg, &opts.extra_args)
                .map_err(|e| map_ospm_err("npm", "install", e))
        }
        "deno" => {
            let (explicit_name, after_name) = extract_flag_and_rest(&opts.extra_args, "--name");
            let temp_opts = OspmOpOptions {
                extra_args: after_name,
                ..opts.clone()
            };
            let (deno, rest_flags) = make_deno(exe, &temp_opts);
            if let Some(tool) =
                deno_global_tool(raw, opts.version.as_deref(), explicit_name.as_deref())?
            {
                deno.install_global_with_flags(&tool, &rest_flags)
                    .map(|_| ())
                    .map_err(|e| map_ospm_err("deno", "install", e))
            } else {
                install_single_cli_pkg(
                    "deno",
                    exe,
                    &name,
                    ver.as_deref(),
                    &opts.extra_args,
                    path_env,
                )
            }
        }
        "uv" | "dotnet" | "gem" | "cabal" | "luarocks" | "mix" | "rv" => {
            install_versioned_lang_pkg(manager, exe, &name, &act)
        }
        "composer" => Composer::with_executable(exe)
            .install(&composer_pkg(raw, opts.version.as_deref())?)
            .map_err(|e| map_ospm_err("composer", "install", e)),
        "jbang" => {
            let app = JbangAppRef::new(raw.trim())
                .map_err(|e| Diagnostic::new(DiagnosticCategory::Usage, "VH206", e.to_string()))?;
            Jbang::with_executable(exe)
                .install(&app, None)
                .map_err(|e| map_ospm_err("jbang", "install", e))
        }
        "mint" => Mint::with_executable(exe)
            .install(&mint_pkg(raw, opts)?)
            .map_err(|e| map_ospm_err("mint", "install", e)),
        cli => install_single_cli_pkg(cli, exe, &name, ver.as_deref(), &opts.extra_args, path_env),
    }
}

fn install_versioned_lang_pkg(
    manager: &str,
    exe: &Path,
    name: &str,
    act: &ActionOptions,
) -> Result<(), Diagnostic> {
    let pkg = pkg_name(name)?;
    let res = match manager {
        "uv" => UvTool::with_executable(exe)
            .install_with_options(&pkg, act)
            .map_err(|e| e.to_string()),
        "dotnet" => DotnetTool::with_executable(exe)
            .install_with_options(&pkg, act)
            .map_err(|e| e.to_string()),
        "gem" => Gem::with_executable(exe)
            .install_with_options(&pkg, act)
            .map_err(|e| e.to_string()),
        "cabal" => Cabal::with_executable(exe)
            .install_with_options(&pkg, act)
            .map_err(|e| e.to_string()),
        "luarocks" => LuaRocks::with_executable(exe)
            .install_with_options(&pkg, act)
            .map_err(|e| e.to_string()),
        "mix" => MixEscript::with_executable(exe)
            .install_with_options(&pkg, act)
            .map_err(|e| e.to_string()),
        "rv" => RvTool::with_executable(exe)
            .install_with_options(&pkg, act)
            .map_err(|e| e.to_string()),
        other => {
            return Err(map_ospm_err(
                other,
                "install",
                "unsupported versioned backend",
            ));
        }
    };
    res.map_err(|e| map_ospm_err(manager, "install", e))
}

fn remove_os_pkg(
    manager: &str,
    exe: &Path,
    name: &str,
    opts: &OspmOpOptions,
) -> Result<(), Diagnostic> {
    let path_env = opts.path_env.as_deref();
    let act = action_options(None, &opts.extra_args);
    match manager {
        "apt" => make_apt(exe.to_path_buf(), path_env)
            .remove_with_options(&pkg_name(name)?, &act)
            .map_err(|e| map_ospm_err("apt", "remove", e)),
        "pacman" => Pacman::with_executable(exe)
            .remove_with_options(&pkg_name(name)?, &act)
            .map_err(|e| map_ospm_err("pacman", "remove", e)),
        "dnf" => Dnf::with_executable(exe)
            .with_assume_yes(true)
            .remove_with_options(&pkg_name(name)?, &act)
            .map_err(|e| map_ospm_err("dnf", "remove", e)),
        "yum" => Yum::with_executable(exe)
            .with_assume_yes(true)
            .remove_with_options(&pkg_name(name)?, &act)
            .map_err(|e| map_ospm_err("yum", "remove", e)),
        "flatpak" => make_flatpak(exe, opts)
            .remove_with_options(&pkg_name(name)?, &act)
            .map_err(|e| map_ospm_err("flatpak", "remove", e)),
        "aur" => Aur::new()
            .with_pacman(exe)
            .with_assume_yes(true)
            .remove_with_options(&pkg_name(name)?, &act)
            .map_err(|e| map_ospm_err("aur", "remove", e)),
        "brew" => {
            let brew = Brew::with_executable(exe);
            if opts.cask {
                let tok = CaskToken::new(name).map_err(|e| map_ospm_err("brew", "remove", e))?;
                brew.uninstall_cask(&tok)
            } else {
                let f = FormulaName::new(name).map_err(|e| map_ospm_err("brew", "remove", e))?;
                brew.uninstall_formula(&f)
            }
            .map_err(|e| map_ospm_err("brew", "remove", e))
        }
        "macports" => MacPorts::with_executable(exe)
            .remove_with_options(&pkg_name(name)?, &act)
            .map_err(|e| map_ospm_err("macports", "remove", e)),
        "freebsd-ports" => {
            let origin = PortOrigin::new(name)
                .map_err(|e| Diagnostic::new(DiagnosticCategory::Usage, "VH206", e.to_string()))?;
            make_freebsd_ports(exe.to_path_buf(), path_env)
                .deinstall(&origin)
                .map_err(|e| map_ospm_err("freebsd-ports", "remove", e))
        }
        "choco" => Chocolatey::with_executable(exe)
            .with_assume_yes(true)
            .remove_with_options(&pkg_name(name)?, &act)
            .map_err(|e| map_ospm_err("choco", "remove", e)),
        "winget" => {
            let (wg, rest) = make_winget(exe, opts);
            wg.remove_with_options(&pkg_name(name)?, &action_options(None, &rest))
                .map_err(|e| map_ospm_err("winget", "remove", e))
        }
        "scoop" => make_scoop(exe, opts)
            .remove_with_options(&pkg_name(name)?, &act)
            .map_err(|e| map_ospm_err("scoop", "remove", e)),
        cli => remove_single_cli_pkg(cli, exe, name, &opts.extra_args, path_env),
    }
}

fn remove_lang_pkg(
    manager: &str,
    exe: &Path,
    raw: &str,
    opts: &OspmOpOptions,
) -> Result<(), Diagnostic> {
    let (name, _) = parse_pkg_spec(raw, None);
    let path_env = opts.path_env.as_deref();
    let act = action_options(None, &opts.extra_args);
    match manager {
        "cargo" => CargoOspm::with_executable(exe)
            .remove_with_options(&pkg_name(&name)?, &act)
            .map_err(|e| map_ospm_err("cargo", "remove", e)),
        "pnpm" => Pnpm::with_executable(exe)
            .remove_global(&PnpmName::new(&name).map_err(|e| map_ospm_err("pnpm", "remove", e))?)
            .map_err(|e| map_ospm_err("pnpm", "remove", e)),
        "bun" => Bun::with_executable(exe)
            .remove_global(&BunName::new(&name).map_err(|e| map_ospm_err("bun", "remove", e))?)
            .map_err(|e| map_ospm_err("bun", "remove", e)),
        "npm" => {
            let pkg = npm_pkg(raw, None)?;
            Npm::with_executable(exe)
                .remove_package_with_flags(&pkg, &opts.extra_args)
                .map_err(|e| map_ospm_err("npm", "remove", e))
        }
        "deno" => {
            let (deno, rest_flags) = make_deno(exe, opts);
            let exec_name = deno_exec_name(raw)?;
            deno.uninstall_global_with_flags(&exec_name, &rest_flags)
                .map_err(|e| map_ospm_err("deno", "remove", e))
        }
        "uv" => UvTool::with_executable(exe)
            .remove_with_options(&pkg_name(&name)?, &act)
            .map_err(|e| map_ospm_err("uv", "remove", e)),
        "dotnet" => DotnetTool::with_executable(exe)
            .remove_with_options(&pkg_name(&name)?, &act)
            .map_err(|e| map_ospm_err("dotnet", "remove", e)),
        "gem" => Gem::with_executable(exe)
            .remove_with_options(&pkg_name(&name)?, &act)
            .map_err(|e| map_ospm_err("gem", "remove", e)),
        "composer" => Composer::with_executable(exe)
            .remove(&composer_pkg(raw, None)?)
            .map_err(|e| map_ospm_err("composer", "remove", e)),
        "jbang" => Jbang::with_executable(exe)
            .uninstall(&pkg_name(&name)?)
            .map_err(|e| map_ospm_err("jbang", "remove", e)),
        "luarocks" => LuaRocks::with_executable(exe)
            .remove_with_options(&pkg_name(&name)?, &act)
            .map_err(|e| map_ospm_err("luarocks", "remove", e)),
        "mint" => Mint::with_executable(exe)
            .uninstall(&pkg_name(&name)?)
            .map_err(|e| map_ospm_err("mint", "remove", e)),
        "mix" => MixEscript::with_executable(exe)
            .remove_with_options(&pkg_name(&name)?, &act)
            .map_err(|e| map_ospm_err("mix", "remove", e)),
        "rv" => RvTool::with_executable(exe)
            .remove_with_options(&pkg_name(&name)?, &act)
            .map_err(|e| map_ospm_err("rv", "remove", e)),
        cli => remove_single_cli_pkg(cli, exe, &name, &opts.extra_args, path_env),
    }
}

#[allow(clippy::too_many_lines)]
fn update_os_pkgs(
    manager: &str,
    exe: &Path,
    packages: &[String],
    opts: &OspmOpOptions,
) -> Result<(), Diagnostic> {
    let path_env = opts.path_env.as_deref();
    let act = action_options(None, &opts.extra_args);
    match manager {
        "apt" => {
            let apt = make_apt(exe.to_path_buf(), path_env);
            for raw in packages {
                let (name, _) = parse_pkg_spec(raw, None);
                apt.update_with_options(&pkg_name(&name)?, &act)
                    .map_err(|e| map_ospm_err("apt", "update", e))?;
            }
            Ok(())
        }
        "brew" => {
            let brew = Brew::with_executable(exe);
            for raw in packages {
                let (name, _) = parse_pkg_spec(raw, None);
                if opts.cask {
                    let tok =
                        CaskToken::new(&name).map_err(|e| map_ospm_err("brew", "update", e))?;
                    brew.upgrade_cask(&tok)
                } else {
                    let f =
                        FormulaName::new(&name).map_err(|e| map_ospm_err("brew", "update", e))?;
                    brew.upgrade_formula(&f)
                }
                .map_err(|e| map_ospm_err("brew", "update", e))?;
            }
            Ok(())
        }
        "pacman" => update_pacman_cli(exe, packages, &opts.extra_args, path_env),
        "dnf" if packages.is_empty() => run_cli_status(
            exe,
            &["upgrade", "-y"],
            &opts.extra_args,
            path_env,
            "dnf",
            "update",
        ),
        "dnf" => update_with_trait(
            &Dnf::with_executable(exe).with_assume_yes(true),
            "dnf",
            packages,
            &act,
        ),
        "yum" if packages.is_empty() => run_cli_status(
            exe,
            &["update", "-y"],
            &opts.extra_args,
            path_env,
            "yum",
            "update",
        ),
        "yum" => update_with_trait(
            &Yum::with_executable(exe).with_assume_yes(true),
            "yum",
            packages,
            &act,
        ),
        "flatpak" => update_with_trait(&make_flatpak(exe, opts), "flatpak", packages, &act),
        "macports" => {
            update_with_trait(&MacPorts::with_executable(exe), "macports", packages, &act)
        }
        "choco" if packages.is_empty() => run_cli_status(
            exe,
            &["upgrade", "all", "-y"],
            &opts.extra_args,
            path_env,
            "choco",
            "update",
        ),
        "choco" => update_with_trait(
            &Chocolatey::with_executable(exe).with_assume_yes(true),
            "choco",
            packages,
            &act,
        ),
        "winget" if packages.is_empty() => run_cli_status(
            exe,
            &["upgrade", "--all", "--silent"],
            &opts.extra_args,
            path_env,
            "winget",
            "update",
        ),
        "winget" => {
            let (wg, rest) = make_winget(exe, opts);
            update_with_trait(&wg, "winget", packages, &action_options(None, &rest))
        }
        "scoop" if packages.is_empty() => run_cli_status(
            exe,
            &["update", "*"],
            &opts.extra_args,
            path_env,
            "scoop",
            "update",
        ),
        "scoop" => update_with_trait(&make_scoop(exe, opts), "scoop", packages, &act),
        "aur" => Err(map_ospm_err(
            "aur",
            "update",
            "aur does not automatically build or update PKGBUILDs",
        )),
        cli => update_cli_pkgs(cli, exe, packages, &opts.extra_args, path_env),
    }
}

fn update_lang_pkgs(
    manager: &str,
    exe: &Path,
    packages: &[String],
    opts: &OspmOpOptions,
) -> Result<(), Diagnostic> {
    let path_env = opts.path_env.as_deref();
    let act = action_options(None, &opts.extra_args);
    match manager {
        "uv" if packages.is_empty() => run_cli_status(
            exe,
            &["tool", "upgrade", "--all"],
            &opts.extra_args,
            path_env,
            "uv",
            "update",
        ),
        "uv" => update_with_trait(&UvTool::with_executable(exe), "uv", packages, &act),
        "dotnet" => update_with_trait(&DotnetTool::with_executable(exe), "dotnet", packages, &act),
        "gem" => update_with_trait(&Gem::with_executable(exe), "gem", packages, &act),
        "composer" => {
            let composer = Composer::with_executable(exe);
            for raw in packages {
                composer
                    .update(&composer_pkg(raw, None)?)
                    .map_err(|e| map_ospm_err("composer", "update", e))?;
            }
            Ok(())
        }
        cli => update_cli_pkgs(cli, exe, packages, &opts.extra_args, path_env),
    }
}

fn update_with_trait<T, E>(
    backend: &T,
    manager: &str,
    packages: &[String],
    act: &ActionOptions,
) -> Result<(), Diagnostic>
where
    T: Update<Error = E>,
    E: std::fmt::Display,
{
    for raw in packages {
        let (name, _) = parse_pkg_spec(raw, None);
        backend
            .update_with_options(&pkg_name(&name)?, act)
            .map_err(|e| map_ospm_err(manager, "update", e))?;
    }
    Ok(())
}

fn update_pacman_cli(
    exe: &Path,
    packages: &[String],
    extra: &[String],
    path_env: Option<&str>,
) -> Result<(), Diagnostic> {
    if packages.is_empty() {
        return run_cli_status(
            exe,
            &["-Syu", "--noconfirm"],
            extra,
            path_env,
            "pacman",
            "update",
        );
    }
    for raw in packages {
        let (name, _) = parse_pkg_spec(raw, None);
        run_cli_status(
            exe,
            &["-S", "--noconfirm", &name],
            extra,
            path_env,
            "pacman",
            "update",
        )?;
    }
    Ok(())
}

fn install_single_cli_pkg(
    name_mgr: &str,
    exe: &Path,
    pkg: &str,
    version: Option<&str>,
    extra: &[String],
    path_env: Option<&str>,
) -> Result<(), Diagnostic> {
    let mut owned_args: Vec<String> = match name_mgr {
        "choco" => {
            let mut a = vec!["install".into(), pkg.into(), "-y".into()];
            if let Some(v) = version {
                a.push("--version".into());
                a.push(v.into());
            }
            a
        }
        "apk" => vec!["add".into(), "--no-cache".into(), pkg.into()],
        "zypper" => vec!["install".into(), "-y".into(), pkg.into()],
        "npm" => {
            let spec = version.map_or_else(|| pkg.to_owned(), |v| format!("{pkg}@{v}"));
            vec!["install".into(), "-g".into(), spec]
        }
        "deno" => vec!["install".into(), "-g".into(), pkg.into()],
        "pipx" => {
            let spec = version.map_or_else(|| pkg.to_owned(), |v| format!("{pkg}=={v}"));
            vec!["install".into(), spec]
        }
        other => return Err(map_ospm_err(other, "install", "unsupported backend")),
    };
    owned_args.extend(extra.iter().cloned());
    let refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();
    run_cli_status(exe, &refs, &[], path_env, name_mgr, "install")
}

fn remove_single_cli_pkg(
    name_mgr: &str,
    exe: &Path,
    pkg: &str,
    extra: &[String],
    path_env: Option<&str>,
) -> Result<(), Diagnostic> {
    let args: Vec<&str> = match name_mgr {
        "zypper" => vec!["remove", "-y", pkg],
        "apk" => vec!["del", pkg],
        "npm" | "deno" => vec!["uninstall", "-g", pkg],
        "pipx" => vec!["uninstall", pkg],
        other => return Err(map_ospm_err(other, "remove", "unsupported backend")),
    };
    run_cli_status(exe, &args, extra, path_env, name_mgr, "remove")
}

fn update_cli_pkgs(
    name_mgr: &str,
    exe: &Path,
    packages: &[String],
    extra: &[String],
    path_env: Option<&str>,
) -> Result<(), Diagnostic> {
    if packages.is_empty() {
        let args: Vec<&str> = match name_mgr {
            "zypper" => vec!["update", "-y"],
            "apk" => vec!["upgrade"],
            "npm" => vec!["update", "-g"],
            "pipx" => vec!["upgrade-all"],
            other => return Err(map_ospm_err(other, "update", "unsupported backend")),
        };
        return run_cli_status(exe, &args, extra, path_env, name_mgr, "update");
    }
    for raw in packages {
        let (pkg, _) = parse_pkg_spec(raw, None);
        let args: Vec<&str> = match name_mgr {
            "zypper" => vec!["update", &pkg, "-y"],
            "apk" => vec!["upgrade", &pkg],
            "npm" => vec!["update", "-g", &pkg],
            "pipx" => vec!["update", &pkg],
            other => return Err(map_ospm_err(other, "update", "unsupported backend")),
        };
        run_cli_status(exe, &args, extra, path_env, name_mgr, "update")?;
    }
    Ok(())
}

impl OspmHostBridge for OspmRegistry {
    fn list_managers(&self, path_env: Option<&str>) -> Result<Vec<OspmManagerInfo>, Diagnostic> {
        Ok(BACKENDS
            .iter()
            .map(|spec| {
                let exe = resolve_executable(spec.executable, path_env);
                let available = manager_is_available(spec, exe.as_deref(), path_env);
                OspmManagerInfo {
                    name: spec.name.to_owned(),
                    kind: spec.kind.to_owned(),
                    executable: exe.as_ref().map(|p| p.to_string_lossy().into_owned()),
                    available,
                    capabilities: spec.capabilities.iter().map(|s| (*s).to_owned()).collect(),
                }
            })
            .collect())
    }

    fn manager_info(
        &self,
        name: &str,
        path_env: Option<&str>,
    ) -> Result<Option<OspmManagerInfo>, Diagnostic> {
        let Some(spec) = find_spec(name) else {
            return Ok(None);
        };
        let exe = resolve_executable(spec.executable, path_env);
        let available = manager_is_available(spec, exe.as_deref(), path_env);
        Ok(Some(OspmManagerInfo {
            name: spec.name.to_owned(),
            kind: spec.kind.to_owned(),
            executable: exe.as_ref().map(|p| p.to_string_lossy().into_owned()),
            available,
            capabilities: spec.capabilities.iter().map(|s| (*s).to_owned()).collect(),
        }))
    }

    fn install(
        &self,
        manager: &str,
        packages: &[String],
        opts: &OspmOpOptions,
    ) -> Result<OspmOpResult, Diagnostic> {
        let spec = find_spec(manager)
            .ok_or_else(|| map_ospm_err(manager, "install", "unknown package manager"))?;
        let exe = require_exe(spec, opts.path_env.as_deref())?;
        for raw in packages {
            if spec.kind == "os" {
                let (name, ver) = parse_pkg_spec(raw, opts.version.as_deref());
                install_os_pkg(spec.name, &exe, &name, ver.as_deref(), opts)?;
            } else {
                install_lang_pkg(spec.name, &exe, raw, opts)?;
            }
        }
        Ok(ok_result(spec.name, "install", packages))
    }

    fn remove(
        &self,
        manager: &str,
        packages: &[String],
        opts: &OspmOpOptions,
    ) -> Result<OspmOpResult, Diagnostic> {
        let spec = find_spec(manager)
            .ok_or_else(|| map_ospm_err(manager, "remove", "unknown package manager"))?;
        let exe = require_exe(spec, opts.path_env.as_deref())?;
        for raw in packages {
            if spec.kind == "os" {
                let (name, _) = parse_pkg_spec(raw, None);
                remove_os_pkg(spec.name, &exe, &name, opts)?;
            } else {
                remove_lang_pkg(spec.name, &exe, raw, opts)?;
            }
        }
        Ok(ok_result(spec.name, "remove", packages))
    }

    fn update(
        &self,
        manager: &str,
        packages: &[String],
        opts: &OspmOpOptions,
    ) -> Result<OspmOpResult, Diagnostic> {
        let spec = find_spec(manager)
            .ok_or_else(|| map_ospm_err(manager, "update", "unknown package manager"))?;
        let exe = require_exe(spec, opts.path_env.as_deref())?;
        if spec.kind == "os" {
            update_os_pkgs(spec.name, &exe, packages, opts)?;
        } else {
            update_lang_pkgs(spec.name, &exe, packages, opts)?;
        }
        Ok(ok_result(spec.name, "update", packages))
    }

    fn is_installed(
        &self,
        manager: &str,
        package: &str,
        opts: &OspmOpOptions,
    ) -> Result<bool, Diagnostic> {
        let spec = find_spec(manager)
            .ok_or_else(|| map_ospm_err(manager, "isInstalled", "unknown package manager"))?;
        let exe = require_exe(spec, opts.path_env.as_deref())?;
        let (name, _) = parse_pkg_spec(package, None);
        let path_env = opts.path_env.as_deref();
        match spec.name {
            "cargo" => is_inst_trait(&CargoOspm::with_executable(exe), "cargo", &name),
            "dnf" => is_inst_trait(&Dnf::with_executable(exe), "dnf", &name),
            "yum" => is_inst_trait(&Yum::with_executable(exe), "yum", &name),
            "flatpak" => is_inst_trait(&make_flatpak(&exe, opts), "flatpak", &name),
            "aur" => is_inst_trait(&Aur::new().with_pacman(exe), "aur", &name),
            "macports" => is_inst_trait(&MacPorts::with_executable(exe), "macports", &name),
            "choco" => is_inst_trait(&Chocolatey::with_executable(exe), "choco", &name),
            "winget" => {
                let (wg, _) = make_winget(&exe, opts);
                is_inst_trait(&wg, "winget", &name)
            }
            "scoop" => is_inst_trait(&make_scoop(&exe, opts), "scoop", &name),
            "npm" => Npm::with_executable(exe)
                .is_package_installed(&npm_pkg(package, None)?)
                .map_err(|e| map_ospm_err("npm", "isInstalled", e)),
            "deno" => {
                let (deno, _) = make_deno(&exe, opts);
                deno.is_global_installed(&deno_exec_name(package)?)
                    .map_err(|e| map_ospm_err("deno", "isInstalled", e))
            }
            "uv" => is_inst_trait(&UvTool::with_executable(exe), "uv", &name),
            "dotnet" => is_inst_trait(&DotnetTool::with_executable(exe), "dotnet", &name),
            "gem" => is_inst_trait(&Gem::with_executable(exe), "gem", &name),
            "cabal" => is_inst_trait(&Cabal::with_executable(exe), "cabal", &name),
            "luarocks" => is_inst_trait(&LuaRocks::with_executable(exe), "luarocks", &name),
            "mix" => is_inst_trait(&MixEscript::with_executable(exe), "mix", &name),
            "rv" => is_inst_trait(&RvTool::with_executable(exe), "rv", &name),
            "freebsd-ports" => {
                let origin = PortOrigin::new(&name).map_err(|e| {
                    Diagnostic::new(DiagnosticCategory::Usage, "VH206", e.to_string())
                })?;
                make_freebsd_ports(exe, path_env)
                    .is_installed(&origin)
                    .map_err(|e| map_ospm_err("freebsd-ports", "isInstalled", e))
            }
            "composer" => Composer::with_executable(exe)
                .is_installed(&composer_pkg(package, None)?)
                .map_err(|e| map_ospm_err("composer", "isInstalled", e)),
            "jbang" => Jbang::with_executable(exe)
                .is_installed(&pkg_name(&name)?)
                .map_err(|e| map_ospm_err("jbang", "isInstalled", e)),
            "mint" => Mint::with_executable(exe)
                .is_installed(package.trim())
                .map_err(|e| map_ospm_err("mint", "isInstalled", e)),
            _ => {
                let listed = self.list_packages(spec.name, &name, opts)?;
                Ok(listed.iter().any(|p| p.name.eq_ignore_ascii_case(&name)))
            }
        }
    }

    fn list_packages(
        &self,
        manager: &str,
        query: &str,
        opts: &OspmOpOptions,
    ) -> Result<Vec<OspmPackageInfo>, Diagnostic> {
        let spec = find_spec(manager)
            .ok_or_else(|| map_ospm_err(manager, "list", "unknown package manager"))?;
        let exe = require_exe(spec, opts.path_env.as_deref())?;
        if spec.kind == "os" {
            list_os_pkgs(spec.name, &exe, query, opts)
        } else {
            list_lang_pkgs(spec.name, &exe, query, opts)
        }
    }

    fn search(
        &self,
        manager: &str,
        query: &str,
        opts: &OspmOpOptions,
    ) -> Result<Vec<OspmPackageInfo>, Diagnostic> {
        let spec = find_spec(manager)
            .ok_or_else(|| map_ospm_err(manager, "search", "unknown package manager"))?;
        let exe = require_exe(spec, opts.path_env.as_deref())?;
        if spec.kind == "os" {
            search_os_pkgs(spec.name, &exe, query, opts)
        } else {
            search_lang_pkgs(spec.name, &exe, query, opts)
        }
    }

    fn update_sources(
        &self,
        manager: &str,
        opts: &OspmOpOptions,
    ) -> Result<OspmOpResult, Diagnostic> {
        let spec = find_spec(manager)
            .ok_or_else(|| map_ospm_err(manager, "updateSources", "unknown package manager"))?;
        let exe = require_exe(spec, opts.path_env.as_deref())?;
        let path_env = opts.path_env.as_deref();
        match spec.name {
            "apt" => make_apt(exe, path_env)
                .update_sources()
                .map_err(|e| map_ospm_err("apt", "updateSources", e))?,
            "dnf" => Dnf::with_executable(exe)
                .update_sources()
                .map_err(|e| map_ospm_err("dnf", "updateSources", e))?,
            "yum" => Yum::with_executable(exe)
                .update_sources()
                .map_err(|e| map_ospm_err("yum", "updateSources", e))?,
            "flatpak" => make_flatpak(&exe, opts)
                .update_sources()
                .map_err(|e| map_ospm_err("flatpak", "updateSources", e))?,
            "macports" => MacPorts::with_executable(exe)
                .update_sources()
                .map_err(|e| map_ospm_err("macports", "updateSources", e))?,
            "winget" => {
                let (wg, _) = make_winget(&exe, opts);
                wg.update_sources()
                    .map_err(|e| map_ospm_err("winget", "updateSources", e))?;
            }
            "cabal" => Cabal::with_executable(exe)
                .update_sources()
                .map_err(|e| map_ospm_err("cabal", "updateSources", e))?,
            "pacman" => run_cli_status(
                &exe,
                &["-Sy"],
                &opts.extra_args,
                path_env,
                "pacman",
                "updateSources",
            )?,
            "apk" => run_cli_status(
                &exe,
                &["update"],
                &opts.extra_args,
                path_env,
                "apk",
                "updateSources",
            )?,
            "zypper" => run_cli_status(
                &exe,
                &["refresh"],
                &opts.extra_args,
                path_env,
                "zypper",
                "updateSources",
            )?,
            other => {
                return Err(map_ospm_err(
                    other,
                    "updateSources",
                    "updateSources is not supported for this manager",
                ));
            }
        }
        Ok(ok_result(spec.name, "updateSources", &[]))
    }

    fn pin(
        &self,
        manager: &str,
        package: &str,
        opts: &OspmOpOptions,
    ) -> Result<OspmOpResult, Diagnostic> {
        let spec = find_spec(manager)
            .ok_or_else(|| map_ospm_err(manager, "pin", "unknown package manager"))?;
        let exe = require_exe(spec, opts.path_env.as_deref())?;
        let (name, _) = parse_pkg_spec(package, None);
        if spec.name == "apt" {
            make_apt(exe, opts.path_env.as_deref())
                .pin(&pkg_name(&name)?)
                .map_err(|e| map_ospm_err("apt", "pin", e))?;
            return Ok(ok_result("apt", "pin", &[name]));
        }
        Err(map_ospm_err(
            spec.name,
            "pin",
            "pin is not supported for this manager",
        ))
    }

    fn unpin(
        &self,
        manager: &str,
        package: &str,
        opts: &OspmOpOptions,
    ) -> Result<OspmOpResult, Diagnostic> {
        let spec = find_spec(manager)
            .ok_or_else(|| map_ospm_err(manager, "unpin", "unknown package manager"))?;
        let exe = require_exe(spec, opts.path_env.as_deref())?;
        let (name, _) = parse_pkg_spec(package, None);
        if spec.name == "apt" {
            make_apt(exe, opts.path_env.as_deref())
                .unpin(&pkg_name(&name)?)
                .map_err(|e| map_ospm_err("apt", "unpin", e))?;
            return Ok(ok_result("apt", "unpin", &[name]));
        }
        Err(map_ospm_err(
            spec.name,
            "unpin",
            "unpin is not supported for this manager",
        ))
    }
}

fn is_inst_trait<T, E>(backend: &T, manager: &str, name: &str) -> Result<bool, Diagnostic>
where
    T: IsInstalled<Error = E>,
    E: std::fmt::Display,
{
    backend
        .is_installed(&pkg_name(name)?)
        .map_err(|e| map_ospm_err(manager, "isInstalled", e))
}

fn list_os_pkgs(
    manager: &str,
    exe: &Path,
    query: &str,
    opts: &OspmOpOptions,
) -> Result<Vec<OspmPackageInfo>, Diagnostic> {
    let qopts = query_options(opts);
    let path_env = opts.path_env.as_deref();
    match manager {
        "apt" => make_apt(exe.to_path_buf(), path_env)
            .list(query, &qopts)
            .map(map_packages)
            .map_err(|e| map_ospm_err("apt", "list", e)),
        "dnf" => Dnf::with_executable(exe)
            .list(query, &qopts)
            .map(map_packages)
            .map_err(|e| map_ospm_err("dnf", "list", e)),
        "yum" => Yum::with_executable(exe)
            .list(query, &qopts)
            .map(map_packages)
            .map_err(|e| map_ospm_err("yum", "list", e)),
        "flatpak" => make_flatpak(exe, opts)
            .list(query, &qopts)
            .map(map_packages)
            .map_err(|e| map_ospm_err("flatpak", "list", e)),
        "aur" => Aur::new()
            .with_pacman(exe)
            .list(query, &qopts)
            .map(map_packages)
            .map_err(|e| map_ospm_err("aur", "list", e)),
        "brew" => list_brew_packages(exe, query),
        "macports" => MacPorts::with_executable(exe)
            .list(query, &qopts)
            .map(map_packages)
            .map_err(|e| map_ospm_err("macports", "list", e)),
        "freebsd-ports" => {
            let pkgs = make_freebsd_ports(exe.to_path_buf(), path_env)
                .list_installed()
                .map_err(|e| map_ospm_err("freebsd-ports", "list", e))?;
            Ok(filter_packages_by_query(pkgs, query))
        }
        "choco" => Chocolatey::with_executable(exe)
            .list(query, &qopts)
            .map(map_packages)
            .map_err(|e| map_ospm_err("choco", "list", e)),
        "winget" => {
            let (wg, rest) = make_winget(exe, opts);
            let mut wg_q = qopts;
            wg_q.flags = rest;
            wg.list(query, &wg_q)
                .map(map_packages)
                .map_err(|e| map_ospm_err("winget", "list", e))
        }
        "scoop" => make_scoop(exe, opts)
            .list(query, &qopts)
            .map(map_packages)
            .map_err(|e| map_ospm_err("scoop", "list", e)),
        cli => list_cli_packages(cli, exe, query, &opts.extra_args, path_env),
    }
}

fn list_lang_pkgs(
    manager: &str,
    exe: &Path,
    query: &str,
    opts: &OspmOpOptions,
) -> Result<Vec<OspmPackageInfo>, Diagnostic> {
    let qopts = query_options(opts);
    let path_env = opts.path_env.as_deref();
    match manager {
        "cargo" => CargoOspm::with_executable(exe)
            .list(query, &qopts)
            .map(map_packages)
            .map_err(|e| map_ospm_err("cargo", "list", e)),
        "pnpm" => {
            let pkgs = Pnpm::with_executable(exe)
                .list_global()
                .map_err(|e| map_ospm_err("pnpm", "list", e))?;
            Ok(pkgs
                .into_iter()
                .filter(|p| query.is_empty() || p.name.contains(query))
                .map(|p| OspmPackageInfo {
                    name: p.name,
                    version: p.version,
                    metadata: BTreeMap::new(),
                })
                .collect())
        }
        "bun" => {
            let deps = Bun::with_executable(exe)
                .list_global()
                .map_err(|e| map_ospm_err("bun", "list", e))?;
            Ok(deps
                .dependencies
                .into_iter()
                .filter(|p| query.is_empty() || p.name.contains(query))
                .map(|p| OspmPackageInfo {
                    name: p.name,
                    version: p.spec,
                    metadata: BTreeMap::new(),
                })
                .collect())
        }
        "npm" => Npm::with_executable(exe)
            .list(query, &qopts)
            .map(map_packages)
            .map_err(|e| map_ospm_err("npm", "list", e)),
        "deno" => {
            let (deno, _) = make_deno(exe, opts);
            list_deno_packages(&deno, query)
        }
        "uv" => UvTool::with_executable(exe)
            .list(query, &qopts)
            .map(map_packages)
            .map_err(|e| map_ospm_err("uv", "list", e)),
        "dotnet" => DotnetTool::with_executable(exe)
            .list(query, &qopts)
            .map(map_packages)
            .map_err(|e| map_ospm_err("dotnet", "list", e)),
        "gem" => Gem::with_executable(exe)
            .list(query, &qopts)
            .map(map_packages)
            .map_err(|e| map_ospm_err("gem", "list", e)),
        "cabal" => Cabal::with_executable(exe)
            .list(query, &qopts)
            .map(map_packages)
            .map_err(|e| map_ospm_err("cabal", "list", e)),
        "luarocks" => LuaRocks::with_executable(exe)
            .list(query, &qopts)
            .map(map_packages)
            .map_err(|e| map_ospm_err("luarocks", "list", e)),
        "mix" => MixEscript::with_executable(exe)
            .list(query, &qopts)
            .map(map_packages)
            .map_err(|e| map_ospm_err("mix", "list", e)),
        "rv" => RvTool::with_executable(exe)
            .list(query, &qopts)
            .map(map_packages)
            .map_err(|e| map_ospm_err("rv", "list", e)),
        "composer" => Composer::with_executable(exe)
            .list()
            .map(|pkgs| filter_packages_by_query(pkgs, query))
            .map_err(|e| map_ospm_err("composer", "list", e)),
        "jbang" => Jbang::with_executable(exe)
            .list()
            .map(|pkgs| filter_packages_by_query(pkgs, query))
            .map_err(|e| map_ospm_err("jbang", "list", e)),
        "mint" => Mint::with_executable(exe)
            .list()
            .map(|pkgs| filter_packages_by_query(pkgs, query))
            .map_err(|e| map_ospm_err("mint", "list", e)),
        cli => list_cli_packages(cli, exe, query, &opts.extra_args, path_env),
    }
}

fn search_os_pkgs(
    manager: &str,
    exe: &Path,
    query: &str,
    opts: &OspmOpOptions,
) -> Result<Vec<OspmPackageInfo>, Diagnostic> {
    let qopts = query_options(opts);
    let path_env = opts.path_env.as_deref();
    match manager {
        "apt" => make_apt(exe.to_path_buf(), path_env)
            .search(query, &qopts)
            .map(map_packages)
            .map_err(|e| map_ospm_err("apt", "search", e)),
        "dnf" => Dnf::with_executable(exe)
            .search(query, &qopts)
            .map(map_packages)
            .map_err(|e| map_ospm_err("dnf", "search", e)),
        "yum" => Yum::with_executable(exe)
            .search(query, &qopts)
            .map(map_packages)
            .map_err(|e| map_ospm_err("yum", "search", e)),
        "flatpak" => make_flatpak(exe, opts)
            .search(query, &qopts)
            .map(map_packages)
            .map_err(|e| map_ospm_err("flatpak", "search", e)),
        "aur" => Aur::new()
            .with_pacman(exe)
            .search(query, &qopts)
            .map(map_packages)
            .map_err(|e| map_ospm_err("aur", "search", e)),
        "macports" => MacPorts::with_executable(exe)
            .search(query, &qopts)
            .map(map_packages)
            .map_err(|e| map_ospm_err("macports", "search", e)),
        "freebsd-ports" => make_freebsd_ports(exe.to_path_buf(), path_env)
            .search(query)
            .map(map_packages)
            .map_err(|e| map_ospm_err("freebsd-ports", "search", e)),
        "choco" => Chocolatey::with_executable(exe)
            .search(query, &qopts)
            .map(map_packages)
            .map_err(|e| map_ospm_err("choco", "search", e)),
        "winget" => {
            let (wg, rest) = make_winget(exe, opts);
            let mut wg_q = qopts;
            wg_q.flags = rest;
            wg.search(query, &wg_q)
                .map(map_packages)
                .map_err(|e| map_ospm_err("winget", "search", e))
        }
        "scoop" => make_scoop(exe, opts)
            .search(query, &qopts)
            .map(map_packages)
            .map_err(|e| map_ospm_err("scoop", "search", e)),
        cli => search_cli_packages(cli, exe, query, &opts.extra_args, path_env),
    }
}

fn search_lang_pkgs(
    manager: &str,
    exe: &Path,
    query: &str,
    opts: &OspmOpOptions,
) -> Result<Vec<OspmPackageInfo>, Diagnostic> {
    let qopts = query_options(opts);
    let path_env = opts.path_env.as_deref();
    match manager {
        "cargo" => CargoOspm::with_executable(exe)
            .search(query, &qopts)
            .map(map_packages)
            .map_err(|e| map_ospm_err("cargo", "search", e)),
        "npm" => Npm::with_executable(exe)
            .search(query, &qopts)
            .map(map_packages)
            .map_err(|e| map_ospm_err("npm", "search", e)),
        "pnpm" => {
            let hits = Pnpm::with_executable(exe)
                .search(query, &PnpmSearchOptions::default())
                .map_err(|e| map_ospm_err("pnpm", "search", e))?;
            Ok(hits
                .into_iter()
                .map(|p| OspmPackageInfo {
                    name: p.name,
                    version: p.version,
                    metadata: BTreeMap::new(),
                })
                .collect())
        }
        "dotnet" => DotnetTool::with_executable(exe)
            .search(query, &qopts)
            .map(map_packages)
            .map_err(|e| map_ospm_err("dotnet", "search", e)),
        "gem" => Gem::with_executable(exe)
            .search(query, &qopts)
            .map(map_packages)
            .map_err(|e| map_ospm_err("gem", "search", e)),
        "composer" => Composer::with_executable(exe)
            .search(query)
            .map(map_packages)
            .map_err(|e| map_ospm_err("composer", "search", e)),
        "cabal" => Cabal::with_executable(exe)
            .search(query, &qopts)
            .map(map_packages)
            .map_err(|e| map_ospm_err("cabal", "search", e)),
        "luarocks" => LuaRocks::with_executable(exe)
            .search(query, &qopts)
            .map(map_packages)
            .map_err(|e| map_ospm_err("luarocks", "search", e)),
        cli => search_cli_packages(cli, exe, query, &opts.extra_args, path_env),
    }
}

fn list_brew_packages(exe: &Path, query: &str) -> Result<Vec<OspmPackageInfo>, Diagnostic> {
    let inst = Brew::with_executable(exe)
        .installed()
        .map_err(|e| map_ospm_err("brew", "list", e))?;
    let mut out = Vec::new();
    for f in inst.formulae {
        if query.is_empty() || f.name.contains(query) {
            out.push(OspmPackageInfo {
                name: f.name,
                version: f
                    .linked
                    .or_else(|| f.versions.first().cloned())
                    .unwrap_or_default(),
                metadata: BTreeMap::from([("type".into(), "formula".into())]),
            });
        }
    }
    for c in inst.casks {
        if query.is_empty() || c.token.contains(query) {
            out.push(OspmPackageInfo {
                name: c.token,
                version: c.version,
                metadata: BTreeMap::from([("type".into(), "cask".into())]),
            });
        }
    }
    Ok(out)
}

fn filter_packages_by_query(pkgs: Vec<Package>, query: &str) -> Vec<OspmPackageInfo> {
    let q_lower = query.trim().to_ascii_lowercase();
    pkgs.into_iter()
        .filter(|p| {
            q_lower.is_empty()
                || p.name.to_ascii_lowercase().contains(&q_lower)
                || p.metadata
                    .get("origin")
                    .is_some_and(|o| o.to_ascii_lowercase().contains(&q_lower))
        })
        .map(|p| OspmPackageInfo {
            name: p.name,
            version: p.version,
            metadata: p.metadata,
        })
        .collect()
}

fn list_cli_packages(
    manager: &str,
    exe: &Path,
    query: &str,
    extra: &[String],
    path_env: Option<&str>,
) -> Result<Vec<OspmPackageInfo>, Diagnostic> {
    let args: Vec<&str> = match manager {
        "pacman" => vec!["-Q"],
        "apk" => vec!["info", "-v"],
        "zypper" => vec!["se", "-i"],
        "npm" => vec!["list", "-g", "--depth=0", "--json"],
        "deno" => vec!["uninstall", "--help"],
        "pipx" => vec!["list", "--short"],
        other => return Err(map_ospm_err(other, "list", "unsupported backend")),
    };
    let out = run_cli_capture(exe, &args, extra, path_env, manager, "list")?;
    if !out.is_ok() {
        return Ok(Vec::new());
    }
    let text = out.text();
    Ok(parse_generic_pkg_lines(manager, &text, query))
}

fn search_cli_packages(
    manager: &str,
    exe: &Path,
    query: &str,
    extra: &[String],
    path_env: Option<&str>,
) -> Result<Vec<OspmPackageInfo>, Diagnostic> {
    let args: Vec<&str> = match manager {
        "pacman" => vec!["-Ss", query],
        "brew" | "npm" | "zypper" | "apk" => vec!["search", query],
        other => {
            return Err(map_ospm_err(
                other,
                "search",
                "search is not supported for this manager",
            ));
        }
    };
    let out = run_cli_capture(exe, &args, extra, path_env, manager, "search")?;
    if !out.is_ok() {
        return Ok(Vec::new());
    }
    let text = out.text();
    Ok(parse_generic_pkg_lines(manager, &text, query))
}

fn parse_generic_pkg_lines(manager: &str, text: &str, query: &str) -> Vec<OspmPackageInfo> {
    if manager == "npm"
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(text)
        && let Some(deps) = val.get("dependencies").and_then(|d| d.as_object())
    {
        return deps
            .iter()
            .filter(|(k, _)| query.is_empty() || k.contains(query))
            .map(|(k, v)| OspmPackageInfo {
                name: k.clone(),
                version: v
                    .get("version")
                    .and_then(|s| s.as_str())
                    .unwrap_or_default()
                    .to_owned(),
                metadata: BTreeMap::new(),
            })
            .collect();
    }

    let q_lower = query.to_ascii_lowercase();
    let mut pkgs = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty()
            || trimmed.starts_with('#')
            || trimmed.ends_with("packages installed.")
        {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let name = parts.next().unwrap_or_default().to_owned();
        let version = parts.next().unwrap_or_default().to_owned();
        if !name.is_empty() && (q_lower.is_empty() || name.to_ascii_lowercase().contains(&q_lower))
        {
            pkgs.push(OspmPackageInfo {
                name,
                version,
                metadata: BTreeMap::new(),
            });
        }
    }
    pkgs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn write_exec_shim(dir: &Path, name: &str, body: &str) {
        use std::io::Write as _;
        use std::process::{Command, Stdio};

        // Write via a child `sh` rather than opening a writable fd in this
        // process: parallel test `fork()`s can briefly inherit the fd across
        // threads and trigger `ETXTBSY` on a later `execve`.
        let path = dir.join(name);
        let mut child = Command::new("/bin/sh")
            .args(["-c", "umask 022 && cat > \"$1\" && chmod 0755 \"$1\"", "sh"])
            .arg(&path)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        {
            let mut stdin = child.stdin.take().unwrap();
            stdin.write_all(body.as_bytes()).unwrap();
            drop(stdin);
        }
        assert!(child.wait().unwrap().success());
    }

    #[test]
    fn ospm_registry_registers_consolidated_managers_and_aliases() {
        let reg = OspmRegistry::new();
        for (query, canonical, kind) in [
            ("flatpak", "flatpak", "os"),
            ("aur", "aur", "os"),
            ("port", "macports", "os"),
            ("freebsd-ports", "freebsd-ports", "os"),
            ("ports", "freebsd-ports", "os"),
            ("dotnet-tool", "dotnet", "lang"),
            ("rubygems", "gem", "lang"),
            ("composer", "composer", "lang"),
            ("cabal", "cabal", "lang"),
            ("jbang", "jbang", "lang"),
            ("luarocks", "luarocks", "lang"),
            ("mint", "mint", "lang"),
            ("mix-escript", "mix", "lang"),
            ("rv", "rv", "lang"),
            ("uv", "uv", "lang"),
        ] {
            let info = reg.manager_info(query, Some("")).unwrap().unwrap();
            assert_eq!(info.name, canonical);
            assert_eq!(info.kind, kind);
        }

        // Empty PATH has no `pkg`, so `freebsd-ports` must report unavailable even on hosts with `make`.
        let empty_dir = tempfile::tempdir().unwrap();
        let empty_path = empty_dir.path().to_string_lossy().into_owned();
        let fb = reg
            .manager_info("freebsd-ports", Some(&empty_path))
            .unwrap()
            .unwrap();
        assert!(!fb.available);
    }

    #[cfg(unix)]
    #[test]
    fn ospm_registry_drives_custom_path_choco_shim() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("choco.db");
        std::fs::write(&db, "").unwrap();
        write_exec_shim(
            dir.path(),
            "choco",
            &format!(
                r#"#!/bin/sh
DB="{db}"
cmd="$1"; shift
while [ "$#" -gt 0 ]; do
  case "$1" in
    -y|--) shift ;;
    *) break ;;
  esac
done
case "$cmd" in
  install) echo "$1|1.9.0" >> "$DB" ;;
  uninstall) (grep -v "^$1|" "$DB" > "$DB.tmp" || true) && mv "$DB.tmp" "$DB" ;;
  list) cat "$DB" ;;
esac
"#,
                db = db.display()
            ),
        );

        let reg = OspmRegistry::new();
        let mut paths = vec![dir.path().to_path_buf()];
        if let Some(existing) = std::env::var_os("PATH") {
            paths.extend(std::env::split_paths(&existing));
        }
        let path_env = std::env::join_paths(paths)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let choco = reg.manager_info("choco", Some(&path_env)).unwrap().unwrap();
        assert!(choco.available);
        assert!(
            reg.manager_info("nonexistent-pm", Some(&path_env))
                .unwrap()
                .is_none()
        );

        let opts = OspmOpOptions {
            path_env: Some(path_env),
            ..OspmOpOptions::default()
        };
        assert!(!reg.is_installed("choco", "terraform", &opts).unwrap());
        reg.install("choco", &["terraform@latest".to_owned()], &opts)
            .unwrap();
        assert!(reg.is_installed("choco", "terraform", &opts).unwrap());
        reg.remove("choco", &["terraform".to_owned()], &opts)
            .unwrap();
        assert!(!reg.is_installed("choco", "terraform", &opts).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn ospm_registry_drives_freebsd_ports_and_uv_shims() {
        let dir = tempfile::tempdir().unwrap();
        let ports_db = dir.path().join("ports.db");
        let uv_db = dir.path().join("uv.db");
        std::fs::write(&ports_db, "").unwrap();
        std::fs::write(&uv_db, "").unwrap();

        write_exec_shim(
            dir.path(),
            "make",
            &format!(
                r#"#!/bin/sh
DB="{db}"
port_dir=""
action=""
for arg in "$@"; do
  case "$arg" in
    /usr/ports/*) port_dir="${{arg#/usr/ports/}}" ;;
    install) action="install" ;;
    deinstall) action="deinstall" ;;
  esac
done
case "$action" in
  install) echo "ripgrep-14.1.0 $port_dir" >> "$DB" ;;
  deinstall) (grep -v " $port_dir$" "$DB" > "$DB.tmp" || true) && mv "$DB.tmp" "$DB" ;;
esac
"#,
                db = ports_db.display()
            ),
        );
        write_exec_shim(
            dir.path(),
            "pkg",
            &format!(
                r#"#!/bin/sh
if [ "$1" = "info" ]; then cat "{db}"; fi
"#,
                db = ports_db.display()
            ),
        );
        write_exec_shim(
            dir.path(),
            "uv",
            &format!(
                r#"#!/bin/sh
DB="{db}"
if [ "$1" = "tool" ]; then
  shift
  sub="$1"; shift
  if [ "${{1:-}}" = "--" ]; then shift; fi
  case "$sub" in
    install)
      spec="$1"
      name="${{spec%%==*}}"
      echo "$name v0.9.1" >> "$DB"
      ;;
    uninstall)
      (grep -v "^$1 " "$DB" > "$DB.tmp" || true) && mv "$DB.tmp" "$DB"
      ;;
    list) cat "$DB" ;;
  esac
fi
"#,
                db = uv_db.display()
            ),
        );

        let path_env = dir.path().to_string_lossy().into_owned();
        let reg = OspmRegistry::new();
        assert!(
            reg.manager_info("freebsd-ports", Some(&path_env))
                .unwrap()
                .unwrap()
                .available
        );
        let opts = OspmOpOptions {
            path_env: Some(path_env),
            ..OspmOpOptions::default()
        };

        assert!(
            !reg.is_installed("freebsd-ports", "sysutils/ripgrep", &opts)
                .unwrap()
        );
        reg.install("freebsd-ports", &["sysutils/ripgrep".to_owned()], &opts)
            .unwrap();
        assert!(
            reg.is_installed("freebsd-ports", "sysutils/ripgrep", &opts)
                .unwrap()
        );
        reg.remove("freebsd-ports", &["sysutils/ripgrep".to_owned()], &opts)
            .unwrap();
        assert!(
            !reg.is_installed("freebsd-ports", "sysutils/ripgrep", &opts)
                .unwrap()
        );

        assert!(!reg.is_installed("uv", "ruff", &opts).unwrap());
        reg.install("uv", &["ruff@0.9.1".to_owned()], &opts)
            .unwrap();
        assert!(reg.is_installed("uv", "ruff", &opts).unwrap());
        reg.remove("uv", &["ruff".to_owned()], &opts).unwrap();
        assert!(!reg.is_installed("uv", "ruff", &opts).unwrap());
    }

    #[cfg(windows)]
    #[test]
    fn ospm_registry_drives_windows_cmd_choco_shim() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("choco.db");
        std::fs::write(&db, "").unwrap();
        let shim = dir.path().join("choco.cmd");
        std::fs::write(
            &shim,
            format!(
                "@echo off\r\nif /I \"%~1\"==\"install\" goto do_install\r\nif /I \"%~1\"==\"uninstall\" goto do_uninstall\r\nif /I \"%~1\"==\"list\" goto do_list\r\nexit /b 0\r\n:do_install\r\nshift\r\n:skip_flags\r\nif \"%~1\"==\"-y\" (shift & goto skip_flags)\r\nif \"%~1\"==\"--\" (shift & goto skip_flags)\r\n>> \"{db}\" echo %~1^|1.9.0\r\nexit /b 0\r\n:do_uninstall\r\nbreak> \"{db}\"\r\nexit /b 0\r\n:do_list\r\ntype \"{db}\"\r\nexit /b 0\r\n",
                db = db.display()
            ),
        )
        .unwrap();

        let reg = OspmRegistry::new();
        let path_env = dir.path().to_string_lossy().into_owned();
        assert!(
            reg.manager_info("choco", Some(&path_env))
                .unwrap()
                .unwrap()
                .available
        );
        let opts = OspmOpOptions {
            path_env: Some(path_env),
            ..OspmOpOptions::default()
        };
        assert!(!reg.is_installed("choco", "terraform", &opts).unwrap());
        reg.install("choco", &["terraform@latest".to_owned()], &opts)
            .unwrap();
        assert!(reg.is_installed("choco", "terraform", &opts).unwrap());
        reg.remove("choco", &["terraform".to_owned()], &opts)
            .unwrap();
        assert!(!reg.is_installed("choco", "terraform", &opts).unwrap());
    }

    #[cfg(unix)]
    #[allow(clippy::too_many_lines)]
    #[test]
    fn ospm_registry_drives_consolidated_npm_and_deno_shims() {
        let dir = tempfile::tempdir().unwrap();
        let npm_db = dir.path().join("npm.db");
        let deno_root = dir.path().join("deno-root");
        std::fs::write(&npm_db, "").unwrap();
        std::fs::create_dir_all(deno_root.join("bin")).unwrap();

        write_exec_shim(
            dir.path(),
            "npm",
            &format!(
                r#"#!/bin/sh
DB="{db}"
cmd="$1"; shift
case "$cmd" in
  install)
    spec=""
    for arg in "$@"; do spec="$arg"; done
    name="${{spec%@*}}"
    ver="${{spec##*@}}"
    [ "$name" = "$ver" ] && ver="1.0.0"
    echo "$name $ver" >> "$DB"
    ;;
  uninstall)
    pkg=""
    for arg in "$@"; do pkg="$arg"; done
    (grep -v "^$pkg " "$DB" > "$DB.tmp" || true) && mv "$DB.tmp" "$DB"
    ;;
  ls)
    printf '{{"dependencies":{{'
    first=1
    while read -r n v; do
      [ -z "$n" ] && continue
      if [ "$first" -eq 0 ]; then printf ','; fi
      printf '"%s":{{"version":"%s"}}' "$n" "$v"
      first=0
    done < "$DB"
    printf '}}}}\n'
    ;;
  search)
    printf '[{{"name":"typescript","version":"5.7.2"}}]\n'
    ;;
esac
"#,
                db = npm_db.display()
            ),
        );

        write_exec_shim(
            dir.path(),
            "deno",
            r#"#!/bin/sh
cmd="$1"; shift
case "$cmd" in
  install)
    root=""
    name=""
    while [ $# -gt 0 ]; do
      case "$1" in
        --root) root="$2"; shift 2 ;;
        -n|--name) name="$2"; shift 2 ;;
        *) shift ;;
      esac
    done
    mkdir -p "$root/bin"
    printf '#!/bin/sh\necho ok\n' > "$root/bin/$name"
    chmod +x "$root/bin/$name"
    ;;
  uninstall)
    root=""
    name=""
    while [ $# -gt 0 ]; do
      case "$1" in
        --root) root="$2"; shift 2 ;;
        -g|--global) shift ;;
        *) name="$1"; shift ;;
      esac
    done
    rm -f "$root/bin/$name"
    ;;
esac
"#,
        );

        let path_env = dir.path().to_string_lossy().into_owned();
        let reg = OspmRegistry::new();
        let npm_opts = OspmOpOptions {
            path_env: Some(path_env.clone()),
            ..OspmOpOptions::default()
        };

        assert!(!reg.is_installed("npm", "typescript", &npm_opts).unwrap());
        reg.install("npm", &["typescript@5.7.2".to_owned()], &npm_opts)
            .unwrap();
        assert!(reg.is_installed("npm", "typescript", &npm_opts).unwrap());
        let listed = reg.list_packages("npm", "", &npm_opts).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "typescript");
        assert_eq!(listed[0].version, "5.7.2");
        let searched = reg.search("npm", "typescript", &npm_opts).unwrap();
        assert_eq!(searched[0].name, "typescript");
        reg.remove("npm", &["typescript".to_owned()], &npm_opts)
            .unwrap();
        assert!(!reg.is_installed("npm", "typescript", &npm_opts).unwrap());

        let deno_opts = OspmOpOptions {
            path_env: Some(path_env),
            extra_args: vec![format!("--root={}", deno_root.display())],
            ..OspmOpOptions::default()
        };
        assert!(!reg.is_installed("deno", "cli", &deno_opts).unwrap());
        reg.install("deno", &["jsr:@std/cli@1.0.0".to_owned()], &deno_opts)
            .unwrap();
        assert!(reg.is_installed("deno", "cli", &deno_opts).unwrap());
        let deno_listed = reg.list_packages("deno", "", &deno_opts).unwrap();
        assert_eq!(deno_listed.len(), 1);
        assert_eq!(deno_listed[0].name, "cli");
        reg.remove("deno", &["cli".to_owned()], &deno_opts).unwrap();
        assert!(!reg.is_installed("deno", "cli", &deno_opts).unwrap());
    }
}
