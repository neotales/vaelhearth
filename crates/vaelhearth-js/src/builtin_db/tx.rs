//! Async transaction actor task and `vael:db` transaction host ops.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use rquickjs::function::Opt;
use rquickjs::{Ctx, Function, Object, Result as QjsResult, Value};
use tokio::sync::{mpsc, oneshot};
use vaeljs_dbapi::ast::{CompiledJsQuery, ParsedJsQuery, compile as compile_ast};
use vaeljs_dbapi::query::{Ident, savepoint_statements};
use vaeljs_dbapi::{Db, Error as DbError, Params, ProviderErrorKind, Row, RowLimit};

use super::codec::{
    DbErrorCode, DbOpError, parse_params, parse_query_options, provider_dialect_str,
    read_handle_id, read_js_string, read_sql_text,
};
use super::{DbEnv, DbHandleResource, DbOpOutcome, immediate_db_err};
use crate::reactor::resolved_promise;

const MAX_SAVEPOINT_DEPTH: usize = 64;

pub(crate) struct ActiveTxGuard {
    db: Arc<Db>,
    active_txs: Arc<AtomicUsize>,
    closed: Arc<AtomicBool>,
    armed: bool,
}

impl ActiveTxGuard {
    pub(crate) fn new(db: Arc<Db>, active_txs: Arc<AtomicUsize>, closed: Arc<AtomicBool>) -> Self {
        active_txs.fetch_add(1, Ordering::SeqCst);
        Self {
            db,
            active_txs,
            closed,
            armed: true,
        }
    }

    pub(crate) async fn finish(mut self) {
        self.armed = false;
        if self.active_txs.fetch_sub(1, Ordering::SeqCst) == 1 && self.closed.load(Ordering::SeqCst)
        {
            self.db.close_shared().await;
        }
    }
}

impl Drop for ActiveTxGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.armed = false;
        if self.active_txs.fetch_sub(1, Ordering::SeqCst) == 1
            && self.closed.load(Ordering::SeqCst)
            && let Ok(handle) = tokio::runtime::Handle::try_current()
        {
            let db = Arc::clone(&self.db);
            drop(handle.spawn(async move {
                db.close_shared().await;
            }));
        }
    }
}

pub(crate) enum TxCommand {
    Execute {
        sql: String,
        params: Params,
        timeout: Option<Duration>,
        reply: oneshot::Sender<Result<u64, DbError>>,
    },
    Query {
        sql: String,
        params: Params,
        limit: RowLimit,
        timeout: Option<Duration>,
        reply: oneshot::Sender<Result<Vec<Row>, DbError>>,
    },
    QueryOne {
        sql: String,
        params: Params,
        limit: RowLimit,
        timeout: Option<Duration>,
        reply: oneshot::Sender<Result<Option<Row>, DbError>>,
    },
    AstExecute {
        query: ParsedJsQuery,
        timeout: Option<Duration>,
        reply: oneshot::Sender<Result<u64, DbOpError>>,
    },
    AstAll {
        query: ParsedJsQuery,
        limit: RowLimit,
        timeout: Option<Duration>,
        reply: oneshot::Sender<Result<Vec<Row>, DbOpError>>,
    },
    AstFirst {
        query: ParsedJsQuery,
        limit: RowLimit,
        timeout: Option<Duration>,
        reply: oneshot::Sender<Result<Option<Row>, DbOpError>>,
    },
    AstStrictOne {
        query: ParsedJsQuery,
        limit: RowLimit,
        timeout: Option<Duration>,
        reply: oneshot::Sender<Result<Row, DbOpError>>,
    },
    AstOneCardinality {
        query: ParsedJsQuery,
        limit: RowLimit,
        timeout: Option<Duration>,
        reply: oneshot::Sender<Result<Option<Row>, DbOpError>>,
    },
    AstExists {
        query: ParsedJsQuery,
        limit: RowLimit,
        timeout: Option<Duration>,
        reply: oneshot::Sender<Result<bool, DbOpError>>,
    },
    SavepointEnter {
        name: String,
        reply: oneshot::Sender<Result<(), DbOpError>>,
    },
    SavepointRelease {
        name: String,
        reply: oneshot::Sender<Result<(), DbOpError>>,
    },
    SavepointRollback {
        name: String,
        reply: oneshot::Sender<Result<(), DbOpError>>,
    },
    Commit {
        reply: oneshot::Sender<Result<(), DbError>>,
    },
    Rollback {
        reply: oneshot::Sender<Result<(), DbError>>,
    },
}

