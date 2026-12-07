//! Reusable `vael:tools` and `vael:ospm` (OSPM) `QuickJS` host modules
//! (`requireTool`, `listTools`, `whichTool`, `toolPath`, `installTool`, `ensureTool`,
//! and the `ospm` registry interface) shared across Vaelhearth, `Vaelflow`,
//! and other `VaelJS` hosts.

#![forbid(unsafe_code)]

pub mod ospm;

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

use rquickjs::function::Opt;
use rquickjs::{Array, Ctx, Function, Object, Result, Value};
use serde::{Deserialize, Serialize};
use vaelhearth_core::{Diagnostic, SourceSpan, ToolDeclaration, ToolTarget};
use vaelhearth_policy::{Capability, CapabilityPolicy};

pub use ospm::{
    OSPM_EXPORTS, OSPM_SPECIFIER, OspmHostBridge, OspmManagerInfo, OspmOpOptions, OspmOpResult,
    OspmPackageInfo, build_ospm_object,
};

/// Canonical module specifier for `vael:tools`.
pub const SPECIFIER: &str = "vael:tools";

/// Named exports exposed by `vael:tools`.
pub const EXPORTS: &[&str] = &[
    "requireTool",
    "listTools",
    "whichTool",
    "toolPath",
    "installTool",
    "ensureTool",
    "ospm",
];

/// Callback invoked when JS calls declarative `requireTool(spec)`.
pub type RequireToolCallback = Rc<dyn Fn(ToolDeclaration)>;

/// Specification passed from JS `vael:tools` `installTool()` / `ensureTool()`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ToolInstallRequest {
    pub id: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default, alias = "scope")]
    pub target: Option<String>,
    #[serde(default)]
    pub os: Vec<String>,
    #[serde(default)]
    pub repo: Option<String>,
    #[serde(default)]
    pub api_base: Option<String>,
    #[serde(default)]
    pub asset_pattern: Option<String>,
    #[serde(default)]
    pub target_templates: BTreeMap<String, String>,
    #[serde(default)]
    pub os_mapping: BTreeMap<String, String>,
    #[serde(default)]
    pub arch_mapping: BTreeMap<String, String>,
    #[serde(default)]
    pub include: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
    #[serde(default)]
    pub libc: Option<String>,
    #[serde(default)]
    pub version_prefix: Option<String>,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub strip_components: Option<usize>,
    #[serde(default)]
    pub bin_path: Option<String>,
    #[serde(default)]
    pub registry_path: Option<String>,
    #[serde(default)]
    pub registry_ref: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
    #[serde(default)]
    pub checksum_asset: Option<String>,
    #[serde(default)]
    pub binaries: Vec<String>,
    #[serde(default)]
    pub locked: bool,
}

/// Summary of an installed or declared tool exposed to `vael:tools`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ToolStatusInfo {
    pub id: String,
    pub version: Option<String>,
    pub installed: bool,
    #[serde(default)]
    pub skipped: bool,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub target: Option<String>,
    pub bin_dir: Option<String>,
    pub binaries: Vec<String>,
}

/// Host bridge trait implemented by OSPM tool managers and injected into `vael:tools`.
#[allow(clippy::missing_errors_doc)]
pub trait ToolHostBridge: Send + Sync {
    /// Lists declared/installed tools for the project.
    fn list_tools(&self) -> std::result::Result<Vec<ToolStatusInfo>, Diagnostic>;

    /// Resolves an executable binary from installed tools or `PATH`.
    fn which_tool(&self, binary: &str) -> std::result::Result<Option<String>, Diagnostic>;

    /// Returns the installation root directory for a tool ID, if installed.
    fn tool_path(&self, id: &str) -> std::result::Result<Option<String>, Diagnostic>;

    /// Installs a tool spec and returns its status.
    fn install_tool(
        &self,
        spec: ToolInstallRequest,
    ) -> std::result::Result<ToolStatusInfo, Diagnostic>;

    /// Ensures a tool is installed (no-op if already installed with valid receipt).
    fn ensure_tool(
        &self,
        spec: ToolInstallRequest,
    ) -> std::result::Result<ToolStatusInfo, Diagnostic>;
}

