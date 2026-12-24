use crate::db::meta::{
    ColumnMeta, TableMeta, bytes_to_hex, decode_cursor, encode_cursor, fetch_table_meta,
    get_session_sql_mode, json_to_mysql_param, raw_pk_to_cursor_json,
};
use crate::db::{
    DbSession, column_kind, mysql_value_to_json, quote_ident, quote_table, row_opt_u64,
};
use crate::error::{AppError, Result};
use crate::guard::validate_raw_where;
use futures_util::StreamExt;
use mysql_async::consts::{ColumnFlags, ColumnType};
use mysql_async::prelude::*;
use mysql_async::{Column, Conn, Params, Value};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::time::Instant;
use tokio::sync::mpsc;

const QUERY_TIMEOUT_SECS: u64 = 30;
pub(crate) const MAX_PAGE_LIMIT: usize = 1000;
const BINARY_CHARSET_ID: u16 = 63;

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum FilterItem {
    Raw {
        raw: String,
    },
    Column {
        column: String,
        op: String,
        #[serde(default)]
        value: JsonValue,
    },
}

#[derive(Debug, Clone, Deserialize)]
pub struct SortItem {
    pub column: String,
    #[serde(default = "default_asc")]
    pub dir: String,
}

fn default_asc() -> String {
    "asc".to_string()
}

fn default_match() -> String {
    "and".to_string()
}

