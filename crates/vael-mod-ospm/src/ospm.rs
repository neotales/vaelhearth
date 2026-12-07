//! Embedder-agnostic `vael:ospm` registry JS API (`find`, `get`, `list`, `available`, `has`)
//! and async `PackageManagerHandle` bindings.

use std::collections::BTreeMap;
use std::sync::Arc;

use rquickjs::function::Opt;
use rquickjs::{Array, Ctx, Function, Object, Result, Value};
use serde::{Deserialize, Serialize};
use vaelhearth_core::Diagnostic;
use vaelhearth_policy::{Capability, CapabilityPolicy};

use crate::throw_js_error;

/// Canonical module specifier for `vael:ospm`.
pub const OSPM_SPECIFIER: &str = "vael:ospm";

/// Named exports exposed by `vael:ospm`.
pub const OSPM_EXPORTS: &[&str] = &["find", "get", "list", "available", "has"];

/// Installed or searched package metadata returned by OSPM managers.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct OspmPackageInfo {
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
}

/// Registered OSPM backend status returned by `list()`, `get()`, and `find()`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct OspmManagerInfo {
    pub name: String,
    pub kind: String,
    pub executable: Option<String>,
    pub available: bool,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

/// Options accepted by OSPM handle operations (`install`, `remove`, `update`, `list`, `search`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct OspmOpOptions {
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub cask: bool,
    #[serde(default)]
    pub global: bool,
    #[serde(default)]
    pub extra_args: Vec<String>,
    #[serde(default)]
    pub path_env: Option<String>,
}

/// Result returned by mutating OSPM operations.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct OspmOpResult {
    pub ok: bool,
    pub manager: String,
    pub operation: String,
    #[serde(default)]
    pub packages: Vec<String>,
    #[serde(default)]
    pub message: Option<String>,
}

/// Host bridge implemented by OSPM registry adapters (`vaelhearth-tools` or custom hosts).
#[allow(clippy::missing_errors_doc)]
pub trait OspmHostBridge: Send + Sync {
    /// Lists all registered package managers and probes binary availability on `path_env`.
    fn list_managers(
        &self,
        path_env: Option<&str>,
    ) -> std::result::Result<Vec<OspmManagerInfo>, Diagnostic>;

    /// Looks up a single registered package manager by name or alias.
    fn manager_info(
        &self,
        name: &str,
        path_env: Option<&str>,
    ) -> std::result::Result<Option<OspmManagerInfo>, Diagnostic>;

    /// Installs one or more packages on `manager`.
    fn install(
        &self,
        manager: &str,
        packages: &[String],
        opts: &OspmOpOptions,
    ) -> std::result::Result<OspmOpResult, Diagnostic>;

    /// Removes one or more packages from `manager`.
    fn remove(
        &self,
        manager: &str,
        packages: &[String],
        opts: &OspmOpOptions,
    ) -> std::result::Result<OspmOpResult, Diagnostic>;

    /// Upgrades one or more packages (or all upgradeable packages when `packages` is empty).
    fn update(
        &self,
        manager: &str,
        packages: &[String],
        opts: &OspmOpOptions,
    ) -> std::result::Result<OspmOpResult, Diagnostic>;

    /// Checks whether `package` is installed according to `manager`.
    fn is_installed(
        &self,
        manager: &str,
        package: &str,
        opts: &OspmOpOptions,
    ) -> std::result::Result<bool, Diagnostic>;

    /// Lists installed packages matching `query` (empty string returns all).
    fn list_packages(
        &self,
        manager: &str,
        query: &str,
        opts: &OspmOpOptions,
    ) -> std::result::Result<Vec<OspmPackageInfo>, Diagnostic>;

    /// Searches remote repositories/sources configured on `manager`.
    fn search(
        &self,
        manager: &str,
        query: &str,
        opts: &OspmOpOptions,
    ) -> std::result::Result<Vec<OspmPackageInfo>, Diagnostic>;

    /// Refreshes package index/source metadata on `manager`.
    fn update_sources(
        &self,
        manager: &str,
        opts: &OspmOpOptions,
    ) -> std::result::Result<OspmOpResult, Diagnostic>;

    /// Holds/pins `package` at its installed version.
    fn pin(
        &self,
        manager: &str,
        package: &str,
        opts: &OspmOpOptions,
    ) -> std::result::Result<OspmOpResult, Diagnostic>;

