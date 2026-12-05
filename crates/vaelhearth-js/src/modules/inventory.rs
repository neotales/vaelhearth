//! `vael:inventory` host module: `hosts`, `host`, `groups`, `connect`, `client`.

use std::rc::Rc;

use rquickjs::function::Opt;
use rquickjs::{Array, Ctx, Function, Object, Result};

use crate::builtins::{SshConnectParams, connect_ssh_raw};
use crate::host::{HostContext, HostModule, InventoryHostInfo, throw_js_error};

pub struct InventoryModule;

impl HostModule for InventoryModule {
    fn specifier(&self) -> &'static str {
        "vael:inventory"
    }

    fn exports(&self) -> &[&str] {
        &["hosts", "host", "groups", "connect", "client"]
    }

    #[allow(clippy::too_many_lines)]
    fn build_object<'js>(&self, ctx: &Ctx<'js>, host: &Rc<HostContext>) -> Result<Object<'js>> {
        let obj = Object::new(ctx.clone())?;

        let bridge = host.inventory_bridge.clone();
        obj.set(
            "hosts",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, selector: Opt<String>| -> Result<Array<'js>> {
                    let Some(b) = bridge.as_ref() else {
                        return Err(throw_js_error(
                            &ctx,
                            "VH_INVENTORY_UNAVAILABLE",
                            "inventory bridge is not initialized in this context",
                        ));
                    };
                    let list = b
                        .hosts(selector.0.as_deref())
                        .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                    let arr = Array::new(ctx.clone())?;
                    for (idx, item) in list.into_iter().enumerate() {
                        arr.set(idx, host_summary_to_js(&ctx, &item)?)?;
                    }
                    Ok(arr)
                },
            )?,
        )?;

        let bridge = host.inventory_bridge.clone();
        obj.set(
            "host",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, name: String| -> Result<Object<'js>> {
                    let Some(b) = bridge.as_ref() else {
                        return Err(throw_js_error(
                            &ctx,
                            "VH_INVENTORY_UNAVAILABLE",
                            "inventory bridge is not initialized in this context",
                        ));
                    };
                    let info = b
                        .host(&name)
                        .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                    host_summary_to_js(&ctx, &info)
                },
            )?,
        )?;

        let bridge = host.inventory_bridge.clone();
        obj.set(
            "groups",
            Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Object<'js>> {
                let Some(b) = bridge.as_ref() else {
                    return Err(throw_js_error(
                        &ctx,
                        "VH_INVENTORY_UNAVAILABLE",
                        "inventory bridge is not initialized in this context",
                    ));
                };
                let map = b
                    .groups()
                    .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                let out = Object::new(ctx.clone())?;
                for (g, members) in map {
                    out.set(g.as_str(), members)?;
                }
                Ok(out)
            })?,
        )?;

        let host_ctx = Rc::clone(host);
        let connect_fn = Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  name: String,
                  overrides: Opt<Object<'js>>|
                  -> Result<Object<'js>> {
                let Some(b) = host_ctx.inventory_bridge.as_ref() else {
                    return Err(throw_js_error(
                        &ctx,
                        "VH_INVENTORY_UNAVAILABLE",
                        "inventory bridge is not initialized in this context",
                    ));
                };
                b.authorize_ssh(&name)
                    .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                let info = b
                    .host(&name)
                    .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                let ov = overrides.0;
                let params = SshConnectParams {
                    host: info.host,
                    port: ov
                        .as_ref()
                        .and_then(|o| o.get::<_, Option<u16>>("port").ok().flatten())
                        .unwrap_or(info.port),
                    username: ov
                        .as_ref()
                        .and_then(|o| o.get::<_, Option<String>>("username").ok().flatten())
                        .unwrap_or(info.username),
                    host_key: None,
                    known_hosts: ov
                        .as_ref()
                        .and_then(|o| o.get::<_, Option<String>>("knownHosts").ok().flatten())
                        .or(info.known_hosts),
                    password: ov
                        .as_ref()
                        .and_then(|o| o.get::<_, Option<String>>("password").ok().flatten())
                        .or(info.password),
                    private_key: ov
                        .as_ref()
                        .and_then(|o| o.get::<_, Option<String>>("privateKey").ok().flatten())
                        .or(info.private_key),
                    passphrase: ov
                        .as_ref()
                        .and_then(|o| o.get::<_, Option<String>>("passphrase").ok().flatten())
                        .or(info.passphrase),
                    agent: ov
                        .as_ref()
                        .and_then(|o| o.get::<_, Option<bool>>("agent").ok().flatten())
                        .unwrap_or(info.agent),
                    agent_socket: ov
                        .as_ref()
                        .and_then(|o| o.get::<_, Option<String>>("agentSocket").ok().flatten()),
                    connect_timeout_ms: ov
                        .as_ref()
                        .and_then(|o| o.get::<_, Option<u64>>("connectTimeoutMs").ok().flatten()),
                    exec_timeout_ms: ov
                        .as_ref()
                        .and_then(|o| o.get::<_, Option<u64>>("execTimeoutMs").ok().flatten()),
                };
                connect_ssh_raw(&ctx, &host_ctx, params)
            },
        )?;
        obj.set("connect", connect_fn.clone())?;
        obj.set("client", connect_fn)?;

        Ok(obj)
    }
}

fn host_summary_to_js<'js>(ctx: &Ctx<'js>, info: &InventoryHostInfo) -> Result<Object<'js>> {
    let out = Object::new(ctx.clone())?;
    out.set("name", info.name.as_str())?;
    out.set("host", info.host.as_str())?;
    out.set("port", info.port)?;
    out.set("username", info.username.as_str())?;
    out.set("groups", info.groups.clone())?;
    out.set("tags", info.tags.clone())?;
    let vars_obj = Object::new(ctx.clone())?;
    for (k, v) in &info.vars {
        vars_obj.set(k.as_str(), v.as_str())?;
    }
    out.set("vars", vars_obj)?;
    Ok(out)
}
