//! Strict parsers and normalizers for `.vaelenv`, YAML, TOML, JSON, and JSONC.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use indexmap::IndexMap;
use serde::Deserialize;
use vaelhearth_core::{
    Diagnostic, DiagnosticCategory, DotenvImport, EntryFilter, EnvironmentEntry, FORMAT_VERSION,
    InventoryConfig, InventoryHost, JobDefinition, PathOperation, Project, RemoteModuleSpec,
    ScheduleSpec, SourceSpan, StepDefinition, StrategyConfig, TaskAction, TaskDefinition,
    TaskHooks, TaskOutput, TaskParameter, TaskParameterType, ToolDeclaration, ToolTarget,
    VaultDeclaration, WorkspaceConfig,
};

use crate::discovery::ConfigFormat;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProject {
    #[serde(default = "default_format_version")]
    format_version: u32,
    #[serde(default)]
    context: Option<String>,
    #[serde(default, alias = "environment")]
    env: IndexMap<String, RawEnvValue>,
    #[serde(default)]
    dotenv: Vec<RawDotenv>,
    #[serde(default)]
    path: Vec<RawPathEntry>,
    #[serde(default, deserialize_with = "deserialize_present_value")]
    tools: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "deserialize_present_value")]
    packages: Option<serde_json::Value>,
    #[serde(default)]
    vaults: Vec<RawVault>,
    #[serde(default)]
    inventory: RawInventory,
    #[serde(default)]
    remotes: Vec<RawRemote>,
    #[serde(default)]
    tasks: IndexMap<String, RawTask>,
    #[serde(default)]
    jobs: IndexMap<String, RawJob>,
    #[serde(default)]
    workspace: WorkspaceConfig,
}

const fn default_format_version() -> u32 {
    FORMAT_VERSION
}

