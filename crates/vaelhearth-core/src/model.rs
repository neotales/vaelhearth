//! Core project, environment, tool, vault, task, and job domain models.

use std::collections::BTreeMap;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

use crate::diagnostics::{Diagnostic, DiagnosticCategory, SourceSpan};

/// Current configuration schema version.
pub const FORMAT_VERSION: u32 = 1;

/// Default execution context when `--context` is not supplied.
pub const DEFAULT_CONTEXT: &str = "default";

/// Returns recognized OS aliases for `std::env::consts::OS`.
#[must_use]
pub fn platform_os_aliases(os: &str) -> &'static [&'static str] {
    match os {
        "macos" => &["macos", "darwin", "mac", "osx"],
        "linux" => &["linux"],
        "windows" => &["windows", "win", "win32"],
        "freebsd" => &["freebsd"],
        _ => &[],
    }
}

/// Operating-system and context filter shared by `dotenv:` and `path:` entries.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct EntryFilter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contexts: Vec<String>,
}

impl EntryFilter {
    /// Returns a filter that matches the default context on any OS.
    #[must_use]
    pub fn always() -> Self {
        Self::default()
    }

    /// Evaluates whether this entry applies on `os` in `context`.
    ///
    /// Presence of `contexts` matters:
    /// - When `contexts` is empty (omitted), the entry applies only in the `default` context.
    /// - When `contexts` is non-empty, it applies only if one of the listed values is `*` or
    ///   matches `context` after trimming.
    #[must_use]
    pub fn matches(&self, os: &str, context: &str) -> bool {
        let os_matches = self.os.as_deref().is_none_or(|declared| {
            let declared = declared.trim().to_ascii_lowercase();
            declared.is_empty()
                || declared == "*"
                || platform_os_aliases(os).contains(&declared.as_str())
        });
        if !os_matches {
            return false;
        }
        if self.contexts.is_empty() {
            return context == DEFAULT_CONTEXT;
        }
        self.contexts.iter().any(|item| {
            let item = item.trim();
            item == "*" || item == context
        })
    }
}

/// An ordered environment assignment with provenance and secret marker.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct EnvironmentEntry {
    pub key: String,
    pub value: String,
    #[serde(default)]
    pub source: SourceSpan,
    #[serde(default)]
    pub secret: bool,
}

/// A dotenv file import scoped by OS and context.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DotenvImport {
    pub path: String,
    #[serde(default = "default_true")]
    pub required: bool,
    #[serde(default)]
    pub filter: EntryFilter,
    #[serde(default)]
    pub source: SourceSpan,
}

const fn default_true() -> bool {
    true
}

/// A PATH prepend or append declaration with provenance.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum PathOperation {
    Prepend {
        path: String,
        #[serde(default)]
        filter: EntryFilter,
        #[serde(default)]
        source: SourceSpan,
    },
    Append {
        path: String,
        #[serde(default)]
        filter: EntryFilter,
        #[serde(default)]
        source: SourceSpan,
    },
}

impl PathOperation {
    /// Returns the entry's filter.
    #[must_use]
    pub fn filter(&self) -> &EntryFilter {
        match self {
            Self::Prepend { filter, .. } | Self::Append { filter, .. } => filter,
        }
    }

    /// Returns the entry's path value.
    #[must_use]
    pub fn value(&self) -> &str {
        match self {
            Self::Prepend { path, .. } | Self::Append { path, .. } => path,
        }
    }
}

/// Installation target scope for a declared tool (`project`, `user`, or `host`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolTarget {
    #[default]
    Project,
    #[serde(alias = "global")]
    User,
    #[serde(alias = "machine", alias = "system")]
    Host,
}

impl ToolTarget {
    /// Parses a target string (`project`, `user`/`global`, or `host`/`machine`/`system`).
    ///
    /// # Errors
    ///
    /// Returns validation diagnostic `VH345` if the string is not a recognized target.
    pub fn parse(raw: &str) -> Result<Self, Diagnostic> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "project" | "local" => Ok(Self::Project),
            "user" | "global" => Ok(Self::User),
            "host" | "machine" | "system" => Ok(Self::Host),
            other => Err(Diagnostic::new(
                DiagnosticCategory::Validation,
                "VH345",
                format!("unknown tool target {other:?}; expected `project`, `user`, or `host`"),
            )),
        }
    }

    /// Canonical lowercase name of this install target.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::User => "user",
            Self::Host => "host",
        }
    }
}

