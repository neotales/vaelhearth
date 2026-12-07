//! Zero-`unsafe` `QuickJS` value inspection, parameter decoding, config JSON
//! serialization, and row/outcome conversion for `vael:db` and `vael:db/migrate`.

use std::time::Duration;

use rquickjs::{Array, Ctx, Function, Object, Result as QjsResult, TypedArray, Value};
use vaeljs_dbapi::{
    ConstraintKind, DbType, Error as DbError, ErrorKind, InvalidArgumentReason, Param, Params,
    ProviderDialect, ProviderErrorKind, Row, RowLimit, Value as DbValue, ast::AstError, wire,
};
use zeroize::{Zeroize as _, Zeroizing};

pub(crate) const MAX_SAFE_INTEGER_I64: i64 = 9_007_199_254_740_991;
pub(crate) const MAX_SAFE_INTEGER_F64: f64 = 9_007_199_254_740_991.0;
pub(crate) const MAX_DB_PARAMS: usize = 4_096;
pub(crate) const MAX_SQL_LEN: usize = 4 * 1024 * 1024;
pub(crate) const MAX_CONFIG_JSON_LEN: usize = 64 * 1024;
const MAX_CONFIG_DEPTH: usize = 4;
const MAX_CONFIG_KEYS: usize = 32;
const MAX_QUERY_ROWS: u64 = 100_000;
const MAX_QUERY_BYTES: u64 = 32 * 1024 * 1024;
const MAX_QUERY_TIMEOUT_MS: u64 = 300_000;

/// Stable screaming-snake-case error codes exposed on `DbError.code`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DbErrorCode {
    Config,
    DriverUnavailable,
    Sql,
    Parameter,
    Cardinality,
    Database,
    Closed,
    InvalidParam,
}

impl DbErrorCode {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Config => "CONFIG",
            Self::DriverUnavailable => "DRIVER_UNAVAILABLE",
            Self::Sql => "SQL",
            Self::Parameter => "PARAMETER",
            Self::Cardinality => "CARDINALITY",
            Self::Database => "DATABASE",
            Self::Closed => "CLOSED",
            Self::InvalidParam => "INVALID_PARAM",
        }
    }
}

/// Redacted error payload carried back to JavaScript via null-prototype objects.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DbOpError {
    pub(crate) code: DbErrorCode,
    pub(crate) message: &'static str,
    pub(crate) database_kind: Option<&'static str>,
    pub(crate) reason: Option<&'static str>,
    pub(crate) constraint_kind: Option<&'static str>,
}

impl DbOpError {
    pub(crate) const fn new(code: DbErrorCode, message: &'static str) -> Self {
        Self {
            code,
            message,
            database_kind: None,
            reason: None,
            constraint_kind: None,
        }
    }

    pub(crate) const fn closed() -> Self {
        Self::new(DbErrorCode::Closed, "database handle is closed")
    }

    pub(crate) const fn invalid_param(message: &'static str) -> Self {
        Self::new(DbErrorCode::InvalidParam, message)
    }
}

pub(crate) const fn provider_kind_str(kind: ProviderErrorKind) -> &'static str {
    match kind {
        ProviderErrorKind::InvalidArgument => "InvalidArgument",
        ProviderErrorKind::Constraint => "Constraint",
        ProviderErrorKind::Busy => "Busy",
        ProviderErrorKind::Timeout => "Timeout",
        ProviderErrorKind::Cancelled => "Cancelled",
        ProviderErrorKind::Unsupported => "Unsupported",
        ProviderErrorKind::Reentrant => "Reentrant",
        ProviderErrorKind::Decode => "Decode",
        ProviderErrorKind::Connection => "Connection",
        ProviderErrorKind::WriteOutcomeUnknown => "WriteOutcomeUnknown",
        ProviderErrorKind::CommitOutcomeUnknown => "CommitOutcomeUnknown",
        ProviderErrorKind::Missing => "Missing",
        ProviderErrorKind::NoRows => "NoRows",
        ProviderErrorKind::TooManyRows => "TooManyRows",
        ProviderErrorKind::Ambiguous => "Ambiguous",
        ProviderErrorKind::Null => "Null",
        ProviderErrorKind::Overflow => "Overflow",
        ProviderErrorKind::WrongType => "WrongType",
    }
}

const fn reason_str(reason: InvalidArgumentReason) -> &'static str {
    match reason {
        InvalidArgumentReason::ParameterTypeMismatch => "ParameterTypeMismatch",
        InvalidArgumentReason::NonFiniteFloat => "NonFiniteFloat",
        InvalidArgumentReason::ZeroFetchRowLimit => "ZeroFetchRowLimit",
        InvalidArgumentReason::ZeroByteLimit => "ZeroByteLimit",
        InvalidArgumentReason::ZeroSetLimit => "ZeroSetLimit",
        InvalidArgumentReason::InvalidIdentifier => "InvalidIdentifier",
        InvalidArgumentReason::InvalidFunctionName => "InvalidFunctionName",
        InvalidArgumentReason::InsertArityMismatch => "InsertArityMismatch",
        InvalidArgumentReason::MissingWhereClause => "MissingWhereClause",
        InvalidArgumentReason::TooManyParameters => "TooManyParameters",
        InvalidArgumentReason::RawPlaceholderMismatch => "RawPlaceholderMismatch",
        InvalidArgumentReason::ExpressionTooDeep => "ExpressionTooDeep",
        InvalidArgumentReason::EmptyProjection => "EmptyProjection",
        InvalidArgumentReason::EmptyListParameter => "EmptyListParameter",
    }
}

