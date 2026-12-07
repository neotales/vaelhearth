//! `QuickJS` host binding for `vael:crypto` backed by `vaeljs_std::crypto`.
//!
//! Exposes the 18 synchronous exports matching `vaeljs-dts` `Profile::Lite`.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use rquickjs::function::{Opt, This};
use rquickjs::{Array, Ctx, Function, Object, Result, TypedArray, Value};
use vaeljs_std::crypto::blake::{self, DEFAULT_BLAKE3_OUTPUT_BYTES};
use vaeljs_std::crypto::cipher::{
    CipherAlgorithm, CipherBudget, CipherDirection, CipherLimits, CipherTable,
};
use vaeljs_std::crypto::envelope::{self, CryptoLimits};
use vaeljs_std::crypto::hash::{DigestTable, HashAlgorithm, OutputEncoding};
use vaeljs_std::crypto::password;
use vaeljs_std::crypto::shamir::{self, ShamirShare};

use crate::host::throw_js_error;

/// Canonical synchronous exports of `vael:crypto` (`Profile::Lite`).
pub const CRYPTO_EXPORTS: &[&str] = &[
    "generateEnvelopeKey",
    "randomBytes",
    "encrypt",
    "decrypt",
    "createEncryptor",
    "createDecryptor",
    "createHash",
    "createHmac",
    "pbkdf2",
    "bcryptHash",
    "bcryptVerify",
    "shamirSplit",
    "shamirCombine",
    "blake3",
    "blake3Keyed",
    "blake3DeriveKey",
    "blake2b",
    "blake2s",
];

fn throw_type_error(ctx: &Ctx<'_>, msg: &str) -> rquickjs::Error {
    if let Ok(ctor) = ctx.eval::<Function<'_>, _>("(m) => new TypeError(m)")
        && let Ok(err) = ctor.call::<_, Value<'_>>((msg,))
    {
        return ctx.throw(err);
    }
    rquickjs::Exception::throw_message(ctx, msg)
}

fn throw_range_error(ctx: &Ctx<'_>, msg: &str) -> rquickjs::Error {
    if let Ok(ctor) = ctx.eval::<Function<'_>, _>("(m) => new RangeError(m)")
        && let Ok(err) = ctor.call::<_, Value<'_>>((msg,))
    {
        return ctx.throw(err);
    }
    rquickjs::Exception::throw_message(ctx, msg)
}

fn throw_opt_code_error(ctx: &Ctx<'_>, code: Option<&str>, msg: &str) -> rquickjs::Error {
    match code {
        Some(c) => throw_js_error(ctx, c, msg),
        None => throw_range_error(ctx, msg),
    }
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

fn extract_data_input<'js>(
    ctx: &Ctx<'js>,
    val: &Value<'js>,
    encoding: Option<&Value<'js>>,
    label: &str,
) -> Result<Vec<u8>> {
    if let Some(js_str) = val.as_string() {
        if let Some(enc_val) = encoding
            && !enc_val.is_undefined()
            && !enc_val.is_null()
        {
            let Some(enc_str) = enc_val.as_string() else {
                return Err(throw_type_error(ctx, "encoding must be a string"));
            };
            let lower = enc_str.to_string()?.to_ascii_lowercase();
            if lower != "utf8" && lower != "utf-8" {
                return Err(throw_type_error(
                    ctx,
                    "only 'utf8' or 'utf-8' input encoding is supported",
                ));
            }
        }
        return Ok(js_str.to_string()?.into_bytes());
    }
    if let Some(enc_val) = encoding
        && !enc_val.is_undefined()
    {
        return Err(throw_type_error(
            ctx,
            "encoding may only be supplied with string input",
        ));
    }
    extract_uint8_bytes(ctx, val, label)
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn parse_int_in_range(
    ctx: &Ctx<'_>,
    val: &Value<'_>,
    min: u64,
    max: u64,
    label: &str,
) -> Result<u64> {
    let Some(num) = val.as_number() else {
        return Err(throw_type_error(ctx, &format!("{label} must be a number")));
    };
    if !num.is_finite() || num < 0.0 || num.fract() != 0.0 || num > 9_007_199_254_740_991.0 {
        return Err(throw_range_error(
            ctx,
            &format!("{label} must be an integer in {min}..={max}"),
        ));
    }
    let int = num as u64;
    if !(min..=max).contains(&int) {
        return Err(throw_range_error(
            ctx,
            &format!("{label} must be in {min}..={max}"),
        ));
    }
    Ok(int)
}

/// Builds the `vael:crypto` module object (`Profile::Lite` synchronous surface).
///
/// # Errors
///
/// Returns a `QuickJS` error if creating function bindings fails.
pub fn build_crypto_object<'js>(ctx: &Ctx<'js>) -> Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;
    let cipher_table = Rc::new(RefCell::new(CipherTable::new(
        CipherLimits::default(),
        Arc::new(CipherBudget::default()),
    )));
    let digest_table = Rc::new(RefCell::new(DigestTable::with_limit(1024)));

    attach_envelope_and_random(ctx, &obj)?;
    attach_cipher_factories(ctx, &obj, &cipher_table)?;
    attach_hash_factories(ctx, &obj, &digest_table)?;
    attach_password_functions(ctx, &obj)?;
    attach_shamir_functions(ctx, &obj)?;
    attach_blake_functions(ctx, &obj)?;
    Ok(obj)
}