/// Backwards-compatible alias for [`ToolTarget`].
pub type ToolScope = ToolTarget;

/// Supported tool & package manager providers for declarative `tools:` and imperative installs.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolProvider {
    #[default]
    Default,
    Vpkg,
    Aqua,
    Github,
    Gitlab,
    Archive,
    Cargo,
    Go,
    Npm,
    Pnpm,
    Bun,
    Deno,
    Uv,
    Pipx,
    Dotnet,
    Gem,
    Composer,
    Cabal,
    Jbang,
    Luarocks,
    Mint,
    Mix,
    Rv,
    Apt,
    Pacman,
    Brew,
    Choco,
    Winget,
    Scoop,
    Dnf,
    Yum,
    Apk,
    Zypper,
    Flatpak,
    Aur,
    Macports,
    #[serde(rename = "freebsd-ports")]
    FreebsdPorts,
    #[serde(rename = "win-installer")]
    WinInstaller,
}

impl ToolProvider {
    /// Parses a provider name or alias (`gh`, `gl`, `url`, `golang`, `apt-get`, `homebrew`, `chocolatey`, `dnf5`, `port`, `freebsd-ports`).
    ///
    /// # Errors
    ///
    /// Returns validation diagnostic `VH344` if `raw` is not a recognized provider.
    pub fn parse(raw: &str) -> Result<Self, Diagnostic> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "default" | "auto" | "os" => Ok(Self::Default),
            "vpkg" => Ok(Self::Vpkg),
            "aqua" => Ok(Self::Aqua),
            "github" | "gh" => Ok(Self::Github),
            "gitlab" | "gl" => Ok(Self::Gitlab),
            "archive" | "url" | "http" | "https" => Ok(Self::Archive),
            "cargo" => Ok(Self::Cargo),
            "go" | "golang" => Ok(Self::Go),
            "npm" => Ok(Self::Npm),
            "pnpm" => Ok(Self::Pnpm),
            "bun" => Ok(Self::Bun),
            "deno" => Ok(Self::Deno),
            "uv" => Ok(Self::Uv),
            "pipx" => Ok(Self::Pipx),
            "dotnet" | "dotnet-tool" => Ok(Self::Dotnet),
            "gem" | "rubygems" => Ok(Self::Gem),
            "composer" => Ok(Self::Composer),
            "cabal" => Ok(Self::Cabal),
            "jbang" => Ok(Self::Jbang),
            "luarocks" => Ok(Self::Luarocks),
            "mint" => Ok(Self::Mint),
            "mix" | "mix-escript" => Ok(Self::Mix),
            "rv" => Ok(Self::Rv),
            "apt" | "apt-get" => Ok(Self::Apt),
            "pacman" => Ok(Self::Pacman),
            "brew" | "homebrew" => Ok(Self::Brew),
            "choco" | "chocolatey" => Ok(Self::Choco),
            "winget" => Ok(Self::Winget),
            "scoop" => Ok(Self::Scoop),
            "dnf" | "dnf5" => Ok(Self::Dnf),
            "yum" => Ok(Self::Yum),
            "apk" => Ok(Self::Apk),
            "zypper" => Ok(Self::Zypper),
            "flatpak" => Ok(Self::Flatpak),
            "aur" => Ok(Self::Aur),
            "macports" | "port" => Ok(Self::Macports),
            "freebsd-ports" | "freebsd_ports" | "freebsdports" | "ports" => Ok(Self::FreebsdPorts),
            "win-installer" | "win_installer" | "wininstaller" => Ok(Self::WinInstaller),
            other => Err(Diagnostic::new(
                DiagnosticCategory::Validation,
                "VH344",
                format!("unknown tool provider {other:?}"),
            )),
        }
    }

    /// Canonical lowercase identifier for this provider.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Vpkg => "vpkg",
            Self::Aqua => "aqua",
            Self::Github => "github",
            Self::Gitlab => "gitlab",
            Self::Archive => "archive",
            Self::Cargo => "cargo",
            Self::Go => "go",
            Self::Npm => "npm",
            Self::Pnpm => "pnpm",
            Self::Bun => "bun",
            Self::Deno => "deno",
            Self::Uv => "uv",
            Self::Pipx => "pipx",
            Self::Dotnet => "dotnet",
            Self::Gem => "gem",
            Self::Composer => "composer",
            Self::Cabal => "cabal",
            Self::Jbang => "jbang",
            Self::Luarocks => "luarocks",
            Self::Mint => "mint",
            Self::Mix => "mix",
            Self::Rv => "rv",
            Self::Apt => "apt",
            Self::Pacman => "pacman",
            Self::Brew => "brew",
            Self::Choco => "choco",
            Self::Winget => "winget",
            Self::Scoop => "scoop",
            Self::Dnf => "dnf",
            Self::Yum => "yum",
            Self::Apk => "apk",
            Self::Zypper => "zypper",
            Self::Flatpak => "flatpak",
            Self::Aur => "aur",
            Self::Macports => "macports",
            Self::FreebsdPorts => "freebsd-ports",
            Self::WinInstaller => "win-installer",
        }
    }

    /// Returns the operating systems supported natively by this provider, or `None` when cross-platform.
    #[must_use]
    pub const fn supported_oses(self) -> Option<&'static [&'static str]> {
        match self {
            Self::Choco | Self::Winget | Self::Scoop | Self::WinInstaller => Some(&["windows"]),
            Self::Apt
            | Self::Pacman
            | Self::Dnf
            | Self::Yum
            | Self::Apk
            | Self::Zypper
            | Self::Flatpak
            | Self::Aur => Some(&["linux"]),
            Self::Macports => Some(&["macos"]),
            Self::FreebsdPorts => Some(&["freebsd"]),
            Self::Brew => Some(&["macos", "linux"]),
            Self::Default
            | Self::Vpkg
            | Self::Aqua
            | Self::Github
            | Self::Gitlab
            | Self::Archive
            | Self::Cargo
            | Self::Go
            | Self::Npm
            | Self::Pnpm
            | Self::Bun
            | Self::Deno
            | Self::Uv
            | Self::Pipx
            | Self::Dotnet
            | Self::Gem
            | Self::Composer
            | Self::Cabal
            | Self::Jbang
            | Self::Luarocks
            | Self::Mint
            | Self::Mix
            | Self::Rv => None,
        }
    }

    /// Returns whether this provider can execute on `host_os` (`linux`, `macos`, `windows`, `freebsd`).
    #[must_use]
    pub fn is_supported_on_os(self, host_os: &str) -> bool {
        let Some(allowed) = self.supported_oses() else {
            return true;
        };
        let norm = host_os.trim().to_ascii_lowercase();
        allowed
            .iter()
            .any(|os| *os == norm || platform_os_aliases(&norm).contains(os))
    }

    /// Natural default [`ToolTarget`] when `target` is omitted on a tool declaration.
    #[must_use]
    pub const fn default_target(self) -> ToolTarget {
        match self {
            Self::Vpkg
            | Self::Aqua
            | Self::Github
            | Self::Gitlab
            | Self::Archive
            | Self::Cargo
            | Self::Go
            | Self::Npm
            | Self::Pnpm
            | Self::Bun
            | Self::Deno
            | Self::Uv
            | Self::Pipx
            | Self::Dotnet
            | Self::Gem
            | Self::Composer
            | Self::Cabal
            | Self::Jbang
            | Self::Luarocks
            | Self::Mint
            | Self::Mix
            | Self::Rv => ToolTarget::Project,
            Self::Winget | Self::Scoop | Self::Brew | Self::Flatpak => ToolTarget::User,
            Self::Default
            | Self::Choco
            | Self::WinInstaller
            | Self::Apt
            | Self::Pacman
            | Self::Dnf
            | Self::Yum
            | Self::Apk
            | Self::Zypper
            | Self::Aur
            | Self::Macports
            | Self::FreebsdPorts => ToolTarget::Host,
        }
    }

    /// Valid install targets accepted by this provider.
    #[must_use]
    pub const fn supported_targets(self) -> &'static [ToolTarget] {
        match self {
            Self::Default
            | Self::Vpkg
            | Self::Aqua
            | Self::Github
            | Self::Gitlab
            | Self::Archive
            | Self::Cargo
            | Self::Go
            | Self::Npm
            | Self::Pnpm
            | Self::Bun
            | Self::Deno
            | Self::Uv
            | Self::Pipx
            | Self::Dotnet
            | Self::Gem
            | Self::Composer
            | Self::Cabal
            | Self::Jbang
            | Self::Luarocks
            | Self::Mint
            | Self::Mix
            | Self::Rv => &[ToolTarget::Project, ToolTarget::User, ToolTarget::Host],
            Self::Winget | Self::Brew | Self::Flatpak | Self::WinInstaller => {
                &[ToolTarget::User, ToolTarget::Host]
            }
            Self::Scoop => &[ToolTarget::User],
            Self::Choco
            | Self::Apt
            | Self::Pacman
            | Self::Dnf
            | Self::Yum
            | Self::Apk
            | Self::Zypper
            | Self::Aur
            | Self::Macports
            | Self::FreebsdPorts => &[ToolTarget::Host],
        }
    }

    /// Validates an optional explicit target or resolves this provider's default target.
    ///
    /// # Errors
    ///
    /// Returns validation diagnostic `VH345` if `explicit` is not supported by this provider.
    pub fn resolve_target(self, explicit: Option<ToolTarget>) -> Result<ToolTarget, Diagnostic> {
        match explicit {
            None => Ok(self.default_target()),
            Some(target) => {
                if self.supported_targets().contains(&target) {
                    Ok(target)
                } else {
                    let allowed: Vec<&str> = self
                        .supported_targets()
                        .iter()
                        .map(|t| t.as_str())
                        .collect();
                    Err(Diagnostic::new(
                        DiagnosticCategory::Validation,
                        "VH345",
                        format!(
                            "provider {:?} does not support install target {:?} (supported: {})",
                            self.as_str(),
                            target.as_str(),
                            allowed.join(", ")
                        ),
                    ))
                }
            }
        }
    }

    /// Splits a shorthand tool id such as `"github:BurntSushi/ripgrep"` or `"aqua:cli/cli"`.
    #[must_use]
    pub fn parse_shorthand_id(raw_id: &str) -> (Option<Self>, String) {
        if let Some((prefix, rest)) = raw_id.split_once(':')
            && !rest.trim().is_empty()
            && let Ok(provider) = Self::parse(prefix)
        {
            return (Some(provider), rest.trim().to_owned());
        }
        (None, raw_id.to_owned())
    }
}