#[derive(Debug, Clone, Deserialize)]
pub struct RowsQueryRequest {
    pub db: String,
    pub name: String,
    #[serde(default)]
    pub filters: Vec<FilterItem>,
    #[serde(rename = "match", default = "default_match")]
    pub match_mode: String,
    #[serde(rename = "rawWhere")]
    pub raw_where: Option<String>,
    #[serde(default)]
    pub sort: Vec<SortItem>,
    pub limit: Option<usize>,
    pub page: Option<u64>,
    pub after: Option<String>,
    pub before: Option<String>,
    #[serde(default)]
    pub last: bool,
    #[serde(rename = "queryId")]
    pub query_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RowsQueryResponse {
    pub columns: Vec<String>,
    pub types: Vec<String>,
    pub rows: Vec<Vec<JsonValue>>,
    pub next: Option<String>,
    pub prev: Option<String>,
    #[serde(rename = "hasMore")]
    pub has_more: bool,
    #[serde(rename = "hasPrev")]
    pub has_prev: bool,
    pub pageable: bool,
    #[serde(rename = "rowsEstimate")]
    pub rows_estimate: u64,
    #[serde(rename = "whereSql", skip_serializing_if = "Option::is_none")]
    pub where_sql: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CountQueryRequest {
    pub db: String,
    pub name: String,
    #[serde(default)]
    pub filters: Vec<FilterItem>,
    #[serde(rename = "match", default = "default_match")]
    pub match_mode: String,
    #[serde(rename = "rawWhere")]
    pub raw_where: Option<String>,
    #[serde(rename = "queryId")]
    pub query_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CountQueryResponse {
    pub count: u64,
    pub ms: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ExportRequest {
    pub db: String,
    pub name: String,
    pub format: String,
    #[serde(default)]
    pub columns: Vec<String>,
    #[serde(default)]
    pub filters: Vec<FilterItem>,
    #[serde(rename = "match", default = "default_match")]
    pub match_mode: String,
    #[serde(rename = "rawWhere")]
    pub raw_where: Option<String>,
    #[serde(default)]
    pub sort: Vec<SortItem>,
    #[serde(default)]
    pub keys: Vec<Vec<JsonValue>>,
    #[serde(rename = "escapeFormulas", default)]
    pub escape_formulas: bool,
    #[serde(rename = "queryId")]
    pub query_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SortDir {
    Asc,
    Desc,
}

impl SortDir {
    fn flip(self) -> Self {
        match self {
            SortDir::Asc => SortDir::Desc,
            SortDir::Desc => SortDir::Asc,
        }
    }

    fn sql(self) -> &'static str {
        match self {
            SortDir::Asc => "ASC",
            SortDir::Desc => "DESC",
        }
    }
}

pub(crate) struct OrderKey {
    pub(crate) col_name: String,
    pub(crate) data_type: String,
    pub(crate) dir: SortDir,
}

/// Executes filtered, sorted, paginated table browsing inside a 30s READ ONLY transaction.
pub async fn query_rows(session: &DbSession, req: &RowsQueryRequest) -> Result<RowsQueryResponse> {
    let mut conn = session.get_conn_for_db(&req.db).await?;
    let meta = fetch_table_meta(&mut conn, &req.db, &req.name).await?;
    if !meta.exists {
        return Err(AppError::not_found("table_not_found", "Table not found"));
    }

    let sql_mode = get_session_sql_mode(&mut conn).await?;
    let (filter_sql, mut params, where_preview) = build_where_clause(
        &meta,
        &req.filters,
        &req.match_mode,
        req.raw_where.as_deref(),
        &sql_mode,
    )?;

    let order_keys = resolve_order_keys(&meta, &req.sort)?;
    let page_limit = req.limit.unwrap_or(100).clamp(1, MAX_PAGE_LIMIT);
    let fq = quote_table(&req.db, &req.name);
    let pageable = !meta.is_view() && !meta.primary_key.is_empty();

    let rows_estimate = fetch_rows_estimate(&mut conn, &req.db, &req.name).await;

    let going_backward = req.before.is_some() || req.last;
    let effective_keys: Vec<OrderKey> = if going_backward {
        order_keys
            .iter()
            .map(|k| OrderKey {
                col_name: k.col_name.clone(),
                data_type: k.data_type.clone(),
                dir: k.dir.flip(),
            })
            .collect()
    } else {
        order_keys
            .iter()
            .map(|k| OrderKey {
                col_name: k.col_name.clone(),
                data_type: k.data_type.clone(),
                dir: k.dir,
            })
            .collect()
    };

    let mut where_parts = Vec::new();
    if let Some(f) = filter_sql {
        where_parts.push(f);
    }

    let mut used_offset = false;
    let mut offset_val: u64 = 0;

    if pageable {
        if let Some(cursor) = req.after.as_deref().filter(|s| !s.is_empty()) {
            let vals = decode_cursor(cursor, effective_keys.len())?;
            let (ks_sql, ks_params) = build_keyset_predicate(&effective_keys, &vals);
            where_parts.push(ks_sql);
            params.extend(ks_params);
        } else if let Some(cursor) = req.before.as_deref().filter(|s| !s.is_empty()) {
            let vals = decode_cursor(cursor, effective_keys.len())?;
            let (ks_sql, ks_params) = build_keyset_predicate(&effective_keys, &vals);
            where_parts.push(ks_sql);
            params.extend(ks_params);
        } else if let Some(page) = req.page
            && page >= 1
            && !req.last
        {
            used_offset = true;
            offset_val = (page - 1).saturating_mul(page_limit as u64);
        }
    }

    let mut sql = format!("SELECT * FROM {fq}");
    if !where_parts.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&where_parts.join(" AND "));
    }

    if !effective_keys.is_empty() {
        let ob: Vec<String> = effective_keys
            .iter()
            .map(|k| format!("{} {}", quote_ident(&k.col_name), k.dir.sql()))
            .collect();
        sql.push_str(" ORDER BY ");
        sql.push_str(&ob.join(", "));
    }

    let fetch_limit = page_limit + 1;
    if used_offset {
        sql.push_str(&format!(" LIMIT {fetch_limit} OFFSET {offset_val}"));
    } else {
        sql.push_str(&format!(" LIMIT {fetch_limit}"));
    }

    let mut running = session.track(conn, req.query_id.as_deref().map(|qid| ("query", qid)));

    let res = run_rows_read_only(
        running.conn()?,
        session.info().server.as_str(),
        &sql,
        params,
        page_limit,
        &order_keys,
    )
    .await;

    running.finish();

    let (columns, types, mut rows, mut key_tuples, fetched_extra) = res?;

    if going_backward {
        rows.reverse();
        key_tuples.reverse();
    }

    let (has_more, has_prev) = if !pageable {
        (false, false)
    } else if req.last {
        (false, fetched_extra)
    } else if req.before.is_some() {
        (true, fetched_extra)
    } else if req.after.is_some() {
        (fetched_extra, true)
    } else if used_offset {
        (fetched_extra, offset_val > 0)
    } else {
        (fetched_extra, false)
    };

    let next = if pageable && has_more {
        key_tuples.last().and_then(|k| encode_cursor(k).ok())
    } else {
        None
    };
    let prev = if pageable && has_prev {
        key_tuples.first().and_then(|k| encode_cursor(k).ok())
    } else {
        None
    };

    Ok(RowsQueryResponse {
        columns,
        types,
        rows,
        next,
        prev,
        has_more,
        has_prev,
        pageable,
        rows_estimate,
        where_sql: where_preview,
    })
}

/// Counts exact matching rows inside a 30s READ ONLY transaction.
pub async fn count_rows(
    session: &DbSession,
    req: &CountQueryRequest,
) -> Result<CountQueryResponse> {
    let started = Instant::now();
    let mut conn = session.get_conn_for_db(&req.db).await?;
    let meta = fetch_table_meta(&mut conn, &req.db, &req.name).await?;
    if !meta.exists {
        return Err(AppError::not_found("table_not_found", "Table not found"));
    }

    let sql_mode = get_session_sql_mode(&mut conn).await?;
    let (filter_sql, params, _) = build_where_clause(
        &meta,
        &req.filters,
        &req.match_mode,
        req.raw_where.as_deref(),
        &sql_mode,
    )?;

    let fq = quote_table(&req.db, &req.name);
    let mut sql = format!("SELECT COUNT(*) FROM {fq}");
    if let Some(f) = filter_sql {
        sql.push_str(" WHERE ");
        sql.push_str(&f);
    }

    let mut running = session.track(conn, req.query_id.as_deref().map(|qid| ("query", qid)));

    let res = run_count_read_only(
        running.conn()?,
        session.info().server.as_str(),
        &sql,
        params,
    )
    .await;

    running.finish();

    let count = res?;
    Ok(CountQueryResponse {
        count,
        ms: started.elapsed().as_millis() as u64,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Csv,
    Json,
    Sql,
}

impl ExportFormat {
    pub fn parse(s: &str) -> Result<Self> {
        match s.to_ascii_lowercase().as_str() {
            "csv" => Ok(Self::Csv),
            "json" => Ok(Self::Json),
            "sql" => Ok(Self::Sql),
            _ => Err(AppError::bad_request(
                "invalid_format",
                "Export format must be csv, json, or sql",
            )),
        }
    }

    pub fn content_type(self) -> &'static str {
        match self {
            Self::Csv => "text/csv; charset=utf-8",
            Self::Json => "application/json; charset=utf-8",
            Self::Sql => "application/sql; charset=utf-8",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Csv => "csv",
            Self::Json => "json",
            Self::Sql => "sql",
        }
    }
}

/// Prepares and spawns a bounded-memory streaming export in a READ ONLY transaction.
pub async fn start_export_stream(
    session: &DbSession,
    req: &ExportRequest,
) -> Result<(
    ExportFormat,
    String,
    mpsc::Receiver<std::result::Result<Vec<u8>, std::io::Error>>,
)> {
    let format = ExportFormat::parse(&req.format)?;
    let mut conn = session.get_conn_for_db(&req.db).await?;
    let meta = fetch_table_meta(&mut conn, &req.db, &req.name).await?;
    if !meta.exists {
        return Err(AppError::not_found("table_not_found", "Table not found"));
    }

    let selected_cols: Vec<String> = if req.columns.is_empty() {
        meta.columns.iter().map(|c| c.name.clone()).collect()
    } else {
        let mut out = Vec::with_capacity(req.columns.len());
        for col in &req.columns {
            let cm = meta.column(col).ok_or_else(|| {
                AppError::bad_request("invalid_column", format!("Unknown column: {col}"))
            })?;
            out.push(cm.name.clone());
        }
        out
    };

    let sql_mode = get_session_sql_mode(&mut conn).await?;
    let (mut where_parts, mut params) = (Vec::new(), Vec::new());

    if !req.keys.is_empty() {
        if meta.primary_key.is_empty() {
            return Err(AppError::bad_request(
                "no_primary_key",
                "Selected-row export requires a primary key",
            ));
        }
        let pk_len = meta.primary_key.len();
        let mut key_or = Vec::with_capacity(req.keys.len());
        for key in &req.keys {
            if key.len() != pk_len {
                return Err(AppError::bad_request(
                    "invalid_key",
                    "Selected key length does not match primary key",
                ));
            }
            let conds: Vec<String> = meta
                .primary_key
                .iter()
                .map(|pk| format!("{} = ?", quote_ident(pk)))
                .collect();
            key_or.push(format!("({})", conds.join(" AND ")));
            for v in key {
                params.push(json_to_mysql_param(v));
            }
        }
        where_parts.push(format!("({})", key_or.join(" OR ")));
    } else {
        let (filter_sql, filter_params, _) = build_where_clause(
            &meta,
            &req.filters,
            &req.match_mode,
            req.raw_where.as_deref(),
            &sql_mode,
        )?;
        if let Some(f) = filter_sql {
            where_parts.push(f);
            params.extend(filter_params);
        }
    }

    let order_keys = resolve_order_keys(&meta, &req.sort)?;
    let col_list: Vec<String> = selected_cols.iter().map(|c| quote_ident(c)).collect();
    let fq = quote_table(&req.db, &req.name);
    let mut sql = format!("SELECT {} FROM {fq}", col_list.join(", "));
    if !where_parts.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&where_parts.join(" AND "));
    }
    if !order_keys.is_empty() {
        let ob: Vec<String> = order_keys
            .iter()
            .map(|k| format!("{} {}", quote_ident(&k.col_name), k.dir.sql()))
            .collect();
        sql.push_str(" ORDER BY ");
        sql.push_str(&ob.join(", "));
    }

    let safe_name: String = req
        .name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let filename = format!("{safe_name}.{}", format.extension());

    // Bounded channel applies backpressure so export memory stays constant regardless of row count
    let (tx, rx) = mpsc::channel::<std::result::Result<Vec<u8>, std::io::Error>>(16);
    let session_clone = session.clone();
    let table_name = meta.table.clone();
    let escape_formulas = req.escape_formulas;
    let query_id = req.query_id.clone();

    tokio::spawn(async move {
        let mut running = session_clone.track(conn, query_id.as_deref().map(|qid| ("query", qid)));
        let Ok(conn) = running.conn() else {
            return;
        };
        let res = tokio::select! {
            res = stream_export_rows(
                conn,
                &sql,
                params,
                format,
                &table_name,
                escape_formulas,
                &tx,
            ) => res,
            // The browser left, and dropping the unfinished query stops it on the server
            _ = tx.closed() => return,
        };
        running.finish();

        if let Err(err) = res {
            // Propagate stream error so the HTTP transfer aborts instead of delivering a truncated file
            let _ = tx.send(Err(std::io::Error::other(err.message))).await;
        }
    });

    Ok((format, filename, rx))
}

async fn stream_export_rows(
    conn: &mut Conn,
    sql: &str,
    params: Vec<Value>,
    format: ExportFormat,
    table_name: &str,
    escape_formulas: bool,
    tx: &mpsc::Sender<std::result::Result<Vec<u8>, std::io::Error>>,
) -> Result<()> {
    // No 30s timeout on export because large tables legitimately stream longer
    conn.query_drop("START TRANSACTION READ ONLY").await?;

    let exec_res = async {
        let p = if params.is_empty() {
            Params::Empty
        } else {
            Params::Positional(params)
        };
        let mut result = conn.exec_iter(sql, p).await?;
        let cols: Vec<Column> = result.columns_ref().to_vec();
        let col_names: Vec<String> = cols.iter().map(|c| c.name_str().into_owned()).collect();
        let quoted_cols: Vec<String> = col_names.iter().map(|c| quote_ident(c)).collect();
        let quoted_table = quote_ident(table_name);

        let mut buf = Vec::with_capacity(8192);
        match format {
            ExportFormat::Csv => {
                for (i, name) in col_names.iter().enumerate() {
                    if i > 0 {
                        buf.push(b',');
                    }
                    write_csv_field(&mut buf, name, false);
                }
                buf.extend_from_slice(b"\r\n");
            }
            ExportFormat::Json => {
                buf.push(b'[');
            }
            ExportFormat::Sql => {}
        }

        if !buf.is_empty() && tx.send(Ok(std::mem::take(&mut buf))).await.is_err() {
            return Ok(());
        }

        let mut first_row = true;
        if let Some(mut stream) = result.stream::<mysql_async::Row>().await? {
            while let Some(row_res) = stream.next().await {
                let row = row_res?;
                match format {
                    ExportFormat::Csv => {
                        for (i, col) in cols.iter().enumerate() {
                            if i > 0 {
                                buf.push(b',');
                            }
                            let val = row.as_ref(i).unwrap_or(&Value::NULL);
                            write_csv_value(&mut buf, val, col, escape_formulas);
                        }
                        buf.extend_from_slice(b"\r\n");
                    }
                    ExportFormat::Json => {
                        if !first_row {
                            buf.push(b',');
                        }
                        first_row = false;
                        buf.push(b'\n');
                        let mut obj = serde_json::Map::with_capacity(cols.len());
                        for (i, col) in cols.iter().enumerate() {
                            let val = row.as_ref(i).unwrap_or(&Value::NULL);
                            obj.insert(col_names[i].clone(), export_json_value(val, col));
                        }
                        serde_json::to_writer(&mut buf, &obj)
                            .map_err(|e| AppError::internal("export_error", e.to_string()))?;
                    }
                    ExportFormat::Sql => {
                        buf.extend_from_slice(b"INSERT INTO ");
                        buf.extend_from_slice(quoted_table.as_bytes());
                        buf.extend_from_slice(b" (");
                        buf.extend_from_slice(quoted_cols.join(", ").as_bytes());
                        buf.extend_from_slice(b") VALUES (");
                        for (i, col) in cols.iter().enumerate() {
                            if i > 0 {
                                buf.extend_from_slice(b", ");
                            }
                            let val = row.as_ref(i).unwrap_or(&Value::NULL);
                            write_sql_literal(&mut buf, val, col);
                        }
                        buf.extend_from_slice(b");\n");
                    }
                }

                if buf.len() >= 8192 && tx.send(Ok(std::mem::take(&mut buf))).await.is_err() {
                    return Ok(());
                }
            }
        }

        if format == ExportFormat::Json {
            if !first_row {
                buf.push(b'\n');
            }
            buf.extend_from_slice(b"]\n");
        }

        if !buf.is_empty() {
            let _ = tx.send(Ok(buf)).await;
        }
        Ok(())
    }
    .await;

    let _ = conn.query_drop("ROLLBACK").await;
    exec_res
}

async fn set_read_only_timeout(conn: &mut Conn, server: &str) -> Result<()> {
    if server.eq_ignore_ascii_case("MariaDB") {
        let _ = conn
            .query_drop(format!(
                "SET SESSION max_statement_time = {QUERY_TIMEOUT_SECS}"
            ))
            .await;
    } else {
        let ms = QUERY_TIMEOUT_SECS * 1000;
        let _ = conn
            .query_drop(format!("SET SESSION max_execution_time = {ms}"))
            .await;
    }
    Ok(())
}

async fn run_count_read_only(
    conn: &mut Conn,
    server: &str,
    sql: &str,
    params: Vec<Value>,
) -> Result<u64> {
    set_read_only_timeout(conn, server).await?;
    conn.query_drop("START TRANSACTION READ ONLY").await?;
    let p = if params.is_empty() {
        Params::Empty
    } else {
        Params::Positional(params)
    };
    let row_res: std::result::Result<Option<mysql_async::Row>, _> = conn.exec_first(sql, p).await;
    let _ = conn.query_drop("ROLLBACK").await;
    let row = row_res?;
    match row {
        Some(r) => Ok(row_opt_u64(&r, 0)?.unwrap_or(0)),
        None => Ok(0),
    }
}

pub(crate) type StreamedPage = (
    Vec<String>,
    Vec<String>,
    Vec<Vec<JsonValue>>,
    Vec<Vec<JsonValue>>,
    bool,
);

pub(crate) async fn run_rows_read_only(
    conn: &mut Conn,
    server: &str,
    sql: &str,
    params: Vec<Value>,
    page_limit: usize,
    order_keys: &[OrderKey],
) -> Result<StreamedPage> {
    set_read_only_timeout(conn, server).await?;
    conn.query_drop("START TRANSACTION READ ONLY").await?;

    let exec_res: Result<StreamedPage> = async {
        let p = if params.is_empty() {
            Params::Empty
        } else {
            Params::Positional(params)
        };
        let mut result = conn.exec_iter(sql, p).await?;
        let columns_meta: Vec<Column> = result.columns_ref().to_vec();
        let columns: Vec<String> = columns_meta
            .iter()
            .map(|c| c.name_str().into_owned())
            .collect();
        let types: Vec<String> = columns_meta
            .iter()
            .map(|c| column_kind(c).to_string())
            .collect();

        let key_indices: Vec<usize> = order_keys
            .iter()
            .filter_map(|k| {
                columns
                    .iter()
                    .position(|c| c.eq_ignore_ascii_case(&k.col_name))
            })
            .collect();

        let mut rows = Vec::new();
        let mut key_tuples = Vec::new();
        let mut fetched_extra = false;

        if let Some(mut stream) = result.stream::<mysql_async::Row>().await? {
            while let Some(row_res) = stream.next().await {
                let row = row_res?;
                if rows.len() >= page_limit {
                    fetched_extra = true;
                    break;
                }
                let mut vals = Vec::with_capacity(columns_meta.len());
                for (idx, col) in columns_meta.iter().enumerate() {
                    let raw = row.as_ref(idx).cloned().unwrap_or(Value::NULL);
                    vals.push(mysql_value_to_json(&raw, col));
                }
                if key_indices.len() == order_keys.len() {
                    let mut tuple = Vec::with_capacity(key_indices.len());
                    for &ki in &key_indices {
                        let raw = row.as_ref(ki).cloned().unwrap_or(Value::NULL);
                        tuple.push(raw_pk_to_cursor_json(&raw));
                    }
                    key_tuples.push(tuple);
                }
                rows.push(vals);
            }
        }

        drop(result);
        Ok((columns, types, rows, key_tuples, fetched_extra))
    }
    .await;

    let _ = conn.query_drop("ROLLBACK").await;
    exec_res
}

async fn fetch_rows_estimate(conn: &mut Conn, db: &str, table: &str) -> u64 {
    let row: Option<mysql_async::Row> = conn
        .exec_first(
            "SELECT COALESCE(TABLE_ROWS, 0) FROM INFORMATION_SCHEMA.TABLES
             WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?",
            (db, table),
        )
        .await
        .ok()
        .flatten();
    row.and_then(|r| row_opt_u64(&r, 0).ok().flatten())
        .unwrap_or(0)
}

/// Stands for one bound value in a filter template, and cannot occur in accepted raw SQL.
const PARAM_MARK: char = '\0';

/// Returns the executable WHERE body, its parameters, and the same text with literals filled in.
fn build_where_clause(
    meta: &TableMeta,
    filters: &[FilterItem],
    match_mode: &str,
    raw_where: Option<&str>,
    sql_mode: &str,
) -> Result<(Option<String>, Vec<Value>, Option<String>)> {
    let joiner = match match_mode.to_ascii_lowercase().as_str() {
        "and" | "" => " AND ",
        "or" => " OR ",
        _ => {
            return Err(AppError::bad_request(
                "invalid_match",
                "match must be 'and' or 'or'",
            ));
        }
    };

    let mut clauses = Vec::new();
    let mut params = Vec::new();

    for (idx, f) in filters.iter().enumerate() {
        let clause = match f {
            FilterItem::Raw { raw } => {
                if raw.trim().is_empty() {
                    continue;
                }
                build_raw_filter(raw, meta, sql_mode)
            }
            FilterItem::Column { column, op, value } if column == "*" => {
                build_any_column_filter(meta, op, value, &mut params)
            }
            FilterItem::Column { column, op, value } => meta
                .column(column)
                .ok_or_else(|| {
                    AppError::bad_request("invalid_column", format!("Unknown column: {column}"))
                })
                .and_then(|cm| build_single_column_filter(cm, op, value, &mut params)),
        };
        clauses.push(clause.map_err(|e| e.with_filter_index(idx))?);
    }

    let mut template = match clauses.len() {
        0 | 1 => clauses.pop(),
        _ => Some(format!("({})", clauses.join(joiner))),
    };
    if let Some(raw) = raw_where
        && !raw.trim().is_empty()
    {
        let raw = build_raw_filter(raw, meta, sql_mode)?;
        template = Some(match template {
            Some(t) => format!("{t} AND {raw}"),
            None => raw,
        });
    }

    // Both texts come from one template so the shown WHERE cannot drift from the executed one
    let preview = template.as_deref().map(|t| fill_literals(t, &params));
    let exec = template.map(|t| t.replace(PARAM_MARK, "?"));
    Ok((exec, params, preview))
}

fn build_raw_filter(raw: &str, meta: &TableMeta, sql_mode: &str) -> Result<String> {
    if raw.contains(PARAM_MARK) {
        return Err(AppError::bad_request(
            "invalid_where",
            "rawWhere cannot contain a NUL character",
        ));
    }
    let expr = validate_raw_where(raw, Some(&meta.db), sql_mode)?;
    // A newline keeps the closing paren out of a trailing line comment
    if expr.contains("--") || expr.contains('#') {
        Ok(format!("({expr}\n)"))
    } else {
        Ok(format!("({expr})"))
    }
}

fn fill_literals(template: &str, params: &[Value]) -> String {
    let mut values = params.iter();
    let mut out = String::with_capacity(template.len());
    for ch in template.chars() {
        match values.as_slice().first() {
            Some(v) if ch == PARAM_MARK => {
                values.next();
                out.push_str(&preview_literal(v));
            }
            _ => out.push(ch),
        }
    }
    out
}

fn preview_literal(v: &Value) -> String {
    match v {
        Value::Int(n) => n.to_string(),
        Value::UInt(n) => n.to_string(),
        // Widen first, because FLOAT columns compare as DOUBLE and 0.1 would not match
        Value::Float(f) => float_literal(f64::from(*f)),
        Value::Double(d) => float_literal(*d),
        Value::Bytes(b) => match std::str::from_utf8(b) {
            Ok(_) => {
                let mut buf = Vec::with_capacity(b.len() + 2);
                write_sql_quoted_str(&mut buf, b);
                String::from_utf8_lossy(&buf).into_owned()
            }
            Err(_) => format!("X'{}'", bytes_to_hex(b)),
        },
        // Filter parameters are never bound as dates, those arrive as text
        Value::NULL | Value::Date(..) | Value::Time(..) => "NULL".to_string(),
    }
}

fn float_literal(d: f64) -> String {
    if d == 0.0 || (1e-5..1e15).contains(&d.abs()) {
        d.to_string()
    } else {
        format!("{d:e}")
    }
}

fn build_any_column_filter(
    meta: &TableMeta,
    op: &str,
    value: &JsonValue,
    params: &mut Vec<Value>,
) -> Result<String> {
    let op_lower = op.to_ascii_lowercase();
    let check_null = matches!(
        op_lower.as_str(),
        "is_null" | "isnull" | "null" | "not_null" | "notnull" | "is_not_null"
    );
    let clauses = meta
        .columns
        .iter()
        .filter(|c| check_null || !c.is_binary_data_type())
        .map(|c| build_single_column_filter(c, op, value, params))
        .collect::<Result<Vec<_>>>()?;

    if clauses.is_empty() {
        return Ok("1 = 0".to_string());
    }
    Ok(format!("({})", clauses.join(" OR ")))
}

fn build_single_column_filter(
    col_meta: &ColumnMeta,
    op: &str,
    value: &JsonValue,
    params: &mut Vec<Value>,
) -> Result<String> {
    let col = quote_ident(&col_meta.name);
    let op_lower = op.to_ascii_lowercase();
    let typed = |v: &JsonValue| typed_json_to_mysql_param(&col_meta.data_type, v);

    let cmp = match op_lower.as_str() {
        "eq" | "=" => "=",
        "neq" | "!=" | "<>" => "<>",
        "lt" | "<" => "<",
        "lte" | "<=" => "<=",
        "gt" | ">" => ">",
        "gte" | ">=" => ">=",
        "contains" | "starts_with" | "startswith" | "ends_with" | "endswith" => {
            let s = escape_like(&json_to_string_arg(value)?);
            let pat = match op_lower.as_str() {
                "contains" => format!("%{s}%"),
                "starts_with" | "startswith" => format!("{s}%"),
                _ => format!("%{s}"),
            };
            params.push(Value::Bytes(pat.into_bytes()));
            return Ok(format!("{col} LIKE {PARAM_MARK} ESCAPE '\\\\'"));
        }
        "is_null" | "isnull" | "null" => return Ok(format!("{col} IS NULL")),
        "not_null" | "notnull" | "is_not_null" => return Ok(format!("{col} IS NOT NULL")),
        "in" => {
            let arr = value.as_array().ok_or_else(|| {
                AppError::bad_request("invalid_filter", "IN filter value must be an array")
            })?;
            if arr.is_empty() {
                return Ok("1 = 0".to_string());
            }
            params.extend(arr.iter().map(typed));
            let marks = vec![PARAM_MARK.to_string(); arr.len()].join(", ");
            return Ok(format!("{col} IN ({marks})"));
        }
        "between" => {
            let arr = value.as_array().ok_or_else(|| {
                AppError::bad_request(
                    "invalid_filter",
                    "BETWEEN filter value must be a 2-element array",
                )
            })?;
            if arr.len() != 2 {
                return Err(AppError::bad_request(
                    "invalid_filter",
                    "BETWEEN filter requires exactly 2 values",
                ));
            }
            params.extend(arr.iter().map(typed));
            return Ok(format!("{col} BETWEEN {PARAM_MARK} AND {PARAM_MARK}"));
        }
        _ => {
            return Err(AppError::bad_request(
                "invalid_operator",
                format!("Unsupported filter operator: {op}"),
            ));
        }
    };
    params.push(typed(value));
    Ok(format!("{col} {cmp} {PARAM_MARK}"))
}

fn resolve_order_keys(meta: &TableMeta, sort: &[SortItem]) -> Result<Vec<OrderKey>> {
    let mut keys: Vec<OrderKey> = Vec::new();
    for s in sort {
        let cm = meta.column(&s.column).ok_or_else(|| {
            AppError::bad_request(
                "invalid_column",
                format!("Unknown sort column: {}", s.column),
            )
        })?;
        let dir = match s.dir.to_ascii_lowercase().as_str() {
            "asc" | "" => SortDir::Asc,
            "desc" => SortDir::Desc,
            _ => {
                return Err(AppError::bad_request(
                    "invalid_sort",
                    format!("Invalid sort direction: {}", s.dir),
                ));
            }
        };
        if !keys
            .iter()
            .any(|k| k.col_name.eq_ignore_ascii_case(&cm.name))
        {
            keys.push(OrderKey {
                col_name: cm.name.clone(),
                data_type: cm.data_type.clone(),
                dir,
            });
        }
    }

    // Append primary key columns as deterministic tie-breakers for keyset pagination
    for pk in &meta.primary_key {
        if !keys.iter().any(|k| k.col_name.eq_ignore_ascii_case(pk)) {
            let dt = meta
                .column(pk)
                .map(|c| c.data_type.clone())
                .unwrap_or_default();
            keys.push(OrderKey {
                col_name: pk.clone(),
                data_type: dt,
                dir: SortDir::Asc,
            });
        }
    }

    Ok(keys)
}

/// Builds a NULL-safe lexicographic keyset predicate matching MySQL ASC/DESC NULL ordering.
pub(crate) fn build_keyset_predicate(
    keys: &[OrderKey],
    values: &[JsonValue],
) -> (String, Vec<Value>) {
    let mut branches = Vec::with_capacity(keys.len());
    let mut params = Vec::new();

    for i in 0..keys.len() {
        let mut conds = Vec::with_capacity(i + 1);
        for j in 0..i {
            let col = quote_ident(&keys[j].col_name);
            if values[j].is_null() {
                conds.push(format!("{col} IS NULL"));
            } else {
                conds.push(format!("{col} = ?"));
                params.push(typed_json_to_mysql_param(&keys[j].data_type, &values[j]));
            }
        }

        let col = quote_ident(&keys[i].col_name);
        match (keys[i].dir, values[i].is_null()) {
            // In MySQL ASC puts NULLs first so any non-NULL comes after NULL
            (SortDir::Asc, true) => {
                conds.push(format!("{col} IS NOT NULL"));
            }
            (SortDir::Asc, false) => {
                conds.push(format!("{col} > ?"));
                params.push(typed_json_to_mysql_param(&keys[i].data_type, &values[i]));
            }
            // In MySQL DESC puts NULLs last so nothing comes after NULL
            (SortDir::Desc, true) => {
                conds.push("1 = 0".to_string());
            }
            (SortDir::Desc, false) => {
                conds.push(format!("({col} < ? OR {col} IS NULL)"));
                params.push(typed_json_to_mysql_param(&keys[i].data_type, &values[i]));
            }
        }

        branches.push(format!("({})", conds.join(" AND ")));
    }

    (format!("({})", branches.join(" OR ")), params)
}

fn escape_like(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

fn json_to_string_arg(v: &JsonValue) -> Result<String> {
    match v {
        JsonValue::String(s) => Ok(s.clone()),
        JsonValue::Number(n) => Ok(n.to_string()),
        JsonValue::Bool(b) => Ok(b.to_string()),
        _ => Err(AppError::bad_request(
            "invalid_filter",
            "Filter value must be a string",
        )),
    }
}

/// Converts a JSON value to a MySQL parameter while preserving exact 32-bit FLOAT and 64-bit DOUBLE.
fn typed_json_to_mysql_param(data_type: &str, v: &JsonValue) -> Value {
    if v.is_null() {
        return Value::NULL;
    }
    if data_type.eq_ignore_ascii_case("float") {
        let parsed = match v {
            JsonValue::String(s) => s.trim().parse::<f32>().ok(),
            JsonValue::Number(n) => n.as_f64().map(|f| f as f32),
            _ => None,
        };
        if let Some(f) = parsed
            && f.is_finite()
        {
            return Value::Float(f);
        }
    } else if data_type.eq_ignore_ascii_case("double") {
        let parsed = match v {
            JsonValue::String(s) => s.trim().parse::<f64>().ok(),
            JsonValue::Number(n) => n.as_f64(),
            _ => None,
        };
        if let Some(d) = parsed
            && d.is_finite()
        {
            return Value::Double(d);
        }
    }
    json_to_mysql_param(v)
}

fn is_binary_col(col: &Column) -> bool {
    if matches!(col.column_type(), ColumnType::MYSQL_TYPE_JSON) {
        return false;
    }
    matches!(
        col.column_type(),
        ColumnType::MYSQL_TYPE_BIT | ColumnType::MYSQL_TYPE_GEOMETRY
    ) || (col.character_set() == BINARY_CHARSET_ID
        && col.flags().contains(ColumnFlags::BINARY_FLAG))
}

fn is_numeric_col(col: &Column) -> bool {
    matches!(
        col.column_type(),
        ColumnType::MYSQL_TYPE_TINY
            | ColumnType::MYSQL_TYPE_SHORT
            | ColumnType::MYSQL_TYPE_LONG
            | ColumnType::MYSQL_TYPE_LONGLONG
            | ColumnType::MYSQL_TYPE_INT24
            | ColumnType::MYSQL_TYPE_FLOAT
            | ColumnType::MYSQL_TYPE_DOUBLE
            | ColumnType::MYSQL_TYPE_DECIMAL
            | ColumnType::MYSQL_TYPE_NEWDECIMAL
            | ColumnType::MYSQL_TYPE_YEAR
    )
}

fn is_date_time_col(col: &Column) -> bool {
    matches!(
        col.column_type(),
        ColumnType::MYSQL_TYPE_DATE
            | ColumnType::MYSQL_TYPE_NEWDATE
            | ColumnType::MYSQL_TYPE_DATETIME
            | ColumnType::MYSQL_TYPE_DATETIME2
            | ColumnType::MYSQL_TYPE_TIMESTAMP
            | ColumnType::MYSQL_TYPE_TIMESTAMP2
            | ColumnType::MYSQL_TYPE_TIME
            | ColumnType::MYSQL_TYPE_TIME2
    )
}

fn write_csv_value(buf: &mut Vec<u8>, val: &Value, col: &Column, escape_formulas: bool) {
    match val {
        Value::NULL => {}
        Value::Int(v) => buf.extend_from_slice(v.to_string().as_bytes()),
        Value::UInt(v) => buf.extend_from_slice(v.to_string().as_bytes()),
        Value::Float(v) => buf.extend_from_slice(v.to_string().as_bytes()),
        Value::Double(v) => buf.extend_from_slice(v.to_string().as_bytes()),
        Value::Date(y, m, d, h, min, s, us) => {
            let text = format_export_date(col, *y, *m, *d, *h, *min, *s, *us);
            write_csv_field(buf, &text, false);
        }
        Value::Time(neg, days, h, m, s, us) => {
            let total_h = u64::from(*days) * 24 + u64::from(*h);
            let sign = if *neg { "-" } else { "" };
            let text = if *us > 0 {
                format!("{sign}{total_h:02}:{m:02}:{s:02}.{us:06}")
            } else {
                format!("{sign}{total_h:02}:{m:02}:{s:02}")
            };
            write_csv_field(buf, &text, false);
        }
        Value::Bytes(bytes) => {
            if is_numeric_col(col) || is_date_time_col(col) {
                let s = String::from_utf8_lossy(bytes);
                write_csv_field(buf, &s, false);
            } else if is_binary_col(col) {
                let hex = bytes_to_hex(bytes);
                write_csv_field(buf, &hex, false);
            } else {
                match std::str::from_utf8(bytes) {
                    Ok(text) => write_csv_field(buf, text, escape_formulas),
                    Err(_) => {
                        let hex = bytes_to_hex(bytes);
                        write_csv_field(buf, &hex, false);
                    }
                }
            }
        }
    }
}

fn write_csv_field(buf: &mut Vec<u8>, text: &str, escape_formula: bool) {
    let needs_prefix = escape_formula
        && text
            .as_bytes()
            .first()
            .is_some_and(|b| matches!(b, b'=' | b'+' | b'-' | b'@'));
    let needs_quote = needs_prefix
        || text.contains(',')
        || text.contains('"')
        || text.contains('\n')
        || text.contains('\r');

    if !needs_quote {
        buf.extend_from_slice(text.as_bytes());
        return;
    }

    buf.push(b'"');
    if needs_prefix {
        buf.push(b'\'');
    }
    for b in text.as_bytes() {
        if *b == b'"' {
            buf.push(b'"');
        }
        buf.push(*b);
    }
    buf.push(b'"');
}

fn export_json_value(val: &Value, col: &Column) -> JsonValue {
    match val {
        Value::NULL => JsonValue::Null,
        Value::Int(v) => {
            if matches!(col.column_type(), ColumnType::MYSQL_TYPE_LONGLONG) {
                JsonValue::String(v.to_string())
            } else {
                serde_json::json!(v)
            }
        }
        Value::UInt(v) => {
            if matches!(col.column_type(), ColumnType::MYSQL_TYPE_LONGLONG) {
                JsonValue::String(v.to_string())
            } else {
                serde_json::json!(v)
            }
        }
        Value::Float(v) => {
            if v.is_finite() {
                serde_json::json!(v)
            } else {
                JsonValue::String(v.to_string())
            }
        }
        Value::Double(v) => {
            if v.is_finite() {
                serde_json::json!(v)
            } else {
                JsonValue::String(v.to_string())
            }
        }
        Value::Date(y, m, d, h, min, s, us) => {
            JsonValue::String(format_export_date(col, *y, *m, *d, *h, *min, *s, *us))
        }
        Value::Time(neg, days, h, m, s, us) => {
            let total_h = u64::from(*days) * 24 + u64::from(*h);
            let sign = if *neg { "-" } else { "" };
            if *us > 0 {
                JsonValue::String(format!("{sign}{total_h:02}:{m:02}:{s:02}.{us:06}"))
            } else {
                JsonValue::String(format!("{sign}{total_h:02}:{m:02}:{s:02}"))
            }
        }
        Value::Bytes(bytes) => {
            if is_binary_col(col) {
                return JsonValue::String(bytes_to_hex(bytes));
            }
            match std::str::from_utf8(bytes) {
                Ok(text) => JsonValue::String(text.to_string()),
                Err(_) => JsonValue::String(bytes_to_hex(bytes)),
            }
        }
    }
}

fn write_sql_literal(buf: &mut Vec<u8>, val: &Value, col: &Column) {
    match val {
        Value::NULL => buf.extend_from_slice(b"NULL"),
        Value::Int(v) => buf.extend_from_slice(v.to_string().as_bytes()),
        Value::UInt(v) => buf.extend_from_slice(v.to_string().as_bytes()),
        Value::Float(v) => buf.extend_from_slice(v.to_string().as_bytes()),
        Value::Double(v) => buf.extend_from_slice(v.to_string().as_bytes()),
        Value::Date(y, m, d, h, min, s, us) => {
            let text = format_export_date(col, *y, *m, *d, *h, *min, *s, *us);
            write_sql_quoted_str(buf, text.as_bytes());
        }
        Value::Time(neg, days, h, m, s, us) => {
            let total_h = u64::from(*days) * 24 + u64::from(*h);
            let sign = if *neg { "-" } else { "" };
            let text = if *us > 0 {
                format!("{sign}{total_h:02}:{m:02}:{s:02}.{us:06}")
            } else {
                format!("{sign}{total_h:02}:{m:02}:{s:02}")
            };
            write_sql_quoted_str(buf, text.as_bytes());
        }
        Value::Bytes(bytes) => {
            if is_numeric_col(col) {
                buf.extend_from_slice(bytes);
            } else if is_binary_col(col) || std::str::from_utf8(bytes).is_err() {
                buf.extend_from_slice(b"X'");
                buf.extend_from_slice(bytes_to_hex(bytes).as_bytes());
                buf.push(b'\'');
            } else {
                write_sql_quoted_str(buf, bytes);
            }
        }
    }
}

fn write_sql_quoted_str(buf: &mut Vec<u8>, bytes: &[u8]) {
    buf.push(b'\'');
    for &b in bytes {
        match b {
            b'\'' => buf.extend_from_slice(b"\\'"),
            b'\\' => buf.extend_from_slice(b"\\\\"),
            b'\0' => buf.extend_from_slice(b"\\0"),
            b'\n' => buf.extend_from_slice(b"\\n"),
            b'\r' => buf.extend_from_slice(b"\\r"),
            0x1a => buf.extend_from_slice(b"\\Z"),
            _ => buf.push(b),
        }
    }
    buf.push(b'\'');
}

#[allow(clippy::too_many_arguments)]
fn format_export_date(
    col: &Column,
    y: u16,
    m: u8,
    d: u8,
    h: u8,
    min: u8,
    s: u8,
    us: u32,
) -> String {
    match col.column_type() {
        ColumnType::MYSQL_TYPE_DATE | ColumnType::MYSQL_TYPE_NEWDATE => {
            format!("{y:04}-{m:02}-{d:02}")
        }
        _ => {
            if us > 0 {
                format!("{y:04}-{m:02}-{d:02} {h:02}:{min:02}:{s:02}.{us:06}")
            } else {
                format!("{y:04}-{m:02}-{d:02} {h:02}:{min:02}:{s:02}")
            }
        }
    }
}