fn attach_envelope_and_random<'js>(ctx: &Ctx<'js>, obj: &Object<'js>) -> Result<()> {
    obj.set(
        "generateEnvelopeKey",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>| -> Result<TypedArray<'js, u8>> {
                let key = envelope::generate_envelope_key()
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))?;
                TypedArray::new(ctx, key.to_vec())
            },
        )?,
    )?;

    obj.set(
        "randomBytes",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, len_val: Value<'js>| -> Result<TypedArray<'js, u8>> {
                let n = parse_int_in_range(&ctx, &len_val, 0, 8_388_608, "length")?;
                let len = usize::try_from(n)
                    .map_err(|_| throw_range_error(&ctx, "length out of range"))?;
                let bytes = envelope::random_bytes(len)
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))?;
                TypedArray::new(ctx, bytes)
            },
        )?,
    )?;

    obj.set(
        "encrypt",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>,
             key_val: Value<'js>,
             plain_val: Value<'js>,
             aad_opt: Opt<Value<'js>>|
             -> Result<TypedArray<'js, u8>> {
                let key = extract_uint8_bytes(&ctx, &key_val, "key")?;
                let plaintext = extract_uint8_bytes(&ctx, &plain_val, "plaintext")?;
                let aad = match aad_opt.0 {
                    Some(v) if !v.is_undefined() => {
                        extract_uint8_bytes(&ctx, &v, "associatedData")?
                    }
                    _ => Vec::new(),
                };
                let sealed = envelope::encrypt(&key, plaintext, &aad, CryptoLimits::default())
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))?;
                TypedArray::new(ctx, sealed)
            },
        )?,
    )?;

    obj.set(
        "decrypt",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>,
             key_val: Value<'js>,
             env_val: Value<'js>,
             aad_opt: Opt<Value<'js>>|
             -> Result<TypedArray<'js, u8>> {
                let key = extract_uint8_bytes(&ctx, &key_val, "key")?;
                let env_bytes = extract_uint8_bytes(&ctx, &env_val, "envelope")?;
                let aad = match aad_opt.0 {
                    Some(v) if !v.is_undefined() => {
                        extract_uint8_bytes(&ctx, &v, "associatedData")?
                    }
                    _ => Vec::new(),
                };
                let plain = envelope::decrypt(&key, env_bytes, &aad, CryptoLimits::default())
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))?;
                TypedArray::new(ctx, plain)
            },
        )?,
    )?;
    Ok(())
}

