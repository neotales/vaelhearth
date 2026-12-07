//! Async `vael:db/migrate` operations backed by `vaeljs-dbapi::migrate`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rquickjs::function::Opt;
use rquickjs::{Array, Ctx, Function, Object, Result as QjsResult, Value};
use vaeljs_dbapi::migrate::{
    DownOptions, FlattenBaseline, FlattenOptions, LoadOptions, MAX_MIGRATION_FILE_BYTES,
    MAX_MIGRATION_FILES, MAX_TOTAL_MIGRATION_BYTES, MigrateError, MigrateOptions,
    MigrationApplyResult, MigrationDef, MigrationFormat, MigrationPlan, MigrationSource,
    MigrationStatus, MigrationTarget, MigrationVerifyResult, PlanDirection, PlanOptions,
    PreparedFlattenBaseline, PreparedMigrations, ReconcileOutcome, UpOptions, down, flatten,
    load_migrations_dir, plan, prepare_flatten_inputs, prepare_migrations, reconcile, status, up,
    verify,
};
use vaeljs_dbapi::{Db, DbConfig, Driver, parse_dsn};
use zeroize::Zeroizing;

use super::codec::{
    DbErrorCode, DbOpError, MAX_CONFIG_JSON_LEN, ZeroizeJson, js_bigint_to_i64, js_config_to_json,
    normalize_config_json, null_proto_response, own_array_element, own_enumerable_string_entries,
    provider_kind_str, read_bounded_option_u64, read_handle_id, read_js_string, set, set_string,
    u64_to_js, zeroize_json_value,
};
use super::{DbEnv, check_db_config_policy};
use crate::reactor::resolved_promise;

const MAX_BINDINGS: usize = 256;
const MAX_MANAGED_OBJECTS: usize = 1_024;

#[derive(Clone, Copy, Debug)]
struct MigrateOpError {
    code: &'static str,
    message: &'static str,
    database_kind: Option<&'static str>,
}

impl MigrateOpError {
    const fn invalid_param(message: &'static str) -> Self {
        Self {
            code: "INVALID_PARAM",
            message,
            database_kind: None,
        }
    }

    const fn config(message: &'static str) -> Self {
        Self {
            code: "CONFIG",
            message,
            database_kind: None,
        }
    }

    const fn invalid_migration(message: &'static str) -> Self {
        Self {
            code: "MIGRATION_INVALID",
            message,
            database_kind: None,
        }
    }
}

impl From<DbOpError> for MigrateOpError {
    fn from(err: DbOpError) -> Self {
        Self {
            code: err.code.as_str(),
            message: err.message,
            database_kind: err.database_kind,
        }
    }
}

impl From<MigrateError> for MigrateOpError {
    fn from(err: MigrateError) -> Self {
        Self {
            code: err.code().as_str(),
            message: err.message(),
            database_kind: err.database_kind().map(provider_kind_str),
        }
    }
}

enum TargetParseError {
    Migrate(MigrateOpError),
    Policy(vaelhearth_core::Diagnostic),
}

impl From<MigrateOpError> for TargetParseError {
    fn from(value: MigrateOpError) -> Self {
        Self::Migrate(value)
    }
}

impl From<DbOpError> for TargetParseError {
    fn from(value: DbOpError) -> Self {
        Self::Migrate(value.into())
    }
}

fn read_string(value: &Value<'_>, err_msg: &'static str) -> Result<String, MigrateOpError> {
    Ok(read_js_string(value, DbErrorCode::InvalidParam, err_msg)?)
}

fn read_migration_sql(value: &Value<'_>, err_msg: &'static str) -> Result<String, MigrateOpError> {
    let s = read_string(value, err_msg)?;
    if s.len() > MAX_MIGRATION_FILE_BYTES {
        return Err(MigrateOpError::invalid_migration(
            "migration SQL exceeds 4 MiB limit",
        ));
    }
    Ok(s)
}

fn read_bool(value: &Value<'_>, err_msg: &'static str) -> Result<bool, MigrateOpError> {
    value
        .as_bool()
        .ok_or_else(|| MigrateOpError::invalid_param(err_msg))
}

fn read_u64_range<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
    min: u64,
    max: u64,
    err_msg: &'static str,
) -> Result<u64, MigrateOpError> {
    if value.is_big_int() {
        let i = js_bigint_to_i64(ctx, value).map_err(|_| MigrateOpError::invalid_param(err_msg))?;
        let v = u64::try_from(i).map_err(|_| MigrateOpError::invalid_param(err_msg))?;
        if v < min || v > max {
            return Err(MigrateOpError::invalid_param(err_msg));
        }
        return Ok(v);
    }
    read_bounded_option_u64(value, min, max, err_msg).map_err(MigrateOpError::from)
}

fn parse_driver_str(s: &str) -> Result<Driver, MigrateOpError> {
    match s {
        "sqlite" => Ok(Driver::Sqlite),
        "postgres" => Ok(Driver::Postgres),
        "mysql" => Ok(Driver::MySql),
        "mariadb" => Ok(Driver::MariaDb),
        "mssql" => Ok(Driver::Mssql),
        _ => Err(MigrateOpError::invalid_param(
            "dialect must be sqlite, postgres, mysql, mariadb, or mssql",
        )),
    }
}

fn own_plain<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
    msg: &'static str,
) -> Result<Vec<(String, Value<'js>)>, MigrateOpError> {
    own_enumerable_string_entries(ctx, value, DbErrorCode::InvalidParam, msg)
        .map_err(MigrateOpError::from)
}

#[derive(Clone)]
enum DecodedTarget {
    Handle(u32),
    Dsn(Zeroizing<String>),
    Config(DbConfig),
}

fn decode_target<'js>(ctx: &Ctx<'js>, value: &Value<'js>) -> Result<DecodedTarget, MigrateOpError> {
    let entries = own_plain(ctx, value, "target envelope must be a plain object")?;
    let mut kind: Option<String> = None;
    let mut id: Option<u32> = None;
    let mut dsn: Option<Zeroizing<String>> = None;
    let mut cfg_val: Option<Value<'_>> = None;

    for (k, v) in entries {
        match k.as_str() {
            "kind" => kind = Some(read_string(&v, "target kind must be a string")?),
            "id" => id = Some(read_handle_id(&v)?),
            "dsn" => dsn = Some(Zeroizing::new(read_string(&v, "DSN must be a string")?)),
            "config" => cfg_val = Some(v),
            _ => return Err(MigrateOpError::invalid_param("unknown target envelope key")),
        }
    }

    match kind.as_deref() {
        Some("handle") => {
            let rid = id.ok_or_else(|| MigrateOpError::invalid_param("missing handle id"))?;
            Ok(DecodedTarget::Handle(rid))
        }
        Some("dsn") => {
            let raw = dsn.ok_or_else(|| MigrateOpError::invalid_param("missing DSN string"))?;
            Ok(DecodedTarget::Dsn(raw))
        }
        Some("config") => {
            let v = cfg_val.ok_or_else(|| MigrateOpError::invalid_param("missing DbConfig"))?;
            let mut json = ZeroizeJson(js_config_to_json(ctx, &v, 0)?);
            let raw = Zeroizing::new(
                serde_json::to_string(&json.0)
                    .map_err(|_| MigrateOpError::config("DbConfig could not be serialized"))?,
            );
            zeroize_json_value(&mut json.0);
            if raw.len() > MAX_CONFIG_JSON_LEN {
                return Err(MigrateOpError::config("DbConfig exceeds 64 KiB limit"));
            }
            let normalized = normalize_config_json(&raw)?;
            let cfg = DbConfig::from_json(&normalized).map_err(MigrateError::from)?;
            Ok(DecodedTarget::Config(cfg))
        }
        _ => Err(MigrateOpError::invalid_param(
            "target must be a Database handle, DbConfig object, or DSN string",
        )),
    }
}

