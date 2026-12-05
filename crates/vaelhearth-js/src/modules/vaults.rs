//! `vael:vaults` host module: `get`, `getMany`, `set`, `remove`, `list`, `vaults`.

use std::rc::Rc;

use rquickjs::function::Opt;
use rquickjs::{Ctx, Function, Object, Result};
use vaelhearth_policy::Capability;

use crate::host::{HostContext, HostModule, throw_js_error};

pub struct VaultsModule;

impl HostModule for VaultsModule {
    fn specifier(&self) -> &'static str {
        "vael:vaults"
    }

    fn exports(&self) -> &[&str] {
        &["get", "getMany", "set", "remove", "list", "vaults"]
    }

    #[allow(clippy::too_many_lines)]
    fn build_object<'js>(&self, ctx: &Ctx<'js>, host: &Rc<HostContext>) -> Result<Object<'js>> {
        let obj = Object::new(ctx.clone())?;

        let bridge = host.vault_bridge.clone();
        let policy = host.policy.clone();
        let redactor = host.redactor.clone();
        obj.set(
            "get",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'_>, uri: String| -> Result<String> {
                    policy
                        .require(Capability::VaultRead, &uri)
                        .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                    let Some(b) = bridge.as_ref() else {
                        return Err(throw_js_error(
                            &ctx,
                            "VH_VAULTS_UNAVAILABLE",
                            "vault bridge is not initialized in this context",
                        ));
                    };
                    let secret = b
                        .get(&uri)
                        .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                    redactor.register(&secret);
                    Ok(secret)
                },
            )?,
        )?;

        let bridge = host.vault_bridge.clone();
        let policy = host.policy.clone();
        let redactor = host.redactor.clone();
        obj.set(
            "getMany",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>, uris: Vec<String>| -> Result<Object<'js>> {
                    policy
                        .require(Capability::VaultRead, "vael:vaults.getMany")
                        .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                    let Some(b) = bridge.as_ref() else {
                        return Err(throw_js_error(
                            &ctx,
                            "VH_VAULTS_UNAVAILABLE",
                            "vault bridge is not initialized in this context",
                        ));
                    };
                    let values = b
                        .get_many(&uris)
                        .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                    let out = Object::new(ctx)?;
                    for (k, v) in values {
                        redactor.register(&v);
                        out.set(k.as_str(), v)?;
                    }
                    Ok(out)
                },
            )?,
        )?;

        let bridge = host.vault_bridge.clone();
        let policy = host.policy.clone();
        let redactor = host.redactor.clone();
        obj.set(
            "set",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'_>, uri: String, value: String| -> Result<()> {
                    policy
                        .require(Capability::VaultWrite, &uri)
                        .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                    let Some(b) = bridge.as_ref() else {
                        return Err(throw_js_error(
                            &ctx,
                            "VH_VAULTS_UNAVAILABLE",
                            "vault bridge is not initialized in this context",
                        ));
                    };
                    redactor.register(&value);
                    b.set(&uri, &value)
                        .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))
                },
            )?,
        )?;

        let bridge = host.vault_bridge.clone();
        let policy = host.policy.clone();
        obj.set(
            "remove",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'_>, uri: String| -> Result<()> {
                    policy
                        .require(Capability::VaultWrite, &uri)
                        .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                    let Some(b) = bridge.as_ref() else {
                        return Err(throw_js_error(
                            &ctx,
                            "VH_VAULTS_UNAVAILABLE",
                            "vault bridge is not initialized in this context",
                        ));
                    };
                    b.remove(&uri)
                        .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))
                },
            )?,
        )?;

        let bridge = host.vault_bridge.clone();
        let policy = host.policy.clone();
        obj.set(
            "list",
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'_>, vault: String, prefix: Opt<String>| -> Result<Vec<String>> {
                    policy
                        .require(Capability::VaultRead, &vault)
                        .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                    let Some(b) = bridge.as_ref() else {
                        return Err(throw_js_error(
                            &ctx,
                            "VH_VAULTS_UNAVAILABLE",
                            "vault bridge is not initialized in this context",
                        ));
                    };
                    b.list(&vault, prefix.0.as_deref())
                        .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))
                },
            )?,
        )?;

        let bridge = host.vault_bridge.clone();
        obj.set(
            "vaults",
            Function::new(ctx.clone(), move |ctx: Ctx<'_>| -> Result<Vec<String>> {
                let Some(b) = bridge.as_ref() else {
                    return Err(throw_js_error(
                        &ctx,
                        "VH_VAULTS_UNAVAILABLE",
                        "vault bridge is not initialized in this context",
                    ));
                };
                b.vaults()
                    .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))
            })?,
        )?;

        Ok(obj)
    }
}
