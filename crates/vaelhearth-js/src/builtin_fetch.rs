//! `QuickJS` host binding for `vael:fetch` backed by `vaeljs_std::fetch`.
//!
//! Exposes the 3 synchronous exports matching `vaeljs-dts` `Profile::Lite`:
//! `FetchError`, `fetchSync`, and `downloadSync`.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use rquickjs::function::Opt;
use rquickjs::{Ctx, Function, Object, Result, TypedArray, Value};
use vaelhearth_policy::Capability;
use vaeljs_std::fetch::{
    self, DownloadOptions, DownloadProgress, FetchBody, FetchError, FetchOptions, FetchResponse,
    Zeroizing,
};

use crate::host::{HostContext, throw_js_error};

/// Canonical synchronous exports of `vael:fetch` (`Profile::Lite`).
pub const FETCH_EXPORTS: &[&str] = &["FetchError", "fetchSync", "downloadSync"];

fn resolve_host_path(root: &Path, raw: &str) -> PathBuf {
    let p = Path::new(raw);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        root.join(p)
    }
}

fn throw_type_error(ctx: &Ctx<'_>, msg: &str) -> rquickjs::Error {
    if let Ok(ctor) = ctx.eval::<Function<'_>, _>("(m) => new TypeError(m)")
        && let Ok(err) = ctor.call::<_, Value<'_>>((msg,))
    {
        return ctx.throw(err);
    }
    rquickjs::Exception::throw_message(ctx, msg)
}

fn ensure_fetch_error_ctor<'js>(ctx: &Ctx<'js>) -> Result<Value<'js>> {
    ctx.eval(
        "(() => { const k = Symbol.for('vael.fetch.FetchError'); if (!globalThis[k]) { globalThis[k] = class FetchError extends Error { constructor(code, message) { super(message); this.name = 'FetchError'; this.code = code; } }; } return globalThis[k]; })()",
    )
}

fn throw_fetch_code(
    ctx: &Ctx<'_>,
    code: &str,
    msg: &str,
    status: Option<u16>,
    url: Option<&str>,
) -> rquickjs::Error {
    if let Ok(maker) = ctx.eval::<Function<'_>, _>(
        "(code, msg, status, url) => { const C = globalThis[Symbol.for('vael.fetch.FetchError')]; const e = C ? new C(code, msg) : Object.assign(new Error(msg), { code }); if (status !== null && status !== undefined) e.status = status; if (url !== null && url !== undefined) e.url = url; return e; }",
    ) && let Ok(js_err) = maker.call::<_, Value<'_>>((code, msg, status, url))
    {
        return ctx.throw(js_err);
    }
    throw_js_error(ctx, code, msg)
}

fn throw_fetch_error(ctx: &Ctx<'_>, err: &FetchError) -> rquickjs::Error {
    let status = match err {
        FetchError::HttpStatus { status, .. } => Some(*status),
        _ => None,
    };
    throw_fetch_code(
        ctx,
        err.code().as_str(),
        &err.to_string(),
        status,
        err.url(),
    )
}

fn extract_uint8_bytes<'js>(ctx: &Ctx<'js>, val: &Value<'js>, label: &str) -> Result<Vec<u8>> {
    if TypedArray::<u8>::from_value(val.clone()).is_err() {
        return Err(throw_type_error(
            ctx,
            &format!("{label} must be a Uint8Array"),
        ));
    }
    let to_arr: Function<'js> = ctx.eval("Array.from")?;
    to_arr.call((val.clone(),))
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn parse_nonneg_u64(ctx: &Ctx<'_>, val: &Value<'_>, label: &str) -> Result<u64> {
    let Some(num) = val.as_number() else {
        return Err(throw_type_error(ctx, &format!("{label} must be a number")));
    };
    if !num.is_finite() || num < 0.0 || num.fract() != 0.0 || num > 9_007_199_254_740_991.0 {
        return Err(throw_type_error(
            ctx,
            &format!("{label} must be a non-negative integer"),
        ));
    }
    Ok(num as u64)
}