enum ResolvedTarget {
    OpenDb(Arc<Db>),
    Config(DbConfig),
}

impl ResolvedTarget {
    fn driver(&self) -> Driver {
        match self {
            Self::OpenDb(db) => db.driver(),
            Self::Config(cfg) => cfg.driver(),
        }
    }

    fn as_migration_target(&self) -> MigrationTarget<'_> {
        match self {
            Self::OpenDb(db) => MigrationTarget::Db(db.as_ref()),
            Self::Config(cfg) => MigrationTarget::Config(cfg),
        }
    }
}

fn resolve_target(
    env: &DbEnv,
    decoded: DecodedTarget,
    subject: &str,
    write: bool,
) -> Result<ResolvedTarget, TargetParseError> {
    match decoded {
        DecodedTarget::Handle(rid) => Ok(ResolvedTarget::OpenDb(env.get_db(rid)?)),
        DecodedTarget::Dsn(dsn) => {
            let cfg = parse_dsn(&dsn).map_err(|e| MigrateOpError::config(e.detail()))?;
            check_db_config_policy(&env.policy, &cfg, subject, write)
                .map_err(TargetParseError::Policy)?;
            Ok(ResolvedTarget::Config(cfg))
        }
        DecodedTarget::Config(cfg) => {
            check_db_config_policy(&env.policy, &cfg, subject, write)
                .map_err(TargetParseError::Policy)?;
            Ok(ResolvedTarget::Config(cfg))
        }
    }
}

fn decode_bindings<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
) -> Result<BTreeMap<String, String>, MigrateOpError> {
    let entries = own_plain(ctx, value, "bindings must be a plain object")?;
    if entries.len() > MAX_BINDINGS {
        return Err(MigrateOpError::invalid_param(
            "bindings exceeds 256 entry limit",
        ));
    }
    let mut out = BTreeMap::new();
    for (k, v) in entries {
        if !v.is_undefined() {
            out.insert(
                k,
                read_string(&v, "binding target identifier must be a string")?,
            );
        }
    }
    Ok(out)
}

fn decode_managed_objects<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
) -> Result<Vec<String>, MigrateOpError> {
    if value.is_proxy() || !value.is_array() {
        return Err(MigrateOpError::invalid_param(
            "managedObjects must be an array of strings",
        ));
    }
    let arr = value.clone().into_array().ok_or_else(|| {
        MigrateOpError::invalid_param("managedObjects must be an array of strings")
    })?;
    if arr.len() > MAX_MANAGED_OBJECTS {
        return Err(MigrateOpError::invalid_param(
            "managedObjects exceeds 1,024 entry limit",
        ));
    }
    let len_u32 = u32::try_from(arr.len())
        .map_err(|_| MigrateOpError::invalid_param("managedObjects exceeds 1,024 entry limit"))?;
    let mut out = Vec::with_capacity(arr.len());
    for idx in 0..len_u32 {
        let item = own_array_element(ctx, &arr, idx)?;
        out.push(read_string(
            &item,
            "managedObjects entries must be strings",
        )?);
    }
    Ok(out)
}

fn decode_loaded_migration<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
) -> Result<MigrationDef, MigrateOpError> {
    let entries = own_plain(ctx, value, "LoadedMigration entry must be a plain object")?;
    let mut version: Option<u64> = None;
    let mut name: Option<String> = None;
    let mut up_sql: Option<String> = None;
    let mut down_sql: Option<String> = None;
    let mut checksum: Option<String> = None;
    let mut has_down: Option<bool> = None;
    let mut baseline = false;
    let mut format = MigrationFormat::Paired;
    let mut bound_driver: Option<Driver> = None;

    for (k, v) in entries {
        match k.as_str() {
            "version" => {
                version = Some(read_u64_range(
                    ctx,
                    &v,
                    1,
                    i64::MAX as u64,
                    "migration version must be an integer in 1..=i64::MAX",
                )?);
            }
            "name" => name = Some(read_string(&v, "migration name must be a string")?),
            "upSql" => up_sql = Some(read_migration_sql(&v, "upSql must be a string")?),
            "downSql" if !v.is_null() && !v.is_undefined() => {
                down_sql = Some(read_migration_sql(&v, "downSql must be a string or null")?);
            }
            "checksum" if !v.is_undefined() => {
                checksum = Some(read_string(&v, "checksum must be a string")?);
            }
            "hasDown" if !v.is_undefined() => {
                has_down = Some(read_bool(&v, "hasDown must be a boolean")?);
            }
            "baseline" if !v.is_undefined() => {
                baseline = read_bool(&v, "baseline must be a boolean")?;
            }
            "format" if !v.is_undefined() => {
                format = match read_string(&v, "format must be 'paired' or 'single'")?.as_str() {
                    "paired" => MigrationFormat::Paired,
                    "single" => MigrationFormat::SingleFile,
                    _ => {
                        return Err(MigrateOpError::invalid_param(
                            "format must be 'paired' or 'single'",
                        ));
                    }
                };
            }
            "boundDriver" if !v.is_null() && !v.is_undefined() => {
                bound_driver = Some(parse_driver_str(&read_string(
                    &v,
                    "boundDriver must be a valid dialect or null",
                )?)?);
            }
            "downSql" | "checksum" | "hasDown" | "baseline" | "format" | "boundDriver" => {}
            _ => {
                return Err(MigrateOpError::invalid_param(
                    "LoadedMigration contains an unknown property",
                ));
            }
        }
    }

    let version =
        version.ok_or_else(|| MigrateOpError::invalid_param("LoadedMigration requires version"))?;
    let name =
        name.ok_or_else(|| MigrateOpError::invalid_param("LoadedMigration requires name"))?;
    let up_sql =
        up_sql.ok_or_else(|| MigrateOpError::invalid_param("LoadedMigration requires upSql"))?;
    if let Some(hd) = has_down
        && hd != down_sql.is_some()
    {
        return Err(MigrateOpError::invalid_param(
            "LoadedMigration hasDown disagrees with downSql",
        ));
    }
    Ok(MigrationDef {
        version,
        name,
        up_sql,
        down_sql,
        checksum: checksum.unwrap_or_default(),
        baseline,
        format,
        bound_driver,
    })
}

