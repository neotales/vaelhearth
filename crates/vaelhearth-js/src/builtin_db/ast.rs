//! Safe `QuickJS` plain-object AST decoder for `vael:db` query builders and
//! `sql` fragments (zero `unsafe`).

use rquickjs::{Array, Ctx, Object, Value};
use vaeljs_dbapi::Value as DbValue;
use vaeljs_dbapi::ast::{
    AstError, JsCte, JsDelete, JsExpr, JsInsert, JsJoinClause, JsOnConflict, JsOrderBy, JsSelect,
    JsSelectItem, JsSetOpKind, JsSqlSegment, JsTableRef, JsUpdate, MAX_AST_DEPTH, MAX_AST_NODES,
    MAX_BY_DIALECT_OVERRIDES, ParsedJsAst, decode_bin_op, decode_join_kind, decode_lock_mode,
    decode_set_op_kind,
};
use vaeljs_dbapi::query::OrderDir;

use super::codec::{
    DbErrorCode, DbOpError, MAX_DB_PARAMS, MAX_SAFE_INTEGER_F64, MAX_SQL_LEN, is_plain_object,
    js_value_to_value, own_array_element, own_data_property_opt, own_enumerable_string_entries,
    read_js_string,
};

struct AstDecoder {
    depth: usize,
    nodes: usize,
    param_refs: usize,
}

impl AstDecoder {
    const fn new() -> Self {
        Self {
            depth: 0,
            nodes: 0,
            param_refs: 0,
        }
    }

    fn enter(&mut self) -> Result<(), DbOpError> {
        if self.depth >= MAX_AST_DEPTH {
            return Err(DbOpError::from(AstError::too_deep()));
        }
        self.bump_node()?;
        self.depth += 1;
        Ok(())
    }

    fn exit(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn bump_node(&mut self) -> Result<(), DbOpError> {
        if self.nodes >= MAX_AST_NODES {
            return Err(DbOpError::invalid_param(
                "query AST exceeds maximum node limit",
            ));
        }
        self.nodes += 1;
        Ok(())
    }

    fn bump_params(&mut self, count: usize) -> Result<(), DbOpError> {
        self.param_refs = self
            .param_refs
            .checked_add(count)
            .filter(|&n| n <= MAX_DB_PARAMS)
            .ok_or_else(|| DbOpError::invalid_param("query parameter count exceeds limit"))?;
        Ok(())
    }
}

fn require_plain_object<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
    context: &'static str,
) -> Result<Object<'js>, DbOpError> {
    if !is_plain_object(ctx, value) {
        return Err(DbOpError::invalid_param(context));
    }
    value
        .clone()
        .into_object()
        .ok_or_else(|| DbOpError::invalid_param(context))
}

fn require_array<'js>(value: &Value<'js>, context: &'static str) -> Result<Array<'js>, DbOpError> {
    if value.is_proxy() || !value.is_array() {
        return Err(DbOpError::invalid_param(context));
    }
    value
        .clone()
        .into_array()
        .ok_or_else(|| DbOpError::invalid_param(context))
}

fn required_prop<'js>(
    ctx: &Ctx<'js>,
    object: &Object<'js>,
    name: &str,
    err_msg: &'static str,
) -> Result<Value<'js>, DbOpError> {
    own_data_property_opt(ctx, object, name)?.ok_or_else(|| DbOpError::invalid_param(err_msg))
}

fn read_ast_string(value: &Value<'_>, err_msg: &'static str) -> Result<String, DbOpError> {
    let s = read_js_string(value, DbErrorCode::InvalidParam, err_msg)?;
    if s.len() > MAX_SQL_LEN {
        return Err(DbOpError::invalid_param("AST string exceeds 4 MiB limit"));
    }
    Ok(s)
}

fn required_string<'js>(
    ctx: &Ctx<'js>,
    object: &Object<'js>,
    name: &str,
    err_msg: &'static str,
) -> Result<String, DbOpError> {
    let val = required_prop(ctx, object, name, err_msg)?;
    read_ast_string(&val, err_msg)
}

fn optional_string<'js>(
    ctx: &Ctx<'js>,
    object: &Object<'js>,
    name: &str,
    err_msg: &'static str,
) -> Result<Option<String>, DbOpError> {
    match own_data_property_opt(ctx, object, name)? {
        Some(val) => read_ast_string(&val, err_msg).map(Some),
        None => Ok(None),
    }
}

fn optional_bool<'js>(
    ctx: &Ctx<'js>,
    object: &Object<'js>,
    name: &str,
    err_msg: &'static str,
) -> Result<Option<bool>, DbOpError> {
    match own_data_property_opt(ctx, object, name)? {
        Some(val) => val
            .as_bool()
            .ok_or_else(|| DbOpError::invalid_param(err_msg))
            .map(Some),
        None => Ok(None),
    }
}

