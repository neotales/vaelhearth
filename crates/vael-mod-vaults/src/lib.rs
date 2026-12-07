//! Reusable `vael:vaults` `QuickJS` host module (`get`, `getMany`, `set`, `remove`, `list`, `vaults`)
//! and [`VaultHostBridge`] abstraction shared across Vaelhearth, `Vaelflow`, and other `VaelJS` hosts.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::sync::Arc;

use rquickjs::function::Opt;
use rquickjs::{Ctx, Function, Object, Result};
use vaelhearth_core::Diagnostic;
use vaelhearth_policy::{Capability, CapabilityPolicy, SecretRedactor};

/// Canonical module specifier for `vael:vaults`.
pub const SPECIFIER: &str = "vael:vaults";

/// Named exports exposed by `vael:vaults`.
pub const EXPORTS: &[&str] = &["get", "getMany", "set", "remove", "list", "vaults"];

/// Host bridge trait implemented by secret vault managers and injected into `vael:vaults`.
#[allow(clippy::missing_errors_doc)]
pub trait VaultHostBridge: Send + Sync {
    /// Reads one secret from a `vault://` or `nv://` URI.
    fn get(&self, uri: &str) -> std::result::Result<String, Diagnostic>;

    /// Reads multiple secrets in one call.
    fn get_many(
        &self,
        uris: &[String],
    ) -> std::result::Result<BTreeMap<String, String>, Diagnostic>;

    /// Writes a secret to a URI.
    fn set(&self, uri: &str, value: &str) -> std::result::Result<(), Diagnostic>;

    /// Removes a secret at a URI.
    fn remove(&self, uri: &str) -> std::result::Result<(), Diagnostic>;

    /// Lists secret names in `vault`, optionally filtered by `prefix`.
    fn list(
        &self,
        vault: &str,
        prefix: Option<&str>,
    ) -> std::result::Result<Vec<String>, Diagnostic>;

    /// Lists configured vault names on the active project.
    fn vaults(&self) -> std::result::Result<Vec<String>, Diagnostic>;
}

/// Builds the frozen JS export object for `vael:vaults`.
///
/// # Errors
///
/// Returns a `QuickJS` error if constructing properties or function bindings fails.
#[allow(clippy::too_many_lines)]
pub fn build_vaults_object<'js>(
    ctx: &Ctx<'js>,
    bridge: Option<&Arc<dyn VaultHostBridge>>,
    policy: &CapabilityPolicy,
    redactor: &SecretRedactor,
) -> Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;

    let b_get = bridge.cloned();
    let p_get = policy.clone();
    let r_get = redactor.clone();
    obj.set(
        "get",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'_>, uri: String| -> Result<String> {
                p_get
                    .require(Capability::VaultRead, &uri)
                    .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                let Some(b) = b_get.as_ref() else {
                    return Err(unavailable(&ctx));
                };
                let secret = b
                    .get(&uri)
                    .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                r_get.register(&secret);
                Ok(secret)
            },
        )?,
    )?;

    let b_many = bridge.cloned();
    let p_many = policy.clone();
    let r_many = redactor.clone();
    obj.set(
        "getMany",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, uris: Vec<String>| -> Result<Object<'js>> {
                p_many
                    .require(Capability::VaultRead, "vael:vaults.getMany")
                    .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                let Some(b) = b_many.as_ref() else {
                    return Err(unavailable(&ctx));
                };
                let values = b
                    .get_many(&uris)
                    .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                let out = Object::new(ctx)?;
                for (k, v) in values {
                    r_many.register(&v);
                    out.set(k.as_str(), v)?;
                }
                Ok(out)
            },
        )?,
    )?;

    let b_set = bridge.cloned();
    let p_set = policy.clone();
    let r_set = redactor.clone();
    obj.set(
        "set",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'_>, uri: String, value: String| -> Result<()> {
                p_set
                    .require(Capability::VaultWrite, &uri)
                    .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                let Some(b) = b_set.as_ref() else {
                    return Err(unavailable(&ctx));
                };
                r_set.register(&value);
                b.set(&uri, &value)
                    .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))
            },
        )?,
    )?;

    let b_rm = bridge.cloned();
    let p_rm = policy.clone();
    obj.set(
        "remove",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'_>, uri: String| -> Result<()> {
                p_rm.require(Capability::VaultWrite, &uri)
                    .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                let Some(b) = b_rm.as_ref() else {
                    return Err(unavailable(&ctx));
                };
                b.remove(&uri)
                    .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))
            },
        )?,
    )?;

    let b_list = bridge.cloned();
    let p_list = policy.clone();
    obj.set(
        "list",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'_>, vault: String, prefix: Opt<String>| -> Result<Vec<String>> {
                p_list
                    .require(Capability::VaultRead, &vault)
                    .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                let Some(b) = b_list.as_ref() else {
                    return Err(unavailable(&ctx));
                };
                b.list(&vault, prefix.0.as_deref())
                    .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))
            },
        )?,
    )?;

    let b_vaults = bridge.cloned();
    obj.set(
        "vaults",
        Function::new(ctx.clone(), move |ctx: Ctx<'_>| -> Result<Vec<String>> {
            let Some(b) = b_vaults.as_ref() else {
                return Err(unavailable(&ctx));
            };
            b.vaults()
                .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))
        })?,
    )?;

    Ok(obj)
}