enum DecodedSource {
    Dir(PathBuf),
    Loaded(Vec<MigrationDef>),
}

fn decode_dir(value: &Value<'_>, root: &Path) -> Result<PathBuf, MigrateOpError> {
    let raw = read_string(value, "migrations directory must be a string")?;
    if raw.is_empty() || raw.contains('\0') {
        return Err(MigrateOpError::invalid_param(
            "migrations directory must be a non-empty string without NUL",
        ));
    }
    let p = PathBuf::from(raw);
    Ok(if p.is_absolute() { p } else { root.join(p) })
}

fn decode_source<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
    root: &Path,
) -> Result<DecodedSource, MigrateOpError> {
    if value.is_proxy() {
        return Err(MigrateOpError::invalid_param(
            "migrations must not be a Proxy",
        ));
    }
    if value.is_string() {
        return Ok(DecodedSource::Dir(decode_dir(value, root)?));
    }
    if value.is_array() {
        let arr = value.clone().into_array().ok_or_else(|| {
            MigrateOpError::invalid_param("migrations must be a directory string or array")
        })?;
        if arr.len() > MAX_MIGRATION_FILES {
            return Err(MigrateOpError::invalid_param(
                "migrations array exceeds 1,024 entry limit",
            ));
        }
        let len_u32 = u32::try_from(arr.len()).map_err(|_| {
            MigrateOpError::invalid_param("migrations array exceeds 1,024 entry limit")
        })?;
        let mut defs = Vec::with_capacity(arr.len());
        let mut total_bytes = 0usize;
        for idx in 0..len_u32 {
            let item = own_array_element(ctx, &arr, idx)?;
            let def = decode_loaded_migration(ctx, &item)?;
            let entry_bytes = def
                .up_sql
                .len()
                .checked_add(def.down_sql.as_ref().map_or(0, String::len))
                .ok_or_else(|| {
                    MigrateOpError::invalid_migration("migrations exceed 32 MiB aggregate limit")
                })?;
            total_bytes = total_bytes
                .checked_add(entry_bytes)
                .filter(|&n| n <= MAX_TOTAL_MIGRATION_BYTES)
                .ok_or_else(|| {
                    MigrateOpError::invalid_migration("migrations exceed 32 MiB aggregate limit")
                })?;
            defs.push(def);
        }
        return Ok(DecodedSource::Loaded(defs));
    }
    Err(MigrateOpError::invalid_param(
        "migrations must be a directory path string or LoadedMigration[]",
    ))
}

fn decode_load_opts<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
) -> Result<LoadOptions, MigrateOpError> {
    if value.is_undefined() || value.is_null() {
        return Ok(LoadOptions::default());
    }
    let entries = own_plain(ctx, value, "loadMigrations options must be a plain object")?;
    let mut opts = LoadOptions::default();
    for (k, v) in entries {
        if v.is_undefined() {
            continue;
        }
        match k.as_str() {
            "bindings" => opts.bindings = decode_bindings(ctx, &v)?,
            "baselineVersion" if !v.is_null() => {
                opts.baseline_version = Some(read_u64_range(
                    ctx,
                    &v,
                    1,
                    i64::MAX as u64,
                    "baselineVersion must be an integer >= 1",
                )?);
            }
            "dialect" if !v.is_null() => {
                opts.dialect = Some(parse_driver_str(&read_string(
                    &v,
                    "dialect must be a string",
                )?)?);
            }
            "baselineVersion" | "dialect" => {}
            _ => {
                return Err(MigrateOpError::invalid_param(
                    "loadMigrations options contains an unknown property",
                ));
            }
        }
    }
    Ok(opts)
}

fn apply_common_opt<'js>(
    ctx: &Ctx<'js>,
    opts: &mut MigrateOptions,
    key: &str,
    val: &Value<'js>,
) -> Result<bool, MigrateOpError> {
    match key {
        "table" => opts.table = read_string(val, "table must be a string")?,
        "schema" => {
            if !val.is_null() {
                opts.schema = Some(read_string(val, "schema must be a string")?);
            }
        }
        "module" => opts.module = read_string(val, "module must be a string")?,
        "lockTimeoutMs" => {
            opts.lock_timeout_ms = read_u64_range(
                ctx,
                val,
                1,
                u64::try_from(i32::MAX).unwrap_or(0),
                "lockTimeoutMs must be an integer in 1..=i32::MAX",
            )?;
        }
        "managedObjects" => opts.managed_objects = decode_managed_objects(ctx, val)?,
        "bindings" => opts.bindings = decode_bindings(ctx, val)?,
        "baselineVersion" => {
            if !val.is_null() {
                opts.baseline_version = Some(read_u64_range(
                    ctx,
                    val,
                    1,
                    i64::MAX as u64,
                    "baselineVersion must be an integer >= 1",
                )?);
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}

fn decode_migrate_opts<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
) -> Result<MigrateOptions, MigrateOpError> {
    if value.is_undefined() || value.is_null() {
        return Ok(MigrateOptions::default());
    }
    let mut opts = MigrateOptions::default();
    for (k, v) in own_plain(ctx, value, "migration options must be a plain object")? {
        if !v.is_undefined() && !apply_common_opt(ctx, &mut opts, &k, &v)? {
            return Err(MigrateOpError::invalid_param(
                "migration options contains an unknown property",
            ));
        }
    }
    Ok(opts)
}

fn decode_plan_opts<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
) -> Result<PlanOptions, MigrateOpError> {
    if value.is_undefined() || value.is_null() {
        return Ok(PlanOptions::default());
    }
    let mut opts = PlanOptions::default();
    for (k, v) in own_plain(ctx, value, "plan options must be a plain object")? {
        if v.is_undefined() || apply_common_opt(ctx, &mut opts.common, &k, &v)? {
            continue;
        }
        match k.as_str() {
            "direction" => {
                opts.direction = match read_string(&v, "direction must be 'up' or 'down'")?.as_str()
                {
                    "up" => PlanDirection::Up,
                    "down" => PlanDirection::Down,
                    _ => {
                        return Err(MigrateOpError::invalid_param(
                            "direction must be 'up' or 'down'",
                        ));
                    }
                };
            }
            "step" => {
                let s = read_u64_range(
                    ctx,
                    &v,
                    1,
                    u64::try_from(MAX_MIGRATION_FILES).unwrap_or(0),
                    "step must be an integer >= 1",
                )?;
                opts.step = usize::try_from(s).ok();
            }
            "to" => {
                opts.to = Some(read_u64_range(
                    ctx,
                    &v,
                    0,
                    i64::MAX as u64,
                    "to must be a non-negative integer version",
                )?);
            }
            _ => {
                return Err(MigrateOpError::invalid_param(
                    "plan options contains an unknown property",
                ));
            }
        }
    }
    Ok(opts)
}

fn decode_step_to<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
    min_to: u64,
    allow_up: bool,
) -> Result<(Option<usize>, Option<u64>, MigrateOptions), MigrateOpError> {
    if value.is_undefined() || value.is_null() {
        return Ok((None, None, MigrateOptions::default()));
    }
    let label = if allow_up {
        "up options"
    } else {
        "down options"
    };
    let msg = if allow_up {
        "up options must be a plain object"
    } else {
        "down options must be a plain object"
    };
    let mut step = None;
    let mut to = None;
    let mut common = MigrateOptions::default();
    for (k, v) in own_plain(ctx, value, msg)? {
        if v.is_undefined() || apply_common_opt(ctx, &mut common, &k, &v)? {
            continue;
        }
        match k.as_str() {
            "step" => {
                let s = read_u64_range(
                    ctx,
                    &v,
                    1,
                    u64::try_from(MAX_MIGRATION_FILES).unwrap_or(0),
                    "step must be an integer >= 1",
                )?;
                step = usize::try_from(s).ok();
            }
            "to" => {
                to = Some(read_u64_range(
                    ctx,
                    &v,
                    min_to,
                    i64::MAX as u64,
                    if min_to == 0 {
                        "to must be a non-negative integer version"
                    } else {
                        "to must be an integer >= 1"
                    },
                )?);
            }
            _ => {
                let _ = label;
                return Err(MigrateOpError::invalid_param(if allow_up {
                    "up options contains an unknown property"
                } else {
                    "down options contains an unknown property"
                }));
            }
        }
    }
    Ok((step, to, common))
}