    /// Removes a hold/pin on `package`.
    fn unpin(
        &self,
        manager: &str,
        package: &str,
        opts: &OspmOpOptions,
    ) -> std::result::Result<OspmOpResult, Diagnostic>;
}

/// Builds the JS `vael:ospm` registry object (`find`, `get`, `list`, `available`, `has`).
///
/// # Errors
///
/// Returns a `QuickJS` error if constructing properties or bindings fails.
pub fn build_ospm_object<'js>(
    ctx: &Ctx<'js>,
    bridge: Option<&Arc<dyn OspmHostBridge>>,
    policy: &CapabilityPolicy,
    path_env: Option<String>,
) -> Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;

    let find_bridge = bridge.cloned();
    let find_policy = policy.clone();
    let find_search_path = path_env.clone();
    obj.set(
        "find",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, target: Opt<Value<'js>>| -> Result<Value<'js>> {
                let b = require_ospm_bridge(&ctx, find_bridge.as_ref())?;
                find_manager(&ctx, b, &find_policy, find_search_path.as_deref(), target.0)
            },
        )?,
    )?;

    let get_bridge = bridge.cloned();
    let get_policy = policy.clone();
    let get_search_path = path_env.clone();
    obj.set(
        "get",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, name: String| -> Result<Value<'js>> {
                let b = require_ospm_bridge(&ctx, get_bridge.as_ref())?;
                let info = b
                    .manager_info(&name, get_search_path.as_deref())
                    .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                match info {
                    Some(m) => {
                        let handle = build_manager_handle(
                            &ctx,
                            &m,
                            b,
                            &get_policy,
                            get_search_path.as_deref(),
                        )?;
                        Ok(handle.into_value())
                    }
                    None => Ok(Value::new_null(ctx)),
                }
            },
        )?,
    )?;

    let list_bridge = bridge.cloned();
    let list_search_path = path_env.clone();
    obj.set(
        "list",
        Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Array<'js>> {
            let b = require_ospm_bridge(&ctx, list_bridge.as_ref())?;
            let items = b
                .list_managers(list_search_path.as_deref())
                .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
            managers_to_js_array(&ctx, &items)
        })?,
    )?;

    let avail_bridge = bridge.cloned();
    let avail_search_path = path_env.clone();
    obj.set(
        "available",
        Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Array<'js>> {
            let b = require_ospm_bridge(&ctx, avail_bridge.as_ref())?;
            let items: Vec<OspmManagerInfo> = b
                .list_managers(avail_search_path.as_deref())
                .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?
                .into_iter()
                .filter(|m| m.available)
                .collect();
            managers_to_js_array(&ctx, &items)
        })?,
    )?;

    let has_bridge = bridge.cloned();
    let has_search_path = path_env;
    obj.set(
        "has",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, name: String| -> Result<bool> {
                let b = require_ospm_bridge(&ctx, has_bridge.as_ref())?;
                let info = b
                    .manager_info(&name, has_search_path.as_deref())
                    .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                Ok(info.is_some_and(|m| m.available))
            },
        )?,
    )?;

    Ok(obj)
}

fn find_manager<'js>(
    ctx: &Ctx<'js>,
    bridge: &Arc<dyn OspmHostBridge>,
    policy: &CapabilityPolicy,
    path_env: Option<&str>,
    target: Option<Value<'js>>,
) -> Result<Value<'js>> {
    match target {
        None => auto_detect_os_manager(ctx, bridge, policy, path_env),
        Some(v) if v.is_undefined() || v.is_null() => {
            auto_detect_os_manager(ctx, bridge, policy, path_env)
        }
        Some(v) if v.is_string() => {
            let name = v
                .as_string()
                .map(rquickjs::String::to_string)
                .transpose()?
                .unwrap_or_default();
            let info = bridge
                .manager_info(&name, path_env)
                .map_err(|d| throw_js_error(ctx, &d.code, &d.message))?;
            match info {
                Some(m) if m.available => {
                    Ok(build_manager_handle(ctx, &m, bridge, policy, path_env)?.into_value())
                }
                _ => Ok(Value::new_null(ctx.clone())),
            }
        }
        Some(v) if v.is_array() => {
            let Some(arr) = v.as_array() else {
                return Ok(Value::new_null(ctx.clone()));
            };
            for item in arr.iter::<String>() {
                let name = item?;
                if let Some(m) = bridge
                    .manager_info(&name, path_env)
                    .map_err(|d| throw_js_error(ctx, &d.code, &d.message))?
                    && m.available
                {
                    return Ok(
                        build_manager_handle(ctx, &m, bridge, policy, path_env)?.into_value()
                    );
                }
            }
            Ok(Value::new_null(ctx.clone()))
        }
        Some(_) => Err(throw_js_error(
            ctx,
            "VH_OSPM_ARGUMENT",
            "ospm.find expects undefined, a manager name string, or string[]",
        )),
    }
}

