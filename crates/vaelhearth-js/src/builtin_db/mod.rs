//! `#![forbid(unsafe_code)]` `QuickJS` host bindings for `vael:db` (`all-drivers`:
//! SQLite, PostgreSQL, MySQL, MariaDB, MSSQL) and `vael:db/migrate`.

mod ast;
mod codec;
mod migrate;
mod tx;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use rquickjs::function::Opt;
use rquickjs::{Array, Ctx, Function, Object, Result as QjsResult, Value};
use tokio::sync::mpsc;
use vaelhearth_core::Diagnostic;
use vaelhearth_policy::{Capability, CapabilityPolicy};
use vaeljs_dbapi::ast::{CompiledJsQuery, ParsedJsQuery, compile as compile_ast};
use vaeljs_dbapi::{Db, DbConfig, Row, Value as DbValue, compile_segments};
use zeroize::Zeroizing;

use self::ast::{decode_ast, decode_value_list};
use self::codec::{
    DbErrorCode, DbOpError, MAX_CONFIG_JSON_LEN, ZeroizeJson, null_proto_response, parse_params,
    parse_query_options, provider_dialect_str, read_config_json, read_handle_id, read_js_string,
    read_sql_text, row_to_js, set, set_string, u64_to_js, value_to_js, zeroize_json_value,
};
use self::tx::{TxCommand, send_tx_op_request};
use crate::host::HostContext;
use crate::reactor::{AsyncReactor, resolved_promise};

#[derive(Clone)]
pub(crate) struct DbHandleResource {
    pub(crate) db: Arc<Db>,
    pub(crate) active_txs: Arc<AtomicUsize>,
    pub(crate) closed: Arc<AtomicBool>,
}

impl DbHandleResource {
    fn new(db: Db) -> Self {
        Self {
            db: Arc::new(db),
            active_txs: Arc::new(AtomicUsize::new(0)),
            closed: Arc::new(AtomicBool::new(false)),
        }
    }
}

/// Per-runtime table of open `vael:db` pools and active transaction actors.
#[derive(Default)]
pub struct DbState {
    next_id: u32,
    dbs: HashMap<u32, DbHandleResource>,
    pub(crate) txs: HashMap<u32, mpsc::Sender<TxCommand>>,
}

impl DbState {
    /// Creates an empty handle table starting IDs at `1`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_id: 1,
            dbs: HashMap::new(),
            txs: HashMap::new(),
        }
    }

    fn alloc_id(&mut self) -> Result<u32, DbOpError> {
        let id = self.next_id;
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or_else(|| DbOpError::new(DbErrorCode::Database, "handle ID space exhausted"))?;
        Ok(id)
    }

    fn insert_db(&mut self, db: Db) -> Result<u32, DbOpError> {
        let id = self.alloc_id()?;
        self.dbs.insert(id, DbHandleResource::new(db));
        Ok(id)
    }

    pub(crate) fn insert_tx(&mut self, sender: mpsc::Sender<TxCommand>) -> Result<u32, DbOpError> {
        let id = self.alloc_id()?;
        self.txs.insert(id, sender);
        Ok(id)
    }

    /// Aborts active transactions and initiates non-blocking close of open pools.
    pub fn clear(&mut self) {
        self.txs.clear();
        for (_, res) in self.dbs.drain() {
            res.closed.store(true, Ordering::SeqCst);
            res.db.initiate_close();
        }
    }
}

#[derive(Clone)]
pub(crate) struct DbEnv {
    pub(crate) reactor: Rc<AsyncReactor>,
    pub(crate) state: Rc<RefCell<DbState>>,
    pub(crate) policy: CapabilityPolicy,
    pub(crate) project_root: PathBuf,
}

impl DbEnv {
    pub(crate) fn get_db(&self, id: u32) -> Result<Arc<Db>, DbOpError> {
        self.state
            .borrow()
            .dbs
            .get(&id)
            .map(|r| Arc::clone(&r.db))
            .ok_or_else(DbOpError::closed)
    }

    pub(crate) fn get_db_resource(&self, id: u32) -> Result<DbHandleResource, DbOpError> {
        self.state
            .borrow()
            .dbs
            .get(&id)
            .cloned()
            .ok_or_else(DbOpError::closed)
    }