fn create_cipher_instance<'js>(
    ctx: &Ctx<'js>,
    table: &Rc<RefCell<CipherTable>>,
    direction: CipherDirection,
    alg_name: &str,
    key_val: &Value<'js>,
    iv_val: &Value<'js>,
    opts: Option<Value<'js>>,
) -> Result<Object<'js>> {
    let alg = CipherAlgorithm::parse(alg_name).ok_or_else(|| {
        throw_js_error(ctx, "VAEL_CRYPTO_ALGORITHM", "unsupported cipher algorithm")
    })?;
    let padding = match opts {
        Some(v) if !v.is_undefined() && !v.is_null() => {
            if matches!(alg, CipherAlgorithm::Aes256Gcm) {
                return Err(throw_js_error(
                    ctx,
                    "VAEL_CRYPTO_UNSUPPORTED",
                    "aes-256-gcm does not accept cipher options",
                ));
            }
            let Some(obj) = v.as_object().filter(|_| !v.is_array()) else {
                return Err(throw_type_error(ctx, "cipher options must be an object"));
            };
            let pad_val: Value<'js> = obj.get("padding")?;
            if pad_val.is_undefined() {
                true
            } else {
                pad_val
                    .as_bool()
                    .ok_or_else(|| throw_type_error(ctx, "options.padding must be a boolean"))?
            }
        }
        _ => true,
    };
    let key = extract_uint8_bytes(ctx, key_val, "key")?;
    let iv = extract_uint8_bytes(ctx, iv_val, "iv")?;
    let id = table
        .borrow_mut()
        .create(direction, alg, &key, &iv, padding)
        .map_err(|e| throw_js_error(ctx, e.code().as_str(), &e.to_string()))?;

    build_cipher_js_object(ctx, table, id)
}

fn build_cipher_js_object<'js>(
    ctx: &Ctx<'js>,
    table: &Rc<RefCell<CipherTable>>,
    id: u32,
) -> Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;

    let t_upd = Rc::clone(table);
    obj.set(
        "update",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  data: Value<'js>,
                  enc: Opt<Value<'js>>|
                  -> Result<TypedArray<'js, u8>> {
                let bytes = extract_data_input(&ctx, &data, enc.0.as_ref(), "data")?;
                t_upd
                    .borrow_mut()
                    .get_mut(id)
                    .and_then(|st| st.update(&bytes))
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))?;
                TypedArray::new(ctx, Vec::<u8>::new())
            },
        )?,
    )?;

    let t_fin = Rc::clone(table);
    obj.set(
        "final",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>| -> Result<TypedArray<'js, u8>> {
                let out = t_fin
                    .borrow_mut()
                    .get_mut(id)
                    .and_then(vaeljs_std::crypto::cipher::CipherState::finalize)
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))?;
                TypedArray::new(ctx, out)
            },
        )?,
    )?;

    let t_aad = Rc::clone(table);
    obj.set(
        "setAAD",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  this: This<Object<'js>>,
                  aad_val: Value<'js>|
                  -> Result<Object<'js>> {
                let aad = extract_uint8_bytes(&ctx, &aad_val, "aad")?;
                t_aad
                    .borrow_mut()
                    .get_mut(id)
                    .and_then(|st| st.set_aad(aad))
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))?;
                Ok(this.0)
            },
        )?,
    )?;

    attach_cipher_tag_and_close_methods(ctx, &obj, table, id)?;
    Ok(obj)
}