const fn constraint_kind_str(kind: ConstraintKind) -> &'static str {
    match kind {
        ConstraintKind::Unique => "Unique",
        ConstraintKind::ForeignKey => "ForeignKey",
        ConstraintKind::NotNull => "NotNull",
        ConstraintKind::Check => "Check",
    }
}

pub(crate) const fn provider_dialect_str(dialect: ProviderDialect) -> &'static str {
    match dialect {
        ProviderDialect::Sqlite | ProviderDialect::LibSql | ProviderDialect::D1 => "sqlite",
        ProviderDialect::Postgres => "postgres",
        ProviderDialect::MySql => "mysql",
        ProviderDialect::MariaDb => "mariadb",
        ProviderDialect::Mssql => "mssql",
        ProviderDialect::ClickHouse => "clickhouse",
    }
}

impl From<AstError> for DbOpError {
    fn from(error: AstError) -> Self {
        match error {
            AstError::InvalidParam { message, reason } => Self {
                code: DbErrorCode::InvalidParam,
                message,
                database_kind: reason.map(|_| "InvalidArgument"),
                reason: reason.map(reason_str),
                constraint_kind: None,
            },
            AstError::Db(err) => Self::from(err),
        }
    }
}

impl From<DbError> for DbOpError {
    fn from(error: DbError) -> Self {
        let code = match error.kind() {
            ErrorKind::Config => DbErrorCode::Config,
            ErrorKind::DriverUnavailable => DbErrorCode::DriverUnavailable,
            ErrorKind::Sql => DbErrorCode::Sql,
            ErrorKind::Parameter => DbErrorCode::Parameter,
            ErrorKind::Cardinality => DbErrorCode::Cardinality,
            ErrorKind::Database => DbErrorCode::Database,
        };
        Self {
            code,
            message: error.detail(),
            database_kind: error.database_kind().map(provider_kind_str),
            reason: error.reason().map(reason_str),
            constraint_kind: error.constraint_kind().map(constraint_kind_str),
        }
    }
}

pub(crate) fn null_proto_response<'js>(ctx: &Ctx<'js>) -> QjsResult<Object<'js>> {
    let factory: Function<'js> = ctx.eval("() => Object.create(null)")?;
    factory.call(())
}

pub(crate) fn set<'js>(
    ctx: &Ctx<'js>,
    object: &Object<'js>,
    name: &str,
    value: Value<'js>,
) -> QjsResult<()> {
    let definer: Function<'js> = ctx.eval(
        "(function(obj, key, val) { Object.defineProperty(obj, key, { value: val, writable: true, enumerable: true, configurable: true }); })",
    )?;
    let _: Value<'_> = definer.call((object.clone(), name, value))?;
    Ok(())
}

pub(crate) fn set_string<'js>(
    ctx: &Ctx<'js>,
    object: &Object<'js>,
    name: &str,
    value: &str,
) -> QjsResult<()> {
    let js_str = rquickjs::String::from_str(ctx.clone(), value)?.into_value();
    set(ctx, object, name, js_str)
}

pub(crate) fn read_js_string(
    value: &Value<'_>,
    err_code: DbErrorCode,
    err_message: &'static str,
) -> Result<String, DbOpError> {
    let Some(s) = value.as_string() else {
        return Err(DbOpError::new(err_code, err_message));
    };
    s.to_string()
        .map_err(|_| DbOpError::new(err_code, err_message))
}

pub(crate) fn js_bigint_to_i64<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> Result<i64, DbOpError> {
    if !value.is_big_int() {
        return Err(DbOpError::invalid_param("expected a bigint parameter"));
    }
    let to_str: Function<'js> = ctx
        .eval("(function(b) { return BigInt.prototype.toString.call(b); })")
        .map_err(|_| DbOpError::invalid_param("bigint parameter could not be read"))?;
    let decimal: String = to_str
        .call((value.clone(),))
        .map_err(|_| DbOpError::invalid_param("bigint parameter could not be read"))?;
    decimal.parse::<i64>().map_err(|_| {
        DbOpError::invalid_param("bigint parameter is outside the signed 64-bit integer range")
    })
}

fn bigint_to_string<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> Result<String, DbOpError> {
    let to_str: Function<'js> = ctx
        .eval("(function(b) { return BigInt.prototype.toString.call(b); })")
        .map_err(|_| DbOpError::invalid_param("decimal bigint could not be formatted"))?;
    to_str
        .call((value.clone(),))
        .map_err(|_| DbOpError::invalid_param("decimal bigint could not be formatted"))
}

pub(crate) fn is_js_date<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> bool {
    if !value.is_object() || value.is_proxy() {
        return false;
    }
    ctx.eval::<Function<'js>, _>(
        "(function(v) { try { Date.prototype.getTime.call(v); return true; } catch (_) { return false; } })",
    )
    .and_then(|f| f.call::<_, bool>((value.clone(),)))
    .unwrap_or(false)
}

pub(crate) fn is_plain_object<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> bool {
    if !value.is_object()
        || value.is_proxy()
        || value.is_array()
        || value.is_function()
        || value.is_error()
        || value.is_promise()
    {
        return false;
    }
    if TypedArray::<u8>::from_value(value.clone()).is_ok() || is_js_date(ctx, value) {
        return false;
    }
    ctx.eval::<Function<'js>, _>(
        "(function(v) { const p = Object.getPrototypeOf(v); if (p !== null && p !== Object.prototype) return false; return !(v instanceof ArrayBuffer) && !ArrayBuffer.isView(v); })",
    )
    .and_then(|f| f.call::<_, bool>((value.clone(),)))
    .unwrap_or(false)
}