    pub(crate) fn get_tx(&self, tx_id: u32) -> Result<mpsc::Sender<TxCommand>, DbOpError> {
        self.state
            .borrow()
            .txs
            .get(&tx_id)
            .cloned()
            .ok_or_else(DbOpError::closed)
    }
}

pub(crate) fn check_db_config_policy(
    policy: &CapabilityPolicy,
    cfg: &DbConfig,
    subject: &str,
    write: bool,
) -> Result<(), Diagnostic> {
    match cfg {
        DbConfig::Sqlite(s) => {
            if write && s.database() != std::path::Path::new(":memory:") {
                policy.require(Capability::FsWrite, subject)?;
            }
            Ok(())
        }
        DbConfig::Postgres(_) | DbConfig::MySql(_) | DbConfig::MariaDb(_) | DbConfig::Mssql(_) => {
            policy.require(Capability::Network, subject)
        }
    }
}

pub(crate) enum DbOpOutcome {
    Handle { id: u32, dialect: &'static str },
    Unit,
    Bool(bool),
    Execute { rows_affected: u64 },
    Rows(Vec<Row>),
    Row(Option<Row>),
    RequiredRow(Row),
    Rendered { sql: String, params: Vec<DbValue> },
    Err(DbOpError),
}

fn set_failure<'js>(ctx: &Ctx<'js>, object: &Object<'js>, error: DbOpError) -> QjsResult<()> {
    set(ctx, object, "ok", Value::new_bool(ctx.clone(), false))?;
    set_string(ctx, object, "name", "DbError")?;
    set_string(ctx, object, "code", error.code.as_str())?;
    set_string(ctx, object, "message", error.message)?;
    if let Some(kind) = error.database_kind {
        set_string(ctx, object, "databaseKind", kind)?;
    }
    if let Some(reason) = error.reason {
        set_string(ctx, object, "reason", reason)?;
    }
    if let Some(constraint_kind) = error.constraint_kind {
        set_string(ctx, object, "constraintKind", constraint_kind)?;
    }
    Ok(())
}

impl DbOpOutcome {
    pub(crate) fn into_js_value<'js>(self, ctx: &Ctx<'js>) -> QjsResult<Value<'js>> {
        let object = null_proto_response(ctx)?;
        match self {
            Self::Handle { id, dialect } => {
                set(ctx, &object, "ok", Value::new_bool(ctx.clone(), true))?;
                set(
                    ctx,
                    &object,
                    "id",
                    Value::new_float(ctx.clone(), f64::from(id)),
                )?;
                set_string(ctx, &object, "dialect", dialect)?;
            }
            Self::Unit => set(ctx, &object, "ok", Value::new_bool(ctx.clone(), true))?,
            Self::Bool(b) => {
                set(ctx, &object, "ok", Value::new_bool(ctx.clone(), true))?;
                set(ctx, &object, "value", Value::new_bool(ctx.clone(), b))?;
            }
            Self::Execute { rows_affected } => {
                let value = u64_to_js(ctx, rows_affected)?;
                let result_obj = Object::new(ctx.clone())?;
                set(ctx, &result_obj, "rowsAffected", value)?;
                set(ctx, &object, "ok", Value::new_bool(ctx.clone(), true))?;
                set(ctx, &object, "value", result_obj.into_value())?;
            }
            Self::Rows(rows) => {
                let array = Array::new(ctx.clone())?;
                for (idx, row) in rows.iter().enumerate() {
                    let Some(js_row) = row_to_js(ctx, row) else {
                        set_failure(
                            ctx,
                            &object,
                            DbOpError::new(
                                DbErrorCode::Database,
                                "database row value could not be converted to JS",
                            ),
                        )?;
                        return Ok(object.into_value());
                    };
                    array.set(idx, js_row)?;
                }
                set(ctx, &object, "ok", Value::new_bool(ctx.clone(), true))?;
                set(ctx, &object, "value", array.into_value())?;
            }
            Self::Row(Some(row)) | Self::RequiredRow(row) => {
                let Some(js_row) = row_to_js(ctx, &row) else {
                    set_failure(
                        ctx,
                        &object,
                        DbOpError::new(
                            DbErrorCode::Database,
                            "database row value could not be converted to JS",
                        ),
                    )?;
                    return Ok(object.into_value());
                };
                set(ctx, &object, "ok", Value::new_bool(ctx.clone(), true))?;
                set(ctx, &object, "value", js_row.into_value())?;
            }
            Self::Row(None) => {
                set(ctx, &object, "ok", Value::new_bool(ctx.clone(), true))?;
                set(ctx, &object, "value", Value::new_null(ctx.clone()))?;
            }
            Self::Rendered { sql, params } => {
                let params_arr = Array::new(ctx.clone())?;
                for (idx, param) in params.iter().enumerate() {
                    let Some(v) = value_to_js(ctx, param) else {
                        set_failure(
                            ctx,
                            &object,
                            DbOpError::new(
                                DbErrorCode::Database,
                                "rendered parameter value could not be converted to JS",
                            ),
                        )?;
                        return Ok(object.into_value());
                    };
                    params_arr.set(idx, v)?;
                }
                let rendered_obj = Object::new(ctx.clone())?;
                set_string(ctx, &rendered_obj, "sql", &sql)?;
                set(ctx, &rendered_obj, "params", params_arr.into_value())?;
                set(ctx, &object, "ok", Value::new_bool(ctx.clone(), true))?;
                set(ctx, &object, "value", rendered_obj.into_value())?;
            }
            Self::Err(error) => set_failure(ctx, &object, error)?,
        }
        Ok(object.into_value())
    }
}