pub(crate) async fn run_tx_task(
    mut tx: vaeljs_dbapi::Transaction<'_>,
    mut receiver: mpsc::Receiver<TxCommand>,
) {
    let mut savepoint_stack: Vec<String> = Vec::new();
    while let Some(command) = receiver.recv().await {
        match command {
            TxCommand::Execute {
                sql,
                params,
                timeout,
                reply,
            } => {
                let _ = reply.send(tx.execute_with_timeout(&sql, &params, timeout).await);
            }
            TxCommand::Query {
                sql,
                params,
                limit,
                timeout,
                reply,
            } => {
                let _ = reply.send(tx.query_with_options(&sql, &params, limit, timeout).await);
            }
            TxCommand::QueryOne {
                sql,
                params,
                limit,
                timeout,
                reply,
            } => {
                let _ = reply.send(
                    tx.query_one_with_options(&sql, &params, limit, timeout)
                        .await,
                );
            }
            TxCommand::AstExecute { .. }
            | TxCommand::AstAll { .. }
            | TxCommand::AstFirst { .. }
            | TxCommand::AstStrictOne { .. }
            | TxCommand::AstOneCardinality { .. }
            | TxCommand::AstExists { .. } => handle_tx_ast_cmd(&mut tx, command).await,
            TxCommand::SavepointEnter { .. }
            | TxCommand::SavepointRelease { .. }
            | TxCommand::SavepointRollback { .. } => {
                handle_tx_savepoint_cmd(&mut tx, &mut savepoint_stack, command).await;
            }
            TxCommand::Commit { reply } => {
                let _ = reply.send(tx.commit().await);
                return;
            }
            TxCommand::Rollback { reply } => {
                let _ = reply.send(tx.rollback().await);
                return;
            }
        }
    }
}

async fn handle_tx_ast_cmd(tx: &mut vaeljs_dbapi::Transaction<'_>, command: TxCommand) {
    let dialect = tx.provider_dialect();
    match command {
        TxCommand::AstExecute {
            query,
            timeout,
            reply,
        } => {
            let outcome = match compile_ast(query, dialect).map_err(DbOpError::from) {
                Ok(CompiledJsQuery::SqlSegments(segs)) => tx
                    .execute_segments(&segs, timeout)
                    .await
                    .map_err(DbOpError::from),
                Ok(c) => match c.as_query() {
                    Some(q) => tx.execute_query(q, timeout).await.map_err(DbOpError::from),
                    None => Err(DbOpError::invalid_param("unsupported AST query")),
                },
                Err(e) => Err(e),
            };
            let _ = reply.send(outcome);
        }
        TxCommand::AstAll {
            query,
            limit,
            timeout,
            reply,
        } => {
            let outcome = match compile_ast(query, dialect).map_err(DbOpError::from) {
                Ok(CompiledJsQuery::SqlSegments(segs)) => tx
                    .query_segments(&segs, limit, timeout)
                    .await
                    .map_err(DbOpError::from),
                Ok(c) => match c.as_query() {
                    Some(q) => tx
                        .query_ast(q, limit, timeout)
                        .await
                        .map_err(DbOpError::from),
                    None => Err(DbOpError::invalid_param("unsupported AST query")),
                },
                Err(e) => Err(e),
            };
            let _ = reply.send(outcome);
        }
        TxCommand::AstFirst {
            query,
            limit,
            timeout,
            reply,
        } => {
            let outcome = match compile_ast(query, dialect).map_err(DbOpError::from) {
                Ok(CompiledJsQuery::SqlSegments(segs)) => tx
                    .query_first_segments(&segs, limit, timeout)
                    .await
                    .map_err(DbOpError::from),
                Ok(c) => match c.as_query() {
                    Some(q) => tx
                        .query_first_ast(q, limit, timeout)
                        .await
                        .map_err(DbOpError::from),
                    None => Err(DbOpError::invalid_param("unsupported AST query")),
                },
                Err(e) => Err(e),
            };
            let _ = reply.send(outcome);
        }
        other => handle_tx_ast_single_or_exists(tx, dialect, other).await,
    }
}