pub(crate) fn own_data_property_opt<'js>(
    ctx: &Ctx<'js>,
    object: &Object<'js>,
    name: &str,
) -> Result<Option<Value<'js>>, DbOpError> {
    if object.as_value().is_proxy() {
        return Err(DbOpError::invalid_param("proxy objects are not allowed"));
    }
    let inspector: Function<'js> = ctx
        .eval(
            "(function(obj, key) { const d = Object.getOwnPropertyDescriptor(obj, key); if (!d) return [0]; if ('get' in d || 'set' in d) return [1]; if (d.value === undefined) return [0]; return [2, d.value]; })",
        )
        .map_err(|_| DbOpError::invalid_param("failed to inspect object property"))?;
    let res: Array<'js> = inspector
        .call((object.clone(), name))
        .map_err(|_| DbOpError::invalid_param("parameter property must be an own data property"))?;
    let tag: i32 = res
        .get(0)
        .map_err(|_| DbOpError::invalid_param("parameter property must be an own data property"))?;
    match tag {
        0 => Ok(None),
        1 => Err(DbOpError::invalid_param(
            "accessor properties are not allowed in parameters",
        )),
        2 => res
            .get(1)
            .map(Some)
            .map_err(|_| DbOpError::invalid_param("failed to read object property")),
        _ => Err(DbOpError::invalid_param(
            "parameter property must be an own data property",
        )),
    }
}

pub(crate) fn own_array_element<'js>(
    ctx: &Ctx<'js>,
    array: &Array<'js>,
    index: u32,
) -> Result<Value<'js>, DbOpError> {
    if array.as_value().is_proxy() {
        return Err(DbOpError::invalid_param("proxy arrays are not allowed"));
    }
    let inspector: Function<'js> = ctx
        .eval(
            "(function(arr, idx) { const d = Object.getOwnPropertyDescriptor(arr, idx); if (!d) return [0]; if ('get' in d || 'set' in d) return [1]; return [2, d.value]; })",
        )
        .map_err(|_| DbOpError::invalid_param("failed to read array element"))?;
    let res: Array<'js> = inspector
        .call((array.clone(), index))
        .map_err(|_| DbOpError::invalid_param("parameter property must be an own data property"))?;
    let tag: i32 = res
        .get(0)
        .map_err(|_| DbOpError::invalid_param("parameter property must be an own data property"))?;
    match tag {
        1 => Err(DbOpError::invalid_param(
            "accessor properties are not allowed in parameters",
        )),
        2 => res
            .get(1)
            .map_err(|_| DbOpError::invalid_param("failed to read array element")),
        _ => Err(DbOpError::invalid_param(
            "parameter property must be an own data property",
        )),
    }
}

pub(crate) fn own_enumerable_string_entries<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
    err_code: DbErrorCode,
    err_msg: &'static str,
) -> Result<Vec<(String, Value<'js>)>, DbOpError> {
    if !is_plain_object(ctx, value) {
        return Err(DbOpError::new(err_code, err_msg));
    }
    let collector: Function<'js> = ctx
        .eval(
            "(function(obj) { const keys = Object.getOwnPropertyNames(obj); if (keys.length > 1024) return { status: 1 }; const out = []; for (let i = 0; i < keys.length; i++) { const k = keys[i]; const d = Object.getOwnPropertyDescriptor(obj, k); if (!d || !d.enumerable) continue; if ('get' in d || 'set' in d) return { status: 2 }; out.push([k, d.value]); } return { status: 0, entries: out }; })",
        )
        .map_err(|_| DbOpError::new(err_code, err_msg))?;
    let obj: Object<'js> = collector
        .call((value.clone(),))
        .map_err(|_| DbOpError::new(err_code, err_msg))?;
    let status: i32 = obj.get("status").unwrap_or(3);
    match status {
        1 => Err(DbOpError::new(
            err_code,
            "object property count exceeds limit",
        )),
        2 => Err(DbOpError::invalid_param(
            "accessor properties are not allowed in parameters",
        )),
        0 => {
            let arr: Array<'js> = obj
                .get("entries")
                .map_err(|_| DbOpError::new(err_code, err_msg))?;
            let mut out = Vec::with_capacity(arr.len());
            for item in arr.iter::<Array<'js>>() {
                let pair = item.map_err(|_| DbOpError::new(err_code, err_msg))?;
                let k: String = pair.get(0).map_err(|_| DbOpError::new(err_code, err_msg))?;
                let v: Value<'js> = pair.get(1).map_err(|_| DbOpError::new(err_code, err_msg))?;
                out.push((k, v));
            }
            Ok(out)
        }
        _ => Err(DbOpError::new(err_code, err_msg)),
    }
}