pub(crate) fn immediate_db_err<'js>(ctx: &Ctx<'js>, err: DbOpError) -> QjsResult<Value<'js>> {
    let val = DbOpOutcome::Err(err).into_js_value(ctx)?;
    resolved_promise(ctx, val)
}

fn spawn_open<'js>(
    ctx: &Ctx<'js>,
    env: &DbEnv,
    cfg: DbConfig,
    subject: &str,
) -> QjsResult<Value<'js>> {
    if let Err(diag) = check_db_config_policy(&env.policy, &cfg, subject, true) {
        return Err(crate::host::throw_js_error(ctx, &diag.code, &diag.message));
    }
    let env_done = env.clone();
    env.reactor.spawn_db_op(
        ctx,
        |_handle| async move { Db::open(&cfg).await },
        move |ctx, res| match res {
            Ok(db) => {
                let dialect = provider_dialect_str(db.provider_dialect());
                match env_done.state.borrow_mut().insert_db(db) {
                    Ok(id) => DbOpOutcome::Handle { id, dialect }.into_js_value(ctx),
                    Err(e) => DbOpOutcome::Err(e).into_js_value(ctx),
                }
            }
            Err(error) => DbOpOutcome::Err(error.into()).into_js_value(ctx),
        },
    )
}

fn op_open<'js>(ctx: &Ctx<'js>, env: &DbEnv, config_val: Opt<Value<'js>>) -> QjsResult<Value<'js>> {
    let raw = config_val
        .0
        .unwrap_or_else(|| Value::new_undefined(ctx.clone()));
    let json = match read_config_json(ctx, &raw) {
        Ok(j) => j,
        Err(e) => return immediate_db_err(ctx, e),
    };
    let cfg = match DbConfig::from_json(&json) {
        Ok(c) => c,
        Err(e) => return immediate_db_err(ctx, e.into()),
    };
    spawn_open(ctx, env, cfg, "vael:db.open")
}

fn op_open_sqlite<'js>(
    ctx: &Ctx<'js>,
    env: &DbEnv,
    db_val: Opt<Value<'js>>,
) -> QjsResult<Value<'js>> {
    let raw = db_val
        .0
        .unwrap_or_else(|| Value::new_undefined(ctx.clone()));
    let database = match read_js_string(&raw, DbErrorCode::Config, "database must be valid UTF-8") {
        Ok(db) => {
            let db = Zeroizing::new(db);
            if db.len() > MAX_CONFIG_JSON_LEN {
                return immediate_db_err(
                    ctx,
                    DbOpError::new(DbErrorCode::Config, "database path exceeds maximum length"),
                );
            }
            db
        }
        Err(e) => return immediate_db_err(ctx, e),
    };
    let mut json = ZeroizeJson(if database.as_str() == ":memory:" {
        serde_json::json!({
            "driver": "sqlite",
            "database": database.as_str(),
            "max_connections": 1,
        })
    } else {
        serde_json::json!({
            "driver": "sqlite",
            "database": database.as_str(),
        })
    });
    let json_str = Zeroizing::new(json.0.to_string());
    zeroize_json_value(&mut json.0);
    let cfg = match DbConfig::from_json(&json_str) {
        Ok(c) => c,
        Err(e) => return immediate_db_err(ctx, e.into()),
    };
    spawn_open(ctx, env, cfg, "vael:db.openSqlite")
}