async fn handle_tx_ast_single_or_exists(
    tx: &mut vaeljs_dbapi::Transaction<'_>,
    dialect: vaeljs_dbapi::ProviderDialect,
    command: TxCommand,
) {
    match command {
        TxCommand::AstStrictOne {
            query,
            limit,
            timeout,
            reply,
        } => {
            let outcome = match compile_ast(query, dialect).map_err(DbOpError::from) {
                Ok(CompiledJsQuery::SqlSegments(segs)) => tx
                    .query_strict_one_segments(&segs, limit, timeout)
                    .await
                    .map_err(DbOpError::from),
                Ok(c) => match c.as_query() {
                    Some(q) => tx
                        .query_strict_one_ast(q, limit, timeout)
                        .await
                        .map_err(DbOpError::from),
                    None => Err(DbOpError::invalid_param("unsupported AST query")),
                },
                Err(e) => Err(e),
            };
            let _ = reply.send(outcome);
        }
        TxCommand::AstOneCardinality {
            query,
            limit,
            timeout,
            reply,
        } => {
            let outcome = match compile_ast(query, dialect).map_err(DbOpError::from) {
                Ok(CompiledJsQuery::SqlSegments(segs)) => tx
                    .query_one_segments(&segs, limit, timeout)
                    .await
                    .map_err(DbOpError::from),
                Ok(c) => match c.as_query() {
                    Some(q) => tx
                        .query_one_ast(q, limit, timeout)
                        .await
                        .map_err(DbOpError::from),
                    None => Err(DbOpError::invalid_param("unsupported AST query")),
                },
                Err(e) => Err(e),
            };
            let _ = reply.send(outcome);
        }
        TxCommand::AstExists {
            query,
            limit,
            timeout,
            reply,
        } => {
            let outcome = match compile_ast(query, dialect).map_err(DbOpError::from) {
                Ok(CompiledJsQuery::Select(sel)) => tx
                    .exists_ast(&sel, limit, timeout)
                    .await
                    .map_err(DbOpError::from),
                Ok(_) => Err(DbOpError::invalid_param(
                    "exists() is only supported on SELECT queries",
                )),
                Err(e) => Err(e),
            };
            let _ = reply.send(outcome);
        }
        _ => {}
    }
}

async fn handle_tx_savepoint_cmd(
    tx: &mut vaeljs_dbapi::Transaction<'_>,
    savepoint_stack: &mut Vec<String>,
    command: TxCommand,
) {
    match command {
        TxCommand::SavepointEnter { name, reply } => {
            let outcome = if savepoint_stack.len() >= MAX_SAVEPOINT_DEPTH {
                Err(DbOpError::new(
                    DbErrorCode::Sql,
                    "maximum savepoint nesting depth exceeded",
                ))
            } else {
                match Ident::new(&name)
                    .and_then(|ident| savepoint_statements(tx.provider_dialect(), &ident))
                {
                    Ok(_) => match tx.savepoint(&name).await {
                        Ok(()) => {
                            savepoint_stack.push(name);
                            Ok(())
                        }
                        Err(err) => Err(DbOpError::from(err)),
                    },
                    Err(err) => Err(DbOpError::from(DbError::from(err))),
                }
            };
            let _ = reply.send(outcome);
        }
        TxCommand::SavepointRelease { name, reply } => {
            let outcome = if savepoint_stack.last() == Some(&name) {
                match tx.release_savepoint(&name).await {
                    Ok(()) => {
                        savepoint_stack.pop();
                        Ok(())
                    }
                    Err(err) if err.database_kind() == Some(ProviderErrorKind::Unsupported) => {
                        savepoint_stack.pop();
                        Ok(())
                    }
                    Err(err) => {
                        tx.poison();
                        Err(DbOpError::from(err))
                    }
                }
            } else {
                Err(DbOpError::new(
                    DbErrorCode::Sql,
                    "savepoint release does not match active savepoint",
                ))
            };
            let _ = reply.send(outcome);
        }
        TxCommand::SavepointRollback { name, reply } => {
            let outcome = if savepoint_stack.last() == Some(&name) {
                match tx.rollback_to_savepoint(&name).await {
                    Ok(()) => Ok(()),
                    Err(err) => {
                        tx.poison();
                        Err(DbOpError::from(err))
                    }
                }
            } else {
                Err(DbOpError::new(
                    DbErrorCode::Sql,
                    "savepoint rollback does not match active savepoint",
                ))
            };
            let _ = reply.send(outcome);
        }
        _ => {}
    }
}