/// Checks whether an OS allowlist (`ToolDeclaration::os`) matches `host_os`.
#[must_use]
pub fn tool_matches_os_list(declared: &[String], host_os: &str) -> bool {
    if declared.is_empty() {
        return true;
    }
    let aliases = platform_os_aliases(host_os);
    declared.iter().any(|item| {
        let norm = item.trim().to_ascii_lowercase();
        norm == "*" || norm == host_os || aliases.contains(&norm.as_str())
    })
}

/// A declarative required-tool specification.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ToolDeclaration {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, alias = "scope", skip_serializing_if = "Option::is_none")]
    pub target: Option<ToolTarget>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub os: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, alias = "apiBase", skip_serializing_if = "Option::is_none")]
    pub api_base: Option<String>,
    #[serde(
        default,
        alias = "assetPattern",
        skip_serializing_if = "Option::is_none"
    )]
    pub asset_pattern: Option<String>,
    #[serde(
        default,
        alias = "targetTemplates",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub target_templates: BTreeMap<String, String>,
    #[serde(
        default,
        alias = "osMapping",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub os_mapping: BTreeMap<String, String>,
    #[serde(
        default,
        alias = "archMapping",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub arch_mapping: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub libc: Option<String>,
    #[serde(
        default,
        alias = "versionPrefix",
        skip_serializing_if = "Option::is_none"
    )]
    pub version_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prerelease: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(
        default,
        alias = "stripComponents",
        skip_serializing_if = "Option::is_none"
    )]
    pub strip_components: Option<usize>,
    #[serde(default, alias = "binPath", skip_serializing_if = "Option::is_none")]
    pub bin_path: Option<String>,
    #[serde(
        default,
        alias = "registryPath",
        skip_serializing_if = "Option::is_none"
    )]
    pub registry_path: Option<String>,
    #[serde(
        default,
        alias = "registryRef",
        skip_serializing_if = "Option::is_none"
    )]
    pub registry_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(
        default,
        alias = "checksumAsset",
        skip_serializing_if = "Option::is_none"
    )]
    pub checksum_asset: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub binaries: Vec<String>,
    #[serde(default)]
    pub source: SourceSpan,
}