fn op_execute<'js>(
    ctx: &Ctx<'js>,
    env: &DbEnv,
    rid_val: &Opt<Value<'js>>,
    sql_val: Opt<Value<'js>>,
    params_val: Opt<Value<'js>>,
    options_val: Opt<Value<'js>>,
) -> QjsResult<Value<'js>> {
    let rid = match rid_val
        .0
        .as_ref()
        .ok_or_else(DbOpError::closed)
        .and_then(read_handle_id)
    {
        Ok(id) => id,
        Err(e) => return immediate_db_err(ctx, e),
    };
    let sql = match read_sql_text(
        &sql_val
            .0
            .unwrap_or_else(|| Value::new_undefined(ctx.clone())),
    ) {
        Ok(s) => s,
        Err(e) => return immediate_db_err(ctx, e),
    };
    let params = match parse_params(
        ctx,
        &params_val
            .0
            .unwrap_or_else(|| Value::new_undefined(ctx.clone())),
    ) {
        Ok(p) => p,
        Err(e) => return immediate_db_err(ctx, e),
    };
    let (_limit, timeout) = match parse_query_options(
        ctx,
        &options_val
            .0
            .unwrap_or_else(|| Value::new_undefined(ctx.clone())),
    ) {
        Ok(o) => o,
        Err(e) => return immediate_db_err(ctx, e),
    };
    let db = match env.get_db(rid) {
        Ok(d) => d,
        Err(e) => return immediate_db_err(ctx, e),
    };
    env.reactor.spawn_db_op(
        ctx,
        |_handle| async move { db.execute_with_timeout(&sql, &params, timeout).await },
        |ctx, res| match res {
            Ok(rows_affected) => DbOpOutcome::Execute { rows_affected }.into_js_value(ctx),
            Err(e) => DbOpOutcome::Err(e.into()).into_js_value(ctx),
        },
    )
}

fn op_query<'js>(
    ctx: &Ctx<'js>,
    env: &DbEnv,
    rid_val: &Opt<Value<'js>>,
    sql_val: Opt<Value<'js>>,
    params_val: Opt<Value<'js>>,
    options_val: Opt<Value<'js>>,
    single: bool,
) -> QjsResult<Value<'js>> {
    let rid = match rid_val
        .0
        .as_ref()
        .ok_or_else(DbOpError::closed)
        .and_then(read_handle_id)
    {
        Ok(id) => id,
        Err(e) => return immediate_db_err(ctx, e),
    };
    let sql = match read_sql_text(
        &sql_val
            .0
            .unwrap_or_else(|| Value::new_undefined(ctx.clone())),
    ) {
        Ok(s) => s,
        Err(e) => return immediate_db_err(ctx, e),
    };
    let params = match parse_params(
        ctx,
        &params_val
            .0
            .unwrap_or_else(|| Value::new_undefined(ctx.clone())),
    ) {
        Ok(p) => p,
        Err(e) => return immediate_db_err(ctx, e),
    };
    let (limit, timeout) = match parse_query_options(
        ctx,
        &options_val
            .0
            .unwrap_or_else(|| Value::new_undefined(ctx.clone())),
    ) {
        Ok(o) => o,
        Err(e) => return immediate_db_err(ctx, e),
    };
    let db = match env.get_db(rid) {
        Ok(d) => d,
        Err(e) => return immediate_db_err(ctx, e),
    };
    if single {
        env.reactor.spawn_db_op(
            ctx,
            |_handle| async move {
                db.query_one_with_options(&sql, &params, limit, timeout)
                    .await
            },
            |ctx, res| match res {
                Ok(row) => DbOpOutcome::Row(row).into_js_value(ctx),
                Err(e) => DbOpOutcome::Err(e.into()).into_js_value(ctx),
            },
        )
    } else {
        env.reactor.spawn_db_op(
            ctx,
            |_handle| async move { db.query_with_options(&sql, &params, limit, timeout).await },
            |ctx, res| match res {
                Ok(rows) => DbOpOutcome::Rows(rows).into_js_value(ctx),
                Err(e) => DbOpOutcome::Err(e.into()).into_js_value(ctx),
            },
        )
    }
}

