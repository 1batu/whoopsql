use crate::db::meta::{
    OTHER_DATABASES_HIDDEN, TableMeta, can_move_to_side_db, fetch_table_meta, get_session_sql_mode,
    unverified_side_effects,
};
use crate::db::{
    DbSession, quote_table, random_hex_id, row_opt_string_by_name, row_opt_u64,
    row_opt_u64_by_name, stream_query,
};
use crate::error::{AppError, Result};
use crate::guard::{GuardedStatement, StatementKind, inspect_statement, split_statements};
use mysql_async::Conn;
use mysql_async::prelude::*;
use serde::Serialize;
use serde_json::Value as JsonValue;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const PLAN_TTL: Duration = Duration::from_secs(600);
const MAX_PLANS: usize = 100;
const EXACT_COUNT_THRESHOLD: u64 = 100_000;
const EXACT_COUNT_CAP: u64 = 100_001;
const LARGE_CHANGE_THRESHOLD: u64 = 1_000_000;

const SAMPLE_ROW_LIMIT: usize = 5;

#[derive(Debug, Clone, Serialize)]
pub struct SampleRows {
    pub columns: Vec<String>,
    pub types: Vec<String>,
    pub rows: Vec<Vec<JsonValue>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlannedStatementView {
    pub id: String,
    pub kind: StatementKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub table: Option<String>,
    pub sql: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rows: Option<u64>,
    #[serde(rename = "rowsExact")]
    pub rows_exact: bool,
    pub undoable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<&'static str>,
    #[serde(rename = "noWhere")]
    pub no_where: bool,
    pub large: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sample: Option<SampleRows>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlanResponse {
    #[serde(rename = "planId")]
    pub plan_id: String,
    pub statements: Vec<PlannedStatementView>,
}

#[derive(Debug, Clone)]
pub struct StoredStatement {
    pub view: PlannedStatementView,
    pub guarded: GuardedStatement,
    pub db: Option<String>,
}

#[derive(Debug, Clone)]
struct StoredPlan {
    created_at: Instant,
    statements: Vec<StoredStatement>,
    used: Vec<String>,
}

#[derive(Default)]
pub struct PlanStore {
    plans: Mutex<HashMap<String, StoredPlan>>,
}

impl PlanStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&self, plan_id: String, statements: Vec<StoredStatement>) -> Result<()> {
        let mut guard = self
            .plans
            .lock()
            .map_err(|_| AppError::internal("lock_error", "Plan store lock poisoned"))?;

        let now = Instant::now();
        guard.retain(|_, p| now.duration_since(p.created_at) < PLAN_TTL);

        // Evict the oldest plan when reaching capacity so idle memory stays bounded
        while guard.len() >= MAX_PLANS {
            if let Some(oldest_key) = guard
                .iter()
                .min_by_key(|(_, p)| p.created_at)
                .map(|(k, _)| k.clone())
            {
                guard.remove(&oldest_key);
            } else {
                break;
            }
        }

        guard.insert(
            plan_id,
            StoredPlan {
                created_at: now,
                statements,
                used: Vec::new(),
            },
        );
        Ok(())
    }

    pub fn get_statement(&self, plan_id: &str, statement_id: &str) -> Result<StoredStatement> {
        let mut guard = self
            .plans
            .lock()
            .map_err(|_| AppError::internal("lock_error", "Plan store lock poisoned"))?;

        let now = Instant::now();
        guard.retain(|_, p| now.duration_since(p.created_at) < PLAN_TTL);

        let plan = guard
            .get(plan_id)
            .ok_or_else(|| AppError::not_found("plan_not_found", "Plan not found or expired"))?;

        plan.statements
            .iter()
            .find(|s| s.view.id == statement_id)
            .cloned()
            .ok_or_else(|| {
                AppError::not_found("statement_not_found", "Statement not found in plan")
            })
    }
}

impl PlanStore {
    /// Marks a statement as run, so a repeated request cannot run it twice.
    pub fn claim(&self, plan_id: &str, statement_id: &str) -> Result<()> {
        let mut guard = self
            .plans
            .lock()
            .map_err(|_| AppError::internal("lock_error", "Plan store lock poisoned"))?;
        let plan = guard
            .get_mut(plan_id)
            .ok_or_else(|| AppError::not_found("plan_not_found", "Plan not found or expired"))?;
        if plan.used.iter().any(|s| s == statement_id) {
            return Err(AppError::conflict(
                "plan_used",
                "This statement was already run, plan it again",
            ));
        }
        plan.used.push(statement_id.to_string());
        Ok(())
    }
}