fn read_uint8_array<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> Result<Vec<u8>, DbOpError> {
    if TypedArray::<u8>::from_value(value.clone()).is_err() {
        return Err(DbOpError::invalid_param("parameter must be a Uint8Array"));
    }
    let helper: Function<'js> = ctx
        .eval(
            "(function(v) { if (!(v instanceof Uint8Array)) return null; if (typeof SharedArrayBuffer !== 'undefined' && v.buffer instanceof SharedArrayBuffer) return false; if (typeof v.buffer?.detached === 'boolean' && v.buffer.detached) return false; return Array.from(v); })",
        )
        .map_err(|_| DbOpError::invalid_param("Uint8Array parameter could not be read"))?;
    let out: Value<'js> = helper
        .call((value.clone(),))
        .map_err(|_| DbOpError::invalid_param("Uint8Array parameter buffer is detached"))?;
    if out.as_bool() == Some(false) {
        return Err(DbOpError::invalid_param(
            "Uint8Array parameter buffer is detached or shared",
        ));
    }
    let arr = out
        .into_array()
        .ok_or_else(|| DbOpError::invalid_param("parameter must be a Uint8Array"))?;
    let mut bytes = Vec::with_capacity(arr.len());
    for item in arr.iter::<u8>() {
        bytes.push(item.map_err(|_| DbOpError::invalid_param("parameter must be a Uint8Array"))?);
    }
    Ok(bytes)
}

fn read_date_millis<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> Result<f64, DbOpError> {
    let get_time: Function<'js> = ctx
        .eval("(function(d) { return Date.prototype.getTime.call(d); })")
        .map_err(|_| DbOpError::invalid_param("invalid Date parameter"))?;
    let ms: Value<'_> = get_time
        .call((value.clone(),))
        .map_err(|_| DbOpError::invalid_param("invalid Date parameter"))?;
    ms.as_number()
        .ok_or_else(|| DbOpError::invalid_param("invalid Date value"))
}

pub(crate) fn js_config_to_json<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
    depth: usize,
) -> Result<serde_json::Value, DbOpError> {
    if depth > MAX_CONFIG_DEPTH {
        return Err(DbOpError::new(
            DbErrorCode::Config,
            "DbConfig nesting depth exceeded",
        ));
    }
    if value.is_proxy() {
        return Err(DbOpError::new(
            DbErrorCode::Config,
            "DbConfig must not contain proxies",
        ));
    }
    if value.is_null() {
        return Ok(serde_json::Value::Null);
    }
    if let Some(b) = value.as_bool() {
        return Ok(serde_json::Value::Bool(b));
    }
    if let Some(i) = value.as_int() {
        return Ok(serde_json::Value::Number(serde_json::Number::from(i)));
    }
    if let Some(n) = value.as_float() {
        return config_float_to_json(n);
    }
    if value.is_string() {
        let s = read_js_string(
            value,
            DbErrorCode::Config,
            "DbConfig string must be valid UTF-8",
        )?;
        if s.len() > MAX_CONFIG_JSON_LEN {
            return Err(DbOpError::new(
                DbErrorCode::Config,
                "DbConfig string exceeds maximum length",
            ));
        }
        return Ok(serde_json::Value::String(s));
    }
    if value.is_object() {
        let entries = own_enumerable_string_entries(
            ctx,
            value,
            DbErrorCode::Config,
            "DbConfig must be a plain object",
        )?;
        if entries.len() > MAX_CONFIG_KEYS {
            return Err(DbOpError::new(
                DbErrorCode::Config,
                "DbConfig has too many fields",
            ));
        }
        let mut map = serde_json::Map::new();
        for (k, v) in entries {
            if !v.is_undefined() {
                map.insert(k, js_config_to_json(ctx, &v, depth + 1)?);
            }
        }
        return Ok(serde_json::Value::Object(map));
    }
    Err(DbOpError::new(
        DbErrorCode::Config,
        "DbConfig contains an unsupported value type",
    ))
}

fn config_float_to_json(n: f64) -> Result<serde_json::Value, DbOpError> {
    if !n.is_finite() {
        return Err(DbOpError::new(
            DbErrorCode::Config,
            "DbConfig number must be finite",
        ));
    }
    if n.fract() == 0.0 && (0.0..=MAX_SAFE_INTEGER_F64).contains(&n) {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        return Ok(serde_json::Value::Number(serde_json::Number::from(
            n as u64,
        )));
    }
    let num = serde_json::Number::from_f64(n).ok_or_else(|| {
        DbOpError::new(
            DbErrorCode::Config,
            "DbConfig number is not JSON-representable",
        )
    })?;
    Ok(serde_json::Value::Number(num))
}

/// Guard that recursively zeroizes all JSON string values when dropped.
pub(crate) struct ZeroizeJson(pub(crate) serde_json::Value);

impl Drop for ZeroizeJson {
    fn drop(&mut self) {
        zeroize_json_value(&mut self.0);
    }
}

pub(crate) fn zeroize_json_value(val: &mut serde_json::Value) {
    match val {
        serde_json::Value::String(s) => s.zeroize(),
        serde_json::Value::Array(arr) => {
            for item in arr {
                zeroize_json_value(item);
            }
        }
        serde_json::Value::Object(map) => {
            for v in map.values_mut() {
                zeroize_json_value(v);
            }
        }
        _ => {}
    }
}

pub(crate) fn normalize_config_json(raw: &str) -> Result<Zeroizing<String>, DbOpError> {
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(raw) else {
        return Ok(Zeroizing::new(raw.to_owned()));
    };
    let mut guarded = ZeroizeJson(parsed);
    let serde_json::Value::Object(ref mut map) = guarded.0 else {
        return Ok(Zeroizing::new(raw.to_owned()));
    };
    let driver = map
        .get("driver")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned);

    if driver.as_deref() == Some("sqlite")
        && map.get("database").and_then(serde_json::Value::as_str) == Some(":memory:")
        && !map.contains_key("max_connections")
    {
        map.insert("max_connections".to_owned(), serde_json::json!(1));
    }

    if matches!(
        driver.as_deref(),
        Some("postgres" | "mysql" | "mariadb" | "mssql")
    ) {
        normalize_network_tls_fields(map)?;
    }

    Ok(Zeroizing::new(guarded.0.to_string()))
}