fn op_close<'js>(ctx: &Ctx<'js>, env: &DbEnv, rid_val: &Opt<Value<'js>>) -> QjsResult<Value<'js>> {
    let Ok(rid) = rid_val
        .0
        .as_ref()
        .ok_or_else(DbOpError::closed)
        .and_then(read_handle_id)
    else {
        return resolved_promise(ctx, DbOpOutcome::Unit.into_js_value(ctx)?);
    };
    let Some(resource) = env.state.borrow_mut().dbs.remove(&rid) else {
        return resolved_promise(ctx, DbOpOutcome::Unit.into_js_value(ctx)?);
    };
    resource.closed.store(true, Ordering::SeqCst);
    if resource.active_txs.load(Ordering::SeqCst) > 0 {
        resource.db.initiate_close();
        return resolved_promise(ctx, DbOpOutcome::Unit.into_js_value(ctx)?);
    }
    env.reactor.spawn_db_op(
        ctx,
        |_handle| async move {
            match Arc::try_unwrap(resource.db) {
                Ok(db) => db.close().await,
                Err(db) => db.close_shared().await,
            }
            DbOpOutcome::Unit
        },
        |ctx, outcome| outcome.into_js_value(ctx),
    )
}

fn op_query_to_sql<'js>(
    ctx: &Ctx<'js>,
    dialect_val: Opt<Value<'js>>,
    ast_val: Opt<Value<'js>>,
    params_val: Opt<Value<'js>>,
) -> QjsResult<Value<'js>> {
    let outcome = (|| -> Result<DbOpOutcome, DbOpError> {
        let dialect_name = read_sql_text(
            &dialect_val
                .0
                .unwrap_or_else(|| Value::new_undefined(ctx.clone())),
        )?;
        let provider_dialect = vaeljs_dbapi::ast::provider_dialect_from_str(&dialect_name)?;
        let ast = decode_ast(
            ctx,
            &ast_val
                .0
                .unwrap_or_else(|| Value::new_undefined(ctx.clone())),
        )?;
        let params = decode_value_list(
            ctx,
            &params_val
                .0
                .unwrap_or_else(|| Value::new_undefined(ctx.clone())),
        )?;
        let compiled = compile_ast(ParsedJsQuery { ast, params }, provider_dialect)?;
        let (sql, parameters) = match compiled {
            CompiledJsQuery::SqlSegments(segs) => {
                compile_segments(&segs, provider_dialect)?.into_parts()
            }
            other => match other.as_query() {
                Some(q) => q
                    .render(provider_dialect)
                    .map_err(vaeljs_dbapi::Error::from)?
                    .into_parts(),
                None => return Err(DbOpError::invalid_param("unsupported AST query")),
            },
        };
        let values = parameters.into_iter().map(|p| p.value().clone()).collect();
        Ok(DbOpOutcome::Rendered {
            sql,
            params: values,
        })
    })();
    match outcome {
        Ok(o) => o.into_js_value(ctx),
        Err(e) => DbOpOutcome::Err(e).into_js_value(ctx),
    }
}

#[derive(Clone, Copy)]
enum AstOpKind {
    Execute,
    All,
    First,
    StrictOne,
    OneCardinality,
    Exists,
}

struct AstDispatchArgs<'js> {
    kind: AstOpKind,
    rid_val: Opt<Value<'js>>,
    is_tx: Opt<Value<'js>>,
    ast_val: Opt<Value<'js>>,
    params_val: Opt<Value<'js>>,
    options_val: Opt<Value<'js>>,
}