/// Builds the frozen JS export object for `vael:tools`.
///
/// # Errors
///
/// Returns a `QuickJS` error if constructing properties or function bindings fails.
#[allow(clippy::too_many_lines)]
pub fn build_tools_object<'js>(
    ctx: &Ctx<'js>,
    bridge: Option<&Arc<dyn ToolHostBridge>>,
    ospm_bridge: Option<&Arc<dyn OspmHostBridge>>,
    policy: &CapabilityPolicy,
    path_env: Option<String>,
    on_require_tool: Option<RequireToolCallback>,
) -> Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;

    obj.set(
        "requireTool",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, spec: Value<'js>| -> Result<()> {
                let decl = parse_tool_declaration_value(&ctx, &spec, "vaelenv.ts")?;
                if let Some(cb) = &on_require_tool {
                    cb(decl);
                }
                Ok(())
            },
        )?,
    )?;

    let b_list = bridge.cloned();
    obj.set(
        "listTools",
        Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Array<'js>> {
            let Some(b) = b_list.as_ref() else {
                return Err(unavailable(&ctx));
            };
            let items = b
                .list_tools()
                .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
            let arr = Array::new(ctx.clone())?;
            for (i, item) in items.into_iter().enumerate() {
                arr.set(i, status_to_js(&ctx, &item)?)?;
            }
            Ok(arr)
        })?,
    )?;

    let b_which = bridge.cloned();
    obj.set(
        "whichTool",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'_>, binary: String| -> Result<Option<String>> {
                let Some(b) = b_which.as_ref() else {
                    return Err(unavailable(&ctx));
                };
                b.which_tool(&binary)
                    .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))
            },
        )?,
    )?;

    let b_path = bridge.cloned();
    obj.set(
        "toolPath",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'_>, id: String| -> Result<Option<String>> {
                let Some(b) = b_path.as_ref() else {
                    return Err(unavailable(&ctx));
                };
                b.tool_path(&id)
                    .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))
            },
        )?,
    )?;

    let b_inst = bridge.cloned();
    let p_inst = policy.clone();
    obj.set(
        "installTool",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  spec: Value<'js>,
                  _opts: Opt<Object<'js>>|
                  -> Result<Object<'js>> {
                p_inst
                    .require(Capability::ToolInstall, "vael:tools.installTool")
                    .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                let Some(b) = b_inst.as_ref() else {
                    return Err(unavailable(&ctx));
                };
                let req = parse_tool_spec(&ctx, &spec)?;
                let status = b
                    .install_tool(req)
                    .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                status_to_js(&ctx, &status)
            },
        )?,
    )?;

    let b_ens = bridge.cloned();
    let p_ens = policy.clone();
    obj.set(
        "ensureTool",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, spec: Value<'js>| -> Result<Object<'js>> {
                p_ens
                    .require(Capability::ToolInstall, "vael:tools.ensureTool")
                    .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                let Some(b) = b_ens.as_ref() else {
                    return Err(unavailable(&ctx));
                };
                let req = parse_tool_spec(&ctx, &spec)?;
                let status = b
                    .ensure_tool(req)
                    .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                status_to_js(&ctx, &status)
            },
        )?,
    )?;

    obj.set(
        "ospm",
        build_ospm_object(ctx, ospm_bridge, policy, path_env)?,
    )?;

    Ok(obj)
}

fn unavailable(ctx: &Ctx<'_>) -> rquickjs::Error {
    throw_js_error(
        ctx,
        "VH_TOOLS_UNAVAILABLE",
        "tool manager bridge is not initialized in this context",
    )
}

pub(crate) fn throw_js_error(ctx: &Ctx<'_>, code: &str, message: &str) -> rquickjs::Error {
    let formatted = if message.contains(code) {
        message.to_owned()
    } else {
        format!("[{code}] {message}")
    };
    let escaped_msg = serde_json::to_string(&formatted).unwrap_or_else(|_| "\"error\"".to_owned());
    let escaped_code = serde_json::to_string(code).unwrap_or_else(|_| "\"VH_JS_ERROR\"".to_owned());
    let script = format!(
        "(() => {{ const e = new Error({escaped_msg}); e.code = {escaped_code}; return e; }})()"
    );
    if let Ok(err_val) = ctx.eval::<Value<'_>, _>(script) {
        return ctx.throw(err_val);
    }
    rquickjs::Exception::throw_message(ctx, message)
}

fn get_opt_str(obj: &Object<'_>, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| obj.get::<_, Option<String>>(*k).unwrap_or(None))
}

fn get_str_vec(obj: &Object<'_>, key: &str) -> Vec<String> {
    let Ok(Some(val)) = obj.get::<_, Option<Value<'_>>>(key) else {
        return Vec::new();
    };
    if let Some(s) = val.as_string() {
        return s.to_string().ok().into_iter().collect();
    }
    val.as_array()
        .map_or_default(|arr| arr.iter::<String>().flatten().collect())
}