fn read_non_neg_u64(value: &Value<'_>, err_msg: &'static str) -> Result<u64, DbOpError> {
    if let Some(i) = value.as_int() {
        return u64::try_from(i).map_err(|_| DbOpError::invalid_param(err_msg));
    }
    let Some(num) = value.as_float() else {
        return Err(DbOpError::invalid_param(err_msg));
    };
    if !num.is_finite() || num.fract() != 0.0 || !(0.0..=MAX_SAFE_INTEGER_F64).contains(&num) {
        return Err(DbOpError::invalid_param(err_msg));
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    Ok(num as u64)
}

fn read_index_usize(value: &Value<'_>, err_msg: &'static str) -> Result<usize, DbOpError> {
    let n = read_non_neg_u64(value, err_msg)?;
    usize::try_from(n).map_err(|_| DbOpError::invalid_param(err_msg))
}

fn bounded_array_len_u32(len: usize, msg: &'static str) -> Result<u32, DbOpError> {
    if len > MAX_AST_NODES {
        return Err(DbOpError::invalid_param(
            "query AST exceeds maximum node limit",
        ));
    }
    u32::try_from(len).map_err(|_| DbOpError::invalid_param(msg))
}

fn read_string_array<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
    decoder: &mut AstDecoder,
    err_msg: &'static str,
) -> Result<Vec<String>, DbOpError> {
    let array = require_array(value, err_msg)?;
    let len_u32 = bounded_array_len_u32(array.len(), "query AST exceeds maximum node limit")?;
    let mut out = Vec::with_capacity(array.len());
    for i in 0..len_u32 {
        decoder.bump_node()?;
        let item = own_array_element(ctx, &array, i)?;
        out.push(read_ast_string(&item, err_msg)?);
    }
    Ok(out)
}

pub(crate) fn decode_value_list<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
) -> Result<Vec<DbValue>, DbOpError> {
    if value.is_undefined() || value.is_null() {
        return Ok(Vec::new());
    }
    let array = require_array(value, "query parameters must be an array")?;
    let len = array.len();
    if len > MAX_DB_PARAMS {
        return Err(DbOpError::invalid_param(
            "query parameter count exceeds limit",
        ));
    }
    let len_u32 = u32::try_from(len)
        .map_err(|_| DbOpError::invalid_param("query parameter count exceeds limit"))?;
    let mut out = Vec::with_capacity(len);
    for idx in 0..len_u32 {
        let item = own_array_element(ctx, &array, idx)?;
        out.push(js_value_to_value(ctx, &item)?);
    }
    Ok(out)
}

pub(crate) fn decode_ast<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
) -> Result<ParsedJsAst, DbOpError> {
    let mut decoder = AstDecoder::new();
    let obj = require_plain_object(ctx, value, "query AST must be a plain object")?;
    let kind = required_string(ctx, &obj, "kind", "query AST requires a string kind")?;
    match kind.as_str() {
        "select" => decode_select(ctx, &obj, &mut decoder).map(ParsedJsAst::Select),
        "insert" => decode_insert(ctx, &obj, &mut decoder).map(ParsedJsAst::Insert),
        "update" => decode_update(ctx, &obj, &mut decoder).map(ParsedJsAst::Update),
        "delete" => decode_delete(ctx, &obj, &mut decoder).map(ParsedJsAst::Delete),
        "sql_fragment" => {
            decode_sql_segments(ctx, &obj, &mut decoder).map(ParsedJsAst::SqlFragment)
        }
        _ => Err(DbOpError::invalid_param("unknown query AST kind")),
    }
}

fn decode_table_ref<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
    decoder: &mut AstDecoder,
) -> Result<JsTableRef, DbOpError> {
    decoder.bump_node()?;
    if value.is_string() {
        return Ok(JsTableRef {
            name: read_ast_string(value, "table name must be a string")?,
            schema: None,
            alias: None,
        });
    }
    let obj = require_plain_object(
        ctx,
        value,
        "table reference must be a string or plain object",
    )?;
    Ok(JsTableRef {
        name: required_string(ctx, &obj, "name", "table reference requires a string name")?,
        schema: optional_string(ctx, &obj, "schema", "table schema must be a string")?,
        alias: optional_string(ctx, &obj, "as", "table alias must be a string")?,
    })
}

fn decode_select_item<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
    decoder: &mut AstDecoder,
) -> Result<JsSelectItem, DbOpError> {
    decoder.enter()?;
    let res = (|| {
        if value.is_string() {
            let col = read_ast_string(value, "select column must be a string")?;
            return Ok(JsSelectItem::Expr {
                expr: JsExpr::Col {
                    table: None,
                    column: col,
                },
                alias: None,
            });
        }
        let obj = require_plain_object(ctx, value, "select item must be a plain object")?;
        let kind = required_string(ctx, &obj, "kind", "select item requires a string kind")?;
        match kind.as_str() {
            "star" => Ok(JsSelectItem::Star),
            "tableStar" => Ok(JsSelectItem::TableStar(required_string(
                ctx,
                &obj,
                "table",
                "tableStar requires a string table",
            )?)),
            "expr" => Ok(JsSelectItem::Expr {
                expr: decode_expr(
                    ctx,
                    &required_prop(ctx, &obj, "expr", "select item requires expr")?,
                    decoder,
                )?,
                alias: optional_string(ctx, &obj, "alias", "select alias must be a string")?,
            }),
            "col" => Ok(JsSelectItem::Expr {
                expr: JsExpr::Col {
                    table: optional_string(
                        ctx,
                        &obj,
                        "table",
                        "column ref table must be a string",
                    )?,
                    column: required_string(ctx, &obj, "column", "column ref requires column")?,
                },
                alias: optional_string(ctx, &obj, "alias", "select alias must be a string")?,
            }),
            _ => Err(DbOpError::invalid_param("unknown select item kind")),
        }
    })();
    decoder.exit();
    res
}