struct DecodedReconcile {
    source: DecodedSource,
    outcome: ReconcileOutcome,
    common: MigrateOptions,
}

fn decode_reconcile_opts<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
    root: &Path,
) -> Result<DecodedReconcile, MigrateOpError> {
    let mut source = None;
    let mut outcome = None;
    let mut common = MigrateOptions::default();
    for (k, v) in own_plain(ctx, value, "reconcile options must be a plain object")? {
        if v.is_undefined() || apply_common_opt(ctx, &mut common, &k, &v)? {
            continue;
        }
        match k.as_str() {
            "migrations" => source = Some(decode_source(ctx, &v, root)?),
            "outcome" => {
                outcome = Some(
                    match read_string(&v, "outcome must be 'applied' or 'reverted'")?.as_str() {
                        "applied" => ReconcileOutcome::Applied,
                        "reverted" | "notApplied" => ReconcileOutcome::Reverted,
                        _ => {
                            return Err(MigrateOpError::invalid_param(
                                "outcome must be 'applied' or 'reverted'",
                            ));
                        }
                    },
                );
            }
            _ => {
                return Err(MigrateOpError::invalid_param(
                    "reconcile options contains an unknown property",
                ));
            }
        }
    }
    Ok(DecodedReconcile {
        source: source
            .ok_or_else(|| MigrateOpError::invalid_param("reconcile requires `migrations`"))?,
        outcome: outcome
            .ok_or_else(|| MigrateOpError::invalid_param("reconcile requires `outcome`"))?,
        common,
    })
}

enum DecodedBaseline {
    File(PathBuf),
    Loaded(MigrationDef),
}

struct DecodedFlatten {
    legacy: DecodedSource,
    legacy_max_version: Option<u64>,
    baseline: DecodedBaseline,
    common: MigrateOptions,
}

fn decode_flatten_opts<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
    root: &Path,
) -> Result<DecodedFlatten, MigrateOpError> {
    let mut legacy = None;
    let mut legacy_max_version = None;
    let mut baseline = None;
    let mut common = MigrateOptions::default();
    for (k, v) in own_plain(ctx, value, "flatten options must be a plain object")? {
        if v.is_undefined() || apply_common_opt(ctx, &mut common, &k, &v)? {
            continue;
        }
        match k.as_str() {
            "migrations" | "legacy" => {
                if legacy.is_some() {
                    return Err(MigrateOpError::invalid_param(
                        "cannot specify both `migrations` and `legacy`",
                    ));
                }
                legacy = Some(decode_source(ctx, &v, root)?);
            }
            "legacyMaxVersion" if !v.is_null() => {
                legacy_max_version = Some(read_u64_range(
                    ctx,
                    &v,
                    1,
                    i64::MAX as u64,
                    "legacyMaxVersion must be an integer >= 1",
                )?);
            }
            "legacyMaxVersion" => {}
            "baseline" => {
                if v.is_string() {
                    baseline = Some(DecodedBaseline::File(decode_dir(&v, root)?));
                } else {
                    baseline = Some(DecodedBaseline::Loaded(decode_loaded_migration(ctx, &v)?));
                }
            }
            _ => {
                return Err(MigrateOpError::invalid_param(
                    "flatten options contains an unknown property",
                ));
            }
        }
    }
    Ok(DecodedFlatten {
        legacy: legacy.ok_or_else(|| {
            MigrateOpError::invalid_param("flatten requires `migrations` (or `legacy`)")
        })?,
        legacy_max_version,
        baseline: baseline
            .ok_or_else(|| MigrateOpError::invalid_param("flatten requires `baseline`"))?,
        common,
    })
}

async fn prepare_migrations_nonblocking(
    source: DecodedSource,
    bindings: BTreeMap<String, String>,
    baseline_version: Option<u64>,
    driver: Option<Driver>,
) -> Result<PreparedMigrations, MigrateOpError> {
    let joined = tokio::task::spawn_blocking(move || match source {
        DecodedSource::Dir(dir) => prepare_migrations(
            MigrationSource::Dir(&dir),
            &bindings,
            baseline_version,
            driver,
        ),
        DecodedSource::Loaded(defs) => prepare_migrations(
            MigrationSource::Loaded(&defs),
            &bindings,
            baseline_version,
            driver,
        ),
    })
    .await;
    match joined {
        Ok(Ok(prepared)) => Ok(prepared),
        Ok(Err(err)) => Err(err.into()),
        Err(_) => Err(MigrateOpError::config("migration preparation task failed")),
    }
}

async fn prepare_flatten_inputs_nonblocking(
    baseline: DecodedBaseline,
    legacy: DecodedSource,
    legacy_max_version: Option<u64>,
    bindings: BTreeMap<String, String>,
    driver: Driver,
) -> Result<(PreparedMigrations, PreparedFlattenBaseline), MigrateOpError> {
    let joined = tokio::task::spawn_blocking(move || {
        let base_src = match &baseline {
            DecodedBaseline::File(path) => FlattenBaseline::File(path),
            DecodedBaseline::Loaded(def) => FlattenBaseline::Loaded(def),
        };
        let legacy_src = match &legacy {
            DecodedSource::Dir(dir) => MigrationSource::Dir(dir),
            DecodedSource::Loaded(defs) => MigrationSource::Loaded(defs),
        };
        prepare_flatten_inputs(legacy_src, legacy_max_version, base_src, &bindings, driver)
    })
    .await;
    match joined {
        Ok(Ok(pair)) => Ok(pair),
        Ok(Err(err)) => Err(err.into()),
        Err(_) => Err(MigrateOpError::config(
            "migration flatten preparation task failed",
        )),
    }
}