fn parse_pairs<'js>(
    ctx: &Ctx<'js>,
    val: &Value<'js>,
    label: &str,
) -> Result<Vec<(String, String)>> {
    if let Some(arr) = val.as_array() {
        let mut pairs = Vec::with_capacity(arr.len());
        for item in arr.iter::<Value<'js>>() {
            let item = item?;
            let Some(tuple) = item.as_array() else {
                return Err(throw_type_error(
                    ctx,
                    &format!("{label} entries must be [name, value] pairs"),
                ));
            };
            let k: String = tuple.get(0)?;
            let v: String = tuple.get(1)?;
            pairs.push((k, v));
        }
        return Ok(pairs);
    }
    let Some(obj) = val.as_object() else {
        return Err(throw_type_error(
            ctx,
            &format!("{label} must be an object or [name, value] pair array"),
        ));
    };
    let mut pairs = Vec::new();
    for prop in obj.props::<String, Value<'js>>() {
        let (k, v) = prop?;
        if v.is_undefined() || v.is_null() {
            continue;
        }
        let Some(vs) = v.as_string() else {
            return Err(throw_type_error(
                ctx,
                &format!("{label}['{k}'] must be a string"),
            ));
        };
        pairs.push((k, vs.to_string()?));
    }
    Ok(pairs)
}

enum UserAgentOpt {
    Unset,
    Omit,
    Custom(String),
}

struct CommonNetOpts {
    headers: Vec<(String, String)>,
    query: Vec<(String, String)>,
    bearer_token: Option<Zeroizing<String>>,
    timeout: Option<Duration>,
    max_redirects: Option<usize>,
    allow_private_ips: bool,
    user_agent: UserAgentOpt,
}

fn parse_common_net_opts<'js>(ctx: &Ctx<'js>, obj: &Object<'js>) -> Result<CommonNetOpts> {
    let h_val: Value<'js> = obj.get("headers")?;
    let headers = if h_val.is_undefined() || h_val.is_null() {
        Vec::new()
    } else {
        parse_pairs(ctx, &h_val, "options.headers")?
    };

    let q_val: Value<'js> = obj.get("query")?;
    let query = if q_val.is_undefined() || q_val.is_null() {
        Vec::new()
    } else {
        parse_pairs(ctx, &q_val, "options.query")?
    };

    let b_val: Value<'js> = obj.get("bearerToken")?;
    let bearer_token = if b_val.is_undefined() || b_val.is_null() {
        None
    } else {
        let Some(s) = b_val.as_string() else {
            return Err(throw_type_error(
                ctx,
                "options.bearerToken must be a string",
            ));
        };
        Some(Zeroizing::new(s.to_string()?))
    };

    let t_val: Value<'js> = obj.get("timeoutMs")?;
    let timeout = if t_val.is_undefined() {
        None
    } else {
        Some(Duration::from_millis(parse_nonneg_u64(
            ctx,
            &t_val,
            "options.timeoutMs",
        )?))
    };

    let r_val: Value<'js> = obj.get("maxRedirects")?;
    let max_redirects = if r_val.is_undefined() {
        None
    } else {
        let raw = parse_nonneg_u64(ctx, &r_val, "options.maxRedirects")?;
        Some(usize::try_from(raw).unwrap_or(usize::MAX))
    };

    let p_val: Value<'js> = obj.get("allowPrivateIps")?;
    let allow_private_ips = if p_val.is_undefined() {
        false
    } else {
        p_val
            .as_bool()
            .ok_or_else(|| throw_type_error(ctx, "options.allowPrivateIps must be a boolean"))?
    };

    let u_val: Value<'js> = obj.get("userAgent")?;
    let user_agent = if u_val.is_undefined() {
        UserAgentOpt::Unset
    } else if u_val.is_null() {
        UserAgentOpt::Omit
    } else {
        let Some(s) = u_val.as_string() else {
            return Err(throw_type_error(
                ctx,
                "options.userAgent must be a string or null",
            ));
        };
        UserAgentOpt::Custom(s.to_string()?)
    };

    Ok(CommonNetOpts {
        headers,
        query,
        bearer_token,
        timeout,
        max_redirects,
        allow_private_ips,
        user_agent,
    })
}