pub(crate) async fn send_tx_request<T>(
    sender: mpsc::Sender<TxCommand>,
    make_command: impl FnOnce(oneshot::Sender<Result<T, DbError>>) -> TxCommand,
) -> Result<T, DbOpError> {
    let (reply_tx, reply_rx) = oneshot::channel();
    if sender.send(make_command(reply_tx)).await.is_err() {
        return Err(DbOpError::closed());
    }
    match reply_rx.await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(error.into()),
        Err(_) => Err(DbOpError::closed()),
    }
}

pub(crate) async fn send_tx_op_request<T>(
    sender: mpsc::Sender<TxCommand>,
    make_command: impl FnOnce(oneshot::Sender<Result<T, DbOpError>>) -> TxCommand,
) -> Result<T, DbOpError> {
    let (reply_tx, reply_rx) = oneshot::channel();
    if sender.send(make_command(reply_tx)).await.is_err() {
        return Err(DbOpError::closed());
    }
    match reply_rx.await {
        Ok(res) => res,
        Err(_) => Err(DbOpError::closed()),
    }
}

pub(super) fn register_ops<'js>(ctx: &Ctx<'js>, ops: &Object<'js>, env: &DbEnv) -> QjsResult<()> {
    let e1 = env.clone();
    ops.set(
        "op_vael_db_tx_begin",
        Function::new(ctx.clone(), move |ctx, rid| op_begin(&ctx, &e1, &rid))?,
    )?;
    let e2 = env.clone();
    ops.set(
        "op_vael_db_tx_execute",
        Function::new(ctx.clone(), move |ctx, tx, sql, p, o| {
            op_execute(&ctx, &e2, &tx, sql, p, o)
        })?,
    )?;
    let e3 = env.clone();
    ops.set(
        "op_vael_db_tx_query",
        Function::new(ctx.clone(), move |ctx, tx, sql, p, o| {
            op_query(&ctx, &e3, &tx, sql, p, o, false)
        })?,
    )?;
    let e4 = env.clone();
    ops.set(
        "op_vael_db_tx_query_one",
        Function::new(ctx.clone(), move |ctx, tx, sql, p, o| {
            op_query(&ctx, &e4, &tx, sql, p, o, true)
        })?,
    )?;
    let e5 = env.clone();
    ops.set(
        "op_vael_db_tx_commit",
        Function::new(ctx.clone(), move |ctx, tx| op_commit(&ctx, &e5, &tx))?,
    )?;
    let e6 = env.clone();
    ops.set(
        "op_vael_db_tx_rollback",
        Function::new(ctx.clone(), move |ctx, tx| op_rollback(&ctx, &e6, &tx))?,
    )?;
    let e7 = env.clone();
    ops.set(
        "op_vael_db_tx_savepoint",
        Function::new(ctx.clone(), move |ctx, tx, act, name| {
            op_savepoint(&ctx, &e7, &tx, act, name)
        })?,
    )?;
    Ok(())
}