fn dispatch_ast_query<'js>(
    ctx: &Ctx<'js>,
    env: &DbEnv,
    args: AstDispatchArgs<'js>,
) -> QjsResult<Value<'js>> {
    let AstDispatchArgs {
        kind,
        rid_val,
        is_tx,
        ast_val,
        params_val,
        options_val,
    } = args;
    let rid = match rid_val
        .0
        .as_ref()
        .ok_or_else(DbOpError::closed)
        .and_then(read_handle_id)
    {
        Ok(id) => id,
        Err(e) => return immediate_db_err(ctx, e),
    };
    let is_tx = is_tx.0.and_then(|v| v.as_bool()).unwrap_or(false);
    let ast = match decode_ast(
        ctx,
        &ast_val
            .0
            .unwrap_or_else(|| Value::new_undefined(ctx.clone())),
    ) {
        Ok(a) => a,
        Err(e) => return immediate_db_err(ctx, e),
    };
    let params = match decode_value_list(
        ctx,
        &params_val
            .0
            .unwrap_or_else(|| Value::new_undefined(ctx.clone())),
    ) {
        Ok(p) => p,
        Err(e) => return immediate_db_err(ctx, e),
    };
    let (limit, timeout) = match parse_query_options(
        ctx,
        &options_val
            .0
            .unwrap_or_else(|| Value::new_undefined(ctx.clone())),
    ) {
        Ok(o) => o,
        Err(e) => return immediate_db_err(ctx, e),
    };
    let query = ParsedJsQuery { ast, params };
    if is_tx {
        let sender = match env.get_tx(rid) {
            Ok(s) => s,
            Err(e) => return immediate_db_err(ctx, e),
        };
        env.reactor.spawn_db_op(
            ctx,
            |_h| exec_tx_ast(sender, kind, query, limit, timeout),
            |ctx, outcome| outcome.into_js_value(ctx),
        )
    } else {
        let db = match env.get_db(rid) {
            Ok(d) => d,
            Err(e) => return immediate_db_err(ctx, e),
        };
        let compiled = match compile_ast(query, db.provider_dialect()) {
            Ok(c) => c,
            Err(e) => return immediate_db_err(ctx, e.into()),
        };
        env.reactor.spawn_db_op(
            ctx,
            |_h| exec_pool_ast(db, kind, compiled, limit, timeout),
            |ctx, outcome| outcome.into_js_value(ctx),
        )
    }
}

async fn exec_tx_ast(
    sender: mpsc::Sender<TxCommand>,
    kind: AstOpKind,
    query: ParsedJsQuery,
    limit: vaeljs_dbapi::RowLimit,
    timeout: Option<std::time::Duration>,
) -> DbOpOutcome {
    match kind {
        AstOpKind::Execute => match send_tx_op_request(sender, |reply| TxCommand::AstExecute {
            query,
            timeout,
            reply,
        })
        .await
        {
            Ok(rows_affected) => DbOpOutcome::Execute { rows_affected },
            Err(e) => DbOpOutcome::Err(e),
        },
        AstOpKind::All => match send_tx_op_request(sender, |reply| TxCommand::AstAll {
            query,
            limit,
            timeout,
            reply,
        })
        .await
        {
            Ok(rows) => DbOpOutcome::Rows(rows),
            Err(e) => DbOpOutcome::Err(e),
        },
        AstOpKind::First => match send_tx_op_request(sender, |reply| TxCommand::AstFirst {
            query,
            limit,
            timeout,
            reply,
        })
        .await
        {
            Ok(row) => DbOpOutcome::Row(row),
            Err(e) => DbOpOutcome::Err(e),
        },
        AstOpKind::StrictOne => match send_tx_op_request(sender, |reply| TxCommand::AstStrictOne {
            query,
            limit,
            timeout,
            reply,
        })
        .await
        {
            Ok(row) => DbOpOutcome::RequiredRow(row),
            Err(e) => DbOpOutcome::Err(e),
        },
        AstOpKind::OneCardinality => {
            match send_tx_op_request(sender, |reply| TxCommand::AstOneCardinality {
                query,
                limit,
                timeout,
                reply,
            })
            .await
            {
                Ok(row) => DbOpOutcome::Row(row),
                Err(e) => DbOpOutcome::Err(e),
            }
        }
        AstOpKind::Exists => match send_tx_op_request(sender, |reply| TxCommand::AstExists {
            query,
            limit,
            timeout,
            reply,
        })
        .await
        {
            Ok(found) => DbOpOutcome::Bool(found),
            Err(e) => DbOpOutcome::Err(e),
        },
    }
}