fn auto_detect_os_manager<'js>(
    ctx: &Ctx<'js>,
    bridge: &Arc<dyn OspmHostBridge>,
    policy: &CapabilityPolicy,
    path_env: Option<&str>,
) -> Result<Value<'js>> {
    let managers = bridge
        .list_managers(path_env)
        .map_err(|d| throw_js_error(ctx, &d.code, &d.message))?;
    if let Some(m) = managers.into_iter().find(|m| m.available && m.kind == "os") {
        return Ok(build_manager_handle(ctx, &m, bridge, policy, path_env)?.into_value());
    }
    Ok(Value::new_null(ctx.clone()))
}

fn managers_to_js_array<'js>(ctx: &Ctx<'js>, items: &[OspmManagerInfo]) -> Result<Array<'js>> {
    let arr = Array::new(ctx.clone())?;
    for (i, item) in items.iter().enumerate() {
        arr.set(i, manager_info_to_js(ctx, item)?)?;
    }
    Ok(arr)
}

fn manager_info_to_js<'js>(ctx: &Ctx<'js>, info: &OspmManagerInfo) -> Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    obj.set("name", info.name.as_str())?;
    obj.set("kind", info.kind.as_str())?;
    obj.set("executable", info.executable.as_deref())?;
    obj.set("available", info.available)?;
    obj.set("capabilities", info.capabilities.clone())?;
    Ok(obj)
}

fn packages_to_js_array<'js>(ctx: &Ctx<'js>, items: &[OspmPackageInfo]) -> Result<Array<'js>> {
    let arr = Array::new(ctx.clone())?;
    for (i, pkg) in items.iter().enumerate() {
        let row = Object::new(ctx.clone())?;
        row.set("name", pkg.name.as_str())?;
        row.set("version", pkg.version.as_str())?;
        let meta = Object::new(ctx.clone())?;
        for (k, v) in &pkg.metadata {
            meta.set(k.as_str(), v.as_str())?;
        }
        row.set("metadata", meta)?;
        arr.set(i, row)?;
    }
    Ok(arr)
}

fn op_result_to_js<'js>(ctx: &Ctx<'js>, res: &OspmOpResult) -> Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    obj.set("ok", res.ok)?;
    obj.set("manager", res.manager.as_str())?;
    obj.set("operation", res.operation.as_str())?;
    obj.set("packages", res.packages.clone())?;
    obj.set("message", res.message.as_deref())?;
    Ok(obj)
}

fn parse_packages_arg(ctx: &Ctx<'_>, val: &Value<'_>) -> Result<Vec<String>> {
    if let Some(s) = val.as_string() {
        return Ok(vec![s.to_string()?]);
    }
    if let Some(arr) = val.as_array() {
        let mut out = Vec::new();
        for item in arr.iter::<String>() {
            out.push(item?);
        }
        return Ok(out);
    }
    Err(throw_js_error(
        ctx,
        "VH_OSPM_ARGUMENT",
        "expected package name string or string[]",
    ))
}

fn parse_op_options(opts: Option<Object<'_>>, path_env: Option<&str>) -> OspmOpOptions {
    let mut parsed = OspmOpOptions {
        path_env: path_env.map(str::to_owned),
        ..OspmOpOptions::default()
    };
    if let Some(obj) = opts {
        parsed.version = obj.get("version").unwrap_or(None);
        parsed.cask = obj.get("cask").unwrap_or(false);
        parsed.global = obj.get("global").unwrap_or(false);
        parsed.extra_args = obj
            .get::<_, Option<Vec<String>>>("extraArgs")
            .ok()
            .flatten()
            .or_else(|| obj.get("args").unwrap_or(None))
            .unwrap_or_default();
        if let Ok(Some(p)) = obj.get::<_, Option<String>>("pathEnv") {
            parsed.path_env = Some(p);
        }
    }
    parsed
}