fn deserialize_present_value<'de, D>(deserializer: D) -> Result<Option<serde_json::Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    serde_json::Value::deserialize(deserializer).map(Some)
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawEnvValue {
    Scalar(String),
    Bool(bool),
    Int(i64),
    Float(f64),
    Detailed {
        value: String,
        #[serde(default)]
        secret: bool,
    },
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawDotenv {
    Path(String),
    Detailed(RawDotenvDetailed),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDotenvDetailed {
    path: String,
    #[serde(default = "default_true")]
    required: bool,
    #[serde(default)]
    os: Option<String>,
    #[serde(default)]
    contexts: Vec<String>,
}

const fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawPathEntry {
    PrependScalar(String),
    Detailed(RawPathDetailed),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPathDetailed {
    #[serde(default)]
    prepend: Option<String>,
    #[serde(default)]
    append: Option<String>,
    #[serde(default)]
    os: Option<String>,
    #[serde(default)]
    contexts: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawToolEntry {
    Shorthand(String),
    Detailed(Box<RawTool>),
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum OneOrManyStrings {
    Single(String),
    Many(Vec<String>),
}

impl OneOrManyStrings {
    fn into_vec(self) -> Vec<String> {
        match self {
            Self::Single(s) => vec![s],
            Self::Many(v) => v,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTool {
    id: String,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default, alias = "scope")]
    target: Option<ToolTarget>,
    #[serde(default)]
    os: Option<OneOrManyStrings>,
    #[serde(default)]
    repo: Option<String>,
    #[serde(default, alias = "apiBase")]
    api_base: Option<String>,
    #[serde(default, alias = "assetPattern")]
    asset_pattern: Option<String>,
    #[serde(default, alias = "targetTemplates")]
    target_templates: BTreeMap<String, String>,
    #[serde(default, alias = "osMapping")]
    os_mapping: BTreeMap<String, String>,
    #[serde(default, alias = "archMapping")]
    arch_mapping: BTreeMap<String, String>,
    #[serde(default)]
    include: Vec<String>,
    #[serde(default)]
    exclude: Vec<String>,
    #[serde(default)]
    libc: Option<String>,
    #[serde(default, alias = "versionPrefix")]
    version_prefix: Option<String>,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    format: Option<String>,
    #[serde(default, alias = "stripComponents")]
    strip_components: Option<usize>,
    #[serde(default, alias = "binPath")]
    bin_path: Option<String>,
    #[serde(default, alias = "registryPath")]
    registry_path: Option<String>,
    #[serde(default, alias = "registryRef")]
    registry_ref: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    sha256: Option<String>,
    #[serde(default, alias = "checksumAsset")]
    checksum_asset: Option<String>,
    #[serde(default)]
    binaries: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawVault {
    name: String,
    driver: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    identity: Option<String>,
    #[serde(default)]
    recipient: Option<String>,
    #[serde(default)]
    options: IndexMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTask {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default, alias = "desc")]
    description: Option<String>,
    #[serde(default)]
    help: Option<String>,
    #[serde(default)]
    r#use: Option<String>,
    #[serde(default)]
    uses: Option<String>,
    #[serde(default)]
    run: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    env: IndexMap<String, String>,
    #[serde(default)]
    dotenv: Vec<RawDotenv>,
    #[serde(default)]
    with: IndexMap<String, String>,
    #[serde(default)]
    needs: Vec<String>,
    #[serde(default)]
    hooks: TaskHooks,
    #[serde(default)]
    before: Vec<String>,
    #[serde(default)]
    after: Vec<String>,
    #[serde(default)]
    extends: Option<String>,
    #[serde(default)]
    template: bool,
    #[serde(default, alias = "state")]
    stateful: bool,
    #[serde(default)]
    parameters: Vec<RawTaskParam>,
    #[serde(default)]
    inputs: Option<RawTaskInputs>,
    #[serde(default)]
    outputs: IndexMap<String, TaskOutput>,
    #[serde(default, rename = "if")]
    if_condition: Option<String>,
    #[serde(default)]
    force: Option<String>,
    #[serde(default)]
    timeout: Option<u64>,
    #[serde(default)]
    strategy: Option<RawStrategy>,
    #[serde(default)]
    matrix: Option<IndexMap<String, Vec<RawScalarDefault>>>,
    #[serde(default, alias = "continue_on_error")]
    allow_failure: bool,
    #[serde(default, alias = "cron")]
    schedule: Option<RawSchedule>,
    #[serde(default)]
    capabilities: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStrategy {
    #[serde(default)]
    matrix: IndexMap<String, Vec<RawScalarDefault>>,
    #[serde(default = "default_true", alias = "fail-fast")]
    fail_fast: bool,
    #[serde(default, alias = "max-parallel")]
    max_parallel: Option<usize>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawSchedule {
    Cron(String),
    Detailed(Box<RawScheduleDetailed>),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawScheduleDetailed {
    cron: String,
    #[serde(default)]
    timezone: Option<String>,
    #[serde(default = "default_enabled_true")]
    enabled: bool,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: IndexMap<String, String>,
}

const fn default_enabled_true() -> bool {
    true
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawInventory {
    #[serde(default)]
    hosts: IndexMap<String, RawInventoryHost>,
    #[serde(default)]
    groups: IndexMap<String, Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawInventoryHost {
    host: String,
    #[serde(default = "default_port_22")]
    port: u16,
    username: String,
    #[serde(default)]
    password: Option<String>,
    #[serde(default)]
    private_key: Option<String>,
    #[serde(default)]
    passphrase: Option<String>,
    #[serde(default)]
    known_hosts: Option<String>,
    #[serde(default)]
    host_key: Option<String>,
    #[serde(default)]
    agent: bool,
    #[serde(default)]
    groups: Vec<String>,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    vars: IndexMap<String, String>,
}

const fn default_port_22() -> u16 {
    22
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRemote {
    name: String,
    url: String,
    commit: String,
    #[serde(default)]
    subdir: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawTaskInputs {
    List(Vec<RawTaskParam>),
    Map(IndexMap<String, RawTaskInputValue>),
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawScalarDefault {
    Str(String),
    Bool(bool),
    Int(i64),
}

impl RawScalarDefault {
    fn into_string(self) -> String {
        match self {
            Self::Str(s) => s,
            Self::Bool(b) => b.to_string(),
            Self::Int(n) => n.to_string(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawTaskInputValue {
    Detail(RawTaskInputDetail),
    Str(String),
    Bool(bool),
    Int(i64),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTaskInputDetail {
    #[serde(default, rename = "type")]
    kind: TaskParameterType,
    #[serde(default)]
    required: bool,
    #[serde(default)]
    default: Option<RawScalarDefault>,
    #[serde(default, alias = "desc")]
    description: Option<String>,
    #[serde(default)]
    long: Option<String>,
    #[serde(default)]
    short: Option<char>,
    #[serde(default)]
    position: Option<usize>,
    #[serde(default)]
    repeatable: bool,
    #[serde(default, alias = "choices")]
    selection: Vec<RawScalarDefault>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTaskParam {
    name: String,
    #[serde(default, rename = "type")]
    kind: TaskParameterType,
    #[serde(default)]
    required: bool,
    #[serde(default)]
    default: Option<RawScalarDefault>,
    #[serde(default, alias = "desc")]
    description: Option<String>,
    #[serde(default)]
    long: Option<String>,
    #[serde(default)]
    short: Option<char>,
    #[serde(default)]
    position: Option<usize>,
    #[serde(default)]
    repeatable: bool,
    #[serde(default, alias = "choices")]
    selection: Vec<RawScalarDefault>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawJob {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default, alias = "desc")]
    description: Option<String>,
    #[serde(default)]
    help: Option<String>,
    #[serde(default)]
    parameters: Vec<RawTaskParam>,
    #[serde(default)]
    inputs: Option<RawTaskInputs>,
    #[serde(default)]
    needs: Vec<String>,
    #[serde(default)]
    steps: Vec<RawStep>,
    #[serde(default)]
    env: IndexMap<String, String>,
    #[serde(default)]
    dotenv: Vec<RawDotenv>,
    #[serde(default, rename = "if")]
    if_condition: Option<String>,
    #[serde(default)]
    force: Option<String>,
    #[serde(default)]
    timeout: Option<u64>,
    #[serde(default)]
    strategy: Option<RawStrategy>,
    #[serde(default)]
    matrix: Option<IndexMap<String, Vec<RawScalarDefault>>>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default, alias = "cron")]
    schedule: Option<RawSchedule>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawStep {
    TaskName(String),
    Detailed(Box<RawStepDetailed>),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStepDetailed {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    task: Option<String>,
    #[serde(default)]
    run: Option<String>,
    #[serde(default)]
    r#use: Option<String>,
    #[serde(default)]
    uses: Option<String>,
    #[serde(default)]
    env: IndexMap<String, String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default, rename = "if")]
    if_condition: Option<String>,
    #[serde(default)]
    force: Option<String>,
    #[serde(default)]
    timeout: Option<u64>,
    #[serde(default, alias = "continue_on_error")]
    allow_failure: bool,
    #[serde(default, alias = "state")]
    stateful: bool,
}

/// Parses a static configuration file (`.vaelenv`, YAML, TOML, JSON, JSONC).
///
/// # Errors
///
/// Returns a validation or runtime diagnostic on I/O or syntax/schema failure.
pub fn parse_static_file(path: &Path) -> Result<Project, Diagnostic> {
    let format = ConfigFormat::from_path(path)?;
    if format.is_script() {
        return Err(Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH104",
            format!(
                "{} is a script entry point and must be evaluated via vaelhearth-js",
                path.display()
            ),
        ));
    }
    let input = std::fs::read_to_string(path).map_err(|err| {
        Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH105",
            format!("failed to read {}: {err}", path.display()),
        )
    })?;
    parse_project_str(path, format, &input)
}

/// Parses a configuration document string according to `format`.
///
/// # Errors
///
/// Returns a validation diagnostic if parsing or schema normalization fails.
pub fn parse_project_str(
    path: &Path,
    format: ConfigFormat,
    input: &str,
) -> Result<Project, Diagnostic> {
    match format {
        ConfigFormat::Dotenv => parse_vaelenv_dotenv(path, input),
        ConfigFormat::Yaml => {
            let raw: RawProject = serde_yaml::from_str(input).map_err(|err| {
                Diagnostic::new(
                    DiagnosticCategory::Validation,
                    "VH106",
                    format!("YAML parse error in {}: {err}", path.display()),
                )
            })?;
            normalize_raw(path, raw)
        }
        ConfigFormat::Toml => {
            let raw: RawProject = toml::from_str(input).map_err(|err| {
                Diagnostic::new(
                    DiagnosticCategory::Validation,
                    "VH107",
                    format!("TOML parse error in {}: {err}", path.display()),
                )
            })?;
            normalize_raw(path, raw)
        }
        ConfigFormat::Json => {
            let raw: RawProject = serde_json::from_str(input).map_err(|err| {
                Diagnostic::new(
                    DiagnosticCategory::Validation,
                    "VH108",
                    format!("JSON parse error in {}: {err}", path.display()),
                )
            })?;
            normalize_raw(path, raw)
        }
        ConfigFormat::Jsonc => {
            let stripped = strip_jsonc(input);
            let raw: RawProject = serde_json::from_str(&stripped).map_err(|err| {
                Diagnostic::new(
                    DiagnosticCategory::Validation,
                    "VH109",
                    format!("JSONC parse error in {}: {err}", path.display()),
                )
            })?;
            normalize_raw(path, raw)
        }
        ConfigFormat::ScriptTs | ConfigFormat::ScriptJs => Err(Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH104",
            format!(
                "{} is a script format, not a static manifest",
                path.display()
            ),
        )),
    }
}

/// Parses a line-oriented `.vaelenv` manifest via `neotales-dotenv`.
///
/// # Errors
///
/// Returns a validation diagnostic on invalid lines, invalid keys, or duplicate keys.
pub fn parse_vaelenv_dotenv(path: &Path, input: &str) -> Result<Project, Diagnostic> {
    let source_path = path.display().to_string();
    let doc = neotales_dotenv::parse(input);
    if let Some((msg, span)) = doc.first_invalid() {
        return Err(Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH110",
            format!("invalid .vaelenv line: {msg}"),
        )
        .at(SourceSpan::new(source_path, span.line, 1)));
    }

    let mut seen = HashSet::new();
    let mut environment = Vec::new();
    for assignment in doc.assignments() {
        let key = assignment.key.trim();
        if !is_valid_env_key(key) {
            return Err(Diagnostic::new(
                DiagnosticCategory::Validation,
                "VH111",
                format!("invalid environment variable name {key:?}"),
            )
            .at(SourceSpan::new(source_path, assignment.span.line, 1)));
        }
        if !seen.insert(key.to_owned()) {
            return Err(Diagnostic::new(
                DiagnosticCategory::Validation,
                "VH112",
                format!("duplicate key {key:?} in .vaelenv"),
            )
            .at(SourceSpan::new(source_path, assignment.span.line, 1)));
        }
        environment.push(EnvironmentEntry {
            key: key.to_owned(),
            value: assignment.value.clone(),
            source: SourceSpan::new(source_path.clone(), assignment.span.line, 1),
            secret: false,
        });
    }

    Ok(Project {
        format_version: FORMAT_VERSION,
        source: SourceSpan::new(source_path, 1, 1),
        environment,
        ..Project::default()
    })
}

fn is_valid_env_key(key: &str) -> bool {
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn normalize_raw(path: &Path, raw: RawProject) -> Result<Project, Diagnostic> {
    let source_path = path.display().to_string();
    if raw.format_version != FORMAT_VERSION {
        return Err(Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH113",
            format!(
                "unsupported format_version {}; expected {FORMAT_VERSION}",
                raw.format_version
            ),
        )
        .at(SourceSpan::new(source_path, 1, 1)));
    }

    if raw.packages.is_some() && raw.tools.is_some() {
        return Err(Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH102",
            "cannot specify both `packages` and `tools` in the same configuration",
        )
        .at(SourceSpan::new(source_path, 1, 1)));
    }

    let environment = normalize_env_entries(raw.env, &source_path)?;
    let dotenv = raw
        .dotenv
        .into_iter()
        .map(|entry| normalize_dotenv(entry, &source_path))
        .collect();
    let path_ops = normalize_path_ops(raw.path, &source_path)?;

    let tools = if let Some(packages_val) = raw.packages {
        parse_packages_value(&packages_val, &source_path)?
    } else if let Some(tools_val) = raw.tools {
        parse_tools_value(&tools_val, &source_path)?
    } else {
        Vec::new()
    };

    let vaults = raw
        .vaults
        .into_iter()
        .map(|v| VaultDeclaration {
            name: v.name,
            driver: v.driver,
            path: v.path,
            url: v.url,
            identity: v.identity,
            recipient: v.recipient,
            options: v.options,
            source: SourceSpan::new(source_path.clone(), 1, 1),
        })
        .collect();

    let inventory = normalize_inventory(raw.inventory, &source_path);
    let remotes = raw
        .remotes
        .into_iter()
        .map(|r| RemoteModuleSpec {
            name: r.name,
            url: r.url,
            commit: r.commit,
            subdir: r.subdir,
            source: SourceSpan::new(source_path.clone(), 1, 1),
        })
        .collect();
    let tasks = normalize_tasks(raw.tasks, &source_path)?;
    let jobs = normalize_jobs(raw.jobs, &source_path)?;

    Ok(Project {
        format_version: raw.format_version,
        source: SourceSpan::new(source_path, 1, 1),
        context: raw.context,
        environment,
        dotenv,
        path: path_ops,
        tools,
        vaults,
        inventory,
        remotes,
        tasks,
        jobs,
        workspace: raw.workspace,
    })
}

fn normalize_inventory(raw: RawInventory, source_path: &str) -> InventoryConfig {
    let mut hosts = IndexMap::new();
    for (name, h) in raw.hosts {
        hosts.insert(
            name.clone(),
            InventoryHost {
                name,
                host: h.host,
                port: h.port,
                username: h.username,
                password: h.password,
                private_key: h.private_key,
                passphrase: h.passphrase,
                known_hosts: h.known_hosts,
                host_key: h.host_key,
                agent: h.agent,
                groups: h.groups,
                tags: h.tags,
                vars: h.vars,
                source: SourceSpan::new(source_path, 1, 1),
            },
        );
    }
    InventoryConfig {
        hosts,
        groups: raw.groups,
    }
}

fn normalize_schedule(raw: Option<RawSchedule>, source_path: &str) -> Option<ScheduleSpec> {
    raw.map(|s| match s {
        RawSchedule::Cron(cron) => ScheduleSpec {
            cron,
            timezone: None,
            enabled: true,
            args: Vec::new(),
            env: IndexMap::new(),
            source: SourceSpan::new(source_path, 1, 1),
        },
        RawSchedule::Detailed(d) => ScheduleSpec {
            cron: d.cron,
            timezone: d.timezone,
            enabled: d.enabled,
            args: d.args,
            env: d.env,
            source: SourceSpan::new(source_path, 1, 1),
        },
    })
}

fn normalize_env_entries(
    raw_env: IndexMap<String, RawEnvValue>,
    source_path: &str,
) -> Result<Vec<EnvironmentEntry>, Diagnostic> {
    let mut environment = Vec::with_capacity(raw_env.len());
    for (key, val) in raw_env {
        if !is_valid_env_key(&key) {
            return Err(Diagnostic::new(
                DiagnosticCategory::Validation,
                "VH111",
                format!("invalid environment key {key:?}"),
            )
            .at(SourceSpan::new(source_path, 1, 1)));
        }
        let (value, secret) = match val {
            RawEnvValue::Scalar(s) => (s, false),
            RawEnvValue::Bool(b) => (b.to_string(), false),
            RawEnvValue::Int(i) => (i.to_string(), false),
            RawEnvValue::Float(f) => (f.to_string(), false),
            RawEnvValue::Detailed { value, secret } => (value, secret),
        };
        environment.push(EnvironmentEntry {
            key,
            value,
            source: SourceSpan::new(source_path, 1, 1),
            secret,
        });
    }
    Ok(environment)
}

fn normalize_path_ops(
    raw_path: Vec<RawPathEntry>,
    source_path: &str,
) -> Result<Vec<PathOperation>, Diagnostic> {
    let mut path_ops = Vec::new();
    for entry in raw_path {
        match entry {
            RawPathEntry::PrependScalar(p) => path_ops.push(PathOperation::Prepend {
                path: p,
                filter: EntryFilter::always(),
                source: SourceSpan::new(source_path, 1, 1),
            }),
            RawPathEntry::Detailed(d) => match (d.prepend, d.append) {
                (Some(p), None) => path_ops.push(PathOperation::Prepend {
                    path: p,
                    filter: EntryFilter {
                        os: d.os,
                        contexts: d.contexts,
                    },
                    source: SourceSpan::new(source_path, 1, 1),
                }),
                (None, Some(a)) => path_ops.push(PathOperation::Append {
                    path: a,
                    filter: EntryFilter {
                        os: d.os,
                        contexts: d.contexts,
                    },
                    source: SourceSpan::new(source_path, 1, 1),
                }),
                _ => {
                    return Err(Diagnostic::new(
                        DiagnosticCategory::Validation,
                        "VH114",
                        "each `path` object must specify exactly one of `prepend` or `append`",
                    )
                    .at(SourceSpan::new(source_path, 1, 1)));
                }
            },
        }
    }
    Ok(path_ops)
}

fn normalize_tasks(
    raw_tasks: IndexMap<String, RawTask>,
    source_path: &str,
) -> Result<IndexMap<String, TaskDefinition>, Diagnostic> {
    let mut tasks = IndexMap::new();
    for (key, t) in raw_tasks {
        let uses = match (t.r#use, t.uses) {
            (Some(_), Some(_)) => {
                return Err(Diagnostic::new(
                    DiagnosticCategory::Validation,
                    "VH115",
                    format!("task {key:?} cannot specify both `use` and `uses`"),
                )
                .at(SourceSpan::new(source_path, 1, 1)));
            }
            (Some(u), None) | (None, Some(u)) => Some(u),
            (None, None) => None,
        };
        let has_action = uses.is_some()
            || t.run.is_some()
            || !t.args.is_empty()
            || t.cwd.is_some()
            || !t.env.is_empty()
            || !t.dotenv.is_empty()
            || !t.with.is_empty();
        let action = if has_action {
            Some(TaskAction {
                uses,
                run: t.run,
                args: t.args,
                cwd: t.cwd,
                env: t.env,
                dotenv: t
                    .dotenv
                    .into_iter()
                    .map(|d| normalize_dotenv(d, source_path))
                    .collect(),
                with: t.with,
                js_handler: false,
            })
        } else {
            None
        };

        let mut hooks = t.hooks;
        hooks.before.extend(t.before);
        hooks.after.extend(t.after);

        let parameters = normalize_task_parameters(t.parameters, t.inputs);

        tasks.insert(
            key,
            TaskDefinition {
                id: t.id,
                name: t.name,
                description: t.description,
                help: t.help,
                action,
                needs: t.needs,
                hooks,
                extends: t.extends,
                template: t.template,
                stateful: t.stateful,
                parameters,
                outputs: t.outputs,
                if_condition: t.if_condition,
                force: t.force,
                timeout: t.timeout,
                js_if_hook: None,
                js_force_hook: None,
                js_timeout_hook: None,
                strategy: normalize_strategy(t.strategy, t.matrix),
                allow_failure: t.allow_failure,
                schedule: normalize_schedule(t.schedule, source_path),
                capabilities: t.capabilities,
                source: SourceSpan::new(source_path, 1, 1),
            },
        );
    }
    Ok(tasks)
}

fn normalize_strategy(
    strategy: Option<RawStrategy>,
    shorthand_matrix: Option<IndexMap<String, Vec<RawScalarDefault>>>,
) -> Option<StrategyConfig> {
    let convert_matrix =
        |raw: IndexMap<String, Vec<RawScalarDefault>>| -> IndexMap<String, Vec<String>> {
            raw.into_iter()
                .map(|(k, vals)| {
                    (
                        k,
                        vals.into_iter()
                            .map(RawScalarDefault::into_string)
                            .collect(),
                    )
                })
                .collect()
        };
    match (strategy, shorthand_matrix) {
        (Some(s), sh) => {
            let matrix = if s.matrix.is_empty() {
                sh.map_or_default(convert_matrix)
            } else {
                convert_matrix(s.matrix)
            };
            Some(StrategyConfig {
                matrix,
                fail_fast: s.fail_fast,
                max_parallel: s.max_parallel,
            })
        }
        (None, Some(sh)) => Some(StrategyConfig {
            matrix: convert_matrix(sh),
            fail_fast: true,
            max_parallel: None,
        }),
        (None, None) => None,
    }
}

fn raw_param_to_task_parameter(p: RawTaskParam) -> TaskParameter {
    TaskParameter {
        name: p.name,
        kind: p.kind,
        required: p.required,
        default: p.default.map(RawScalarDefault::into_string),
        description: p.description,
        long: p.long,
        short: p.short,
        position: p.position,
        repeatable: p.repeatable,
        selection: p
            .selection
            .into_iter()
            .map(RawScalarDefault::into_string)
            .collect(),
    }
}

fn normalize_task_parameters(
    raw_params: Vec<RawTaskParam>,
    raw_inputs: Option<RawTaskInputs>,
) -> Vec<TaskParameter> {
    let mut parameters: Vec<TaskParameter> = raw_params
        .into_iter()
        .map(raw_param_to_task_parameter)
        .collect();
    let Some(inputs) = raw_inputs else {
        return parameters;
    };
    match inputs {
        RawTaskInputs::List(items) => {
            for p in items {
                let param = raw_param_to_task_parameter(p);
                if parameters
                    .iter()
                    .all(|existing| existing.name != param.name)
                {
                    parameters.push(param);
                }
            }
        }
        RawTaskInputs::Map(map) => {
            for (name, val) in map {
                let param = match val {
                    RawTaskInputValue::Detail(d) => TaskParameter {
                        name,
                        kind: d.kind,
                        required: d.required,
                        default: d.default.map(RawScalarDefault::into_string),
                        description: d.description,
                        long: d.long,
                        short: d.short,
                        position: d.position,
                        repeatable: d.repeatable,
                        selection: d
                            .selection
                            .into_iter()
                            .map(RawScalarDefault::into_string)
                            .collect(),
                    },
                    RawTaskInputValue::Str(s) => TaskParameter {
                        name,
                        default: Some(s),
                        ..TaskParameter::default()
                    },
                    RawTaskInputValue::Bool(b) => TaskParameter {
                        name,
                        kind: TaskParameterType::Bool,
                        default: Some(b.to_string()),
                        ..TaskParameter::default()
                    },
                    RawTaskInputValue::Int(n) => TaskParameter {
                        name,
                        kind: TaskParameterType::Int,
                        default: Some(n.to_string()),
                        ..TaskParameter::default()
                    },
                };
                if parameters
                    .iter()
                    .all(|existing| existing.name != param.name)
                {
                    parameters.push(param);
                }
            }
        }
    }
    parameters
}

fn normalize_jobs(
    raw_jobs: IndexMap<String, RawJob>,
    source_path: &str,
) -> Result<IndexMap<String, JobDefinition>, Diagnostic> {
    let mut jobs = IndexMap::new();
    for (key, j) in raw_jobs {
        let mut steps = Vec::with_capacity(j.steps.len());
        for step in j.steps {
            match step {
                RawStep::TaskName(name) => steps.push(StepDefinition {
                    task: Some(name),
                    ..StepDefinition::default()
                }),
                RawStep::Detailed(s) => {
                    let uses = match (s.r#use, s.uses) {
                        (Some(_), Some(_)) => {
                            return Err(Diagnostic::new(
                                DiagnosticCategory::Validation,
                                "VH115",
                                format!("job {key:?} step cannot specify both `use` and `uses`"),
                            )
                            .at(SourceSpan::new(source_path, 1, 1)));
                        }
                        (Some(u), None) | (None, Some(u)) => Some(u),
                        (None, None) => None,
                    };
                    if s.task.is_some() && s.run.is_some() {
                        return Err(Diagnostic::new(
                            DiagnosticCategory::Validation,
                            "VH116",
                            format!("job {key:?} step cannot specify both `task` and `run`"),
                        )
                        .at(SourceSpan::new(source_path, 1, 1)));
                    }
                    steps.push(StepDefinition {
                        id: s.id,
                        name: s.name,
                        task: s.task,
                        run: s.run,
                        uses,
                        env: s.env,
                        cwd: s.cwd,
                        if_condition: s.if_condition,
                        force: s.force,
                        timeout: s.timeout,
                        js_if_hook: None,
                        js_force_hook: None,
                        js_timeout_hook: None,
                        allow_failure: s.allow_failure,
                        stateful: s.stateful,
                        js_handler: false,
                    });
                }
            }
        }
        jobs.insert(
            key,
            JobDefinition {
                id: j.id,
                name: j.name,
                description: j.description,
                help: j.help,
                parameters: normalize_task_parameters(j.parameters, j.inputs),
                needs: j.needs,
                steps,
                env: j.env,
                dotenv: j
                    .dotenv
                    .into_iter()
                    .map(|d| normalize_dotenv(d, source_path))
                    .collect(),
                if_condition: j.if_condition,
                force: j.force,
                timeout: j.timeout,
                js_if_hook: None,
                js_force_hook: None,
                js_timeout_hook: None,
                strategy: normalize_strategy(j.strategy, j.matrix),
                cwd: j.cwd,
                schedule: normalize_schedule(j.schedule, source_path),
                source: SourceSpan::new(source_path, 1, 1),
            },
        );
    }
    Ok(jobs)
}

/// Field names exclusive to legacy Vaelhearth `ToolDeclaration` objects.
pub const VAELHEARTH_ONLY_TOOL_FIELDS: &[&str] = &[
    "repo",
    "api_base",
    "apiBase",
    "asset_pattern",
    "assetPattern",
    "target_templates",
    "targetTemplates",
    "os_mapping",
    "osMapping",
    "arch_mapping",
    "archMapping",
    "include",
    "exclude",
    "libc",
    "version_prefix",
    "versionPrefix",
    "prerelease",
    "format",
    "strip_components",
    "stripComponents",
    "bin_path",
    "binPath",
    "registry_path",
    "registryPath",
    "registry_ref",
    "registryRef",
    "url",
    "sha256",
    "checksum_asset",
    "checksumAsset",
    "binaries",
];

/// Field names exclusive to Vaelget `DesiredPackageSpec` objects.
pub const VAELGET_ONLY_PACKAGE_FIELDS: &[&str] = &[
    "source",
    "package",
    "path",
    "registry",
    "ensure",
    "arch",
    "depends_on",
    "dependsOn",
    "reboot",
    "reboot_reason",
    "rebootReason",
    "accept_demands",
    "acceptDemands",
    "side_by_side",
    "sideBySide",
];

fn has_any_field(obj: &serde_json::Map<String, serde_json::Value>, fields: &[&str]) -> bool {
    fields.iter().any(|field| obj.contains_key(*field))
}

/// Returns `true` if a string entry in `tools:` uses Vaelget shorthand syntax
/// (`pkg@version`, `provider:pkg`, `./local`, `/abs`, or `*.vpkg`).
#[must_use]
pub fn is_vaelget_tool_shorthand(raw: &str) -> bool {
    raw.contains('@')
        || (raw.contains(':') && !raw.contains('/'))
        || raw.starts_with("./")
        || raw.starts_with('/')
        || is_vpkg_extension(raw)
}

/// Returns `true` if a tool object entry has Vaelget-only package fields and no
/// legacy Vaelhearth-only tool fields, using `has_key` to probe field presence.
pub fn is_vaelget_tool_object_with<F>(mut has_key: F) -> bool
where
    F: FnMut(&str) -> bool,
{
    let has_legacy_fields = VAELHEARTH_ONLY_TOOL_FIELDS.iter().any(|f| has_key(f));
    let has_package_fields = VAELGET_ONLY_PACKAGE_FIELDS.iter().any(|f| has_key(f));
    !has_legacy_fields && has_package_fields
}

/// Parses a `packages` section (list, map, or detailed objects) via Vaelget's
/// `MachineProfile::from_json_value` with `InstallScope::Project` defaults and converts
/// each entry into a Vaelhearth [`ToolDeclaration`].
///
/// # Errors
///
/// Returns a validation diagnostic if the declaration exceeds Vaelget's bounds, fails
/// manifest validation, specifies `ensure: absent`, or uses an unsupported provider scope.
pub fn parse_packages_value(
    packages_val: &serde_json::Value,
    source_path: &str,
) -> Result<Vec<ToolDeclaration>, Diagnostic> {
    let encoded_len = serde_json::to_vec(packages_val).map_or(usize::MAX, |bytes| bytes.len());
    if encoded_len > vaelget_manifest::MAX_MACHINE_PROFILE_BYTES {
        return Err(Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH117",
            format!(
                "packages configuration in {source_path} exceeds {} byte limit",
                vaelget_manifest::MAX_MACHINE_PROFILE_BYTES
            ),
        )
        .at(SourceSpan::new(source_path.to_owned(), 1, 1)));
    }

    let options = vaelget_manifest::MachineParseOptions::default()
        .with_default_scope(vaelget_core::InstallScope::Project);
    let profile = vaelget_manifest::MachineProfile::from_json_value(
        &serde_json::json!({ "packages": packages_val }),
        &options,
    )
    .map_err(|err| {
        let msg = err.to_string();
        let code = if msg.contains("does not support scope") {
            "VH345"
        } else {
            "VH117"
        };
        Diagnostic::new(
            DiagnosticCategory::Validation,
            code,
            format!("invalid packages declaration in {source_path}: {msg}"),
        )
        .at(SourceSpan::new(source_path.to_owned(), 1, 1))
    })?;

    profile
        .packages
        .into_iter()
        .map(|spec| desired_package_to_tool_declaration(spec, source_path))
        .collect()
}

/// Parses a `tools` section, preserving full backwards compatibility with legacy Vaelhearth
/// [`ToolDeclaration`] entries while also accepting Vaelget concise map and `@version` forms.
///
/// # Errors
///
/// Returns a validation diagnostic if any entry is malformed or fails Vaelget validation.
pub fn parse_tools_value(
    tools_val: &serde_json::Value,
    source_path: &str,
) -> Result<Vec<ToolDeclaration>, Diagnostic> {
    match tools_val {
        serde_json::Value::Object(map) => parse_tools_map(tools_val, map, source_path),
        serde_json::Value::Array(items) => parse_tools_array(items, source_path),
        _ => Err(Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH117",
            format!("invalid `tools` section in {source_path}: expected list or map"),
        )
        .at(SourceSpan::new(source_path.to_owned(), 1, 1))),
    }
}

fn parse_tools_map(
    tools_val: &serde_json::Value,
    map: &serde_json::Map<String, serde_json::Value>,
    source_path: &str,
) -> Result<Vec<ToolDeclaration>, Diagnostic> {
    let uses_legacy = map.values().any(|val| {
        val.as_object()
            .is_some_and(|obj| has_any_field(obj, VAELHEARTH_ONLY_TOOL_FIELDS))
    });
    if !uses_legacy {
        return parse_packages_value(tools_val, source_path);
    }
    let mut out = Vec::with_capacity(map.len());
    for (key, val) in map {
        if let Some(obj) = val.as_object()
            && has_any_field(obj, VAELHEARTH_ONLY_TOOL_FIELDS)
        {
            let mut cloned = obj.clone();
            cloned
                .entry("id".to_owned())
                .or_insert_with(|| serde_json::Value::String(key.clone()));
            let raw: RawTool =
                serde_json::from_value(serde_json::Value::Object(cloned)).map_err(|err| {
                    Diagnostic::new(
                        DiagnosticCategory::Validation,
                        "VH117",
                        format!("invalid tool entry {key:?} in {source_path}: {err}"),
                    )
                    .at(SourceSpan::new(source_path.to_owned(), 1, 1))
                })?;
            out.push(normalize_tool_entry(
                RawToolEntry::Detailed(Box::new(raw)),
                source_path,
            ));
        } else {
            let mut single = serde_json::Map::new();
            single.insert(key.clone(), val.clone());
            out.extend(parse_packages_value(
                &serde_json::Value::Object(single),
                source_path,
            )?);
        }
    }
    Ok(out)
}

fn is_vpkg_extension(s: &str) -> bool {
    Path::new(s)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("vpkg"))
}

fn parse_tools_array(
    items: &[serde_json::Value],
    source_path: &str,
) -> Result<Vec<ToolDeclaration>, Diagnostic> {
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        match item {
            serde_json::Value::String(s) => {
                if is_vaelget_tool_shorthand(s) {
                    out.extend(parse_packages_value(
                        &serde_json::Value::Array(vec![item.clone()]),
                        source_path,
                    )?);
                } else {
                    out.push(normalize_tool_entry(
                        RawToolEntry::Shorthand(s.clone()),
                        source_path,
                    ));
                }
            }
            serde_json::Value::Object(obj) => {
                if is_vaelget_tool_object_with(|k| obj.contains_key(k)) {
                    out.extend(parse_packages_value(
                        &serde_json::Value::Array(vec![item.clone()]),
                        source_path,
                    )?);
                } else {
                    let raw: RawTool = serde_json::from_value(item.clone()).map_err(|err| {
                        Diagnostic::new(
                            DiagnosticCategory::Validation,
                            "VH117",
                            format!("invalid tool entry in {source_path}: {err}"),
                        )
                        .at(SourceSpan::new(source_path.to_owned(), 1, 1))
                    })?;
                    out.push(normalize_tool_entry(
                        RawToolEntry::Detailed(Box::new(raw)),
                        source_path,
                    ));
                }
            }
            _ => {
                return Err(Diagnostic::new(
                    DiagnosticCategory::Validation,
                    "VH117",
                    format!("invalid tool entry in {source_path}: expected string or object"),
                )
                .at(SourceSpan::new(source_path.to_owned(), 1, 1)));
            }
        }
    }
    Ok(out)
}

fn desired_package_to_tool_declaration(
    spec: vaelget_manifest::DesiredPackageSpec,
    source_path: &str,
) -> Result<ToolDeclaration, Diagnostic> {
    let span = SourceSpan::new(source_path.to_owned(), 1, 1);
    if spec.ensure == vaelget_manifest::EnsureState::Absent {
        return Err(Diagnostic::new(
            DiagnosticCategory::Validation,
            "VH117",
            format!(
                "package {} in {source_path} specifies `ensure: absent`, which is not supported in Vaelhearth",
                spec.id
            ),
        )
        .at(span));
    }

    let scope = spec
        .effective_scope(vaelget_core::InstallScope::Project)
        .map_err(|err| {
            Diagnostic::new(DiagnosticCategory::Validation, "VH345", err.to_string())
                .at(span.clone())
        })?;
    let target = match scope {
        vaelget_core::InstallScope::Project => ToolTarget::Project,
        vaelget_core::InstallScope::User => ToolTarget::User,
        vaelget_core::InstallScope::Global => ToolTarget::Host,
    };

    let version = match spec.ensure {
        vaelget_manifest::EnsureState::Latest => Some("latest".to_owned()),
        vaelget_manifest::EnsureState::Present => spec.version,
        vaelget_manifest::EnsureState::Absent => unreachable!(),
    };

    let os = spec
        .os
        .unwrap_or_default()
        .into_iter()
        .map(|entry| entry.as_str().to_owned())
        .collect();

    let (id, provider, repo, url, registry_ref) = match spec.source {
        vaelget_manifest::DesiredPackageSource::Vpkg {
            package,
            path,
            registry,
        } => {
            let id = package.map_or_else(|| spec.id.to_string(), |p| p.to_string());
            (id, Some("vpkg".to_owned()), None, path, registry)
        }
        vaelget_manifest::DesiredPackageSource::Ospm { provider, package } => {
            let id = if package.is_empty() {
                spec.id.to_string()
            } else {
                package.clone()
            };
            let repo = package.contains('/').then_some(package);
            (id, Some(provider.as_str().to_owned()), repo, None, None)
        }
    };

    Ok(ToolDeclaration {
        id,
        version,
        provider,
        target: Some(target),
        os,
        repo,
        url,
        registry_ref,
        source: span,
        ..ToolDeclaration::default()
    })
}

fn normalize_tool_entry(entry: RawToolEntry, source_path: &str) -> ToolDeclaration {
    let source = SourceSpan::new(source_path.to_owned(), 1, 1);
    match entry {
        RawToolEntry::Shorthand(id) => ToolDeclaration {
            id,
            source,
            ..ToolDeclaration::default()
        },
        RawToolEntry::Detailed(t) => ToolDeclaration {
            id: t.id,
            version: t.version,
            provider: t.provider,
            target: t.target,
            os: t.os.map_or_default(OneOrManyStrings::into_vec),
            repo: t.repo,
            api_base: t.api_base,
            asset_pattern: t.asset_pattern,
            target_templates: t.target_templates,
            os_mapping: t.os_mapping,
            arch_mapping: t.arch_mapping,
            include: t.include,
            exclude: t.exclude,
            libc: t.libc,
            version_prefix: t.version_prefix,
            prerelease: t.prerelease,
            format: t.format,
            strip_components: t.strip_components,
            bin_path: t.bin_path,
            registry_path: t.registry_path,
            registry_ref: t.registry_ref,
            url: t.url,
            sha256: t.sha256,
            checksum_asset: t.checksum_asset,
            binaries: t.binaries,
            source,
        },
    }
}

fn normalize_dotenv(raw: RawDotenv, source_path: &str) -> DotenvImport {
    match raw {
        RawDotenv::Path(path) => DotenvImport {
            path,
            required: true,
            filter: EntryFilter::always(),
            source: SourceSpan::new(source_path.to_owned(), 1, 1),
        },
        RawDotenv::Detailed(d) => DotenvImport {
            path: d.path,
            required: d.required,
            filter: EntryFilter {
                os: d.os,
                contexts: d.contexts,
            },
            source: SourceSpan::new(source_path.to_owned(), 1, 1),
        },
    }
}

/// Strips `//` line comments, `/* ... */` block comments, and trailing commas from JSONC.
#[must_use]
pub fn strip_jsonc(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut in_string = false;

    while i < bytes.len() {
        let ch = bytes[i];
        if in_string {
            out.push(ch as char);
            if ch == b'\\' && i + 1 < bytes.len() {
                i += 1;
                out.push(bytes[i] as char);
            } else if ch == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }

        if ch == b'"' {
            in_string = true;
            out.push('"');
            i += 1;
            continue;
        }
        if ch == b'/' && bytes.get(i + 1) == Some(&b'/') {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if ch == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        // Check for UTF-8 multibyte character
        if ch >= 0x80 {
            let rest = &input[i..];
            if let Some(c) = rest.chars().next() {
                out.push(c);
                i += c.len_utf8();
                continue;
            }
        }
        out.push(ch as char);
        i += 1;
    }

    // Remove trailing commas before '}' or ']'.
    let no_comments = out;
    let mut cleaned = String::with_capacity(no_comments.len());
    let chars: Vec<char> = no_comments.chars().collect();
    let mut idx = 0;
    let mut in_str = false;
    while idx < chars.len() {
        let c = chars[idx];
        if in_str {
            cleaned.push(c);
            if c == '\\' && idx + 1 < chars.len() {
                idx += 1;
                cleaned.push(chars[idx]);
            } else if c == '"' {
                in_str = false;
            }
            idx += 1;
            continue;
        }
        if c == '"' {
            in_str = true;
            cleaned.push(c);
            idx += 1;
            continue;
        }
        if c == ',' {
            let mut look = idx + 1;
            while look < chars.len() && chars[look].is_whitespace() {
                look += 1;
            }
            if matches!(chars.get(look), Some('}' | ']')) {
                idx += 1;
                continue;
            }
        }
        cleaned.push(c);
        idx += 1;
    }
    cleaned
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_yaml_with_use_vaeljs_and_jobs() {
        let yaml = r#"
format_version: 1
env:
  HOST: localhost
  URL: https://$HOST
tasks:
  mine:
    use: vaeljs
    run: |
      console.log("hi");
jobs:
  ci:
    steps:
      - mine
      - name: echo
        uses: exec
        run: echo ok
"#;
        let project =
            parse_project_str(Path::new("vaelenv.yaml"), ConfigFormat::Yaml, yaml).expect("parses");
        assert_eq!(
            project.tasks["mine"]
                .action
                .as_ref()
                .unwrap()
                .uses
                .as_deref(),
            Some("vaeljs")
        );
        assert_eq!(project.jobs["ci"].steps.len(), 2);
    }

    #[test]
    fn parses_jsonc_and_vaelenv_dotenv() {
        let jsonc = r#"{
            // comment
            "format_version": 1,
            "env": { "FOO": "bar", },
        }"#;
        let p = parse_project_str(Path::new("vaelenv.jsonc"), ConfigFormat::Jsonc, jsonc)
            .expect("jsonc parses");
        assert_eq!(p.environment[0].key, "FOO");

        let env = parse_project_str(
            Path::new(".vaelenv"),
            ConfigFormat::Dotenv,
            "A=1\n# comment\nB=\"two\"\n",
        )
        .expect("dotenv parses");
        assert_eq!(env.environment.len(), 2);
    }

    #[test]
    fn parses_strategy_matrix_and_shorthand_matrix() {
        let yaml = r#"
format_version: 1
tasks:
  t:
    state: true
    matrix:
      arch: [amd64, arm64]
    run: "echo ${{ matrix.arch }}"
jobs:
  build:
    strategy:
      fail-fast: false
      max-parallel: 2
      matrix:
        os: [linux, macos]
        ver: [1, 2]
    steps:
      - run: "echo ${{ matrix.os }}-${{ matrix.ver }}"
"#;
        let p = parse_project_str(Path::new("vaelenv.yaml"), ConfigFormat::Yaml, yaml)
            .expect("parses strategy");
        assert!(p.tasks["t"].stateful);
        let ts = p.tasks["t"].strategy.as_ref().unwrap();
        assert!(ts.fail_fast);
        assert_eq!(ts.matrix["arch"], vec!["amd64", "arm64"]);

        let js = p.jobs["build"].strategy.as_ref().unwrap();
        assert!(!js.fail_fast);
        assert_eq!(js.max_parallel, Some(2));
        assert_eq!(js.matrix["os"], vec!["linux", "macos"]);
        assert_eq!(js.matrix["ver"], vec!["1", "2"]);
    }

    #[test]
    fn parses_packages_list_map_and_detailed_across_formats() {
        let yaml = r#"
format_version: 1
packages:
  - neotales/ripgrep@14.1.0
  - brew:jq
  - ./tools/custom.vpkg
  - id: neotales/fd
    version: "10.0.0"
    os: [linux, macos]
    ensure: latest
"#;
        let p = parse_project_str(Path::new("vaelenv.yaml"), ConfigFormat::Yaml, yaml)
            .expect("yaml packages list parses");
        assert_eq!(p.tools.len(), 4);
        assert_eq!(p.tools[0].id, "neotales/ripgrep");
        assert_eq!(p.tools[0].version.as_deref(), Some("14.1.0"));
        assert_eq!(p.tools[0].provider.as_deref(), Some("vpkg"));
        assert_eq!(p.tools[0].target, Some(ToolTarget::Project));

        assert_eq!(p.tools[1].id, "jq");
        assert_eq!(p.tools[1].provider.as_deref(), Some("brew"));
        assert_eq!(p.tools[1].target, Some(ToolTarget::User));

        assert_eq!(p.tools[2].id, "local/custom");
        assert_eq!(p.tools[2].provider.as_deref(), Some("vpkg"));
        assert_eq!(p.tools[2].url.as_deref(), Some("tools/custom.vpkg"));
        assert_eq!(p.tools[2].target, Some(ToolTarget::Project));

        assert_eq!(p.tools[3].id, "neotales/fd");
        assert_eq!(p.tools[3].version.as_deref(), Some("latest"));
        assert_eq!(p.tools[3].os, vec!["linux", "macos"]);

        let toml_cfg = r#"
format_version = 1

[packages]
"neotales/ripgrep" = "14.1.0"
"brew:jq" = "*"
"apt:curl" = "latest"
"scoop:git" = "*"
"winget:Git.Git" = "*"

[packages."neotales/nextest"]
provider = "cargo"
package = "cargo-nextest"
version = "0.9.0"
"#;
        let tp = parse_project_str(Path::new("vaelenv.toml"), ConfigFormat::Toml, toml_cfg)
            .expect("toml packages map parses");
        let by_id: BTreeMap<&str, &ToolDeclaration> =
            tp.tools.iter().map(|t| (t.id.as_str(), t)).collect();
        assert_eq!(by_id["neotales/ripgrep"].target, Some(ToolTarget::Project));
        assert_eq!(by_id["jq"].target, Some(ToolTarget::User));
        assert_eq!(by_id["curl"].target, Some(ToolTarget::Host));
        assert_eq!(by_id["curl"].version.as_deref(), Some("latest"));
        assert_eq!(by_id["git"].target, Some(ToolTarget::User));
        assert_eq!(by_id["Git.Git"].target, Some(ToolTarget::User));
        assert_eq!(by_id["cargo-nextest"].provider.as_deref(), Some("cargo"));
        assert_eq!(by_id["cargo-nextest"].target, Some(ToolTarget::Project));

        let json_cfg = r#"{
            "format_version": 1,
            "packages": [
                {
                    "id": "neotales/rg",
                    "source": { "type": "vpkg", "package": "neotales/ripgrep" },
                    "version": "14.1.0"
                }
            ]
        }"#;
        let jp = parse_project_str(Path::new("vaelenv.json"), ConfigFormat::Json, json_cfg)
            .expect("json detailed packages parses");
        assert_eq!(jp.tools[0].id, "neotales/ripgrep");
        assert_eq!(jp.tools[0].provider.as_deref(), Some("vpkg"));
        assert_eq!(jp.tools[0].target, Some(ToolTarget::Project));
    }

    #[test]
    fn tools_alias_supports_vaelget_concise_and_legacy_forms() {
        let yaml_map = r#"
format_version: 1
tools:
  "neotales/ripgrep": "14.1.0"
  "brew:jq": "*"
"#;
        let mp = parse_project_str(Path::new("vaelenv.yaml"), ConfigFormat::Yaml, yaml_map)
            .expect("tools map parses");
        assert_eq!(mp.tools.len(), 2);
        let by_id: BTreeMap<&str, &ToolDeclaration> =
            mp.tools.iter().map(|t| (t.id.as_str(), t)).collect();
        assert_eq!(by_id["neotales/ripgrep"].version.as_deref(), Some("14.1.0"));
        assert_eq!(by_id["jq"].provider.as_deref(), Some("brew"));
        assert_eq!(by_id["jq"].target, Some(ToolTarget::User));

        let yaml_mixed = r#"
format_version: 1
tools:
  - "neotales/ripgrep@14.1.0"
  - "brew:jq"
  - id: "github:acme/hello"
    apiBase: "https://example.test"
    assetPattern: "hello-{version}.tar.gz"
    checksumAsset: "SHA256SUMS"
    binaries: ["hello"]
"#;
        let mx = parse_project_str(Path::new("vaelenv.yaml"), ConfigFormat::Yaml, yaml_mixed)
            .expect("mixed tools list parses");
        assert_eq!(mx.tools.len(), 3);
        assert_eq!(mx.tools[0].id, "neotales/ripgrep");
        assert_eq!(mx.tools[0].version.as_deref(), Some("14.1.0"));
        assert_eq!(mx.tools[1].id, "jq");
        assert_eq!(mx.tools[1].target, Some(ToolTarget::User));
        assert_eq!(mx.tools[2].id, "github:acme/hello");
        assert_eq!(
            mx.tools[2].api_base.as_deref(),
            Some("https://example.test")
        );
        assert_eq!(mx.tools[2].binaries, vec!["hello"]);
    }

    #[test]
    fn rejects_both_packages_and_tools_invalid_scopes_and_bounds() {
        let both = r#"
format_version: 1
packages: ["neotales/ripgrep"]
tools: ["jq"]
"#;
        let err = parse_project_str(Path::new("vaelenv.yaml"), ConfigFormat::Yaml, both)
            .expect_err("must reject both packages and tools");
        assert_eq!(err.code, "VH102");

        let both_with_null = r#"
format_version: 1
packages: ["neotales/ripgrep"]
tools:
"#;
        let err_null = parse_project_str(
            Path::new("vaelenv.yaml"),
            ConfigFormat::Yaml,
            both_with_null,
        )
        .expect_err("must reject both packages and null tools");
        assert_eq!(err_null.code, "VH102");

        let bad_apt_scope = r"
format_version: 1
packages:
  - id: neotales/curl
    provider: apt
    scope: project
";
        let err_apt =
            parse_project_str(Path::new("vaelenv.yaml"), ConfigFormat::Yaml, bad_apt_scope)
                .expect_err("apt+project must fail");
        assert_eq!(err_apt.code, "VH345");

        let bad_winget_scope = r"
format_version: 1
packages:
  - id: neotales/git
    provider: winget
    target: project
";
        let err_winget = parse_project_str(
            Path::new("vaelenv.yaml"),
            ConfigFormat::Yaml,
            bad_winget_scope,
        )
        .expect_err("winget+project must fail");
        assert_eq!(err_winget.code, "VH345");

        let absent_pkg = r"
format_version: 1
packages:
  - id: neotales/ripgrep
    ensure: absent
";
        let err_absent =
            parse_project_str(Path::new("vaelenv.yaml"), ConfigFormat::Yaml, absent_pkg)
                .expect_err("ensure: absent must fail");
        assert_eq!(err_absent.code, "VH117");

        let unknown_field = r"
format_version: 1
packages:
  - id: neotales/ripgrep
    bogusField: true
";
        let err_unknown =
            parse_project_str(Path::new("vaelenv.yaml"), ConfigFormat::Yaml, unknown_field)
                .expect_err("unknown field must fail");
        assert_eq!(err_unknown.code, "VH117");

        let oversized = format!(
            "format_version: 1\npackages:\n  \"neotales/ripgrep\": \"{}\"\n",
            "a".repeat(vaelget_manifest::MAX_MACHINE_PROFILE_BYTES + 64)
        );
        let err_size = parse_project_str(Path::new("vaelenv.yaml"), ConfigFormat::Yaml, &oversized)
            .expect_err("oversized packages config must fail");
        assert_eq!(err_size.code, "VH117");

        let null_packages = "format_version: 1\npackages:\n";
        let err_null_pkg =
            parse_project_str(Path::new("vaelenv.yaml"), ConfigFormat::Yaml, null_packages)
                .expect_err("null packages must fail");
        assert_eq!(err_null_pkg.code, "VH117");

        let mut deep = serde_json::json!("leaf");
        for _ in 0..70 {
            deep = serde_json::Value::Array(vec![deep]);
        }
        let err_depth =
            parse_packages_value(&deep, "vaelenv.json").expect_err("depth > 64 must fail");
        assert_eq!(err_depth.code, "VH117");
    }

    #[test]
    fn rejects_packages_exceeding_max_value_nodes() {
        let too_many_nodes =
            serde_json::Value::Array(vec![
                serde_json::Value::String("a".to_owned());
                vaelget_manifest::MAX_VALUE_NODES + 1
            ]);
        let err_nodes = parse_packages_value(&too_many_nodes, "vaelenv.json")
            .expect_err("nodes > MAX_VALUE_NODES must fail");
        assert_eq!(err_nodes.code, "VH117");
        assert!(
            err_nodes.message.contains("maximum node count"),
            "unexpected node bound error: {}",
            err_nodes.message
        );
    }

    #[test]
    fn allows_large_manifest_with_small_packages_section() {
        let big_unrelated_manifest = format!(
            "format_version: 1\npackages:\n  - neotales/ripgrep@14.1.0\nenv:\n  BIG_PAD: \"{}\"\n",
            "x".repeat(vaelget_manifest::MAX_MACHINE_PROFILE_BYTES + 4096)
        );
        let big_ok = parse_project_str(
            Path::new("vaelenv.yaml"),
            ConfigFormat::Yaml,
            &big_unrelated_manifest,
        )
        .expect("large manifest with small packages section must succeed");
        assert_eq!(big_ok.tools.len(), 1);
        assert_eq!(big_ok.tools[0].id, "neotales/ripgrep");
    }
}