fn decode_select_items<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
    decoder: &mut AstDecoder,
) -> Result<Vec<JsSelectItem>, DbOpError> {
    let array = require_array(value, "select items must be an array")?;
    let len_u32 = bounded_array_len_u32(array.len(), "query AST exceeds maximum node limit")?;
    let mut out = Vec::with_capacity(array.len());
    for i in 0..len_u32 {
        let item = own_array_element(ctx, &array, i)?;
        out.push(decode_select_item(ctx, &item, decoder)?);
    }
    Ok(out)
}

fn decode_sql_segments<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    decoder: &mut AstDecoder,
) -> Result<Vec<JsSqlSegment>, DbOpError> {
    let seg_val = required_prop(ctx, obj, "segments", "sql fragment requires segments")?;
    let array = require_array(&seg_val, "sql fragment segments must be an array")?;
    let len_u32 = bounded_array_len_u32(array.len(), "query AST exceeds maximum node limit")?;
    let mut out = Vec::with_capacity(array.len());
    for i in 0..len_u32 {
        decoder.bump_node()?;
        let item = own_array_element(ctx, &array, i)?;
        let seg_obj = require_plain_object(ctx, &item, "sql segment must be a plain object")?;
        let kind = required_string(ctx, &seg_obj, "kind", "sql segment requires kind")?;
        out.push(match kind.as_str() {
            "text" => JsSqlSegment::Text(required_string(
                ctx,
                &seg_obj,
                "text",
                "text segment requires string",
            )?),
            "param" => {
                decoder.bump_params(1)?;
                let iv = required_prop(ctx, &seg_obj, "index", "param segment requires index")?;
                JsSqlSegment::Param(read_index_usize(&iv, "param index must be an integer")?)
            }
            "ident" => JsSqlSegment::Ident {
                table: optional_string(
                    ctx,
                    &seg_obj,
                    "table",
                    "ident segment table must be a string",
                )?,
                column: required_string(ctx, &seg_obj, "column", "ident segment requires column")?,
            },
            "raw" => decode_raw_sql_segment(ctx, &seg_obj, decoder)?,
            _ => return Err(DbOpError::invalid_param("unknown sql segment kind")),
        });
    }
    Ok(out)
}

fn decode_raw_sql_segment<'js>(
    ctx: &Ctx<'js>,
    seg_obj: &Object<'js>,
    decoder: &mut AstDecoder,
) -> Result<JsSqlSegment, DbOpError> {
    let sql = required_string(ctx, seg_obj, "sql", "raw segment requires sql")?;
    let mut param_indices = Vec::new();
    if let Some(p_val) = own_data_property_opt(ctx, seg_obj, "paramIndices")? {
        let p_arr = require_array(&p_val, "raw segment paramIndices must be an array")?;
        decoder.bump_params(p_arr.len())?;
        let p_len_u32 = bounded_array_len_u32(p_arr.len(), "query parameter count exceeds limit")?;
        param_indices.reserve(p_arr.len());
        for j in 0..p_len_u32 {
            let iv = own_array_element(ctx, &p_arr, j)?;
            param_indices.push(read_index_usize(&iv, "raw param index must be an integer")?);
        }
    }
    Ok(JsSqlSegment::Raw { sql, param_indices })
}

fn decode_expr_list<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
    decoder: &mut AstDecoder,
    err_msg: &'static str,
) -> Result<Vec<JsExpr>, DbOpError> {
    let array = require_array(value, err_msg)?;
    let len_u32 = bounded_array_len_u32(array.len(), "query AST exceeds maximum node limit")?;
    let mut out = Vec::with_capacity(array.len());
    for i in 0..len_u32 {
        let item = own_array_element(ctx, &array, i)?;
        out.push(decode_expr(ctx, &item, decoder)?);
    }
    Ok(out)
}

fn decode_expr_kind<'js>(ctx: &Ctx<'js>, obj: &Object<'js>) -> Result<String, DbOpError> {
    if let Some(k) = optional_string(ctx, obj, "kind", "expression kind must be a string")? {
        return Ok(k);
    }
    if let Some(vk) = optional_string(ctx, obj, "__vaelDbKind", "expression kind must be a string")?
    {
        return match vk.as_str() {
            "column" => Ok("col".to_owned()),
            "sql_fragment" => Ok("sql_fragment".to_owned()),
            _ => Err(DbOpError::invalid_param("unknown expression AST kind")),
        };
    }
    Err(DbOpError::invalid_param(
        "expression AST node requires kind",
    ))
}

fn decode_expr<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
    decoder: &mut AstDecoder,
) -> Result<JsExpr, DbOpError> {
    decoder.enter()?;
    let res = (|| {
        let obj = require_plain_object(ctx, value, "expression AST node must be a plain object")?;
        let kind = decode_expr_kind(ctx, &obj)?;
        decode_expr_by_kind(ctx, &obj, &kind, decoder)
    })();
    decoder.exit();
    res
}