fn wrap_async<'js>(
    _ctx: &Ctx<'js>,
    make_async: &Function<'js>,
    inner: Function<'js>,
) -> Result<Value<'js>> {
    make_async.call((inner,))
}

fn require_ospm_bridge<'a>(
    ctx: &Ctx<'_>,
    bridge: Option<&'a Arc<dyn OspmHostBridge>>,
) -> Result<&'a Arc<dyn OspmHostBridge>> {
    bridge.ok_or_else(|| {
        throw_js_error(
            ctx,
            "VH_OSPM_UNAVAILABLE",
            "OSPM registry bridge is not initialized in this context",
        )
    })
}

fn build_manager_handle<'js>(
    ctx: &Ctx<'js>,
    info: &OspmManagerInfo,
    bridge: &Arc<dyn OspmHostBridge>,
    policy: &CapabilityPolicy,
    path_env: Option<&str>,
) -> Result<Object<'js>> {
    let obj = manager_info_to_js(ctx, info)?;
    let make_async: Function<'js> = ctx.eval("(fn) => async (...args) => fn(...args)")?;
    let path_str = path_env.map(str::to_owned);

    attach_mutating_handle_methods(
        ctx,
        &obj,
        &make_async,
        &info.name,
        bridge,
        policy,
        path_str.as_deref(),
    )?;
    attach_query_handle_methods(
        ctx,
        &obj,
        &make_async,
        &info.name,
        bridge,
        path_str.as_deref(),
    )?;
    Ok(obj)
}

#[allow(clippy::too_many_arguments)]
fn attach_pkg_list_op<'js>(
    ctx: &Ctx<'js>,
    make_async: &Function<'js>,
    manager: &str,
    op_name: &'static str,
    bridge: &Arc<dyn OspmHostBridge>,
    policy: &CapabilityPolicy,
    path_env: Option<&str>,
    is_install: bool,
) -> Result<Value<'js>> {
    let host_bridge = Arc::clone(bridge);
    let caps_policy = policy.clone();
    let mgr_name = manager.to_owned();
    let search_path = path_env.map(str::to_owned);
    let raw_fn = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, pkgs: Value<'js>, opts: Opt<Object<'js>>| -> Result<Object<'js>> {
            caps_policy
                .require(
                    Capability::ToolInstall,
                    &format!("vael:ospm.{mgr_name}.{op_name}"),
                )
                .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
            let list = parse_packages_arg(&ctx, &pkgs)?;
            let parsed = parse_op_options(opts.0, search_path.as_deref());
            let res = if is_install {
                host_bridge.install(&mgr_name, &list, &parsed)
            } else {
                host_bridge.remove(&mgr_name, &list, &parsed)
            }
            .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
            op_result_to_js(&ctx, &res)
        },
    )?;
    wrap_async(ctx, make_async, raw_fn)
}

#[allow(clippy::too_many_arguments)]
fn attach_pin_op<'js>(
    ctx: &Ctx<'js>,
    make_async: &Function<'js>,
    manager: &str,
    op_name: &'static str,
    bridge: &Arc<dyn OspmHostBridge>,
    policy: &CapabilityPolicy,
    path_env: Option<&str>,
    is_pin: bool,
) -> Result<Value<'js>> {
    let host_bridge = Arc::clone(bridge);
    let caps_policy = policy.clone();
    let mgr_name = manager.to_owned();
    let search_path = path_env.map(str::to_owned);
    let raw_fn = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, pkg: String, opts: Opt<Object<'js>>| -> Result<Object<'js>> {
            caps_policy
                .require(
                    Capability::ToolInstall,
                    &format!("vael:ospm.{mgr_name}.{op_name}"),
                )
                .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
            let parsed = parse_op_options(opts.0, search_path.as_deref());
            let res = if is_pin {
                host_bridge.pin(&mgr_name, &pkg, &parsed)
            } else {
                host_bridge.unpin(&mgr_name, &pkg, &parsed)
            }
            .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
            op_result_to_js(&ctx, &res)
        },
    )?;
    wrap_async(ctx, make_async, raw_fn)
}