enum MigrateOpOutcome {
    Unit,
    Loaded(Vec<MigrationDef>),
    Status(MigrationStatus),
    Plan(MigrationPlan),
    Apply(MigrationApplyResult),
    Verify(MigrationVerifyResult),
    Err(MigrateOpError),
}

fn set_u64<'js>(ctx: &Ctx<'js>, object: &Object<'js>, name: &str, value: u64) -> QjsResult<()> {
    let val = u64_to_js(ctx, value)?;
    set(ctx, object, name, val)
}

fn set_migrate_failure<'js>(
    ctx: &Ctx<'js>,
    object: &Object<'js>,
    err: MigrateOpError,
) -> QjsResult<()> {
    set(ctx, object, "ok", Value::new_bool(ctx.clone(), false))?;
    set_string(ctx, object, "name", "DbError")?;
    set_string(ctx, object, "code", err.code)?;
    set_string(ctx, object, "message", err.message)?;
    if let Some(kind) = err.database_kind {
        set_string(ctx, object, "databaseKind", kind)?;
    }
    Ok(())
}

impl MigrateOpOutcome {
    fn into_js_value<'js>(self, ctx: &Ctx<'js>) -> QjsResult<Value<'js>> {
        let obj = null_proto_response(ctx)?;
        match self {
            Self::Unit => set(ctx, &obj, "ok", Value::new_bool(ctx.clone(), true))?,
            Self::Loaded(defs) => encode_loaded_defs(ctx, &obj, defs)?,
            Self::Status(st) => encode_status(ctx, &obj, st)?,
            Self::Plan(p) => encode_plan(ctx, &obj, p)?,
            Self::Apply(res) => encode_apply(ctx, &obj, res)?,
            Self::Verify(v) => encode_verify(ctx, &obj, &v)?,
            Self::Err(err) => set_migrate_failure(ctx, &obj, err)?,
        }
        Ok(obj.into_value())
    }
}

fn encode_loaded_defs<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    defs: Vec<MigrationDef>,
) -> QjsResult<()> {
    let arr = Array::new(ctx.clone())?;
    for (idx, d) in defs.into_iter().enumerate() {
        let item = Object::new(ctx.clone())?;
        set_u64(ctx, &item, "version", d.version)?;
        set_string(ctx, &item, "name", &d.name)?;
        set_string(ctx, &item, "checksum", &d.checksum)?;
        set(
            ctx,
            &item,
            "hasDown",
            Value::new_bool(ctx.clone(), d.has_down()),
        )?;
        set(
            ctx,
            &item,
            "baseline",
            Value::new_bool(ctx.clone(), d.baseline),
        )?;
        set_string(
            ctx,
            &item,
            "format",
            match d.format {
                MigrationFormat::Paired => "paired",
                MigrationFormat::SingleFile => "single",
            },
        )?;
        set_string(ctx, &item, "upSql", &d.up_sql)?;
        match &d.down_sql {
            Some(down) => set_string(ctx, &item, "downSql", down)?,
            None => set(ctx, &item, "downSql", Value::new_null(ctx.clone()))?,
        }
        match d.bound_driver {
            Some(drv) => set_string(ctx, &item, "boundDriver", drv.as_str())?,
            None => set(ctx, &item, "boundDriver", Value::new_null(ctx.clone()))?,
        }
        arr.set(idx, item)?;
    }
    set(ctx, obj, "ok", Value::new_bool(ctx.clone(), true))?;
    set(ctx, obj, "value", arr.into_value())
}

fn encode_status<'js>(ctx: &Ctx<'js>, obj: &Object<'js>, st: MigrationStatus) -> QjsResult<()> {
    let val = Object::new(ctx.clone())?;
    set_string(ctx, &val, "driver", st.driver.as_str())?;
    set_string(ctx, &val, "module", &st.module)?;
    set_string(ctx, &val, "table", &st.table)?;
    set(
        ctx,
        &val,
        "initialized",
        Value::new_bool(ctx.clone(), st.initialized),
    )?;
    set(
        ctx,
        &val,
        "healthy",
        Value::new_bool(ctx.clone(), st.healthy),
    )?;
    match st.current_version {
        Some(v) => set_u64(ctx, &val, "currentVersion", v)?,
        None => set(ctx, &val, "currentVersion", Value::new_null(ctx.clone()))?,
    }
    set_string(ctx, &val, "bindingFingerprint", &st.binding_fingerprint)?;
    let applied_arr = Array::new(ctx.clone())?;
    for (idx, a) in st.applied.into_iter().enumerate() {
        let entry = Object::new(ctx.clone())?;
        set_u64(ctx, &entry, "version", a.version)?;
        match &a.name {
            Some(n) => set_string(ctx, &entry, "name", n)?,
            None => set(ctx, &entry, "name", Value::new_null(ctx.clone()))?,
        }
        set_string(ctx, &entry, "checksum", &a.checksum)?;
        applied_arr.set(idx, entry)?;
    }
    set(ctx, &val, "applied", applied_arr.into_value())?;
    let pending_arr = Array::new(ctx.clone())?;
    for (idx, p) in st.pending.into_iter().enumerate() {
        let entry = Object::new(ctx.clone())?;
        set_u64(ctx, &entry, "version", p.version)?;
        set_string(ctx, &entry, "name", &p.name)?;
        set_string(ctx, &entry, "checksum", &p.checksum)?;
        set(
            ctx,
            &entry,
            "hasDown",
            Value::new_bool(ctx.clone(), p.has_down),
        )?;
        set(
            ctx,
            &entry,
            "baseline",
            Value::new_bool(ctx.clone(), p.baseline),
        )?;
        pending_arr.set(idx, entry)?;
    }
    set(ctx, &val, "pending", pending_arr.into_value())?;
    match st.drift {
        Some(d) => {
            let d_obj = Object::new(ctx.clone())?;
            set_string(ctx, &d_obj, "kind", d.kind)?;
            set_string(ctx, &d_obj, "message", d.message)?;
            set(ctx, &val, "drift", d_obj.into_value())?;
        }
        None => set(ctx, &val, "drift", Value::new_null(ctx.clone()))?,
    }
    match st.dirty {
        Some(d) => {
            let d_obj = Object::new(ctx.clone())?;
            set_string(ctx, &d_obj, "direction", d.direction.as_str())?;
            set_string(ctx, &d_obj, "stage", d.stage)?;
            set_u64(ctx, &d_obj, "version", d.version)?;
            set_string(ctx, &d_obj, "checksum", &d.checksum)?;
            set(ctx, &val, "dirty", d_obj.into_value())?;
        }
        None => set(ctx, &val, "dirty", Value::new_null(ctx.clone()))?,
    }
    set(ctx, obj, "ok", Value::new_bool(ctx.clone(), true))?;
    set(ctx, obj, "value", val.into_value())
}