/// A declarative secret vault backend configured on the project.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct VaultDeclaration {
    pub name: String,
    pub driver: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient: Option<String>,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub options: IndexMap<String, String>,
    #[serde(default)]
    pub source: SourceSpan,
}

/// Multi-project workspace configuration.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceConfig {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<String>,
}

/// Supported parameter types on a task definition.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskParameterType {
    #[default]
    String,
    #[serde(alias = "boolean")]
    Bool,
    #[serde(alias = "integer")]
    Int,
}

/// A typed task/job parameter declaration.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct TaskParameter {
    pub name: String,
    #[serde(default)]
    pub kind: TaskParameterType,
    #[serde(default)]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    #[serde(default, alias = "desc", skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Long CLI option name without leading `--`. Defaults to kebab-case of `name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long: Option<String>,
    /// Single-character short CLI option name without leading `-`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short: Option<char>,
    /// Zero-based positional CLI argument index accepted for this input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<usize>,
    /// Whether this flag or positional input may be passed multiple times.
    #[serde(default)]
    pub repeatable: bool,
    /// Allowed discrete values for validation and shell completion.
    #[serde(default, alias = "choices", skip_serializing_if = "Vec::is_empty")]
    pub selection: Vec<String>,
}

impl TaskParameter {
    /// Returns the effective long option name (without `--`), or `None` if this is purely positional.
    #[must_use]
    pub fn cli_long(&self) -> Option<String> {
        if let Some(long) = &self.long {
            let trimmed = long.trim_start_matches('-').trim();
            return (!trimmed.is_empty()).then(|| trimmed.to_owned());
        }
        if self.position.is_some() {
            return None;
        }
        let kebab = input_to_kebab(&self.name);
        (!kebab.is_empty()).then_some(kebab)
    }