fn decode_expr_by_kind<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    kind: &str,
    decoder: &mut AstDecoder,
) -> Result<JsExpr, DbOpError> {
    match kind {
        "col" => Ok(JsExpr::Col {
            table: optional_string(
                ctx,
                obj,
                "table",
                "column expression table must be a string",
            )?,
            column: required_string(ctx, obj, "column", "column expression requires column")?,
        }),
        "param" => {
            decoder.bump_params(1)?;
            let idx_val = required_prop(ctx, obj, "index", "param expression requires index")?;
            Ok(JsExpr::Param(read_index_usize(
                &idx_val,
                "param index must be a non-negative integer",
            )?))
        }
        "null" => Ok(JsExpr::Null),
        "wildcard" => Ok(JsExpr::Wildcard),
        "excluded" => Ok(JsExpr::Excluded(required_string(
            ctx,
            obj,
            "column",
            "excluded expression requires column",
        )?)),
        "binary" => decode_expr_binary(ctx, obj, decoder),
        "and" => Ok(JsExpr::And(decode_expr_list(
            ctx,
            &required_prop(ctx, obj, "items", "and expression requires items")?,
            decoder,
            "and items must be an array",
        )?)),
        "or" => Ok(JsExpr::Or(decode_expr_list(
            ctx,
            &required_prop(ctx, obj, "items", "or expression requires items")?,
            decoder,
            "or items must be an array",
        )?)),
        "not" => Ok(JsExpr::Not(Box::new(decode_child_expr(
            ctx, obj, "not", decoder,
        )?))),
        "neg" => Ok(JsExpr::Neg(Box::new(decode_child_expr(
            ctx, obj, "neg", decoder,
        )?))),
        "isNull" => Ok(JsExpr::IsNull(Box::new(decode_child_expr(
            ctx, obj, "isNull", decoder,
        )?))),
        "isNotNull" => Ok(JsExpr::IsNotNull(Box::new(decode_child_expr(
            ctx,
            obj,
            "isNotNull",
            decoder,
        )?))),
        "in" => decode_expr_in_list(ctx, obj, decoder, false),
        "notIn" => decode_expr_in_list(ctx, obj, decoder, true),
        "inSubquery" => decode_expr_in_subquery(ctx, obj, decoder, false),
        "notInSubquery" => decode_expr_in_subquery(ctx, obj, decoder, true),
        "between" => decode_expr_between(ctx, obj, decoder),
        "func" => decode_expr_func(ctx, obj, decoder),
        "case" => decode_expr_case(ctx, obj, decoder),
        "subquery" => {
            let q = required_prop(ctx, obj, "query", "subquery expression requires query")?;
            let q_obj = require_plain_object(ctx, &q, "subquery must be a select AST")?;
            Ok(JsExpr::Subquery(Box::new(decode_select(
                ctx, &q_obj, decoder,
            )?)))
        }
        "exists" => {
            let q = required_prop(ctx, obj, "query", "exists expression requires query")?;
            let q_obj = require_plain_object(ctx, &q, "exists must be a select AST")?;
            Ok(JsExpr::Exists(Box::new(decode_select(
                ctx, &q_obj, decoder,
            )?)))
        }
        "raw" => decode_expr_raw(ctx, obj, decoder),
        "sql_fragment" => Ok(JsExpr::SqlFragment(decode_sql_segments(ctx, obj, decoder)?)),
        "byDialect" => decode_expr_by_dialect(ctx, obj, decoder),
        _ => Err(DbOpError::invalid_param("unknown expression AST kind")),
    }
}

fn decode_child_expr<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    label: &str,
    decoder: &mut AstDecoder,
) -> Result<JsExpr, DbOpError> {
    let msg = match label {
        "not" => "not expression requires expr",
        "neg" => "neg expression requires expr",
        "isNull" => "isNull expression requires expr",
        _ => "isNotNull expression requires expr",
    };
    let child = required_prop(ctx, obj, "expr", msg)?;
    decode_expr(ctx, &child, decoder)
}

fn decode_expr_binary<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    decoder: &mut AstDecoder,
) -> Result<JsExpr, DbOpError> {
    let op = decode_bin_op(&required_string(
        ctx,
        obj,
        "op",
        "binary expression requires op",
    )?)?;
    let left = decode_expr(
        ctx,
        &required_prop(ctx, obj, "left", "binary expression requires left")?,
        decoder,
    )?;
    let right = decode_expr(
        ctx,
        &required_prop(ctx, obj, "right", "binary expression requires right")?,
        decoder,
    )?;
    Ok(JsExpr::Binary {
        op,
        left: Box::new(left),
        right: Box::new(right),
    })
}

fn decode_expr_in_list<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    decoder: &mut AstDecoder,
    negated: bool,
) -> Result<JsExpr, DbOpError> {
    let expr = decode_expr(
        ctx,
        &required_prop(ctx, obj, "expr", "in expression requires expr")?,
        decoder,
    )?;
    let list = decode_expr_list(
        ctx,
        &required_prop(ctx, obj, "list", "in expression requires list")?,
        decoder,
        "in list must be an array",
    )?;
    Ok(JsExpr::InList {
        expr: Box::new(expr),
        list,
        negated,
    })
}

fn decode_expr_in_subquery<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    decoder: &mut AstDecoder,
    negated: bool,
) -> Result<JsExpr, DbOpError> {
    let expr = decode_expr(
        ctx,
        &required_prop(ctx, obj, "expr", "inSubquery expression requires expr")?,
        decoder,
    )?;
    let q = required_prop(ctx, obj, "query", "inSubquery expression requires query")?;
    let q_obj = require_plain_object(ctx, &q, "subquery must be a select AST")?;
    Ok(JsExpr::InSubquery {
        expr: Box::new(expr),
        query: Box::new(decode_select(ctx, &q_obj, decoder)?),
        negated,
    })
}