fn encode_plan<'js>(ctx: &Ctx<'js>, obj: &Object<'js>, p: MigrationPlan) -> QjsResult<()> {
    let val = Object::new(ctx.clone())?;
    set_string(ctx, &val, "driver", p.driver.as_str())?;
    set_string(ctx, &val, "direction", p.direction.as_str())?;
    match p.current_version {
        Some(v) => set_u64(ctx, &val, "currentVersion", v)?,
        None => set(ctx, &val, "currentVersion", Value::new_null(ctx.clone()))?,
    }
    match p.target_version {
        Some(v) => set_u64(ctx, &val, "targetVersion", v)?,
        None => set(ctx, &val, "targetVersion", Value::new_null(ctx.clone()))?,
    }
    let steps_arr = Array::new(ctx.clone())?;
    for (idx, s) in p.steps.into_iter().enumerate() {
        let step = Object::new(ctx.clone())?;
        set_u64(ctx, &step, "version", s.version)?;
        set_string(ctx, &step, "name", &s.name)?;
        set_string(ctx, &step, "checksum", &s.checksum)?;
        set_string(ctx, &step, "sql", &s.sql)?;
        if let Some(batches) = s.batches {
            let b_arr = Array::new(ctx.clone())?;
            for (b_idx, b) in batches.into_iter().enumerate() {
                b_arr.set(b_idx, b)?;
            }
            set(ctx, &step, "batches", b_arr.into_value())?;
        }
        steps_arr.set(idx, step)?;
    }
    set(ctx, &val, "steps", steps_arr.into_value())?;
    set(ctx, obj, "ok", Value::new_bool(ctx.clone(), true))?;
    set(ctx, obj, "value", val.into_value())
}

fn encode_apply<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    res: MigrationApplyResult,
) -> QjsResult<()> {
    let val = Object::new(ctx.clone())?;
    set_string(ctx, &val, "driver", res.driver.as_str())?;
    set_string(ctx, &val, "direction", res.direction.as_str())?;
    let applied_arr = Array::new(ctx.clone())?;
    for (idx, a) in res.applied.into_iter().enumerate() {
        let entry = Object::new(ctx.clone())?;
        set_u64(ctx, &entry, "version", a.version)?;
        set_string(ctx, &entry, "name", &a.name)?;
        set_string(ctx, &entry, "checksum", &a.checksum)?;
        applied_arr.set(idx, entry)?;
    }
    set(ctx, &val, "applied", applied_arr.into_value())?;
    match res.current_version {
        Some(v) => set_u64(ctx, &val, "currentVersion", v)?,
        None => set(ctx, &val, "currentVersion", Value::new_null(ctx.clone()))?,
    }
    set_u64(ctx, &val, "appliedCount", res.applied_count as u64)?;
    set(ctx, obj, "ok", Value::new_bool(ctx.clone(), true))?;
    set(ctx, obj, "value", val.into_value())
}

fn encode_verify<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    v: &MigrationVerifyResult,
) -> QjsResult<()> {
    let val = Object::new(ctx.clone())?;
    set(ctx, &val, "valid", Value::new_bool(ctx.clone(), v.valid))?;
    match v.driver {
        Some(d) => set_string(ctx, &val, "driver", d.as_str())?,
        None => set(ctx, &val, "driver", Value::new_null(ctx.clone()))?,
    }
    set_u64(ctx, &val, "localCount", v.local_count as u64)?;
    set_u64(ctx, &val, "appliedCount", v.applied_count as u64)?;
    set_u64(ctx, &val, "pendingCount", v.pending_count as u64)?;
    set_string(ctx, &val, "bindingFingerprint", &v.binding_fingerprint)?;
    set(ctx, obj, "ok", Value::new_bool(ctx.clone(), true))?;
    set(ctx, obj, "value", val.into_value())
}

fn immediate_err<'js>(ctx: &Ctx<'js>, err: MigrateOpError) -> QjsResult<Value<'js>> {
    let val = MigrateOpOutcome::Err(err).into_js_value(ctx)?;
    resolved_promise(ctx, val)
}

fn handle_target_err<'js>(ctx: &Ctx<'js>, err: TargetParseError) -> QjsResult<Value<'js>> {
    match err {
        TargetParseError::Migrate(m) => immediate_err(ctx, m),
        TargetParseError::Policy(diag) => {
            Err(crate::host::throw_js_error(ctx, &diag.code, &diag.message))
        }
    }
}

fn spawn_migrate<'js, F>(ctx: &Ctx<'js>, env: &DbEnv, fut: F) -> QjsResult<Value<'js>>
where
    F: std::future::Future<Output = MigrateOpOutcome> + Send + 'static,
{
    env.reactor
        .spawn_db_op(ctx, |_handle| fut, |ctx, out| out.into_js_value(ctx))
}

pub(super) fn register_ops<'js>(ctx: &Ctx<'js>, ops: &Object<'js>, env: &DbEnv) -> QjsResult<()> {
    macro_rules! reg {
        ($name:expr, $closure:expr) => {{
            let e = env.clone();
            ops.set(
                $name,
                Function::new(ctx.clone(), move |ctx, a, b, c| $closure(&ctx, &e, a, b, c))?,
            )?;
        }};
    }
    let e_load = env.clone();
    ops.set(
        "op_vael_db_migrate_load",
        Function::new(ctx.clone(), move |ctx, d, o| op_load(&ctx, &e_load, d, o))?,
    )?;
    reg!("op_vael_db_migrate_status", op_status);
    reg!("op_vael_db_migrate_plan", op_plan);
    reg!("op_vael_db_migrate_up", op_up);
    reg!("op_vael_db_migrate_down", op_down);
    reg!("op_vael_db_migrate_verify", op_verify);
    let e_rec = env.clone();
    ops.set(
        "op_vael_db_migrate_reconcile",
        Function::new(ctx.clone(), move |ctx, t, o| {
            op_reconcile(&ctx, &e_rec, t, o)
        })?,
    )?;
    let e_flat = env.clone();
    ops.set(
        "op_vael_db_migrate_flatten",
        Function::new(ctx.clone(), move |ctx, t, o| {
            op_flatten(&ctx, &e_flat, t, o)
        })?,
    )?;
    Ok(())
}

fn op_load<'js>(
    ctx: &Ctx<'js>,
    env: &DbEnv,
    dir: Opt<Value<'js>>,
    opts: Opt<Value<'js>>,
) -> QjsResult<Value<'js>> {
    let dir = match decode_dir(
        &dir.0.unwrap_or_else(|| Value::new_undefined(ctx.clone())),
        &env.project_root,
    ) {
        Ok(d) => d,
        Err(e) => return immediate_err(ctx, e),
    };
    let opts = match decode_load_opts(
        ctx,
        &opts.0.unwrap_or_else(|| Value::new_undefined(ctx.clone())),
    ) {
        Ok(o) => o,
        Err(e) => return immediate_err(ctx, e),
    };
    spawn_migrate(ctx, env, async move {
        match tokio::task::spawn_blocking(move || load_migrations_dir(&dir, &opts)).await {
            Ok(Ok(defs)) => MigrateOpOutcome::Loaded(defs),
            Ok(Err(err)) => MigrateOpOutcome::Err(err.into()),
            Err(_) => MigrateOpOutcome::Err(MigrateOpError::config(
                "migration directory loading task failed",
            )),
        }
    })
}