fn normalize_network_tls_fields(
    map: &mut serde_json::Map<String, serde_json::Value>,
) -> Result<(), DbOpError> {
    if let Some(mut tls_mode_val) = map.remove("tlsMode") {
        if map.contains_key("tls_mode") {
            zeroize_json_value(&mut tls_mode_val);
            return Err(DbOpError::new(
                DbErrorCode::Config,
                "tlsMode and tls_mode conflict",
            ));
        }
        let Some(mode_str) = tls_mode_val.as_str() else {
            zeroize_json_value(&mut tls_mode_val);
            return Err(DbOpError::new(
                DbErrorCode::Config,
                "tlsMode must be a string",
            ));
        };
        let normalized = match mode_str {
            "verifyFull" => "verify_full",
            "insecure" => "insecure",
            "plaintext" => "plaintext",
            _ => {
                zeroize_json_value(&mut tls_mode_val);
                return Err(DbOpError::new(
                    DbErrorCode::Config,
                    "tlsMode must be verifyFull, insecure, or plaintext",
                ));
            }
        };
        zeroize_json_value(&mut tls_mode_val);
        map.insert(
            "tls_mode".to_owned(),
            serde_json::Value::String(normalized.to_owned()),
        );
    }
    if let Some(mut ca_file_val) = map.remove("caFile") {
        if map.contains_key("ca_file") {
            zeroize_json_value(&mut ca_file_val);
            return Err(DbOpError::new(
                DbErrorCode::Config,
                "caFile and ca_file conflict",
            ));
        }
        map.insert("ca_file".to_owned(), ca_file_val);
    }
    Ok(())
}

fn parse_typed_param<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> Result<DbValue, DbOpError> {
    let entries = own_enumerable_string_entries(
        ctx,
        value,
        DbErrorCode::InvalidParam,
        "invalid typed parameter",
    )?;
    if entries.len() > 4 {
        return Err(DbOpError::invalid_param(
            "typed parameter contains unexpected properties",
        ));
    }
    let mut kind_ok = false;
    let mut type_str: Option<String> = None;
    let mut inner_val: Option<Value<'_>> = None;

    for (name, prop) in entries {
        match name.as_str() {
            "__vaelDbKind" => {
                if read_js_string(
                    &prop,
                    DbErrorCode::InvalidParam,
                    "invalid typed parameter marker",
                )? != "typed_param"
                {
                    return Err(DbOpError::invalid_param("invalid typed parameter marker"));
                }
                kind_ok = true;
            }
            "type" => {
                type_str = Some(read_js_string(
                    &prop,
                    DbErrorCode::InvalidParam,
                    "typed parameter type must be string",
                )?);
            }
            "value" => inner_val = Some(prop),
            _ => {
                return Err(DbOpError::invalid_param(
                    "typed parameter contains an unknown property",
                ));
            }
        }
    }

    if !kind_ok {
        return Err(DbOpError::invalid_param(
            "parameter values must be null, boolean, finite number, i64 bigint, string, Uint8Array, or typed parameter",
        ));
    }
    let ty = type_str.ok_or_else(|| DbOpError::invalid_param("typed parameter requires type"))?;
    let val =
        inner_val.ok_or_else(|| DbOpError::invalid_param("typed parameter requires value"))?;
    decode_typed_param_value(ctx, &ty, &val)
}

fn decode_typed_param_value<'js>(
    ctx: &Ctx<'js>,
    ty: &str,
    val: &Value<'js>,
) -> Result<DbValue, DbOpError> {
    match ty {
        "uuid" => decode_typed_uuid(ctx, val),
        "date" => decode_typed_date(ctx, val),
        "timestamp" | "timestampTz" => decode_typed_timestamp(ctx, val, ty == "timestampTz"),
        "decimal" => decode_typed_decimal(ctx, val),
        "json" => decode_typed_json(val),
        _ => Err(DbOpError::invalid_param("unknown typed parameter kind")),
    }
}

fn decode_typed_uuid<'js>(ctx: &Ctx<'js>, val: &Value<'js>) -> Result<DbValue, DbOpError> {
    if val.is_null() {
        return Ok(DbValue::Null(DbType::Uuid));
    }
    if val.is_string() {
        let text = read_js_string(
            val,
            DbErrorCode::InvalidParam,
            "uuid parameter must be valid UTF-8",
        )?;
        let bytes = wire::parse_uuid_str(&text)
            .ok_or_else(|| DbOpError::invalid_param("invalid UUID format"))?;
        return Ok(DbValue::Uuid(bytes));
    }
    if TypedArray::<u8>::from_value(val.clone()).is_ok() {
        let arr: [u8; 16] = read_uint8_array(ctx, val)?
            .try_into()
            .map_err(|_| DbOpError::invalid_param("UUID Uint8Array must be 16 bytes"))?;
        return Ok(DbValue::Uuid(arr));
    }
    Err(DbOpError::invalid_param(
        "uuid parameter must be null, string, or 16-byte Uint8Array",
    ))
}