fn get_str_map(obj: &Object<'_>, keys: &[&str]) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    for k in keys {
        if let Ok(Some(sub)) = obj.get::<_, Option<Object<'_>>>(*k) {
            for (mk, mv) in sub.props::<String, String>().flatten() {
                map.insert(mk, mv);
            }
            break;
        }
    }
    map
}

/// Converts a JS `ToolSpec` object or shorthand string into a [`ToolDeclaration`].
///
/// # Errors
///
/// Returns a `QuickJS` error if required fields are missing or target validation fails.
pub fn parse_tool_declaration_value<'js>(
    ctx: &Ctx<'js>,
    spec: &Value<'js>,
    source_path: &str,
) -> Result<ToolDeclaration> {
    let req = parse_tool_spec(ctx, spec)?;
    let target = req
        .target
        .as_deref()
        .map(ToolTarget::parse)
        .transpose()
        .map_err(|d| throw_js_error(ctx, &d.code, &d.message))?;
    Ok(ToolDeclaration {
        id: req.id,
        version: req.version,
        provider: req.provider,
        target,
        os: req.os,
        repo: req.repo,
        api_base: req.api_base,
        asset_pattern: req.asset_pattern,
        target_templates: req.target_templates,
        os_mapping: req.os_mapping,
        arch_mapping: req.arch_mapping,
        include: req.include,
        exclude: req.exclude,
        libc: req.libc,
        version_prefix: req.version_prefix,
        prerelease: req.prerelease,
        format: req.format,
        strip_components: req.strip_components,
        bin_path: req.bin_path,
        registry_path: req.registry_path,
        registry_ref: req.registry_ref,
        url: req.url,
        sha256: req.sha256,
        checksum_asset: req.checksum_asset,
        binaries: req.binaries,
        source: SourceSpan::new(source_path.to_owned(), 1, 1),
    })
}

fn parse_tool_spec<'js>(ctx: &Ctx<'js>, spec: &Value<'js>) -> Result<ToolInstallRequest> {
    if let Some(id) = spec.as_string() {
        return Ok(ToolInstallRequest {
            id: id.to_string()?,
            ..ToolInstallRequest::default()
        });
    }
    if let Some(obj) = spec.as_object() {
        let id: String = obj.get("id").map_err(|_| {
            throw_js_error(ctx, "VH_TOOLS_ARGUMENT", "tool spec object requires `id`")
        })?;
        return Ok(ToolInstallRequest {
            id,
            version: obj.get("version").unwrap_or(None),
            provider: obj.get("provider").unwrap_or(None),
            target: get_opt_str(obj, &["target", "scope"]),
            os: get_str_vec(obj, "os"),
            repo: obj.get("repo").unwrap_or(None),
            api_base: get_opt_str(obj, &["apiBase", "api_base"]),
            asset_pattern: get_opt_str(obj, &["assetPattern", "asset_pattern"]),
            target_templates: get_str_map(obj, &["targetTemplates", "target_templates"]),
            os_mapping: get_str_map(obj, &["osMapping", "os_mapping"]),
            arch_mapping: get_str_map(obj, &["archMapping", "arch_mapping"]),
            include: get_str_vec(obj, "include"),
            exclude: get_str_vec(obj, "exclude"),
            libc: obj.get("libc").unwrap_or(None),
            version_prefix: get_opt_str(obj, &["versionPrefix", "version_prefix"]),
            prerelease: obj.get("prerelease").unwrap_or(false),
            format: obj.get("format").unwrap_or(None),
            strip_components: obj
                .get::<_, Option<usize>>("stripComponents")
                .unwrap_or(None)
                .or_else(|| obj.get("strip_components").unwrap_or(None)),
            bin_path: get_opt_str(obj, &["binPath", "bin_path"]),
            registry_path: get_opt_str(obj, &["registryPath", "registry_path"]),
            registry_ref: get_opt_str(obj, &["registryRef", "registry_ref"]),
            url: obj.get("url").unwrap_or(None),
            sha256: obj.get("sha256").unwrap_or(None),
            checksum_asset: get_opt_str(obj, &["checksumAsset", "checksum_asset"]),
            binaries: obj.get("binaries").unwrap_or_default(),
            locked: obj.get("locked").unwrap_or(false),
        });
    }
    Err(throw_js_error(
        ctx,
        "VH_TOOLS_ARGUMENT",
        "expected tool id string or specification object",
    ))
}