fn op_status<'js>(
    ctx: &Ctx<'js>,
    env: &DbEnv,
    target: Opt<Value<'js>>,
    source: Opt<Value<'js>>,
    opts: Opt<Value<'js>>,
) -> QjsResult<Value<'js>> {
    let decoded = match decode_target(
        ctx,
        &target
            .0
            .unwrap_or_else(|| Value::new_undefined(ctx.clone())),
    ) {
        Ok(t) => t,
        Err(e) => return immediate_err(ctx, e),
    };
    let resolved = match resolve_target(env, decoded, "vael:db/migrate.status", false) {
        Ok(r) => r,
        Err(e) => return handle_target_err(ctx, e),
    };
    let source = match decode_source(
        ctx,
        &source
            .0
            .unwrap_or_else(|| Value::new_undefined(ctx.clone())),
        &env.project_root,
    ) {
        Ok(s) => s,
        Err(e) => return immediate_err(ctx, e),
    };
    let opts = match decode_migrate_opts(
        ctx,
        &opts.0.unwrap_or_else(|| Value::new_undefined(ctx.clone())),
    ) {
        Ok(o) => o,
        Err(e) => return immediate_err(ctx, e),
    };
    spawn_migrate(ctx, env, async move {
        let prepared = match prepare_migrations_nonblocking(
            source,
            opts.bindings.clone(),
            opts.baseline_version,
            Some(resolved.driver()),
        )
        .await
        {
            Ok(p) => p,
            Err(e) => return MigrateOpOutcome::Err(e),
        };
        match status(
            resolved.as_migration_target(),
            MigrationSource::Prepared(&prepared),
            &opts,
        )
        .await
        {
            Ok(st) => MigrateOpOutcome::Status(st),
            Err(e) => MigrateOpOutcome::Err(e.into()),
        }
    })
}

fn op_plan<'js>(
    ctx: &Ctx<'js>,
    env: &DbEnv,
    target: Opt<Value<'js>>,
    source: Opt<Value<'js>>,
    opts: Opt<Value<'js>>,
) -> QjsResult<Value<'js>> {
    let decoded = match decode_target(
        ctx,
        &target
            .0
            .unwrap_or_else(|| Value::new_undefined(ctx.clone())),
    ) {
        Ok(t) => t,
        Err(e) => return immediate_err(ctx, e),
    };
    let resolved = match resolve_target(env, decoded, "vael:db/migrate.plan", false) {
        Ok(r) => r,
        Err(e) => return handle_target_err(ctx, e),
    };
    let source = match decode_source(
        ctx,
        &source
            .0
            .unwrap_or_else(|| Value::new_undefined(ctx.clone())),
        &env.project_root,
    ) {
        Ok(s) => s,
        Err(e) => return immediate_err(ctx, e),
    };
    let opts = match decode_plan_opts(
        ctx,
        &opts.0.unwrap_or_else(|| Value::new_undefined(ctx.clone())),
    ) {
        Ok(o) => o,
        Err(e) => return immediate_err(ctx, e),
    };
    spawn_migrate(ctx, env, async move {
        let prepared = match prepare_migrations_nonblocking(
            source,
            opts.common.bindings.clone(),
            opts.common.baseline_version,
            Some(resolved.driver()),
        )
        .await
        {
            Ok(p) => p,
            Err(e) => return MigrateOpOutcome::Err(e),
        };
        match plan(
            resolved.as_migration_target(),
            MigrationSource::Prepared(&prepared),
            &opts,
        )
        .await
        {
            Ok(p) => MigrateOpOutcome::Plan(p),
            Err(e) => MigrateOpOutcome::Err(e.into()),
        }
    })
}

fn op_up<'js>(
    ctx: &Ctx<'js>,
    env: &DbEnv,
    target: Opt<Value<'js>>,
    source: Opt<Value<'js>>,
    opts: Opt<Value<'js>>,
) -> QjsResult<Value<'js>> {
    let decoded = match decode_target(
        ctx,
        &target
            .0
            .unwrap_or_else(|| Value::new_undefined(ctx.clone())),
    ) {
        Ok(t) => t,
        Err(e) => return immediate_err(ctx, e),
    };
    let resolved = match resolve_target(env, decoded, "vael:db/migrate.up", true) {
        Ok(r) => r,
        Err(e) => return handle_target_err(ctx, e),
    };
    let source = match decode_source(
        ctx,
        &source
            .0
            .unwrap_or_else(|| Value::new_undefined(ctx.clone())),
        &env.project_root,
    ) {
        Ok(s) => s,
        Err(e) => return immediate_err(ctx, e),
    };
    let (step, to, common) = match decode_step_to(
        ctx,
        &opts.0.unwrap_or_else(|| Value::new_undefined(ctx.clone())),
        1,
        true,
    ) {
        Ok(o) => o,
        Err(e) => return immediate_err(ctx, e),
    };
    let up_opts = UpOptions { step, to, common };
    spawn_migrate(ctx, env, async move {
        let prepared = match prepare_migrations_nonblocking(
            source,
            up_opts.common.bindings.clone(),
            up_opts.common.baseline_version,
            Some(resolved.driver()),
        )
        .await
        {
            Ok(p) => p,
            Err(e) => return MigrateOpOutcome::Err(e),
        };
        match up(
            resolved.as_migration_target(),
            MigrationSource::Prepared(&prepared),
            &up_opts,
        )
        .await
        {
            Ok(res) => MigrateOpOutcome::Apply(res),
            Err(e) => MigrateOpOutcome::Err(e.into()),
        }
    })
}

fn op_down<'js>(
    ctx: &Ctx<'js>,
    env: &DbEnv,
    target: Opt<Value<'js>>,
    source: Opt<Value<'js>>,
    opts: Opt<Value<'js>>,
) -> QjsResult<Value<'js>> {
    let decoded = match decode_target(
        ctx,
        &target
            .0
            .unwrap_or_else(|| Value::new_undefined(ctx.clone())),
    ) {
        Ok(t) => t,
        Err(e) => return immediate_err(ctx, e),
    };
    let resolved = match resolve_target(env, decoded, "vael:db/migrate.down", true) {
        Ok(r) => r,
        Err(e) => return handle_target_err(ctx, e),
    };
    let source = match decode_source(
        ctx,
        &source
            .0
            .unwrap_or_else(|| Value::new_undefined(ctx.clone())),
        &env.project_root,
    ) {
        Ok(s) => s,
        Err(e) => return immediate_err(ctx, e),
    };
    let (step, to, common) = match decode_step_to(
        ctx,
        &opts.0.unwrap_or_else(|| Value::new_undefined(ctx.clone())),
        0,
        false,
    ) {
        Ok(o) => o,
        Err(e) => return immediate_err(ctx, e),
    };
    let down_opts = DownOptions { step, to, common };
    spawn_migrate(ctx, env, async move {
        let prepared = match prepare_migrations_nonblocking(
            source,
            down_opts.common.bindings.clone(),
            down_opts.common.baseline_version,
            Some(resolved.driver()),
        )
        .await
        {
            Ok(p) => p,
            Err(e) => return MigrateOpOutcome::Err(e),
        };
        match down(
            resolved.as_migration_target(),
            MigrationSource::Prepared(&prepared),
            &down_opts,
        )
        .await
        {
            Ok(res) => MigrateOpOutcome::Apply(res),
            Err(e) => MigrateOpOutcome::Err(e.into()),
        }
    })
}