fn unavailable(ctx: &Ctx<'_>) -> rquickjs::Error {
    throw_js_error(
        ctx,
        "VH_VAULTS_UNAVAILABLE",
        "vault bridge is not initialized in this context",
    )
}

fn throw_js_error(ctx: &Ctx<'_>, code: &str, message: &str) -> rquickjs::Error {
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
    if let Ok(err_val) = ctx.eval::<rquickjs::Value<'_>, _>(script) {
        return ctx.throw(err_val);
    }
    rquickjs::Exception::throw_message(ctx, message)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::sync::Mutex;

    use rquickjs::{CatchResultExt, Context, Runtime};

    use super::*;

    struct MockVaultBridge {
        items: Mutex<BTreeMap<String, String>>,
    }

    impl VaultHostBridge for MockVaultBridge {
        fn get(&self, uri: &str) -> std::result::Result<String, Diagnostic> {
            Ok(self
                .items
                .lock()
                .unwrap()
                .get(uri)
                .cloned()
                .unwrap_or_default())
        }

        fn get_many(
            &self,
            uris: &[String],
        ) -> std::result::Result<BTreeMap<String, String>, Diagnostic> {
            let guard = self.items.lock().unwrap();
            let mut out = BTreeMap::new();
            for u in uris {
                if let Some(v) = guard.get(u) {
                    out.insert(u.clone(), v.clone());
                }
            }
            Ok(out)
        }

        fn set(&self, uri: &str, value: &str) -> std::result::Result<(), Diagnostic> {
            self.items
                .lock()
                .unwrap()
                .insert(uri.to_owned(), value.to_owned());
            Ok(())
        }

        fn remove(&self, uri: &str) -> std::result::Result<(), Diagnostic> {
            self.items.lock().unwrap().remove(uri);
            Ok(())
        }

        fn list(
            &self,
            _vault: &str,
            prefix: Option<&str>,
        ) -> std::result::Result<Vec<String>, Diagnostic> {
            let pfx = prefix.unwrap_or("");
            Ok(self
                .items
                .lock()
                .unwrap()
                .keys()
                .filter(|k| k.contains(pfx))
                .cloned()
                .collect())
        }

        fn vaults(&self) -> std::result::Result<Vec<String>, Diagnostic> {
            Ok(vec!["default".to_owned()])
        }
    }

    #[test]
    fn vaults_module_registers_secrets_and_enforces_capabilities() {
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();
        let bridge: Arc<dyn VaultHostBridge> = Arc::new(MockVaultBridge {
            items: Mutex::new(BTreeMap::new()),
        });
        let redactor = SecretRedactor::new();

        ctx.with(|ctx| {
            let mod_obj =
                build_vaults_object(&ctx, Some(&bridge), &CapabilityPolicy::AllowAll, &redactor)
                    .unwrap();
            ctx.globals().set("vaults", mod_obj).unwrap();
            let got: String = ctx
                .eval(
                    r#"
vaults.set("nv://default/api_key", "super-secret-value");
vaults.get("nv://default/api_key")
"#,
                )
                .unwrap();
            assert_eq!(got, "super-secret-value");
            assert_eq!(
                redactor.redact_text("leak super-secret-value"),
                "leak [REDACTED]"
            );

            let strict = CapabilityPolicy::Enforce(BTreeSet::new());
            let restricted = build_vaults_object(&ctx, Some(&bridge), &strict, &redactor).unwrap();
            ctx.globals().set("restrictedVaults", restricted).unwrap();
            let err = ctx
                .eval::<String, _>(r#"restrictedVaults.get("nv://default/api_key")"#)
                .catch(&ctx)
                .unwrap_err();
            assert!(err.to_string().contains("VH501"), "{err}");
        });
    }
}