fn decode_typed_date<'js>(ctx: &Ctx<'js>, val: &Value<'js>) -> Result<DbValue, DbOpError> {
    if val.is_null() {
        return Ok(DbValue::Null(DbType::Date));
    }
    if val.is_string() {
        let text = read_js_string(
            val,
            DbErrorCode::InvalidParam,
            "date parameter must be valid UTF-8",
        )?;
        let days = wire::parse_iso_date(&text)
            .ok_or_else(|| DbOpError::invalid_param("invalid ISO-8601 date"))?;
        return Ok(DbValue::Date(days));
    }
    if is_js_date(ctx, val) {
        let ms = read_date_millis(ctx, val)?;
        if !ms.is_finite() || !(-8.64e15..=8.64e15).contains(&ms) {
            return Err(DbOpError::invalid_param("invalid Date value"));
        }
        #[allow(clippy::cast_possible_truncation)]
        let days_i64 = (ms.floor() as i64).div_euclid(86_400_000);
        let days = i32::try_from(days_i64)
            .ok()
            .filter(|d| wire::is_valid_unix_days(*d))
            .ok_or_else(|| DbOpError::invalid_param("date is outside valid range"))?;
        return Ok(DbValue::Date(days));
    }
    Err(DbOpError::invalid_param(
        "date parameter must be null, YYYY-MM-DD string, or Date",
    ))
}

fn decode_typed_timestamp<'js>(
    ctx: &Ctx<'js>,
    val: &Value<'js>,
    is_tz: bool,
) -> Result<DbValue, DbOpError> {
    if val.is_null() {
        return Ok(DbValue::Null(if is_tz {
            DbType::TimestampTz
        } else {
            DbType::Timestamp
        }));
    }
    let micros = if val.is_string() {
        let text = read_js_string(
            val,
            DbErrorCode::InvalidParam,
            "timestamp parameter must be valid UTF-8",
        )?;
        let parsed = if is_tz {
            wire::parse_iso_timestamptz(&text)
        } else {
            wire::parse_iso_timestamp(&text)
        };
        parsed.ok_or_else(|| DbOpError::invalid_param("invalid ISO-8601 timestamp"))?
    } else if val.is_big_int() {
        let m = js_bigint_to_i64(ctx, val)?;
        if !wire::is_valid_unix_micros(m) {
            return Err(DbOpError::invalid_param(
                "timestamp microseconds outside valid range",
            ));
        }
        m
    } else if is_js_date(ctx, val) {
        let ms = read_date_millis(ctx, val)?;
        if !ms.is_finite() || !(-8.64e15..=8.64e15).contains(&ms) {
            return Err(DbOpError::invalid_param("invalid Date timestamp"));
        }
        #[allow(clippy::cast_possible_truncation)]
        (ms.trunc() as i64)
            .checked_mul(1_000)
            .filter(|m| wire::is_valid_unix_micros(*m))
            .ok_or_else(|| DbOpError::invalid_param("timestamp outside valid range"))?
    } else {
        return Err(DbOpError::invalid_param(
            "timestamp parameter must be null, ISO-8601 string, Date, or bigint microseconds",
        ));
    };
    Ok(if is_tz {
        DbValue::TimestampTz(micros)
    } else {
        DbValue::Timestamp(micros)
    })
}

fn decode_typed_decimal<'js>(ctx: &Ctx<'js>, val: &Value<'js>) -> Result<DbValue, DbOpError> {
    if val.is_null() {
        return Ok(DbValue::Null(DbType::Decimal));
    }
    let text = if val.is_string() {
        read_js_string(
            val,
            DbErrorCode::InvalidParam,
            "decimal parameter must be valid UTF-8",
        )?
    } else if let Some(i) = val.as_int() {
        i.to_string()
    } else if let Some(n) = val.as_float() {
        if !n.is_finite() {
            return Err(DbOpError::invalid_param("decimal number must be finite"));
        }
        if n == 0.0 {
            "0".to_owned()
        } else if n.fract() == 0.0 && (-MAX_SAFE_INTEGER_F64..=MAX_SAFE_INTEGER_F64).contains(&n) {
            #[allow(clippy::cast_possible_truncation)]
            (n as i64).to_string()
        } else {
            n.to_string()
        }
    } else if val.is_big_int() {
        bigint_to_string(ctx, val)?
    } else {
        return Err(DbOpError::invalid_param(
            "decimal parameter must be null, string, finite number, or bigint",
        ));
    };
    if !wire::validate_decimal_str(&text) {
        return Err(DbOpError::invalid_param("invalid base-10 decimal syntax"));
    }
    Ok(DbValue::Decimal(text))
}

fn decode_typed_json(val: &Value<'_>) -> Result<DbValue, DbOpError> {
    if val.is_null() {
        return Ok(DbValue::Null(DbType::Json));
    }
    if val.is_string() {
        let text = read_js_string(
            val,
            DbErrorCode::InvalidParam,
            "json parameter must be valid UTF-8",
        )?;
        if !wire::validate_json_str(&text) {
            return Err(DbOpError::invalid_param("invalid RFC 8259 JSON payload"));
        }
        return Ok(DbValue::Json(text));
    }
    Err(DbOpError::invalid_param(
        "json parameter payload must be valid JSON string or null",
    ))
}