fn attach_cipher_tag_and_close_methods<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    table: &Rc<RefCell<CipherTable>>,
    id: u32,
) -> Result<()> {
    let t_tag = Rc::clone(table);
    obj.set(
        "setAuthTag",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  this: This<Object<'js>>,
                  tag_val: Value<'js>|
                  -> Result<Object<'js>> {
                let tag = extract_uint8_bytes(&ctx, &tag_val, "tag")?;
                t_tag
                    .borrow_mut()
                    .get_mut(id)
                    .and_then(|st| st.set_tag(&tag))
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))?;
                Ok(this.0)
            },
        )?,
    )?;

    let t_get_tag = Rc::clone(table);
    obj.set(
        "getAuthTag",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>| -> Result<TypedArray<'js, u8>> {
                let tag = t_get_tag
                    .borrow()
                    .get(id)
                    .and_then(vaeljs_std::crypto::cipher::CipherState::auth_tag)
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))?;
                TypedArray::new(ctx, tag.to_vec())
            },
        )?,
    )?;

    let tbl_pad = Rc::clone(table);
    obj.set(
        "setAutoPadding",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, this: This<Object<'js>>, enabled: bool| -> Result<Object<'js>> {
                tbl_pad
                    .borrow_mut()
                    .get_mut(id)
                    .and_then(|st| st.set_padding(enabled))
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))?;
                Ok(this.0)
            },
        )?,
    )?;

    let t_close = Rc::clone(table);
    let close_fn = Function::new(ctx.clone(), move || {
        t_close.borrow_mut().close(id);
    })?;
    obj.set("close", close_fn.clone())?;
    obj.set("dispose", close_fn)?;
    Ok(())
}

fn attach_cipher_factories<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    table: &Rc<RefCell<CipherTable>>,
) -> Result<()> {
    let t_enc = Rc::clone(table);
    obj.set(
        "createEncryptor",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  alg: String,
                  key: Value<'js>,
                  iv: Value<'js>,
                  opts: Opt<Value<'js>>|
                  -> Result<Object<'js>> {
                create_cipher_instance(
                    &ctx,
                    &t_enc,
                    CipherDirection::Encrypt,
                    &alg,
                    &key,
                    &iv,
                    opts.0,
                )
            },
        )?,
    )?;

    let t_dec = Rc::clone(table);
    obj.set(
        "createDecryptor",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  alg: String,
                  key: Value<'js>,
                  iv: Value<'js>,
                  opts: Opt<Value<'js>>|
                  -> Result<Object<'js>> {
                create_cipher_instance(
                    &ctx,
                    &t_dec,
                    CipherDirection::Decrypt,
                    &alg,
                    &key,
                    &iv,
                    opts.0,
                )
            },
        )?,
    )?;
    Ok(())
}

fn build_hash_js_object<'js>(
    ctx: &Ctx<'js>,
    table: &Rc<RefCell<DigestTable>>,
    id: u32,
) -> Result<Object<'js>> {
    let obj = Object::new(ctx.clone())?;

    let t_upd = Rc::clone(table);
    obj.set(
        "update",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  this: This<Object<'js>>,
                  data: Value<'js>,
                  enc: Opt<Value<'js>>|
                  -> Result<Object<'js>> {
                let bytes = extract_data_input(&ctx, &data, enc.0.as_ref(), "data")?;
                t_upd
                    .borrow_mut()
                    .update(id, &bytes)
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))?;
                Ok(this.0)
            },
        )?,
    )?;

    let t_dig = Rc::clone(table);
    obj.set(
        "digest",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, enc_opt: Opt<Value<'js>>| -> Result<Value<'js>> {
                let requested = match enc_opt.0 {
                    Some(v) if !v.is_undefined() => {
                        let Some(s) = v.as_string() else {
                            return Err(throw_type_error(&ctx, "encoding must be a string"));
                        };
                        let name = s.to_string()?;
                        let parsed = OutputEncoding::parse(&name).ok_or_else(|| {
                            throw_type_error(&ctx, &format!("unsupported digest encoding `{name}`"))
                        })?;
                        Some(parsed)
                    }
                    _ => None,
                };
                let encoding = requested.unwrap_or(OutputEncoding::Binary);
                let out = t_dig
                    .borrow_mut()
                    .digest(id, encoding)
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))?;
                if requested.is_some() {
                    let s: String = out.iter().map(|&b| char::from(b)).collect();
                    Ok(rquickjs::String::from_str(ctx.clone(), &s)?.into_value())
                } else {
                    Ok(TypedArray::new(ctx.clone(), out)?.into_value())
                }
            },
        )?,
    )?;

    let t_close = Rc::clone(table);
    let close_fn = Function::new(ctx.clone(), move || {
        t_close.borrow_mut().close(id);
    })?;
    obj.set("close", close_fn.clone())?;
    obj.set("dispose", close_fn)?;
    Ok(obj)
}