fn attach_mutating_handle_methods<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    make_async: &Function<'js>,
    manager: &str,
    bridge: &Arc<dyn OspmHostBridge>,
    policy: &CapabilityPolicy,
    path_env: Option<&str>,
) -> Result<()> {
    obj.set(
        "install",
        attach_pkg_list_op(
            ctx, make_async, manager, "install", bridge, policy, path_env, true,
        )?,
    )?;

    let wrapped_rm = attach_pkg_list_op(
        ctx, make_async, manager, "remove", bridge, policy, path_env, false,
    )?;
    obj.set("remove", wrapped_rm.clone())?;
    obj.set("uninstall", wrapped_rm)?;

    // update / upgrade(pkgOrPkgs?, opts?)
    let up_bridge = Arc::clone(bridge);
    let up_policy = policy.clone();
    let up_mgr = manager.to_owned();
    let up_path = path_env.map(str::to_owned);
    let fn_up = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>,
              pkgs: Opt<Value<'js>>,
              opts: Opt<Object<'js>>|
              -> Result<Object<'js>> {
            up_policy
                .require(
                    Capability::ToolInstall,
                    &format!("vael:ospm.{up_mgr}.update"),
                )
                .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
            let list = match pkgs.0 {
                Some(v) if !v.is_undefined() && !v.is_null() => parse_packages_arg(&ctx, &v)?,
                _ => Vec::new(),
            };
            let parsed = parse_op_options(opts.0, up_path.as_deref());
            let res = up_bridge
                .update(&up_mgr, &list, &parsed)
                .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
            op_result_to_js(&ctx, &res)
        },
    )?;
    let wrapped_up = wrap_async(ctx, make_async, fn_up)?;
    obj.set("update", wrapped_up.clone())?;
    obj.set("upgrade", wrapped_up)?;

    // updateSources(opts?)
    let src_bridge = Arc::clone(bridge);
    let src_policy = policy.clone();
    let src_mgr = manager.to_owned();
    let src_path = path_env.map(str::to_owned);
    let fn_src = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, opts: Opt<Object<'js>>| -> Result<Object<'js>> {
            src_policy
                .require(
                    Capability::ToolInstall,
                    &format!("vael:ospm.{src_mgr}.updateSources"),
                )
                .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
            let parsed = parse_op_options(opts.0, src_path.as_deref());
            let res = src_bridge
                .update_sources(&src_mgr, &parsed)
                .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
            op_result_to_js(&ctx, &res)
        },
    )?;
    obj.set("updateSources", wrap_async(ctx, make_async, fn_src)?)?;

    obj.set(
        "pin",
        attach_pin_op(
            ctx, make_async, manager, "pin", bridge, policy, path_env, true,
        )?,
    )?;
    obj.set(
        "unpin",
        attach_pin_op(
            ctx, make_async, manager, "unpin", bridge, policy, path_env, false,
        )?,
    )?;
    Ok(())
}

fn attach_query_handle_methods<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    make_async: &Function<'js>,
    manager: &str,
    bridge: &Arc<dyn OspmHostBridge>,
    path_env: Option<&str>,
) -> Result<()> {
    let b_inst = Arc::clone(bridge);
    let m_inst = manager.to_owned();
    let pe_inst = path_env.map(str::to_owned);
    let fn_inst = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, pkg: String, opts: Opt<Object<'js>>| -> Result<bool> {
            let parsed = parse_op_options(opts.0, pe_inst.as_deref());
            b_inst
                .is_installed(&m_inst, &pkg, &parsed)
                .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))
        },
    )?;
    obj.set("isInstalled", wrap_async(ctx, make_async, fn_inst)?)?;

    let b_ls = Arc::clone(bridge);
    let m_ls = manager.to_owned();
    let pe_ls = path_env.map(str::to_owned);
    let fn_ls = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, query: Opt<String>, opts: Opt<Object<'js>>| -> Result<Array<'js>> {
            let parsed = parse_op_options(opts.0, pe_ls.as_deref());
            let items = b_ls
                .list_packages(&m_ls, query.0.as_deref().unwrap_or(""), &parsed)
                .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
            packages_to_js_array(&ctx, &items)
        },
    )?;
    obj.set("list", wrap_async(ctx, make_async, fn_ls)?)?;

    let b_se = Arc::clone(bridge);
    let m_se = manager.to_owned();
    let pe_se = path_env.map(str::to_owned);
    let fn_se = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, query: String, opts: Opt<Object<'js>>| -> Result<Array<'js>> {
            let parsed = parse_op_options(opts.0, pe_se.as_deref());
            let items = b_se
                .search(&m_se, &query, &parsed)
                .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
            packages_to_js_array(&ctx, &items)
        },
    )?;
    obj.set("search", wrap_async(ctx, make_async, fn_se)?)?;
    Ok(())
}