fn parse_fetch_options<'js>(ctx: &Ctx<'js>, opt: Option<Value<'js>>) -> Result<FetchOptions> {
    let mut out = FetchOptions::default();
    let Some(val) = opt.filter(|v| !v.is_undefined() && !v.is_null()) else {
        return Ok(out);
    };
    let Some(obj) = val.as_object().filter(|_| !val.is_array()) else {
        return Err(throw_type_error(ctx, "FetchOptions must be an object"));
    };

    let common = parse_common_net_opts(ctx, obj)?;
    out.headers = common.headers;
    out.query = common.query;
    out.bearer_token = common.bearer_token;
    if let Some(t) = common.timeout {
        out.timeout = t;
    }
    if let Some(r) = common.max_redirects {
        out.max_redirects = r;
    }
    out.allow_private_ips = common.allow_private_ips;
    match common.user_agent {
        UserAgentOpt::Unset => {}
        UserAgentOpt::Omit => out.user_agent = None,
        UserAgentOpt::Custom(ua) => out.user_agent = Some(ua),
    }

    let m_val: Value<'js> = obj.get("method")?;
    if !m_val.is_undefined() {
        let Some(s) = m_val.as_string() else {
            return Err(throw_type_error(ctx, "options.method must be a string"));
        };
        out.method = s.to_string()?;
    }

    let max_val: Value<'js> = obj.get("maxResponseBytes")?;
    if !max_val.is_undefined() {
        let raw = parse_nonneg_u64(ctx, &max_val, "options.maxResponseBytes")?;
        out.max_response_bytes = usize::try_from(raw).unwrap_or(usize::MAX);
    }

    let body_val: Value<'js> = obj.get("body")?;
    let json_val: Value<'js> = obj.get("json")?;
    let has_body = !body_val.is_undefined();
    let has_json = !json_val.is_undefined();
    if has_body && has_json {
        return Err(throw_fetch_code(
            ctx,
            "VAEL_FETCH_INVALID_OPTION",
            "options.body and options.json are mutually exclusive",
            None,
            None,
        ));
    }
    if has_body {
        if let Some(s) = body_val.as_string() {
            out.body = FetchBody::Text(s.to_string()?);
        } else {
            out.body = FetchBody::Bytes(extract_uint8_bytes(ctx, &body_val, "options.body")?);
        }
    } else if has_json {
        let json_str: String = ctx
            .json_stringify(json_val)?
            .ok_or_else(|| {
                throw_fetch_code(
                    ctx,
                    "VAEL_FETCH_INVALID_OPTION",
                    "options.json must be JSON-serializable",
                    None,
                    None,
                )
            })?
            .to_string()?;
        let parsed: serde_json::Value = serde_json::from_str(&json_str).map_err(|e| {
            throw_fetch_code(
                ctx,
                "VAEL_FETCH_INVALID_OPTION",
                &format!("invalid options.json: {e}"),
                None,
                None,
            )
        })?;
        out.body = FetchBody::Json(parsed);
    }
    Ok(out)
}

fn build_fetch_response_object<'js>(ctx: &Ctx<'js>, resp: FetchResponse) -> Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    obj.set("status", resp.status)?;
    obj.set("statusText", resp.status_text.clone())?;
    obj.set("ok", resp.ok)?;
    obj.set("url", resp.url.clone())?;
    obj.set("redirected", resp.redirected)?;

    let headers_obj = Object::new(ctx.clone())?;
    for (k, v) in &resp.headers {
        headers_obj.set(k.to_ascii_lowercase().as_str(), v.as_str())?;
    }
    obj.set("headers", headers_obj)?;
    obj.set("body", TypedArray::new_copy(ctx.clone(), &resp.body)?)?;

    let shared = Rc::new(resp);
    let r_hdr = Rc::clone(&shared);
    obj.set(
        "header",
        Function::new(ctx.clone(), move |name: String| -> Option<String> {
            r_hdr.header(&name).map(str::to_owned)
        })?,
    )?;

    let r_vals = Rc::clone(&shared);
    obj.set(
        "headerValues",
        Function::new(ctx.clone(), move |name: String| -> Vec<String> {
            r_vals
                .header_values(&name)
                .into_iter()
                .map(str::to_owned)
                .collect()
        })?,
    )?;

    let r_bytes = Rc::clone(&shared);
    obj.set(
        "bytes",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>| -> Result<TypedArray<'js, u8>> {
                TypedArray::new_copy(ctx, &r_bytes.body)
            },
        )?,
    )?;

    let r_text = Rc::clone(&shared);
    obj.set(
        "text",
        Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<String> {
            r_text
                .text()
                .map(str::to_owned)
                .map_err(|e| throw_fetch_error(&ctx, &e))
        })?,
    )?;

    let r_json = shared;
    obj.set(
        "json",
        Function::new(ctx.clone(), move |ctx: Ctx<'js>| -> Result<Value<'js>> {
            let text = r_json.text().map_err(|e| throw_fetch_error(&ctx, &e))?;
            if let Err(err) = r_json.json_value() {
                return Err(throw_fetch_error(&ctx, &err));
            }
            ctx.json_parse(text)
        })?,
    )?;
    Ok(obj)
}