async fn exec_pool_ast(
    db: Arc<Db>,
    kind: AstOpKind,
    compiled: CompiledJsQuery,
    limit: vaeljs_dbapi::RowLimit,
    timeout: Option<std::time::Duration>,
) -> DbOpOutcome {
    match kind {
        AstOpKind::Execute => {
            let res = match compiled {
                CompiledJsQuery::SqlSegments(s) => db
                    .execute_segments(&s, timeout)
                    .await
                    .map_err(DbOpError::from),
                o => match o.as_query() {
                    Some(q) => db.execute_query(q, timeout).await.map_err(DbOpError::from),
                    None => Err(DbOpError::invalid_param("unsupported AST query")),
                },
            };
            match res {
                Ok(rows_affected) => DbOpOutcome::Execute { rows_affected },
                Err(e) => DbOpOutcome::Err(e),
            }
        }
        AstOpKind::All => {
            let res = match compiled {
                CompiledJsQuery::SqlSegments(s) => db
                    .query_segments(&s, limit, timeout)
                    .await
                    .map_err(DbOpError::from),
                o => match o.as_query() {
                    Some(q) => db
                        .query_ast(q, limit, timeout)
                        .await
                        .map_err(DbOpError::from),
                    None => Err(DbOpError::invalid_param("unsupported AST query")),
                },
            };
            match res {
                Ok(rows) => DbOpOutcome::Rows(rows),
                Err(e) => DbOpOutcome::Err(e),
            }
        }
        AstOpKind::First => {
            let res = match compiled {
                CompiledJsQuery::SqlSegments(s) => db
                    .query_first_segments(&s, limit, timeout)
                    .await
                    .map_err(DbOpError::from),
                o => match o.as_query() {
                    Some(q) => db
                        .query_first_ast(q, limit, timeout)
                        .await
                        .map_err(DbOpError::from),
                    None => Err(DbOpError::invalid_param("unsupported AST query")),
                },
            };
            match res {
                Ok(row) => DbOpOutcome::Row(row),
                Err(e) => DbOpOutcome::Err(e),
            }
        }
        other => exec_pool_ast_single_or_exists(db, other, compiled, limit, timeout).await,
    }
}

async fn exec_pool_ast_single_or_exists(
    db: Arc<Db>,
    kind: AstOpKind,
    compiled: CompiledJsQuery,
    limit: vaeljs_dbapi::RowLimit,
    timeout: Option<std::time::Duration>,
) -> DbOpOutcome {
    match kind {
        AstOpKind::StrictOne => {
            let res = match compiled {
                CompiledJsQuery::SqlSegments(s) => db
                    .query_strict_one_segments(&s, limit, timeout)
                    .await
                    .map_err(DbOpError::from),
                o => match o.as_query() {
                    Some(q) => db
                        .query_strict_one_ast(q, limit, timeout)
                        .await
                        .map_err(DbOpError::from),
                    None => Err(DbOpError::invalid_param("unsupported AST query")),
                },
            };
            match res {
                Ok(row) => DbOpOutcome::RequiredRow(row),
                Err(e) => DbOpOutcome::Err(e),
            }
        }
        AstOpKind::OneCardinality => {
            let res = match compiled {
                CompiledJsQuery::SqlSegments(s) => db
                    .query_one_segments(&s, limit, timeout)
                    .await
                    .map_err(DbOpError::from),
                o => match o.as_query() {
                    Some(q) => db
                        .query_one_ast(q, limit, timeout)
                        .await
                        .map_err(DbOpError::from),
                    None => Err(DbOpError::invalid_param("unsupported AST query")),
                },
            };
            match res {
                Ok(row) => DbOpOutcome::Row(row),
                Err(e) => DbOpOutcome::Err(e),
            }
        }
        AstOpKind::Exists => {
            let res = match compiled {
                CompiledJsQuery::Select(sel) => db
                    .exists_ast(&sel, limit, timeout)
                    .await
                    .map_err(DbOpError::from),
                _ => Err(DbOpError::invalid_param(
                    "exists() is only supported on SELECT queries",
                )),
            };
            match res {
                Ok(found) => DbOpOutcome::Bool(found),
                Err(e) => DbOpOutcome::Err(e),
            }
        }
        AstOpKind::Execute | AstOpKind::All | AstOpKind::First => unreachable!(),
    }
}