fn attach_hash_factories<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    table: &Rc<RefCell<DigestTable>>,
) -> Result<()> {
    let t_hash = Rc::clone(table);
    obj.set(
        "createHash",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, alg_name: String| -> Result<Object<'js>> {
                let alg = HashAlgorithm::parse(&alg_name).ok_or_else(|| {
                    throw_js_error(&ctx, "VAEL_CRYPTO_ALGORITHM", "unsupported hash algorithm")
                })?;
                let id = t_hash
                    .borrow_mut()
                    .create_hash(alg)
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))?;
                build_hash_js_object(&ctx, &t_hash, id)
            },
        )?,
    )?;

    let t_hmac = Rc::clone(table);
    obj.set(
        "createHmac",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, alg_name: String, key_val: Value<'js>| -> Result<Object<'js>> {
                let alg = HashAlgorithm::parse(&alg_name).ok_or_else(|| {
                    throw_js_error(&ctx, "VAEL_CRYPTO_ALGORITHM", "unsupported hash algorithm")
                })?;
                let key = extract_data_input(&ctx, &key_val, None, "key")?;
                let id = t_hmac
                    .borrow_mut()
                    .create_hmac(alg, &key)
                    .map_err(|e| throw_js_error(&ctx, e.code().as_str(), &e.to_string()))?;
                build_hash_js_object(&ctx, &t_hmac, id)
            },
        )?,
    )?;
    Ok(())
}

fn attach_password_functions<'js>(ctx: &Ctx<'js>, obj: &Object<'js>) -> Result<()> {
    obj.set(
        "pbkdf2",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>,
             alg_name: String,
             pw_val: Value<'js>,
             salt_val: Value<'js>,
             iter_val: Value<'js>,
             len_val: Value<'js>|
             -> Result<TypedArray<'js, u8>> {
                let alg = HashAlgorithm::parse(&alg_name).ok_or_else(|| {
                    throw_js_error(&ctx, "VAEL_CRYPTO_ALGORITHM", "unsupported hash algorithm")
                })?;
                let pw = extract_data_input(&ctx, &pw_val, None, "password")?;
                let salt = extract_data_input(&ctx, &salt_val, None, "salt")?;
                let iter_u64 = parse_int_in_range(&ctx, &iter_val, 1, 1_000_000, "iterations")?;
                let iterations =
                    u32::try_from(iter_u64).map_err(|_| throw_range_error(&ctx, "iterations"))?;
                let len_u64 = parse_int_in_range(&ctx, &len_val, 1, 1024, "length")?;
                let len =
                    usize::try_from(len_u64).map_err(|_| throw_range_error(&ctx, "length"))?;
                let derived = password::pbkdf2(alg, &pw, &salt, iterations, len)
                    .map_err(|e| throw_opt_code_error(&ctx, e.code().as_str(), &e.to_string()))?;
                TypedArray::new(ctx, derived)
            },
        )?,
    )?;

    obj.set(
        "bcryptHash",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, pw_val: Value<'js>, cost_opt: Opt<Value<'js>>| -> Result<String> {
                let pw = extract_data_input(&ctx, &pw_val, None, "password")?;
                let cost = match cost_opt.0 {
                    Some(v) if !v.is_undefined() => {
                        let raw = parse_int_in_range(&ctx, &v, 4, 16, "cost")?;
                        u32::try_from(raw).unwrap_or(10)
                    }
                    _ => 10,
                };
                password::bcrypt_hash(&pw, cost)
                    .map_err(|e| throw_opt_code_error(&ctx, e.code().as_str(), &e.to_string()))
            },
        )?,
    )?;

    obj.set(
        "bcryptVerify",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>, pw_val: Value<'js>, hash: String| -> Result<bool> {
                let pw = extract_data_input(&ctx, &pw_val, None, "password")?;
                Ok(password::bcrypt_verify(&pw, &hash))
            },
        )?,
    )?;
    Ok(())
}