fn op_verify<'js>(
    ctx: &Ctx<'js>,
    env: &DbEnv,
    source: Opt<Value<'js>>,
    target: Opt<Value<'js>>,
    opts: Opt<Value<'js>>,
) -> QjsResult<Value<'js>> {
    let source = match decode_source(
        ctx,
        &source
            .0
            .unwrap_or_else(|| Value::new_undefined(ctx.clone())),
        &env.project_root,
    ) {
        Ok(s) => s,
        Err(e) => return immediate_err(ctx, e),
    };
    let target_val = target
        .0
        .unwrap_or_else(|| Value::new_undefined(ctx.clone()));
    let resolved = if target_val.is_undefined() || target_val.is_null() {
        None
    } else {
        let decoded = match decode_target(ctx, &target_val) {
            Ok(t) => t,
            Err(e) => return immediate_err(ctx, e),
        };
        match resolve_target(env, decoded, "vael:db/migrate.verify", false) {
            Ok(r) => Some(r),
            Err(e) => return handle_target_err(ctx, e),
        }
    };
    let opts = match decode_migrate_opts(
        ctx,
        &opts.0.unwrap_or_else(|| Value::new_undefined(ctx.clone())),
    ) {
        Ok(o) => o,
        Err(e) => return immediate_err(ctx, e),
    };
    spawn_migrate(ctx, env, async move {
        let prepared = match prepare_migrations_nonblocking(
            source,
            opts.bindings.clone(),
            opts.baseline_version,
            resolved.as_ref().map(ResolvedTarget::driver),
        )
        .await
        {
            Ok(p) => p,
            Err(e) => return MigrateOpOutcome::Err(e),
        };
        match verify(
            MigrationSource::Prepared(&prepared),
            resolved.as_ref().map(ResolvedTarget::as_migration_target),
            &opts,
        )
        .await
        {
            Ok(res) => MigrateOpOutcome::Verify(res),
            Err(e) => MigrateOpOutcome::Err(e.into()),
        }
    })
}

fn op_reconcile<'js>(
    ctx: &Ctx<'js>,
    env: &DbEnv,
    target: Opt<Value<'js>>,
    opts: Opt<Value<'js>>,
) -> QjsResult<Value<'js>> {
    let decoded = match decode_target(
        ctx,
        &target
            .0
            .unwrap_or_else(|| Value::new_undefined(ctx.clone())),
    ) {
        Ok(t) => t,
        Err(e) => return immediate_err(ctx, e),
    };
    let resolved = match resolve_target(env, decoded, "vael:db/migrate.reconcile", true) {
        Ok(r) => r,
        Err(e) => return handle_target_err(ctx, e),
    };
    let opts = match decode_reconcile_opts(
        ctx,
        &opts.0.unwrap_or_else(|| Value::new_undefined(ctx.clone())),
        &env.project_root,
    ) {
        Ok(o) => o,
        Err(e) => return immediate_err(ctx, e),
    };
    spawn_migrate(ctx, env, async move {
        let driver = resolved.driver();
        if !matches!(driver, Driver::MySql | Driver::MariaDb) {
            return match reconcile(
                resolved.as_migration_target(),
                MigrationSource::Loaded(&[]),
                opts.outcome,
                &opts.common,
            )
            .await
            {
                Ok(()) => MigrateOpOutcome::Unit,
                Err(e) => MigrateOpOutcome::Err(e.into()),
            };
        }
        let prepared = match prepare_migrations_nonblocking(
            opts.source,
            opts.common.bindings.clone(),
            opts.common.baseline_version,
            Some(driver),
        )
        .await
        {
            Ok(p) => p,
            Err(e) => return MigrateOpOutcome::Err(e),
        };
        match reconcile(
            resolved.as_migration_target(),
            MigrationSource::Prepared(&prepared),
            opts.outcome,
            &opts.common,
        )
        .await
        {
            Ok(()) => MigrateOpOutcome::Unit,
            Err(e) => MigrateOpOutcome::Err(e.into()),
        }
    })
}

fn op_flatten<'js>(
    ctx: &Ctx<'js>,
    env: &DbEnv,
    target: Opt<Value<'js>>,
    opts: Opt<Value<'js>>,
) -> QjsResult<Value<'js>> {
    let decoded = match decode_target(
        ctx,
        &target
            .0
            .unwrap_or_else(|| Value::new_undefined(ctx.clone())),
    ) {
        Ok(t) => t,
        Err(e) => return immediate_err(ctx, e),
    };
    let resolved = match resolve_target(env, decoded, "vael:db/migrate.flatten", true) {
        Ok(r) => r,
        Err(e) => return handle_target_err(ctx, e),
    };
    let opts = match decode_flatten_opts(
        ctx,
        &opts.0.unwrap_or_else(|| Value::new_undefined(ctx.clone())),
        &env.project_root,
    ) {
        Ok(o) => o,
        Err(e) => return immediate_err(ctx, e),
    };
    spawn_migrate(ctx, env, async move {
        let driver = resolved.driver();
        if !matches!(driver, Driver::Sqlite | Driver::Postgres) {
            let placeholder_baseline = MigrationDef {
                version: 1,
                name: "baseline".to_owned(),
                up_sql: "SELECT 1;".to_owned(),
                down_sql: None,
                checksum: String::new(),
                baseline: true,
                format: MigrationFormat::Paired,
                bound_driver: None,
            };
            let flatten_opts = FlattenOptions {
                common: opts.common,
                legacy: MigrationSource::Loaded(&[]),
                legacy_max_version: opts.legacy_max_version,
                baseline: FlattenBaseline::Loaded(&placeholder_baseline),
            };
            return match flatten(resolved.as_migration_target(), flatten_opts).await {
                Ok(()) => MigrateOpOutcome::Unit,
                Err(e) => MigrateOpOutcome::Err(e.into()),
            };
        }
        let (prep_legacy, prep_baseline) = match prepare_flatten_inputs_nonblocking(
            opts.baseline,
            opts.legacy,
            opts.legacy_max_version,
            opts.common.bindings.clone(),
            driver,
        )
        .await
        {
            Ok(pair) => pair,
            Err(e) => return MigrateOpOutcome::Err(e),
        };
        let flatten_opts = FlattenOptions {
            common: opts.common,
            legacy: MigrationSource::Prepared(&prep_legacy),
            legacy_max_version: opts.legacy_max_version,
            baseline: FlattenBaseline::Prepared(&prep_baseline),
        };
        match flatten(resolved.as_migration_target(), flatten_opts).await {
            Ok(()) => MigrateOpOutcome::Unit,
            Err(e) => MigrateOpOutcome::Err(e.into()),
        }
    })
}