pub(crate) fn js_value_to_value<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
) -> Result<DbValue, DbOpError> {
    if value.is_null() {
        return Ok(DbValue::Null(DbType::Untyped));
    }
    if let Some(b) = value.as_bool() {
        return Ok(DbValue::Bool(b));
    }
    if let Some(i) = value.as_int() {
        return Ok(DbValue::I64(i64::from(i)));
    }
    if let Some(number) = value.as_float() {
        if !number.is_finite() {
            return Err(DbOpError::invalid_param(
                "float parameter must be finite (NaN and Infinity are not supported)",
            ));
        }
        if number.fract() == 0.0 && (-MAX_SAFE_INTEGER_F64..=MAX_SAFE_INTEGER_F64).contains(&number)
        {
            #[allow(clippy::cast_possible_truncation)]
            return Ok(DbValue::I64(number as i64));
        }
        return Ok(DbValue::F64(number));
    }
    if value.is_big_int() {
        return Ok(DbValue::I64(js_bigint_to_i64(ctx, value)?));
    }
    if value.is_string() {
        return Ok(DbValue::Text(read_js_string(
            value,
            DbErrorCode::InvalidParam,
            "string parameter must be valid UTF-8",
        )?));
    }
    if TypedArray::<u8>::from_value(value.clone()).is_ok() {
        return Ok(DbValue::Bytes(read_uint8_array(ctx, value)?));
    }
    if is_plain_object(ctx, value) {
        return parse_typed_param(ctx, value);
    }
    Err(DbOpError::invalid_param(
        "parameter values must be null, boolean, finite number, i64 bigint, string, or Uint8Array",
    ))
}

pub(crate) fn parse_params<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> Result<Params, DbOpError> {
    if value.is_undefined() || value.is_null() {
        return Ok(Params::none());
    }
    if value.is_proxy() {
        return Err(DbOpError::invalid_param(
            "proxy objects are not allowed as parameters",
        ));
    }
    if value.is_array() {
        let array = value
            .clone()
            .into_array()
            .ok_or_else(|| DbOpError::invalid_param("positional parameters must be an array"))?;
        let len = array.len();
        if len > MAX_DB_PARAMS {
            return Err(DbOpError::invalid_param(
                "positional parameter count exceeds limit",
            ));
        }
        let len_u32 = u32::try_from(len)
            .map_err(|_| DbOpError::invalid_param("positional parameter count exceeds limit"))?;
        let mut out = Vec::with_capacity(len);
        for index in 0..len_u32 {
            let item = own_array_element(ctx, &array, index)?;
            out.push(Param::from_value(js_value_to_value(ctx, &item)?));
        }
        return Ok(Params::positional(out));
    }
    if is_plain_object(ctx, value) {
        let entries = own_enumerable_string_entries(
            ctx,
            value,
            DbErrorCode::InvalidParam,
            "named parameters must be a plain object",
        )?;
        if entries.len() > MAX_DB_PARAMS {
            return Err(DbOpError::invalid_param(
                "named parameter count exceeds limit",
            ));
        }
        let mut pairs = Vec::with_capacity(entries.len());
        for (name, prop_val) in entries {
            pairs.push((name, Param::from_value(js_value_to_value(ctx, &prop_val)?)));
        }
        return Ok(Params::named(pairs));
    }
    Err(DbOpError::invalid_param(
        "parameters must be undefined, null, an array, or a plain object",
    ))
}

pub(crate) fn read_bounded_option_u64(
    value: &Value<'_>,
    min: u64,
    max: u64,
    err_msg: &'static str,
) -> Result<u64, DbOpError> {
    let int_val = if let Some(i) = value.as_int() {
        u64::try_from(i).map_err(|_| DbOpError::invalid_param(err_msg))?
    } else if let Some(num) = value.as_float() {
        if !num.is_finite() || num.fract() != 0.0 || !(0.0..=MAX_SAFE_INTEGER_F64).contains(&num) {
            return Err(DbOpError::invalid_param(err_msg));
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        {
            num as u64
        }
    } else {
        return Err(DbOpError::invalid_param(err_msg));
    };
    if int_val < min || int_val > max {
        return Err(DbOpError::invalid_param(err_msg));
    }
    Ok(int_val)
}

pub(crate) fn parse_query_options<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
) -> Result<(RowLimit, Option<Duration>), DbOpError> {
    if value.is_undefined() || value.is_null() {
        return Ok((RowLimit::default(), None));
    }
    let entries = own_enumerable_string_entries(
        ctx,
        value,
        DbErrorCode::InvalidParam,
        "query options must be a plain object",
    )?;
    let mut limit = RowLimit::default();
    let mut timeout: Option<Duration> = None;

    for (name, prop) in entries {
        if prop.is_undefined() {
            continue;
        }
        match name.as_str() {
            "maxRows" => {
                let rows = read_bounded_option_u64(
                    &prop,
                    1,
                    MAX_QUERY_ROWS,
                    "options.maxRows must be an integer between 1 and 100000",
                )?;
                let rows_usize = usize::try_from(rows).map_err(|_| {
                    DbOpError::invalid_param("options.maxRows exceeds addressable rows")
                })?;
                limit = limit
                    .with_rows(rows_usize)
                    .map_err(|e| DbOpError::from(DbError::from(e)))?;
            }
            "maxBytes" => {
                let bytes = read_bounded_option_u64(
                    &prop,
                    1,
                    MAX_QUERY_BYTES,
                    "options.maxBytes must be an integer between 1 and 33554432",
                )?;
                let bytes_usize = usize::try_from(bytes).map_err(|_| {
                    DbOpError::invalid_param("options.maxBytes exceeds addressable bytes")
                })?;
                limit = limit
                    .with_bytes(bytes_usize)
                    .map_err(|e| DbOpError::from(DbError::from(e)))?;
            }
            "timeoutMs" => {
                let ms = read_bounded_option_u64(
                    &prop,
                    1,
                    MAX_QUERY_TIMEOUT_MS,
                    "options.timeoutMs must be an integer between 1 and 300000",
                )?;
                timeout = Some(Duration::from_millis(ms));
            }
            _ => {
                return Err(DbOpError::invalid_param(
                    "query options contain an unknown field",
                ));
            }
        }
    }
    Ok((limit, timeout))
}