fn decode_expr_between<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    decoder: &mut AstDecoder,
) -> Result<JsExpr, DbOpError> {
    let expr = decode_expr(
        ctx,
        &required_prop(ctx, obj, "expr", "between expression requires expr")?,
        decoder,
    )?;
    let low = decode_expr(
        ctx,
        &required_prop(ctx, obj, "low", "between expression requires low")?,
        decoder,
    )?;
    let high = decode_expr(
        ctx,
        &required_prop(ctx, obj, "high", "between expression requires high")?,
        decoder,
    )?;
    let negated =
        optional_bool(ctx, obj, "negated", "between negated must be a boolean")?.unwrap_or(false);
    Ok(JsExpr::Between {
        expr: Box::new(expr),
        low: Box::new(low),
        high: Box::new(high),
        negated,
    })
}

fn decode_expr_func<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    decoder: &mut AstDecoder,
) -> Result<JsExpr, DbOpError> {
    let name = required_string(ctx, obj, "name", "func expression requires name")?;
    let args = match own_data_property_opt(ctx, obj, "args")? {
        Some(v) => decode_expr_list(ctx, &v, decoder, "func args must be an array")?,
        None => Vec::new(),
    };
    let distinct =
        optional_bool(ctx, obj, "distinct", "func distinct must be a boolean")?.unwrap_or(false);
    Ok(JsExpr::Func {
        name,
        args,
        distinct,
    })
}

fn decode_expr_case<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    decoder: &mut AstDecoder,
) -> Result<JsExpr, DbOpError> {
    let wt_val = required_prop(ctx, obj, "whenThen", "case expression requires whenThen")?;
    let wt_arr = require_array(&wt_val, "case whenThen must be an array")?;
    let len_u32 = bounded_array_len_u32(wt_arr.len(), "query AST exceeds maximum node limit")?;
    let mut when_then = Vec::with_capacity(wt_arr.len());
    for i in 0..len_u32 {
        decoder.bump_node()?;
        let arm_val = own_array_element(ctx, &wt_arr, i)?;
        let arm_obj = require_plain_object(ctx, &arm_val, "case branch must be a plain object")?;
        when_then.push((
            decode_expr(
                ctx,
                &required_prop(ctx, &arm_obj, "when", "case branch requires when")?,
                decoder,
            )?,
            decode_expr(
                ctx,
                &required_prop(ctx, &arm_obj, "then", "case branch requires then")?,
                decoder,
            )?,
        ));
    }
    let else_expr = match own_data_property_opt(ctx, obj, "elseExpr")? {
        Some(e_val) => Some(Box::new(decode_expr(ctx, &e_val, decoder)?)),
        None => None,
    };
    Ok(JsExpr::Case {
        when_then,
        else_expr,
    })
}

fn decode_expr_raw<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    decoder: &mut AstDecoder,
) -> Result<JsExpr, DbOpError> {
    let sql = required_string(ctx, obj, "sql", "raw expression requires sql")?;
    let mut param_indices = Vec::new();
    if let Some(p_val) = own_data_property_opt(ctx, obj, "paramIndices")? {
        let p_arr = require_array(&p_val, "raw paramIndices must be an array")?;
        decoder.bump_params(p_arr.len())?;
        let len_u32 = bounded_array_len_u32(p_arr.len(), "query parameter count exceeds limit")?;
        param_indices.reserve(p_arr.len());
        for i in 0..len_u32 {
            let iv = own_array_element(ctx, &p_arr, i)?;
            param_indices.push(read_index_usize(&iv, "raw param index must be an integer")?);
        }
    }
    let mut inline_params = Vec::new();
    if let Some(p_val) = own_data_property_opt(ctx, obj, "params")? {
        let p_arr = require_array(&p_val, "query parameters must be an array")?;
        decoder.bump_params(p_arr.len())?;
        let len_u32 = bounded_array_len_u32(p_arr.len(), "query parameter count exceeds limit")?;
        inline_params.reserve(p_arr.len());
        for i in 0..len_u32 {
            let item = own_array_element(ctx, &p_arr, i)?;
            inline_params.push(js_value_to_value(ctx, &item)?);
        }
    }
    Ok(JsExpr::Raw {
        sql,
        param_indices,
        inline_params,
    })
}

fn decode_expr_by_dialect<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    decoder: &mut AstDecoder,
) -> Result<JsExpr, DbOpError> {
    let default = match own_data_property_opt(ctx, obj, "default")? {
        Some(d_val) => Some(Box::new(decode_expr(ctx, &d_val, decoder)?)),
        None => None,
    };
    let mut overrides = Vec::new();
    if let Some(ov_val) = own_data_property_opt(ctx, obj, "overrides")? {
        let ov_arr = require_array(&ov_val, "byDialect overrides must be an array")?;
        if ov_arr.len() > MAX_BY_DIALECT_OVERRIDES {
            return Err(DbOpError::invalid_param(
                "byDialect overrides exceed dialect count",
            ));
        }
        let len_u32 = u32::try_from(ov_arr.len())
            .map_err(|_| DbOpError::invalid_param("byDialect overrides exceed dialect count"))?;
        for i in 0..len_u32 {
            decoder.bump_node()?;
            let entry = own_array_element(ctx, &ov_arr, i)?;
            let entry_obj =
                require_plain_object(ctx, &entry, "byDialect override must be a plain object")?;
            let dialect = required_string(
                ctx,
                &entry_obj,
                "dialect",
                "byDialect override requires dialect",
            )?;
            let expr = decode_expr(
                ctx,
                &required_prop(ctx, &entry_obj, "expr", "byDialect override requires expr")?,
                decoder,
            )?;
            overrides.push((dialect, expr));
        }
    }
    Ok(JsExpr::ByDialect { default, overrides })
}