fn parse_download_options<'js>(
    ctx: &Ctx<'js>,
    opt: Option<Value<'js>>,
) -> Result<(DownloadOptions, Option<Function<'js>>)> {
    let mut out = DownloadOptions::default();
    let Some(val) = opt.filter(|v| !v.is_undefined() && !v.is_null()) else {
        return Ok((out, None));
    };
    let Some(obj) = val.as_object().filter(|_| !val.is_array()) else {
        return Err(throw_type_error(ctx, "DownloadOptions must be an object"));
    };

    let common = parse_common_net_opts(ctx, obj)?;
    out.headers = common.headers;
    out.query = common.query;
    out.bearer_token = common.bearer_token;
    if let Some(t) = common.timeout {
        out.timeout = t;
    }
    if let Some(r) = common.max_redirects {
        out.max_redirects = r;
    }
    out.allow_private_ips = common.allow_private_ips;
    match common.user_agent {
        UserAgentOpt::Unset => {}
        UserAgentOpt::Omit => out.user_agent = None,
        UserAgentOpt::Custom(ua) => out.user_agent = Some(ua),
    }

    let max_val: Value<'js> = obj.get("maxBytes")?;
    if !max_val.is_undefined() {
        out.max_bytes = parse_nonneg_u64(ctx, &max_val, "options.maxBytes")?;
    }
    let sha_val: Value<'js> = obj.get("expectedSha256")?;
    if !sha_val.is_undefined() && !sha_val.is_null() {
        let Some(s) = sha_val.as_string() else {
            return Err(throw_type_error(
                ctx,
                "options.expectedSha256 must be a string",
            ));
        };
        out.expected_sha256 = Some(s.to_string()?);
    }
    let ov_val: Value<'js> = obj.get("overwrite")?;
    if !ov_val.is_undefined() {
        out.overwrite = ov_val
            .as_bool()
            .ok_or_else(|| throw_type_error(ctx, "options.overwrite must be a boolean"))?;
    }
    let prog_val: Value<'js> = obj.get("onProgress")?;
    let on_progress = if prog_val.is_undefined() || prog_val.is_null() {
        None
    } else {
        let Some(cb) = prog_val.as_function() else {
            return Err(throw_type_error(
                ctx,
                "options.onProgress must be a function",
            ));
        };
        Some(cb.clone())
    };
    Ok((out, on_progress))
}

/// Builds the `vael:fetch` module object (`Profile::Lite` synchronous surface).
///
/// # Errors
///
/// Returns a `QuickJS` error if creating exports or `FetchError` class fails.
pub fn build_fetch_object<'js>(ctx: &Ctx<'js>, host: &Rc<HostContext>) -> Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    let err_ctor = ensure_fetch_error_ctor(ctx)?;
    obj.set("FetchError", err_ctor)?;

    let h_fetch = Rc::clone(host);
    obj.set(
        "fetchSync",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, url: String, opts_opt: Opt<Value<'js>>| -> Result<Object<'js>> {
                h_fetch
                    .policy
                    .require(Capability::Network, &url)
                    .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                let opts = parse_fetch_options(&ctx, opts_opt.0)?;
                let resp =
                    fetch::fetch_sync(&url, &opts).map_err(|e| throw_fetch_error(&ctx, &e))?;
                build_fetch_response_object(&ctx, resp)
            },
        )?,
    )?;

    let h_dl = Rc::clone(host);
    obj.set(
        "downloadSync",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  url: String,
                  dest_path: String,
                  opts_opt: Opt<Value<'js>>|
                  -> Result<Object<'js>> {
                h_dl.policy
                    .require(Capability::Network, &url)
                    .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                h_dl.policy
                    .require(Capability::FsWrite, &dest_path)
                    .map_err(|d| throw_js_error(&ctx, &d.code, &d.message))?;
                let (opts, cb_opt) = parse_download_options(&ctx, opts_opt.0)?;
                let dest_full = resolve_host_path(&h_dl.project_root, &dest_path);

                let res = if let Some(cb) = cb_opt {
                    let mut adapter = |p: DownloadProgress| {
                        if let Ok(snap) = Object::new(ctx.clone()) {
                            let _ = snap.set("bytesWritten", p.bytes_written);
                            let _ = snap.set("totalBytes", p.total_bytes);
                            let _ = cb.call::<_, ()>((snap,));
                        }
                    };
                    fetch::download_sync(&url, &dest_full, &opts, Some(&mut adapter))
                } else {
                    fetch::download_sync(&url, &dest_full, &opts, None)
                }
                .map_err(|e| throw_fetch_error(&ctx, &e))?;

                let out = Object::new(ctx)?;
                out.set("path", res.path.to_string_lossy().into_owned())?;
                out.set("status", res.status)?;
                out.set("url", res.url)?;
                out.set("bytesWritten", res.bytes_written)?;
                out.set("sha256", res.sha256)?;
                out.set("contentType", res.content_type)?;
                out.set("etag", res.etag)?;
                Ok(out)
            },
        )?,
    )?;
    Ok(obj)
}