    /// Returns true if `--<opt>` matches this parameter's long flag or raw name.
    #[must_use]
    pub fn matches_long(&self, opt: &str) -> bool {
        if self.cli_long().as_deref() == Some(opt) {
            return true;
        }
        self.long.is_none() && self.position.is_none() && self.name == opt
    }

    /// Returns the `INPUT_<UPPER_SNAKE>` environment variable name for this input.
    #[must_use]
    pub fn env_var_name(&self) -> String {
        input_to_env_var(&self.name)
    }
}

/// Collects effective parameters for a job (its own declared parameters plus
/// unique parameters from referenced task steps).
#[must_use]
pub fn effective_job_parameters(project: &Project, job_name: &str) -> Vec<TaskParameter> {
    let Some(job) = project.jobs.get(job_name) else {
        return Vec::new();
    };
    let mut params = job.parameters.clone();
    for step in &job.steps {
        let Some(task_name) = step.task.as_deref() else {
            continue;
        };
        let task_params = crate::planner::resolve_task_definition(project, task_name).map_or_else(
            |_| {
                project
                    .tasks
                    .get(task_name)
                    .map_or_else(Vec::new, |t| t.parameters.clone())
            },
            |t| t.parameters,
        );
        for p in task_params {
            if params.iter().all(|existing| existing.name != p.name) {
                params.push(p);
            }
        }
    }
    params
}

fn split_identifier_words(name: &str) -> Vec<String> {
    let chars: Vec<char> = name.chars().collect();
    let mut words = Vec::new();
    let mut current = String::new();

    for (idx, &ch) in chars.iter().enumerate() {
        if matches!(ch, '-' | '_' | '.' | '/') || ch.is_whitespace() {
            if !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
            continue;
        }
        if !current.is_empty() && ch.is_uppercase() {
            let prev = chars[idx - 1];
            let next_is_lower = chars.get(idx + 1).is_some_and(|n| n.is_lowercase());
            if prev.is_lowercase()
                || prev.is_ascii_digit()
                || (prev.is_uppercase() && next_is_lower)
            {
                words.push(std::mem::take(&mut current));
            }
        }
        current.push(ch);
    }
    if !current.is_empty() {
        words.push(current);
    }
    words
}

/// Converts a task input name into its `INPUT_<UPPER_SNAKE>` environment variable name.
#[must_use]
pub fn input_to_env_var(name: &str) -> String {
    let words = split_identifier_words(name);
    if words.is_empty() {
        return "INPUT_".to_owned();
    }
    let joined = words
        .into_iter()
        .map(|w| w.to_ascii_uppercase())
        .collect::<Vec<_>>()
        .join("_");
    format!("INPUT_{joined}")
}

/// Converts a task input name into lowercase kebab-case for CLI flags.
#[must_use]
pub fn input_to_kebab(name: &str) -> String {
    split_identifier_words(name)
        .into_iter()
        .map(|w| w.to_ascii_lowercase())
        .collect::<Vec<_>>()
        .join("-")
}