fn decode_ctes<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    decoder: &mut AstDecoder,
) -> Result<Vec<JsCte>, DbOpError> {
    let Some(ctes_val) = own_data_property_opt(ctx, obj, "ctes")? else {
        return Ok(Vec::new());
    };
    let arr = require_array(&ctes_val, "ctes must be an array")?;
    let len_u32 = bounded_array_len_u32(arr.len(), "query AST exceeds maximum node limit")?;
    let mut ctes = Vec::with_capacity(arr.len());
    for i in 0..len_u32 {
        decoder.bump_node()?;
        let item = own_array_element(ctx, &arr, i)?;
        let cte_obj = require_plain_object(ctx, &item, "CTE must be a plain object")?;
        let name = required_string(ctx, &cte_obj, "name", "CTE requires a string name")?;
        let recursive = optional_bool(
            ctx,
            &cte_obj,
            "recursive",
            "CTE recursive must be a boolean",
        )?
        .unwrap_or(false);
        let q_val = required_prop(ctx, &cte_obj, "query", "CTE requires query")?;
        let q_obj = require_plain_object(ctx, &q_val, "CTE query must be a select AST")?;
        ctes.push(JsCte {
            name,
            recursive,
            query: Box::new(decode_select(ctx, &q_obj, decoder)?),
        });
    }
    Ok(ctes)
}

fn decode_joins<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    decoder: &mut AstDecoder,
) -> Result<Vec<JsJoinClause>, DbOpError> {
    let Some(joins_val) = own_data_property_opt(ctx, obj, "joins")? else {
        return Ok(Vec::new());
    };
    let arr = require_array(&joins_val, "joins must be an array")?;
    let len_u32 = bounded_array_len_u32(arr.len(), "query AST exceeds maximum node limit")?;
    let mut joins = Vec::with_capacity(arr.len());
    for i in 0..len_u32 {
        decoder.bump_node()?;
        let item = own_array_element(ctx, &arr, i)?;
        let j_obj = require_plain_object(ctx, &item, "join must be a plain object")?;
        let kind = decode_join_kind(&required_string(ctx, &j_obj, "kind", "join requires kind")?)?;
        let table = decode_table_ref(
            ctx,
            &required_prop(ctx, &j_obj, "table", "join requires table")?,
            decoder,
        )?;
        let on = match own_data_property_opt(ctx, &j_obj, "on")? {
            Some(on_val) => Some(decode_expr(ctx, &on_val, decoder)?),
            None => None,
        };
        joins.push(JsJoinClause { kind, table, on });
    }
    Ok(joins)
}

fn decode_order_by<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    decoder: &mut AstDecoder,
) -> Result<Vec<JsOrderBy>, DbOpError> {
    let Some(ob_val) = own_data_property_opt(ctx, obj, "orderBy")? else {
        return Ok(Vec::new());
    };
    let arr = require_array(&ob_val, "orderBy must be an array")?;
    let len_u32 = bounded_array_len_u32(arr.len(), "query AST exceeds maximum node limit")?;
    let mut order_by = Vec::with_capacity(arr.len());
    for i in 0..len_u32 {
        decoder.bump_node()?;
        let item = own_array_element(ctx, &arr, i)?;
        let ob_obj = require_plain_object(ctx, &item, "orderBy item must be a plain object")?;
        let expr = decode_expr(
            ctx,
            &required_prop(ctx, &ob_obj, "expr", "orderBy item requires expr")?,
            decoder,
        )?;
        let dir = match optional_string(ctx, &ob_obj, "dir", "orderBy dir must be asc or desc")?
            .as_deref()
        {
            None | Some("asc") => OrderDir::Asc,
            Some("desc") => OrderDir::Desc,
            Some(_) => return Err(DbOpError::invalid_param("orderBy dir must be asc or desc")),
        };
        let nulls_first =
            match optional_string(ctx, &ob_obj, "nulls", "orderBy nulls must be first or last")?
                .as_deref()
            {
                None => None,
                Some("first") => Some(true),
                Some("last") => Some(false),
                Some(_) => {
                    return Err(DbOpError::invalid_param(
                        "orderBy nulls must be first or last",
                    ));
                }
            };
        order_by.push(JsOrderBy {
            expr,
            dir,
            nulls_first,
        });
    }
    Ok(order_by)
}