fn op_begin<'js>(ctx: &Ctx<'js>, env: &DbEnv, rid_val: &Opt<Value<'js>>) -> QjsResult<Value<'js>> {
    let rid = match rid_val
        .0
        .as_ref()
        .ok_or_else(DbOpError::closed)
        .and_then(read_handle_id)
    {
        Ok(id) => id,
        Err(e) => return immediate_db_err(ctx, e),
    };
    let DbHandleResource {
        db,
        active_txs,
        closed,
    } = match env.get_db_resource(rid) {
        Ok(r) => r,
        Err(e) => return immediate_db_err(ctx, e),
    };
    let dialect = provider_dialect_str(db.provider_dialect());
    let env_done = env.clone();
    env.reactor.spawn_db_op(
        ctx,
        move |handle| async move {
            let tx_guard = ActiveTxGuard::new(Arc::clone(&db), active_txs, Arc::clone(&closed));
            let mut conn = match db.connection().await {
                Ok(c) => c,
                Err(error) => {
                    tx_guard.finish().await;
                    return Err(DbOpError::from(error));
                }
            };
            if closed.load(Ordering::SeqCst) {
                drop(conn);
                tx_guard.finish().await;
                return Err(DbOpError::closed());
            }
            let (sender, receiver) = mpsc::channel::<TxCommand>(8);
            let (ready_tx, ready_rx) = oneshot::channel::<Result<(), DbError>>();
            drop(handle.spawn(async move {
                let guard = tx_guard;
                {
                    match conn.begin().await {
                        Ok(tx) => {
                            let _ = ready_tx.send(Ok(()));
                            run_tx_task(tx, receiver).await;
                        }
                        Err(error) => {
                            let _ = ready_tx.send(Err(error));
                        }
                    }
                }
                drop(conn);
                guard.finish().await;
            }));
            match ready_rx.await {
                Ok(Ok(())) => Ok((sender, closed)),
                Ok(Err(error)) => Err(DbOpError::from(error)),
                Err(_) => Err(DbOpError::new(
                    DbErrorCode::Database,
                    "database transaction task terminated unexpectedly",
                )),
            }
        },
        move |ctx, res| match res {
            Ok((sender, closed)) => {
                if closed.load(Ordering::SeqCst) || env_done.get_db(rid).is_err() {
                    if let Ok(handle) = env_done.reactor.tokio_handle() {
                        drop(handle.spawn(async move {
                            let _ = send_tx_request(sender, |reply| TxCommand::Rollback { reply })
                                .await;
                        }));
                    }
                    return DbOpOutcome::Err(DbOpError::closed()).into_js_value(ctx);
                }
                match env_done.state.borrow_mut().insert_tx(sender) {
                    Ok(tx_id) => DbOpOutcome::Handle { id: tx_id, dialect }.into_js_value(ctx),
                    Err(e) => DbOpOutcome::Err(e).into_js_value(ctx),
                }
            }
            Err(e) => DbOpOutcome::Err(e).into_js_value(ctx),
        },
    )
}

fn op_execute<'js>(
    ctx: &Ctx<'js>,
    env: &DbEnv,
    tx_val: &Opt<Value<'js>>,
    sql_val: Opt<Value<'js>>,
    params_val: Opt<Value<'js>>,
    options_val: Opt<Value<'js>>,
) -> QjsResult<Value<'js>> {
    let tx_id = match tx_val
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
    let sender = match env.get_tx(tx_id) {
        Ok(s) => s,
        Err(e) => return immediate_db_err(ctx, e),
    };
    env.reactor.spawn_db_op(
        ctx,
        |_handle| async move {
            send_tx_request(sender, |reply| TxCommand::Execute {
                sql,
                params,
                timeout,
                reply,
            })
            .await
        },
        |ctx, res| match res {
            Ok(rows_affected) => DbOpOutcome::Execute { rows_affected }.into_js_value(ctx),
            Err(e) => DbOpOutcome::Err(e).into_js_value(ctx),
        },
    )
}

fn op_query<'js>(
    ctx: &Ctx<'js>,
    env: &DbEnv,
    tx_val: &Opt<Value<'js>>,
    sql_val: Opt<Value<'js>>,
    params_val: Opt<Value<'js>>,
    options_val: Opt<Value<'js>>,
    single: bool,
) -> QjsResult<Value<'js>> {
    let tx_id = match tx_val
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
    let sender = match env.get_tx(tx_id) {
        Ok(s) => s,
        Err(e) => return immediate_db_err(ctx, e),
    };
    if single {
        env.reactor.spawn_db_op(
            ctx,
            |_handle| async move {
                send_tx_request(sender, |reply| TxCommand::QueryOne {
                    sql,
                    params,
                    limit,
                    timeout,
                    reply,
                })
                .await
            },
            |ctx, res| match res {
                Ok(row) => DbOpOutcome::Row(row).into_js_value(ctx),
                Err(e) => DbOpOutcome::Err(e).into_js_value(ctx),
            },
        )
    } else {
        env.reactor.spawn_db_op(
            ctx,
            |_handle| async move {
                send_tx_request(sender, |reply| TxCommand::Query {
                    sql,
                    params,
                    limit,
                    timeout,
                    reply,
                })
                .await
            },
            |ctx, res| match res {
                Ok(rows) => DbOpOutcome::Rows(rows).into_js_value(ctx),
                Err(e) => DbOpOutcome::Err(e).into_js_value(ctx),
            },
        )
    }
}