fn status_to_js<'js>(ctx: &Ctx<'js>, status: &ToolStatusInfo) -> Result<Object<'js>> {
    let out = Object::new(ctx.clone())?;
    out.set("id", status.id.as_str())?;
    out.set("version", status.version.as_deref())?;
    out.set("installed", status.installed)?;
    out.set("skipped", status.skipped)?;
    out.set("reason", status.reason.as_deref())?;
    out.set("provider", status.provider.as_deref())?;
    out.set("target", status.target.as_deref())?;
    out.set("binDir", status.bin_dir.as_deref())?;
    out.set("binaries", status.binaries.clone())?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::{BTreeMap, BTreeSet};

    use rquickjs::{CatchResultExt, Context, Runtime};

    use super::*;

    struct MockToolBridge;

    impl ToolHostBridge for MockToolBridge {
        fn list_tools(&self) -> std::result::Result<Vec<ToolStatusInfo>, Diagnostic> {
            Ok(vec![ToolStatusInfo {
                id: "ripgrep".to_owned(),
                version: Some("14.1.0".to_owned()),
                installed: true,
                bin_dir: Some("/tools/rg/bin".to_owned()),
                binaries: vec!["rg".to_owned()],
                ..ToolStatusInfo::default()
            }])
        }

        fn which_tool(&self, binary: &str) -> std::result::Result<Option<String>, Diagnostic> {
            Ok((binary == "rg").then(|| "/tools/rg/bin/rg".to_owned()))
        }

        fn tool_path(&self, id: &str) -> std::result::Result<Option<String>, Diagnostic> {
            Ok((id == "ripgrep").then(|| "/tools/rg".to_owned()))
        }

        fn install_tool(
            &self,
            spec: ToolInstallRequest,
        ) -> std::result::Result<ToolStatusInfo, Diagnostic> {
            Ok(ToolStatusInfo {
                id: spec.id,
                version: spec.version,
                installed: true,
                bin_dir: Some("/tools/new/bin".to_owned()),
                binaries: spec.binaries,
                ..ToolStatusInfo::default()
            })
        }

        fn ensure_tool(
            &self,
            spec: ToolInstallRequest,
        ) -> std::result::Result<ToolStatusInfo, Diagnostic> {
            self.install_tool(spec)
        }
    }

    #[test]
    fn tools_module_supports_declarative_and_imperative_apis() {
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();
        let bridge: Arc<dyn ToolHostBridge> = Arc::new(MockToolBridge);
        let declared = Rc::new(RefCell::new(Vec::new()));
        let declared_cb = Rc::clone(&declared);

        ctx.with(|ctx| {
            let mod_obj = build_tools_object(
                &ctx,
                Some(&bridge),
                None,
                &CapabilityPolicy::AllowAll,
                None,
                Some(Rc::new(move |decl| declared_cb.borrow_mut().push(decl))),
            )
            .unwrap();
            ctx.globals().set("tools", mod_obj).unwrap();
            let found: Option<String> = ctx
                .eval(
                    r#"
tools.requireTool({ id: "jq", version: "1.7" });
tools.ensureTool({ id: "fd", version: "10.0" });
tools.whichTool("rg")
"#,
                )
                .unwrap();
            assert_eq!(found.as_deref(), Some("/tools/rg/bin/rg"));
            assert_eq!(declared.borrow().len(), 1);
            assert_eq!(declared.borrow()[0].id, "jq");

            let restricted = build_tools_object(
                &ctx,
                Some(&bridge),
                None,
                &CapabilityPolicy::Enforce(BTreeSet::new()),
                None,
                None,
            )
            .unwrap();
            ctx.globals().set("restrictedTools", restricted).unwrap();
            let err = ctx
                .eval::<Value<'_>, _>(r#"restrictedTools.installTool("fd")"#)
                .catch(&ctx)
                .unwrap_err();
            assert!(err.to_string().contains("VH501"), "{err}");
        });
    }

    struct MockOspmBridge {
        installed: std::sync::Mutex<Vec<String>>,
    }

    impl OspmHostBridge for MockOspmBridge {
        fn list_managers(
            &self,
            _path_env: Option<&str>,
        ) -> std::result::Result<Vec<OspmManagerInfo>, Diagnostic> {
            Ok(vec![
                OspmManagerInfo {
                    name: "choco".to_owned(),
                    kind: "os".to_owned(),
                    executable: Some("C:\\ProgramData\\chocolatey\\bin\\choco.exe".to_owned()),
                    available: true,
                    capabilities: vec!["install".to_owned(), "list".to_owned()],
                },
                OspmManagerInfo {
                    name: "missing".to_owned(),
                    kind: "os".to_owned(),
                    executable: None,
                    available: false,
                    capabilities: vec!["install".to_owned()],
                },
            ])
        }

        fn manager_info(
            &self,
            name: &str,
            path_env: Option<&str>,
        ) -> std::result::Result<Option<OspmManagerInfo>, Diagnostic> {
            Ok(self
                .list_managers(path_env)?
                .into_iter()
                .find(|m| m.name == name))
        }

        fn install(
            &self,
            manager: &str,
            packages: &[String],
            _opts: &OspmOpOptions,
        ) -> std::result::Result<OspmOpResult, Diagnostic> {
            self.installed
                .lock()
                .unwrap()
                .extend(packages.iter().cloned());
            Ok(OspmOpResult {
                ok: true,
                manager: manager.to_owned(),
                operation: "install".to_owned(),
                packages: packages.to_vec(),
                message: None,
            })
        }

        fn remove(
            &self,
            manager: &str,
            packages: &[String],
            _opts: &OspmOpOptions,
        ) -> std::result::Result<OspmOpResult, Diagnostic> {
            Ok(OspmOpResult {
                ok: true,
                manager: manager.to_owned(),
                operation: "remove".to_owned(),
                packages: packages.to_vec(),
                message: None,
            })
        }

        fn update(
            &self,
            manager: &str,
            packages: &[String],
            _opts: &OspmOpOptions,
        ) -> std::result::Result<OspmOpResult, Diagnostic> {
            Ok(OspmOpResult {
                ok: true,
                manager: manager.to_owned(),
                operation: "update".to_owned(),
                packages: packages.to_vec(),
                message: None,
            })
        }

        fn is_installed(
            &self,
            _manager: &str,
            package: &str,
            _opts: &OspmOpOptions,
        ) -> std::result::Result<bool, Diagnostic> {
            Ok(self
                .installed
                .lock()
                .unwrap()
                .iter()
                .any(|p| p.starts_with(package)))
        }

        fn list_packages(
            &self,
            _manager: &str,
            _query: &str,
            _opts: &OspmOpOptions,
        ) -> std::result::Result<Vec<OspmPackageInfo>, Diagnostic> {
            Ok(self
                .installed
                .lock()
                .unwrap()
                .iter()
                .map(|p| OspmPackageInfo {
                    name: p.clone(),
                    version: "latest".to_owned(),
                    metadata: BTreeMap::new(),
                })
                .collect())
        }

        fn search(
            &self,
            _manager: &str,
            _query: &str,
            _opts: &OspmOpOptions,
        ) -> std::result::Result<Vec<OspmPackageInfo>, Diagnostic> {
            Ok(Vec::new())
        }

        fn update_sources(
            &self,
            manager: &str,
            _opts: &OspmOpOptions,
        ) -> std::result::Result<OspmOpResult, Diagnostic> {
            Ok(OspmOpResult {
                ok: true,
                manager: manager.to_owned(),
                operation: "update_sources".to_owned(),
                packages: Vec::new(),
                message: None,
            })
        }

        fn pin(
            &self,
            manager: &str,
            package: &str,
            _opts: &OspmOpOptions,
        ) -> std::result::Result<OspmOpResult, Diagnostic> {
            Ok(OspmOpResult {
                ok: true,
                manager: manager.to_owned(),
                operation: "pin".to_owned(),
                packages: vec![package.to_owned()],
                message: None,
            })
        }

        fn unpin(
            &self,
            manager: &str,
            package: &str,
            _opts: &OspmOpOptions,
        ) -> std::result::Result<OspmOpResult, Diagnostic> {
            Ok(OspmOpResult {
                ok: true,
                manager: manager.to_owned(),
                operation: "unpin".to_owned(),
                packages: vec![package.to_owned()],
                message: None,
            })
        }
    }

    #[test]
    fn ospm_registry_supports_find_install_and_policy_checks() {
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();
        let mock = Arc::new(MockOspmBridge {
            installed: std::sync::Mutex::new(Vec::new()),
        });
        let bridge: Arc<dyn OspmHostBridge> = mock.clone();

        ctx.with(|ctx| {
            let ospm_obj =
                build_ospm_object(&ctx, Some(&bridge), &CapabilityPolicy::AllowAll, None).unwrap();
            ctx.globals().set("ospm", ospm_obj).unwrap();
            let promise = rquickjs::Module::evaluate(
                ctx.clone(),
                "test_ospm.mjs",
                r#"
const missing = ospm.find("missing");
if (missing !== null) throw new Error("expected missing to be null");
const choco = ospm.find(["missing", "choco"]);
if (!choco) throw new Error("expected choco");
await choco.install("terraform@latest");
if (!(await choco.isInstalled("terraform"))) throw new Error("expected terraform installed");
"#,
            )
            .unwrap();
            promise.finish::<Value<'_>>().unwrap();
        });
        assert_eq!(*mock.installed.lock().unwrap(), vec!["terraform@latest"]);
    }
}