/// Validates and normalizes an input value against its declared type and `selection` choices.
///
/// # Errors
/// Returns `VH202` (`DiagnosticCategory::Usage`) if the value does not match the expected type or selection.
pub fn normalize_and_validate_input(
    param: &TaskParameter,
    raw: &str,
) -> Result<String, Diagnostic> {
    let normalized = match param.kind {
        TaskParameterType::String => raw.to_owned(),
        TaskParameterType::Bool => match raw.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => "true".to_owned(),
            "false" | "0" | "no" => "false".to_owned(),
            _ => {
                return Err(Diagnostic::new(
                    DiagnosticCategory::Usage,
                    "VH202",
                    format!(
                        "invalid boolean value {raw:?} for input {:?} (expected true/false, yes/no, or 1/0)",
                        param.name
                    ),
                ));
            }
        },
        TaskParameterType::Int => {
            let trimmed = raw.trim();
            trimmed.parse::<i64>().map_err(|_| {
                Diagnostic::new(
                    DiagnosticCategory::Usage,
                    "VH202",
                    format!("invalid integer value {raw:?} for input {:?}", param.name),
                )
            })?;
            trimmed.to_owned()
        }
    };
    if !param.selection.is_empty() && !param.selection.iter().any(|c| c == &normalized) {
        return Err(Diagnostic::new(
            DiagnosticCategory::Usage,
            "VH202",
            format!(
                "invalid value {normalized:?} for input {:?}; allowed choices: {}",
                param.name,
                param.selection.join(", ")
            ),
        ));
    }
    Ok(normalized)
}

/// Output visibility policy.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskOutputVisibility {
    #[default]
    Public,
    Private,
}

/// A declared task output.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct TaskOutput {
    #[serde(default, alias = "desc", skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub visibility: TaskOutputVisibility,
}

/// Before/after sibling task hooks.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct TaskHooks {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub before: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<String>,
}

/// Executable action attached to a task.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct TaskAction {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uses: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub env: IndexMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dotenv: Vec<DotenvImport>,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub with: IndexMap<String, String>,
    #[serde(default)]
    pub js_handler: bool,
}

/// Outcome of planning or executing a task node.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskOutcome {
    Planned,
    Succeeded,
    Skipped,
    Blocked,
    Failed,
    TimedOut,
    Cancelled,
}

/// Matrix and concurrency execution strategy for a job or task.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct StrategyConfig {
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub matrix: IndexMap<String, Vec<String>>,
    #[serde(default = "default_true", alias = "fail-fast")]
    pub fail_fast: bool,
    #[serde(
        default,
        alias = "max-parallel",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_parallel: Option<usize>,
}

impl Default for StrategyConfig {
    fn default() -> Self {
        Self {
            matrix: IndexMap::new(),
            fail_fast: true,
            max_parallel: None,
        }
    }
}

/// A task node in the dependency graph.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct TaskDefinition {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, alias = "desc", skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<TaskAction>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needs: Vec<String>,
    #[serde(default)]
    pub hooks: TaskHooks,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extends: Option<String>,
    #[serde(default)]
    pub template: bool,
    #[serde(default, alias = "state", skip_serializing_if = "std::ops::Not::not")]
    pub stateful: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parameters: Vec<TaskParameter>,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub outputs: IndexMap<String, TaskOutput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub if_condition: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub force: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub js_if_hook: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub js_force_hook: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub js_timeout_hook: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy: Option<StrategyConfig>,
    #[serde(default)]
    pub allow_failure: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<ScheduleSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub source: SourceSpan,
}

/// One ordered step inside a job.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct StepDefinition {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uses: Option<String>,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub env: IndexMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub if_condition: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub force: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub js_if_hook: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub js_force_hook: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub js_timeout_hook: Option<String>,
    #[serde(default)]
    pub allow_failure: bool,
    #[serde(default, alias = "state", skip_serializing_if = "std::ops::Not::not")]
    pub stateful: bool,
    #[serde(default)]
    pub js_handler: bool,
}

/// A named sequence of ordered steps (distinct from `TaskDefinition`).
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct JobDefinition {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, alias = "desc", skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parameters: Vec<TaskParameter>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<StepDefinition>,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub env: IndexMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dotenv: Vec<DotenvImport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub if_condition: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub force: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub js_if_hook: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub js_force_hook: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub js_timeout_hook: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy: Option<StrategyConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<ScheduleSpec>,
    #[serde(default)]
    pub source: SourceSpan,
}