fn decimal_to_bigint_js<'js>(ctx: &Ctx<'js>, decimal: &str) -> QjsResult<Value<'js>> {
    let parse_bi: Function<'js> = ctx.eval("(function(s) { return BigInt(s); })")?;
    parse_bi.call((decimal,))
}

pub(crate) fn u64_to_js<'js>(ctx: &Ctx<'js>, value: u64) -> QjsResult<Value<'js>> {
    if value <= u64::try_from(MAX_SAFE_INTEGER_I64).unwrap_or(0) {
        #[allow(clippy::cast_precision_loss)]
        Ok(Value::new_float(ctx.clone(), value as f64))
    } else {
        decimal_to_bigint_js(ctx, &value.to_string())
    }
}

pub(crate) fn value_to_js<'js>(ctx: &Ctx<'js>, value: &DbValue) -> Option<Value<'js>> {
    match value {
        DbValue::Null(_) => Some(Value::new_null(ctx.clone())),
        DbValue::Bool(b) => Some(Value::new_bool(ctx.clone(), *b)),
        DbValue::I64(n) => {
            if (-MAX_SAFE_INTEGER_I64..=MAX_SAFE_INTEGER_I64).contains(n) {
                #[allow(clippy::cast_precision_loss)]
                Some(Value::new_float(ctx.clone(), *n as f64))
            } else {
                decimal_to_bigint_js(ctx, &n.to_string()).ok()
            }
        }
        DbValue::F64(n) => Some(Value::new_float(ctx.clone(), *n)),
        DbValue::Text(text) | DbValue::Decimal(text) => {
            rquickjs::String::from_str(ctx.clone(), text)
                .ok()
                .map(rquickjs::String::into_value)
        }
        DbValue::Bytes(bytes) => TypedArray::<u8>::new_copy(ctx.clone(), bytes.as_slice())
            .ok()
            .map(TypedArray::into_value),
        DbValue::Uuid(bytes) => {
            let formatted = wire::format_uuid_bytes(bytes);
            rquickjs::String::from_str(ctx.clone(), &formatted)
                .ok()
                .map(rquickjs::String::into_value)
        }
        DbValue::Date(days) => wire::format_unix_date(*days)
            .and_then(|s| rquickjs::String::from_str(ctx.clone(), &s).ok())
            .map(rquickjs::String::into_value),
        DbValue::Timestamp(micros) => wire::format_unix_timestamp(*micros)
            .and_then(|s| rquickjs::String::from_str(ctx.clone(), &s).ok())
            .map(rquickjs::String::into_value),
        DbValue::TimestampTz(micros) => wire::format_unix_timestamptz(*micros)
            .and_then(|s| rquickjs::String::from_str(ctx.clone(), &s).ok())
            .map(rquickjs::String::into_value),
        DbValue::Json(json) => ctx.json_parse(json.as_str()).ok(),
    }
}

pub(crate) fn row_to_js<'js>(ctx: &Ctx<'js>, row: &Row) -> Option<Object<'js>> {
    let obj = Object::new(ctx.clone()).ok()?;
    for (name, value) in row.columns() {
        let js_value = value_to_js(ctx, value)?;
        set(ctx, &obj, name, js_value).ok()?;
    }
    Some(obj)
}

pub(crate) fn read_handle_id(value: &Value<'_>) -> Result<u32, DbOpError> {
    let raw = read_bounded_option_u64(
        value,
        0,
        u64::from(u32::MAX),
        "database handle id is invalid",
    )?;
    u32::try_from(raw).map_err(|_| DbOpError::invalid_param("database handle id is invalid"))
}

pub(crate) fn read_sql_text(value: &Value<'_>) -> Result<String, DbOpError> {
    let s = read_js_string(value, DbErrorCode::Sql, "expected a string argument")?;
    if s.len() > MAX_SQL_LEN {
        return Err(DbOpError::new(
            DbErrorCode::Sql,
            "SQL string argument exceeds 4 MiB limit",
        ));
    }
    Ok(s)
}

pub(crate) fn read_config_json<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
) -> Result<Zeroizing<String>, DbOpError> {
    if value.is_string() {
        let raw = Zeroizing::new(read_js_string(
            value,
            DbErrorCode::Config,
            "configuration must be valid UTF-8",
        )?);
        if raw.len() > MAX_CONFIG_JSON_LEN {
            return Err(DbOpError::new(
                DbErrorCode::Config,
                "configuration JSON exceeds 64 KiB limit",
            ));
        }
        return normalize_config_json(&raw);
    }
    if value.is_object() && !value.is_proxy() && !value.is_array() {
        let mut json = ZeroizeJson(js_config_to_json(ctx, value, 0)?);
        let raw = Zeroizing::new(serde_json::to_string(&json.0).map_err(|_| {
            DbOpError::new(DbErrorCode::Config, "configuration could not be serialized")
        })?);
        zeroize_json_value(&mut json.0);
        if raw.len() > MAX_CONFIG_JSON_LEN {
            return Err(DbOpError::new(
                DbErrorCode::Config,
                "configuration JSON exceeds 64 KiB limit",
            ));
        }
        return normalize_config_json(&raw);
    }
    Err(DbOpError::new(
        DbErrorCode::Config,
        "configuration must be a JSON object or string",
    ))
}