/// Warnings worth asking about before each change.
pub fn plan_warnings(mut warnings: Vec<&'static str>) -> Vec<&'static str> {
    warnings.retain(|w| *w != OTHER_DATABASES_HIDDEN);
    warnings
}

/// Evaluates undoability for a parsed statement against current database metadata.
pub async fn evaluate_undoability(
    conn: &mut Conn,
    session: &DbSession,
    guarded: &GuardedStatement,
) -> Result<(bool, Option<String>, Option<TableMeta>)> {
    if guarded.kind == StatementKind::Read {
        return Ok((false, None, None));
    }

    if guarded.kind == StatementKind::Other {
        let reason = guarded.pre_reason.unwrap_or("unsupported").to_string();
        return Ok((false, Some(reason), None));
    }

    if let Some(reason) = guarded.pre_reason {
        return Ok((false, Some(reason.to_string()), None));
    }

    if !session.info().undo_ready {
        let reason = session
            .info()
            .undo_reason
            .clone()
            .unwrap_or_else(|| "no_side_database".to_string());
        return Ok((false, Some(reason), None));
    }

    let (Some(db), Some(table)) = (
        guarded.target_db.as_deref(),
        guarded.target_table.as_deref(),
    ) else {
        return Ok((false, Some("unsupported".to_string()), None));
    };

    let mut meta = fetch_table_meta(conn, db, table).await?;
    if !meta.exists {
        return Ok((false, Some("unsupported".to_string()), Some(meta)));
    }
    if meta.is_view() {
        return Ok((false, Some("is_view".to_string()), Some(meta)));
    }
    if !meta.is_innodb() {
        return Ok((false, Some("not_innodb".to_string()), Some(meta)));
    }
    if meta.primary_key.is_empty() {
        return Ok((false, Some("no_primary_key".to_string()), Some(meta)));
    }
    // Never allow undo if any column has an unrecognized GENERATED modifier or ambiguous skip
    if meta
        .columns
        .iter()
        .any(|c| c.has_unknown_generated_extra() || (c.generated && !c.is_definitely_generated()))
    {
        return Ok((false, Some("unsupported".to_string()), Some(meta)));
    }

    match guarded.kind {
        StatementKind::Update => {
            if meta.has_trigger_for("UPDATE") {
                return Ok((false, Some("has_trigger".to_string()), Some(meta)));
            }
            for col in &guarded.set_columns {
                if meta.is_pk_column(col) || meta.is_referenced_by_fk(col) {
                    return Ok((false, Some("changes_key".to_string()), Some(meta)));
                }
            }
            if guarded.limit_sql.is_some()
                && !order_by_covers_pk(&guarded.order_by_columns, &meta.primary_key)
            {
                return Ok((false, Some("limit_without_order".to_string()), Some(meta)));
            }
        }
        StatementKind::Delete => {
            if meta.has_trigger_for("DELETE") || meta.has_trigger_for("INSERT") {
                return Ok((false, Some("has_trigger".to_string()), Some(meta)));
            }
            if meta.has_cascading_delete_fk() {
                return Ok((false, Some("cascade".to_string()), Some(meta)));
            }
            if guarded.limit_sql.is_some()
                && !order_by_covers_pk(&guarded.order_by_columns, &meta.primary_key)
            {
                return Ok((false, Some("limit_without_order".to_string()), Some(meta)));
            }
        }
        StatementKind::DropTable | StatementKind::Truncate => {
            if !meta.triggers.is_empty() {
                return Ok((false, Some("has_trigger".to_string()), Some(meta)));
            }
            if !meta.incoming_fks.is_empty() || !meta.outgoing_fks.is_empty() {
                return Ok((false, Some("foreign_key".to_string()), Some(meta)));
            }
            if !can_move_to_side_db(conn, &meta.db, &meta.table).await? {
                return Ok((false, Some("no_privilege".to_string()), Some(meta)));
            }
        }
        StatementKind::Read | StatementKind::Other => {}
    }

    let set_columns = (guarded.kind == StatementKind::Update).then_some(&guarded.set_columns[..]);
    meta.warnings = unverified_side_effects(conn, &meta, set_columns).await;
    Ok((true, None, Some(meta)))
}

fn order_by_covers_pk(order_cols: &[String], pk_cols: &[String]) -> bool {
    if pk_cols.is_empty() || order_cols.is_empty() {
        return false;
    }
    pk_cols
        .iter()
        .all(|pk| order_cols.iter().any(|oc| oc.eq_ignore_ascii_case(pk)))
}

/// Plans one or more SQL statements, stores them in PlanStore, and returns their views.
pub async fn plan_sql(
    session: &DbSession,
    store: &PlanStore,
    db: Option<&str>,
    sql: &str,
) -> Result<PlanResponse> {
    let raw_statements = split_statements(sql);
    if raw_statements.is_empty() {
        return Err(AppError::bad_request(
            "empty_sql",
            "No SQL statements found",
        ));
    }

    let mut conn = match db {
        Some(d) if !d.is_empty() => session.get_conn_for_db(d).await?,
        _ => session.get_conn().await?,
    };
    let sql_mode = get_session_sql_mode(&mut conn).await?;

    let mut stored = Vec::with_capacity(raw_statements.len());
    let mut views = Vec::with_capacity(raw_statements.len());

    for (idx, raw) in raw_statements.into_iter().enumerate() {
        let guarded = inspect_statement(&raw, db, &sql_mode)?;
        let (undoable, reason, meta_opt) =
            evaluate_undoability(&mut conn, session, &guarded).await?;

        let (rows, rows_exact) =
            estimate_affected_rows(&mut conn, &guarded, meta_opt.as_ref()).await;
        let large = rows.is_some_and(|r| r > LARGE_CHANGE_THRESHOLD);
        let sample = fetch_sample_rows(&mut conn, &guarded, meta_opt.as_ref()).await;

        let view = PlannedStatementView {
            id: format!("s{}", idx + 1),
            kind: guarded.kind,
            table: guarded.target_table.clone(),
            sql: guarded.original_sql.clone(),
            rows,
            rows_exact,
            undoable,
            reason,
            warnings: meta_opt
                .map(|m| plan_warnings(m.warnings))
                .unwrap_or_default(),
            no_where: guarded.no_where,
            large,
            sample,
        };

        views.push(view.clone());
        stored.push(StoredStatement {
            view,
            guarded,
            db: db.map(ToString::to_string),
        });
    }

    let plan_id = random_hex_id()?;
    store.insert(plan_id.clone(), stored)?;

    Ok(PlanResponse {
        plan_id,
        statements: views,
    })
}

async fn estimate_affected_rows(
    conn: &mut Conn,
    guarded: &GuardedStatement,
    meta: Option<&TableMeta>,
) -> (Option<u64>, bool) {
    let Some(meta) = meta else {
        return (None, false);
    };
    if !meta.exists || meta.is_view() {
        return (None, false);
    }

    match guarded.kind {
        StatementKind::Update | StatementKind::Delete => {
            let fq = quote_table(&meta.db, &meta.table);
            let mut inner = format!("SELECT 1 FROM {}", guarded.from_sql(&fq));
            if let Some(w) = guarded.where_sql.as_deref() {
                inner.push_str(" WHERE ");
                inner.push_str(w);
            }
            if let Some(ob) = guarded.order_by_sql.as_deref() {
                inner.push_str(" ORDER BY ");
                inner.push_str(ob);
            }
            if let Some(lim) = guarded.limit_sql.as_deref() {
                inner.push_str(" LIMIT ");
                inner.push_str(lim);
            }

            let explain_sql = format!("EXPLAIN {inner}");
            let est = read_explain_rows(conn, &explain_sql, &meta.table).await;

            if let Some(est_rows) = est
                && est_rows >= EXACT_COUNT_THRESHOLD
            {
                return (Some(est_rows), false);
            }

            // Cap the exact count so stale EXPLAIN stats cannot trigger a full scan
            let count_sql = format!(
                "SELECT COUNT(*) FROM (SELECT 1 FROM ({inner}) AS `_whoopsql_i` LIMIT {EXACT_COUNT_CAP}) AS `_whoopsql_c`"
            );
            match conn.query_first::<mysql_async::Row, _>(count_sql).await {
                Ok(Some(r)) => match row_opt_u64(&r, 0) {
                    Ok(Some(cnt)) if cnt >= EXACT_COUNT_CAP => {
                        (Some(est.unwrap_or(cnt).max(cnt)), false)
                    }
                    Ok(Some(cnt)) => (Some(cnt), true),
                    _ => (est, false),
                },
                _ => (est, false),
            }
        }
        StatementKind::DropTable | StatementKind::Truncate => {
            let est: Option<u64> = conn
                .exec_first::<mysql_async::Row, _, _>(
                    "SELECT TABLE_ROWS FROM INFORMATION_SCHEMA.TABLES
                     WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?",
                    (&meta.db, &meta.table),
                )
                .await
                .ok()
                .flatten()
                .and_then(|r| row_opt_u64(&r, 0).ok().flatten());

            if let Some(est_rows) = est
                && est_rows >= EXACT_COUNT_THRESHOLD
            {
                return (Some(est_rows), false);
            }

            let fq = quote_table(&meta.db, &meta.table);
            let count_sql = format!(
                "SELECT COUNT(*) FROM (SELECT 1 FROM {fq} LIMIT {EXACT_COUNT_CAP}) AS `_whoopsql_c`"
            );
            match conn.query_first::<mysql_async::Row, _>(count_sql).await {
                Ok(Some(r)) => match row_opt_u64(&r, 0) {
                    Ok(Some(cnt)) if cnt >= EXACT_COUNT_CAP => {
                        (Some(est.unwrap_or(cnt).max(cnt)), false)
                    }
                    Ok(Some(cnt)) => (Some(cnt), true),
                    _ => (est, false),
                },
                _ => (est, false),
            }
        }
        StatementKind::Read | StatementKind::Other => (None, false),
    }
}

async fn fetch_sample_rows(
    conn: &mut Conn,
    guarded: &GuardedStatement,
    meta: Option<&TableMeta>,
) -> Option<SampleRows> {
    if !matches!(guarded.kind, StatementKind::Update | StatementKind::Delete) {
        return None;
    }
    let meta = meta?;
    if !meta.exists || meta.is_view() {
        return None;
    }
    if matches!(guarded.pre_reason, Some("multi_table" | "sql_mode")) {
        return None;
    }

    let effective_limit = guarded
        .limit_sql
        .as_deref()
        .and_then(|s| s.trim().parse::<usize>().ok())
        .map(|n| n.min(SAMPLE_ROW_LIMIT))
        .unwrap_or(SAMPLE_ROW_LIMIT);

    if effective_limit == 0 {
        return Some(SampleRows {
            columns: meta.columns.iter().map(|c| c.name.clone()).collect(),
            types: meta
                .columns
                .iter()
                .map(|c| data_type_kind(&c.data_type).to_string())
                .collect(),
            rows: Vec::new(),
        });
    }

    let fq = quote_table(&meta.db, &meta.table);
    let mut sql = format!("SELECT * FROM {}", guarded.from_sql(&fq));
    if let Some(w) = guarded.where_sql.as_deref() {
        sql.push_str(" WHERE ");
        sql.push_str(w);
    }
    if let Some(ob) = guarded.order_by_sql.as_deref() {
        sql.push_str(" ORDER BY ");
        sql.push_str(ob);
    }
    sql.push_str(&format!(" LIMIT {effective_limit}"));

    let qr = stream_query(conn, &sql, effective_limit).await.ok()?;
    Some(SampleRows {
        columns: qr.columns,
        types: qr.types,
        rows: qr.rows,
    })
}

fn data_type_kind(dt: &str) -> &'static str {
    match dt.to_ascii_lowercase().as_str() {
        "json" => "json",
        "tinyint" | "smallint" | "mediumint" | "int" | "integer" | "bigint" | "float"
        | "double" | "decimal" | "numeric" | "year" => "number",
        "date" | "datetime" | "timestamp" | "time" => "date",
        "binary" | "varbinary" | "tinyblob" | "blob" | "mediumblob" | "longblob" | "bit"
        | "geometry" => "binary",
        _ => "text",
    }
}

async fn read_explain_rows(conn: &mut Conn, explain_sql: &str, target_table: &str) -> Option<u64> {
    let rows: Vec<mysql_async::Row> = conn.query(explain_sql).await.ok()?;
    for row in &rows {
        let tbl = row_opt_string_by_name(row, "table").ok().flatten();
        if tbl
            .as_deref()
            .is_some_and(|t| t.eq_ignore_ascii_case(target_table))
        {
            if let Some(est) = row_opt_u64_by_name(row, "rows").ok().flatten() {
                return Some(est);
            }
        }
    }
    rows.first()
        .and_then(|r| row_opt_u64_by_name(r, "rows").ok().flatten())
}