/// First-class cron/interval schedule attached to a task or job.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct ScheduleSpec {
    pub cron: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub env: IndexMap<String, String>,
    #[serde(default)]
    pub source: SourceSpan,
}

/// One managed host inside `inventory:`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct InventoryHost {
    pub name: String,
    pub host: String,
    #[serde(default = "default_ssh_port")]
    pub port: u16,
    pub username: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub private_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passphrase: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known_hosts: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_key: Option<String>,
    #[serde(default)]
    pub agent: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub vars: IndexMap<String, String>,
    #[serde(default)]
    pub source: SourceSpan,
}

const fn default_ssh_port() -> u16 {
    22
}

/// Project host & group inventory for `vh inventory` and `vael:inventory`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct InventoryConfig {
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub hosts: IndexMap<String, InventoryHost>,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub groups: IndexMap<String, Vec<String>>,
}

/// Content-addressed commit-pinned remote module/package specification.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct RemoteModuleSpec {
    pub name: String,
    pub url: String,
    pub commit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subdir: Option<String>,
    #[serde(default)]
    pub source: SourceSpan,
}

/// Normalized Vaelhearth project manifest.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub format_version: u32,
    #[serde(default)]
    pub source: SourceSpan,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub environment: Vec<EnvironmentEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dotenv: Vec<DotenvImport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub path: Vec<PathOperation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<ToolDeclaration>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vaults: Vec<VaultDeclaration>,
    #[serde(default)]
    pub inventory: InventoryConfig,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remotes: Vec<RemoteModuleSpec>,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub tasks: IndexMap<String, TaskDefinition>,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub jobs: IndexMap<String, JobDefinition>,
    #[serde(default)]
    pub workspace: WorkspaceConfig,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_targets_and_shorthand_rules_work() {
        assert_eq!(
            ToolProvider::parse_shorthand_id("github:BurntSushi/ripgrep"),
            (Some(ToolProvider::Github), "BurntSushi/ripgrep".to_owned())
        );
        assert_eq!(
            ToolProvider::parse_shorthand_id("aqua:cli/cli"),
            (Some(ToolProvider::Aqua), "cli/cli".to_owned())
        );
        assert_eq!(
            ToolProvider::parse_shorthand_id("ripgrep"),
            (None, "ripgrep".to_owned())
        );

        assert!(!ToolProvider::Choco.is_supported_on_os("linux"));
        assert!(ToolProvider::Choco.is_supported_on_os("windows"));
        assert!(ToolProvider::Brew.is_supported_on_os("macos"));
        assert!(!ToolProvider::Brew.is_supported_on_os("windows"));

        assert_eq!(ToolProvider::Github.default_target(), ToolTarget::Project);
        assert_eq!(ToolProvider::Winget.default_target(), ToolTarget::User);
        assert_eq!(ToolProvider::Scoop.default_target(), ToolTarget::User);
        assert_eq!(ToolProvider::Choco.default_target(), ToolTarget::Host);

        assert_eq!(
            ToolProvider::Winget
                .resolve_target(Some(ToolTarget::Host))
                .unwrap(),
            ToolTarget::Host
        );
        let err = ToolProvider::Choco
            .resolve_target(Some(ToolTarget::Project))
            .unwrap_err();
        assert_eq!(err.code, "VH345");

        assert_eq!(ToolProvider::parse("port").unwrap(), ToolProvider::Macports);
        assert_eq!(
            ToolProvider::parse("ports").unwrap(),
            ToolProvider::FreebsdPorts
        );
        assert_eq!(
            ToolProvider::parse("freebsd-ports").unwrap(),
            ToolProvider::FreebsdPorts
        );
        assert_eq!(
            ToolProvider::parse("dotnet-tool").unwrap(),
            ToolProvider::Dotnet
        );
        assert_eq!(ToolProvider::parse("rubygems").unwrap(), ToolProvider::Gem);
        assert_eq!(
            ToolProvider::parse("mix-escript").unwrap(),
            ToolProvider::Mix
        );
        assert_eq!(
            ToolProvider::parse("win-installer").unwrap(),
            ToolProvider::WinInstaller
        );
        assert_eq!(
            ToolProvider::parse_shorthand_id("freebsd-ports:sysutils/ripgrep"),
            (
                Some(ToolProvider::FreebsdPorts),
                "sysutils/ripgrep".to_owned()
            )
        );
        assert_eq!(
            ToolProvider::parse_shorthand_id("flatpak:org.mozilla.firefox"),
            (
                Some(ToolProvider::Flatpak),
                "org.mozilla.firefox".to_owned()
            )
        );

        assert!(ToolProvider::FreebsdPorts.is_supported_on_os("freebsd"));
        assert!(!ToolProvider::FreebsdPorts.is_supported_on_os("linux"));
        assert!(ToolProvider::Macports.is_supported_on_os("macos"));
        assert!(!ToolProvider::Macports.is_supported_on_os("linux"));
        assert!(ToolProvider::Flatpak.is_supported_on_os("linux"));
        assert!(!ToolProvider::Flatpak.is_supported_on_os("windows"));
        assert!(ToolProvider::Aur.is_supported_on_os("linux"));
        assert!(ToolProvider::WinInstaller.is_supported_on_os("windows"));
        assert_eq!(ToolProvider::Flatpak.default_target(), ToolTarget::User);
        assert_eq!(ToolProvider::Dotnet.default_target(), ToolTarget::Project);
        assert_eq!(ToolProvider::parse("vpkg").unwrap(), ToolProvider::Vpkg);
        assert_eq!(ToolProvider::Vpkg.as_str(), "vpkg");
        assert!(ToolProvider::Vpkg.is_supported_on_os("linux"));
        assert!(ToolProvider::Vpkg.is_supported_on_os("macos"));
        assert!(ToolProvider::Vpkg.is_supported_on_os("windows"));
        assert_eq!(ToolProvider::Vpkg.default_target(), ToolTarget::Project);
        assert_eq!(
            ToolProvider::Vpkg
                .resolve_target(Some(ToolTarget::User))
                .unwrap(),
            ToolTarget::User
        );
        assert_eq!(
            ToolProvider::Vpkg
                .resolve_target(Some(ToolTarget::Host))
                .unwrap(),
            ToolTarget::Host
        );
        assert_eq!(
            ToolProvider::FreebsdPorts.default_target(),
            ToolTarget::Host
        );
    }

    #[test]
    fn input_naming_and_validation_helpers_work() {
        assert_eq!(input_to_env_var("targetEnv"), "INPUT_TARGET_ENV");
        assert_eq!(input_to_env_var("httpURL"), "INPUT_HTTP_URL");
        assert_eq!(input_to_env_var("dry-run"), "INPUT_DRY_RUN");
        assert_eq!(input_to_env_var("NO_RESTORE"), "INPUT_NO_RESTORE");
        assert_eq!(input_to_env_var("v2Server"), "INPUT_V2_SERVER");

        assert_eq!(input_to_kebab("targetEnv"), "target-env");
        assert_eq!(input_to_kebab("NO_RESTORE"), "no-restore");
        assert_eq!(input_to_kebab("dry_run"), "dry-run");

        let param = TaskParameter {
            name: "dry_run".to_owned(),
            kind: TaskParameterType::Bool,
            selection: Vec::new(),
            ..TaskParameter::default()
        };
        assert_eq!(param.cli_long().as_deref(), Some("dry-run"));
        assert!(param.matches_long("dry-run"));
        assert!(param.matches_long("dry_run"));
        assert_eq!(param.env_var_name(), "INPUT_DRY_RUN");

        let pos_param = TaskParameter {
            name: "target".to_owned(),
            position: Some(0),
            ..TaskParameter::default()
        };
        assert_eq!(pos_param.cli_long(), None);
        assert!(!pos_param.matches_long("target"));

        assert_eq!(normalize_and_validate_input(&param, "YES").unwrap(), "true");
        assert_eq!(normalize_and_validate_input(&param, "0").unwrap(), "false");
        assert_eq!(
            normalize_and_validate_input(&param, "maybe")
                .unwrap_err()
                .code,
            "VH202"
        );

        let choice_param = TaskParameter {
            name: "channel".to_owned(),
            kind: TaskParameterType::String,
            selection: vec!["dev".to_owned(), "staging".to_owned(), "prod".to_owned()],
            ..TaskParameter::default()
        };
        assert_eq!(
            normalize_and_validate_input(&choice_param, "prod").unwrap(),
            "prod"
        );
        assert_eq!(
            normalize_and_validate_input(&choice_param, "canary")
                .unwrap_err()
                .code,
            "VH202"
        );
    }
}