fn attach_shamir_functions<'js>(ctx: &Ctx<'js>, obj: &Object<'js>) -> Result<()> {
    obj.set(
        "shamirSplit",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>,
             secret_val: Value<'js>,
             thresh_val: Value<'js>,
             count_val: Value<'js>|
             -> Result<Array<'js>> {
                let secret = extract_uint8_bytes(&ctx, &secret_val, "secret")?;
                let thresh = parse_int_in_range(&ctx, &thresh_val, 2, 255, "threshold")?;
                let count = parse_int_in_range(&ctx, &count_val, 2, 255, "shareCount")?;
                let shares = shamir::shamir_split(
                    &secret,
                    usize::try_from(thresh).unwrap_or(2),
                    usize::try_from(count).unwrap_or(2),
                )
                .map_err(|e| throw_opt_code_error(&ctx, e.code().as_str(), &e.to_string()))?;
                let freeze: Function<'js> = ctx.eval("Object.freeze")?;
                let out = Array::new(ctx.clone())?;
                for (i, share) in shares.into_iter().enumerate() {
                    let rec = Object::new(ctx.clone())?;
                    rec.set("index", share.index())?;
                    rec.set(
                        "value",
                        TypedArray::new(ctx.clone(), share.into_value().to_vec())?,
                    )?;
                    let frozen: Object<'js> = freeze.call((rec,))?;
                    out.set(i, frozen)?;
                }
                Ok(out)
            },
        )?,
    )?;

    obj.set(
        "shamirCombine",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>,
             shares_val: Value<'js>,
             thresh_opt: Opt<Value<'js>>|
             -> Result<TypedArray<'js, u8>> {
                let Some(arr) = shares_val.as_array() else {
                    return Err(throw_type_error(&ctx, "shares must be an array"));
                };
                let mut shares = Vec::with_capacity(arr.len());
                for item in arr.iter::<Value<'js>>() {
                    let item = item?;
                    let Some(rec) = item.as_object().filter(|_| !item.is_array()) else {
                        return Err(throw_type_error(&ctx, "each share must be an object"));
                    };
                    let idx_val: Value<'js> = rec.get("index")?;
                    let idx_u64 = parse_int_in_range(&ctx, &idx_val, 1, 255, "share.index")?;
                    let val_val: Value<'js> = rec.get("value")?;
                    let bytes = extract_uint8_bytes(&ctx, &val_val, "share.value")?;
                    shares.push(ShamirShare::new(u8::try_from(idx_u64).unwrap_or(1), bytes));
                }
                if let Some(t_val) = thresh_opt.0
                    && !t_val.is_undefined()
                {
                    let t = parse_int_in_range(&ctx, &t_val, 2, 255, "threshold")?;
                    if usize::try_from(t).unwrap_or(usize::MAX) > shares.len() {
                        return Err(throw_range_error(
                            &ctx,
                            "threshold must not exceed shares.length",
                        ));
                    }
                }
                let recovered = shamir::shamir_combine(&shares)
                    .map_err(|e| throw_opt_code_error(&ctx, e.code().as_str(), &e.to_string()))?;
                TypedArray::new(ctx, recovered.to_vec())
            },
        )?,
    )?;
    Ok(())
}

fn parse_blake_len<'js>(
    ctx: &Ctx<'js>,
    opts: Option<&Value<'js>>,
    default: usize,
    max: u64,
) -> Result<(usize, Option<Vec<u8>>)> {
    let Some(val) = opts.filter(|v| !v.is_undefined() && !v.is_null()) else {
        return Ok((default, None));
    };
    let Some(obj) = val.as_object().filter(|_| !val.is_array()) else {
        return Err(throw_type_error(ctx, "options must be an object"));
    };
    let out_len_val: Value<'_> = obj.get("outputLength")?;
    let out_len = if out_len_val.is_undefined() {
        default
    } else {
        let raw = parse_int_in_range(ctx, &out_len_val, 1, max, "outputLength")?;
        usize::try_from(raw).unwrap_or(default)
    };
    let key_val: Value<'_> = obj.get("key")?;
    let key = if key_val.is_undefined() {
        None
    } else {
        Some(extract_uint8_bytes(ctx, &key_val, "options.key")?)
    };
    Ok((out_len, key))
}