fn decode_set_ops<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    decoder: &mut AstDecoder,
) -> Result<Vec<(JsSetOpKind, JsSelect)>, DbOpError> {
    let Some(so_val) = own_data_property_opt(ctx, obj, "setOps")? else {
        return Ok(Vec::new());
    };
    let arr = require_array(&so_val, "setOps must be an array")?;
    let len_u32 = bounded_array_len_u32(arr.len(), "query AST exceeds maximum node limit")?;
    let mut set_ops = Vec::with_capacity(arr.len());
    for i in 0..len_u32 {
        decoder.bump_node()?;
        let item = own_array_element(ctx, &arr, i)?;
        let so_obj = require_plain_object(ctx, &item, "setOp item must be a plain object")?;
        let op_kind =
            decode_set_op_kind(&required_string(ctx, &so_obj, "op", "setOp requires op")?)?;
        let q_val = required_prop(ctx, &so_obj, "query", "setOp requires query")?;
        let q_obj = require_plain_object(ctx, &q_val, "setOp query must be a select AST")?;
        set_ops.push((op_kind, decode_select(ctx, &q_obj, decoder)?));
    }
    Ok(set_ops)
}

fn decode_select<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    decoder: &mut AstDecoder,
) -> Result<JsSelect, DbOpError> {
    decoder.enter()?;
    let res = (|| {
        let ctes = decode_ctes(ctx, obj, decoder)?;
        let distinct = optional_bool(ctx, obj, "distinct", "select distinct must be a boolean")?
            .unwrap_or(false);
        let items = match own_data_property_opt(ctx, obj, "items")? {
            Some(v) => decode_select_items(ctx, &v, decoder)?,
            None => Vec::new(),
        };
        let from = match own_data_property_opt(ctx, obj, "from")? {
            Some(v) => Some(decode_table_ref(ctx, &v, decoder)?),
            None => None,
        };
        let joins = decode_joins(ctx, obj, decoder)?;
        let where_expr = match own_data_property_opt(ctx, obj, "where")? {
            Some(v) => Some(decode_expr(ctx, &v, decoder)?),
            None => None,
        };
        let group_by = match own_data_property_opt(ctx, obj, "groupBy")? {
            Some(v) => decode_expr_list(ctx, &v, decoder, "groupBy must be an array")?,
            None => Vec::new(),
        };
        let having = match own_data_property_opt(ctx, obj, "having")? {
            Some(v) => Some(decode_expr(ctx, &v, decoder)?),
            None => None,
        };
        let order_by = decode_order_by(ctx, obj, decoder)?;
        let limit = match own_data_property_opt(ctx, obj, "limit")? {
            Some(v) => Some(read_non_neg_u64(
                &v,
                "limit must be a non-negative integer",
            )?),
            None => None,
        };
        let offset = match own_data_property_opt(ctx, obj, "offset")? {
            Some(v) => Some(read_non_neg_u64(
                &v,
                "offset must be a non-negative integer",
            )?),
            None => None,
        };
        let lock = match optional_string(ctx, obj, "lock", "lock mode must be a string")?.as_deref()
        {
            None => None,
            Some(mode) => Some(decode_lock_mode(mode)?),
        };
        let set_ops = decode_set_ops(ctx, obj, decoder)?;
        Ok(JsSelect {
            ctes,
            distinct,
            items,
            from,
            joins,
            where_expr,
            group_by,
            having,
            order_by,
            limit,
            offset,
            lock,
            set_ops,
        })
    })();
    decoder.exit();
    res
}

fn decode_conflict_set_map<'js>(
    ctx: &Ctx<'js>,
    value: &Value<'js>,
    decoder: &mut AstDecoder,
    err_msg: &'static str,
) -> Result<Vec<(String, JsExpr)>, DbOpError> {
    let entries = own_enumerable_string_entries(ctx, value, DbErrorCode::InvalidParam, err_msg)?;
    if entries.len() > MAX_AST_NODES {
        return Err(DbOpError::invalid_param(
            "query AST exceeds maximum node limit",
        ));
    }
    let mut out = Vec::with_capacity(entries.len());
    for (name, val) in entries {
        out.push((name, decode_expr(ctx, &val, decoder)?));
    }
    Ok(out)
}

fn decode_on_conflict<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    decoder: &mut AstDecoder,
) -> Result<Option<JsOnConflict>, DbOpError> {
    let Some(oc_val) = own_data_property_opt(ctx, obj, "onConflict")? else {
        return Ok(None);
    };
    let oc_obj = require_plain_object(ctx, &oc_val, "onConflict must be a plain object")?;
    let mode = required_string(ctx, &oc_obj, "mode", "onConflict requires mode")?;
    match mode.as_str() {
        "ignore" => {
            let target = match own_data_property_opt(ctx, &oc_obj, "target")? {
                Some(v) => {
                    read_string_array(ctx, &v, decoder, "onConflict target must be a string array")?
                }
                None => Vec::new(),
            };
            Ok(Some(JsOnConflict::Ignore { target }))
        }
        "update" => {
            let t_val = required_prop(ctx, &oc_obj, "target", "onConflict update requires target")?;
            let target = read_string_array(
                ctx,
                &t_val,
                decoder,
                "onConflict target must be a string array",
            )?;
            let columns = match own_data_property_opt(ctx, &oc_obj, "columns")? {
                Some(v) => read_string_array(
                    ctx,
                    &v,
                    decoder,
                    "onConflict columns must be a string array",
                )?,
                None => Vec::new(),
            };
            let set = match own_data_property_opt(ctx, &oc_obj, "set")? {
                Some(v) => decode_conflict_set_map(
                    ctx,
                    &v,
                    decoder,
                    "onConflict set must be a plain object",
                )?,
                None => Vec::new(),
            };
            Ok(Some(JsOnConflict::Update {
                target,
                columns,
                set,
            }))
        }
        "insertIgnore" => Ok(Some(JsOnConflict::InsertIgnore)),
        "onDuplicateKeyUpdate" => {
            let columns = match own_data_property_opt(ctx, &oc_obj, "columns")? {
                Some(v) => read_string_array(
                    ctx,
                    &v,
                    decoder,
                    "onDuplicateKeyUpdate columns must be a string array",
                )?,
                None => Vec::new(),
            };
            let set = match own_data_property_opt(ctx, &oc_obj, "set")? {
                Some(v) => decode_conflict_set_map(
                    ctx,
                    &v,
                    decoder,
                    "onDuplicateKeyUpdate set must be a plain object",
                )?,
                None => Vec::new(),
            };
            Ok(Some(JsOnConflict::OnDuplicateKeyUpdate { columns, set }))
        }
        _ => Err(DbOpError::invalid_param("unknown onConflict mode")),
    }
}