fn op_commit<'js>(ctx: &Ctx<'js>, env: &DbEnv, tx_val: &Opt<Value<'js>>) -> QjsResult<Value<'js>> {
    let Ok(tx_id) = tx_val
        .0
        .as_ref()
        .ok_or_else(DbOpError::closed)
        .and_then(read_handle_id)
    else {
        return immediate_db_err(ctx, DbOpError::closed());
    };
    let Some(sender) = env.state.borrow_mut().txs.remove(&tx_id) else {
        return immediate_db_err(ctx, DbOpError::closed());
    };
    env.reactor.spawn_db_op(
        ctx,
        |_handle| async move {
            match send_tx_request(sender, |reply| TxCommand::Commit { reply }).await {
                Ok(()) => DbOpOutcome::Unit,
                Err(e) => DbOpOutcome::Err(e),
            }
        },
        |ctx, outcome| outcome.into_js_value(ctx),
    )
}

fn op_rollback<'js>(
    ctx: &Ctx<'js>,
    env: &DbEnv,
    tx_val: &Opt<Value<'js>>,
) -> QjsResult<Value<'js>> {
    let Ok(tx_id) = tx_val
        .0
        .as_ref()
        .ok_or_else(DbOpError::closed)
        .and_then(read_handle_id)
    else {
        return resolved_promise(ctx, DbOpOutcome::Unit.into_js_value(ctx)?);
    };
    let Some(sender) = env.state.borrow_mut().txs.remove(&tx_id) else {
        return resolved_promise(ctx, DbOpOutcome::Unit.into_js_value(ctx)?);
    };
    env.reactor.spawn_db_op(
        ctx,
        |_handle| async move {
            let _ = send_tx_request(sender, |reply| TxCommand::Rollback { reply }).await;
            DbOpOutcome::Unit
        },
        |ctx, outcome| outcome.into_js_value(ctx),
    )
}

fn op_savepoint<'js>(
    ctx: &Ctx<'js>,
    env: &DbEnv,
    tx_val: &Opt<Value<'js>>,
    action_val: Opt<Value<'js>>,
    name_val: Opt<Value<'js>>,
) -> QjsResult<Value<'js>> {
    let tx_id = match tx_val
        .0
        .as_ref()
        .ok_or_else(DbOpError::closed)
        .and_then(read_handle_id)
    {
        Ok(id) => id,
        Err(e) => return immediate_db_err(ctx, e),
    };
    let action = match read_sql_text(
        &action_val
            .0
            .unwrap_or_else(|| Value::new_undefined(ctx.clone())),
    ) {
        Ok(a) => a,
        Err(e) => return immediate_db_err(ctx, e),
    };
    let name = match read_js_string(
        &name_val
            .0
            .unwrap_or_else(|| Value::new_undefined(ctx.clone())),
        DbErrorCode::InvalidParam,
        "savepoint name must be valid UTF-8",
    ) {
        Ok(n) => n,
        Err(e) => return immediate_db_err(ctx, e),
    };
    if !matches!(action.as_str(), "enter" | "release" | "rollback") {
        return immediate_db_err(
            ctx,
            DbOpError::invalid_param("savepoint action must be enter, release, or rollback"),
        );
    }
    let sender = match env.get_tx(tx_id) {
        Ok(s) => s,
        Err(e) => return immediate_db_err(ctx, e),
    };
    env.reactor.spawn_db_op(
        ctx,
        |_handle| async move {
            let res = match action.as_str() {
                "enter" => {
                    send_tx_op_request(sender, |reply| TxCommand::SavepointEnter { name, reply })
                        .await
                }
                "release" => {
                    send_tx_op_request(sender, |reply| TxCommand::SavepointRelease { name, reply })
                        .await
                }
                _ => {
                    send_tx_op_request(sender, |reply| TxCommand::SavepointRollback { name, reply })
                        .await
                }
            };
            match res {
                Ok(()) => DbOpOutcome::Unit,
                Err(e) => DbOpOutcome::Err(e),
            }
        },
        |ctx, outcome| outcome.into_js_value(ctx),
    )
}