fn attach_blake_functions<'js>(ctx: &Ctx<'js>, obj: &Object<'js>) -> Result<()> {
    obj.set(
        "blake3",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>,
             data_val: Value<'js>,
             opts: Opt<Value<'js>>|
             -> Result<TypedArray<'js, u8>> {
                let data = extract_data_input(&ctx, &data_val, None, "data")?;
                let (len, _) =
                    parse_blake_len(&ctx, opts.0.as_ref(), DEFAULT_BLAKE3_OUTPUT_BYTES, 65_536)?;
                let digest = blake::blake3_hash(&data, len)
                    .map_err(|e| throw_opt_code_error(&ctx, e.code().as_str(), &e.to_string()))?;
                TypedArray::new(ctx, digest)
            },
        )?,
    )?;

    obj.set(
        "blake3Keyed",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>,
             key_val: Value<'js>,
             data_val: Value<'js>,
             opts: Opt<Value<'js>>|
             -> Result<TypedArray<'js, u8>> {
                let key = extract_uint8_bytes(&ctx, &key_val, "key")?;
                let data = extract_data_input(&ctx, &data_val, None, "data")?;
                let (len, _) =
                    parse_blake_len(&ctx, opts.0.as_ref(), DEFAULT_BLAKE3_OUTPUT_BYTES, 65_536)?;
                let digest = blake::blake3_keyed(&key, &data, len)
                    .map_err(|e| throw_opt_code_error(&ctx, e.code().as_str(), &e.to_string()))?;
                TypedArray::new(ctx, digest)
            },
        )?,
    )?;

    obj.set(
        "blake3DeriveKey",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>,
             context_str: String,
             material_val: Value<'js>,
             opts: Opt<Value<'js>>|
             -> Result<TypedArray<'js, u8>> {
                let material = extract_data_input(&ctx, &material_val, None, "keyMaterial")?;
                let (len, _) =
                    parse_blake_len(&ctx, opts.0.as_ref(), DEFAULT_BLAKE3_OUTPUT_BYTES, 65_536)?;
                let derived = blake::blake3_derive_key(&context_str, &material, len)
                    .map_err(|e| throw_opt_code_error(&ctx, e.code().as_str(), &e.to_string()))?;
                TypedArray::new(ctx, derived)
            },
        )?,
    )?;

    obj.set(
        "blake2b",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>,
             data_val: Value<'js>,
             opts: Opt<Value<'js>>|
             -> Result<TypedArray<'js, u8>> {
                let data = extract_data_input(&ctx, &data_val, None, "data")?;
                let (len, key) = parse_blake_len(&ctx, opts.0.as_ref(), 64, 64)?;
                let digest = blake::blake2b(&data, key.as_deref(), len)
                    .map_err(|e| throw_opt_code_error(&ctx, e.code().as_str(), &e.to_string()))?;
                TypedArray::new(ctx, digest)
            },
        )?,
    )?;

    obj.set(
        "blake2s",
        Function::new(
            ctx.clone(),
            |ctx: Ctx<'js>,
             data_val: Value<'js>,
             opts: Opt<Value<'js>>|
             -> Result<TypedArray<'js, u8>> {
                let data = extract_data_input(&ctx, &data_val, None, "data")?;
                let (len, key) = parse_blake_len(&ctx, opts.0.as_ref(), 32, 32)?;
                let digest = blake::blake2s(&data, key.as_deref(), len)
                    .map_err(|e| throw_opt_code_error(&ctx, e.code().as_str(), &e.to_string()))?;
                TypedArray::new(ctx, digest)
            },
        )?,
    )?;
    Ok(())
}