fn decode_insert<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    decoder: &mut AstDecoder,
) -> Result<JsInsert, DbOpError> {
    decoder.enter()?;
    let res = (|| {
        let table = decode_table_ref(
            ctx,
            &required_prop(ctx, obj, "table", "insert AST requires table")?,
            decoder,
        )?;
        let columns = match own_data_property_opt(ctx, obj, "columns")? {
            Some(v) => {
                read_string_array(ctx, &v, decoder, "insert columns must be a string array")?
            }
            None => Vec::new(),
        };
        let rows_val = required_prop(ctx, obj, "rows", "insert AST requires rows")?;
        let rows_arr = require_array(&rows_val, "insert rows must be an array")?;
        let len_u32 =
            bounded_array_len_u32(rows_arr.len(), "query AST exceeds maximum node limit")?;
        let mut rows = Vec::with_capacity(rows_arr.len());
        for i in 0..len_u32 {
            let entry_val = own_array_element(ctx, &rows_arr, i)?;
            rows.push(decode_expr_list(
                ctx,
                &entry_val,
                decoder,
                "insert row must be an array of expressions",
            )?);
        }
        let on_conflict = decode_on_conflict(ctx, obj, decoder)?;
        let returning = match own_data_property_opt(ctx, obj, "returning")? {
            Some(v) => decode_select_items(ctx, &v, decoder)?,
            None => Vec::new(),
        };
        Ok(JsInsert {
            table,
            columns,
            rows,
            on_conflict,
            returning,
        })
    })();
    decoder.exit();
    res
}

fn decode_update<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    decoder: &mut AstDecoder,
) -> Result<JsUpdate, DbOpError> {
    decoder.enter()?;
    let res = (|| {
        let table = decode_table_ref(
            ctx,
            &required_prop(ctx, obj, "table", "update AST requires table")?,
            decoder,
        )?;
        let assign_val = required_prop(ctx, obj, "assignments", "update AST requires assignments")?;
        let assign_arr = require_array(&assign_val, "update assignments must be an array")?;
        let len_u32 =
            bounded_array_len_u32(assign_arr.len(), "query AST exceeds maximum node limit")?;
        let mut assignments = Vec::with_capacity(assign_arr.len());
        for i in 0..len_u32 {
            decoder.bump_node()?;
            let item = own_array_element(ctx, &assign_arr, i)?;
            let a_obj =
                require_plain_object(ctx, &item, "update assignment must be a plain object")?;
            let col = required_string(ctx, &a_obj, "column", "update assignment requires column")?;
            let val = required_prop(ctx, &a_obj, "value", "update assignment requires value")?;
            assignments.push((col, decode_expr(ctx, &val, decoder)?));
        }
        let where_expr = match own_data_property_opt(ctx, obj, "where")? {
            Some(v) => Some(decode_expr(ctx, &v, decoder)?),
            None => None,
        };
        let unfiltered = optional_bool(
            ctx,
            obj,
            "unfiltered",
            "update unfiltered must be a boolean",
        )?
        .unwrap_or(false);
        let returning = match own_data_property_opt(ctx, obj, "returning")? {
            Some(v) => decode_select_items(ctx, &v, decoder)?,
            None => Vec::new(),
        };
        Ok(JsUpdate {
            table,
            assignments,
            where_expr,
            unfiltered,
            returning,
        })
    })();
    decoder.exit();
    res
}

fn decode_delete<'js>(
    ctx: &Ctx<'js>,
    obj: &Object<'js>,
    decoder: &mut AstDecoder,
) -> Result<JsDelete, DbOpError> {
    decoder.enter()?;
    let res = (|| {
        let table = decode_table_ref(
            ctx,
            &required_prop(ctx, obj, "table", "delete AST requires table")?,
            decoder,
        )?;
        let where_expr = match own_data_property_opt(ctx, obj, "where")? {
            Some(v) => Some(decode_expr(ctx, &v, decoder)?),
            None => None,
        };
        let unfiltered = optional_bool(
            ctx,
            obj,
            "unfiltered",
            "delete unfiltered must be a boolean",
        )?
        .unwrap_or(false);
        let returning = match own_data_property_opt(ctx, obj, "returning")? {
            Some(v) => decode_select_items(ctx, &v, decoder)?,
            None => Vec::new(),
        };
        Ok(JsDelete {
            table,
            where_expr,
            unfiltered,
            returning,
        })
    })();
    decoder.exit();
    res
}