/// Builds and freezes the `vael:db` and `vael:db/migrate` module objects in `ctx`.
pub(crate) fn install_db_modules<'js>(
    ctx: &Ctx<'js>,
    host: &Rc<HostContext>,
) -> QjsResult<(Object<'js>, Object<'js>)> {
    let env = DbEnv {
        reactor: Rc::clone(&host.reactor),
        state: Rc::clone(&host.db_state),
        policy: host.policy.clone(),
        project_root: host.project_root.clone(),
    };
    let ops = Object::new(ctx.clone())?;
    register_pool_ops(ctx, &ops, &env)?;
    register_ast_ops(ctx, &ops, &env)?;
    tx::register_ops(ctx, &ops, &env)?;
    migrate::register_ops(ctx, &ops, &env)?;

    let setup: Function<'js> = ctx.eval(
        r"
        (function(ops, isProxy, installDb, installMigrate) {
            const dbHandles = new WeakMap();
            const weakSet = Function.prototype.call.bind(WeakMap.prototype.set);
            const weakGet = Function.prototype.call.bind(WeakMap.prototype.get);
            const db = installDb({
                ops,
                isProxy,
                registerHandle: (handle, meta) => weakSet(dbHandles, handle, meta),
            });
            const migrate = installMigrate({
                ops,
                isProxy,
                DbError: db.DbError,
                getHandle: (handle) => weakGet(dbHandles, handle),
            });
            return { db, migrate };
        })
        ",
    )?;
    let install_db: Function<'js> = ctx.eval(vaeljs_builtins::db::INSTALLER_SOURCE)?;
    let install_migrate: Function<'js> = ctx.eval(vaeljs_builtins::db::MIGRATE_INSTALLER_SOURCE)?;
    let is_proxy_fn = Function::new(ctx.clone(), |v: Value<'_>| v.is_proxy())?;
    let bundle: Object<'js> = setup.call((ops, is_proxy_fn, install_db, install_migrate))?;
    Ok((bundle.get("db")?, bundle.get("migrate")?))
}

fn register_pool_ops<'js>(ctx: &Ctx<'js>, ops: &Object<'js>, env: &DbEnv) -> QjsResult<()> {
    let e_open = env.clone();
    ops.set(
        "op_vael_db_open",
        Function::new(ctx.clone(), move |ctx, c| op_open(&ctx, &e_open, c))?,
    )?;
    let e_sqlite = env.clone();
    ops.set(
        "op_vael_db_open_sqlite",
        Function::new(ctx.clone(), move |ctx, d| {
            op_open_sqlite(&ctx, &e_sqlite, d)
        })?,
    )?;
    let e_exec = env.clone();
    ops.set(
        "op_vael_db_execute",
        Function::new(ctx.clone(), move |ctx, r, s, p, o| {
            op_execute(&ctx, &e_exec, &r, s, p, o)
        })?,
    )?;
    let e_query = env.clone();
    ops.set(
        "op_vael_db_query",
        Function::new(ctx.clone(), move |ctx, r, s, p, o| {
            op_query(&ctx, &e_query, &r, s, p, o, false)
        })?,
    )?;
    let e_one = env.clone();
    ops.set(
        "op_vael_db_query_one",
        Function::new(ctx.clone(), move |ctx, r, s, p, o| {
            op_query(&ctx, &e_one, &r, s, p, o, true)
        })?,
    )?;
    let e_close = env.clone();
    ops.set(
        "op_vael_db_close",
        Function::new(ctx.clone(), move |ctx, r| op_close(&ctx, &e_close, &r))?,
    )?;
    Ok(())
}

fn register_ast_ops<'js>(ctx: &Ctx<'js>, ops: &Object<'js>, env: &DbEnv) -> QjsResult<()> {
    ops.set(
        "op_vael_db_query_to_sql",
        Function::new(ctx.clone(), move |ctx, d, a, p| {
            op_query_to_sql(&ctx, d, a, p)
        })?,
    )?;
    for (name, kind) in [
        ("op_vael_db_query_execute", AstOpKind::Execute),
        ("op_vael_db_query_all", AstOpKind::All),
        ("op_vael_db_query_first", AstOpKind::First),
        ("op_vael_db_query_strict_one", AstOpKind::StrictOne),
        (
            "op_vael_db_query_one_cardinality",
            AstOpKind::OneCardinality,
        ),
        ("op_vael_db_query_exists", AstOpKind::Exists),
    ] {
        let e = env.clone();
        ops.set(
            name,
            Function::new(
                ctx.clone(),
                move |ctx, rid_val, is_tx, ast_val, params_val, options_val| {
                    dispatch_ast_query(
                        &ctx,
                        &e,
                        AstDispatchArgs {
                            kind,
                            rid_val,
                            is_tx,
                            ast_val,
                            params_val,
                            options_val,
                        },
                    )
                },
            )?,
        )?;
    }
    Ok(())
}
