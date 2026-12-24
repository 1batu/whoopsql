use crate::db::meta::{ColumnMeta, TableMeta, build_safe_sql_mode, get_session_sql_mode};
use crate::db::{DbSession, quote_ident, quote_table, random_hex_id, row_opt_u64, stream_query};
use crate::error::{AppError, Result};
use crate::guard::{GuardedStatement, StatementKind, is_select_text};
use crate::policy::{AccessContext, Action, authorize};
use crate::undo::plan::{PlanStore, evaluate_undoability};
use crate::undo::{
    BackupMeta, ColumnSnapshot, DEFAULT_RETENTION_DAYS, cleanup_expired_backups,
    format_trash_comment, quote_side_table, record_warnings, release_change_lock, trash_table_name,
    try_change_lock,
};
use mysql_async::Conn;
use mysql_async::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;
use std::time::Instant;

const MAX_READ_ROWS: usize = 500;

#[derive(Debug, Clone, Deserialize)]
pub struct RunRequest {
    #[serde(rename = "planId")]
    pub plan_id: String,
    #[serde(rename = "statementId")]
    pub statement_id: String,
    #[serde(rename = "withUndo", default = "default_true")]
    pub with_undo: bool,
    #[serde(default)]
    pub accepted: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize)]
pub struct RunResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub columns: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub types: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rows: Option<Vec<Vec<JsonValue>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub affected: Option<u64>,
    #[serde(rename = "changeId", skip_serializing_if = "Option::is_none")]
    pub change_id: Option<String>,
    #[serde(rename = "historyMissing", skip_serializing_if = "Option::is_none")]
    pub history_missing: Option<bool>,
    pub ms: u64,
}

/// Executes a previously planned statement with safety and undo guarantees.
pub async fn run_planned_statement(
    session: &DbSession,
    store: &PlanStore,
    req: &RunRequest,
) -> Result<RunResponse> {
    let started = Instant::now();
    let stored = store.get_statement(&req.plan_id, &req.statement_id)?;
    let guarded = &stored.guarded;
    // Always use the database bound at plan time so the statement cannot target another database
    let active_db = stored.db.as_deref();

    let action = if guarded.kind == StatementKind::Read {
        Action::Read
    } else {
        Action::Write
    };

    authorize(
        &AccessContext {
            read_only: session.is_read_only(),
            target_db: guarded
                .target_db
                .clone()
                .or_else(|| active_db.map(ToString::to_string)),
        },
        action,
    )?;

    if guarded.kind == StatementKind::Read {
        store.claim(&req.plan_id, &req.statement_id)?;
        let conn = open_conn(session, active_db).await?;
        let mut running = session.track(conn, Some((&req.plan_id, &req.statement_id)));

        // Enforce read-only at the database layer for every Read statement regardless of user grants
        let res = run_read_only_query(running.conn()?, &guarded.original_sql).await;

        running.finish();
        let qr = res?;

        return Ok(RunResponse {
            columns: Some(qr.columns),
            types: Some(qr.types),
            rows: Some(qr.rows),
            truncated: Some(qr.truncated),
            affected: None,
            change_id: None,
            history_missing: None,
            ms: started.elapsed().as_millis() as u64,
        });
    }

    // Require explicit confirmation for non-undoable, WHERE-less, large, or undo-disabled writes
    let needs_confirm =
        !stored.view.undoable || stored.view.no_where || stored.view.large || !req.with_undo;
    if needs_confirm && !req.accepted {
        return Err(AppError::bad_request(
            "confirmation_required",
            "Explicit confirmation is required for this statement",
        ));
    }

    store.claim(&req.plan_id, &req.statement_id)?;

    // Opportunistically expire old backups on writes without a background timer
    let _ = cleanup_expired_backups(session).await;

    let conn = open_conn(session, active_db).await?;
    let mut running = session.track(conn, Some((&req.plan_id, &req.statement_id)));

    let run_res = execute_write(running.conn()?, session, guarded, req.with_undo).await;

    running.finish();
    let (affected, change_id, history_missing) = run_res?;

    Ok(RunResponse {
        columns: None,
        types: None,
        rows: None,
        truncated: None,
        affected: Some(affected),
        change_id,
        history_missing,
        ms: started.elapsed().as_millis() as u64,
    })
}

async fn open_conn(session: &DbSession, db: Option<&str>) -> Result<Conn> {
    match db {
        Some(d) if !d.is_empty() => session.get_conn_for_db(d).await,
        _ => session.get_conn().await,
    }
}

async fn run_read_only_query(conn: &mut Conn, sql: &str) -> Result<crate::db::QueryRows> {
    if is_select_text(sql) {
        // Without this the driver reads and discards every remaining row of a huge table
        conn.query_drop(format!(
            "SET SESSION sql_select_limit = {}",
            MAX_READ_ROWS + 1
        ))
        .await?;
    }
    conn.query_drop("START TRANSACTION READ ONLY").await?;
    let res = stream_query(conn, sql, MAX_READ_ROWS).await;
    let _ = conn.query_drop("ROLLBACK").await;
    res
}

async fn execute_write(
    conn: &mut Conn,
    session: &DbSession,
    guarded: &GuardedStatement,
    with_undo: bool,
) -> Result<(u64, Option<String>, Option<bool>)> {
    // Re-check undoability right before running so we never silently run without backup
    let (undoable_now, reason_now, meta_opt) = evaluate_undoability(conn, session, guarded).await?;

    if with_undo && !undoable_now {
        return Err(AppError::conflict(
            "undo_unavailable",
            format!(
                "Undo is no longer available for this statement: {}",
                reason_now.as_deref().unwrap_or("unsupported")
            ),
        ));
    }

    if !with_undo {
        conn.query_drop(&guarded.original_sql).await?;
        let affected = conn.affected_rows();
        let reason = if undoable_now {
            Some("turned_off")
        } else {
            reason_now.as_deref()
        };
        // Do not fail the request after the statement already ran if history logging fails
        let (change_id, history_missing) =
            match record_plain_change(conn, session, guarded, affected, reason).await {
                Ok(id) => (id, None),
                Err(_) => (None, Some(true)),
            };
        return Ok((affected, change_id, history_missing));
    }

    let meta = meta_opt.ok_or_else(|| {
        AppError::conflict("undo_unavailable", "Target table metadata is unavailable")
    })?;

    let change_id = random_hex_id()?;
    if !try_change_lock(conn, &change_id, 0).await? {
        return Err(AppError::conflict(
            "undo_unavailable",
            "Could not reserve the change for undo",
        ));
    }
    let run_res = match guarded.kind {
        StatementKind::Update => {
            exec_update_with_undo(conn, session, guarded, &meta, &change_id).await
        }
        StatementKind::Delete => {
            exec_delete_with_undo(conn, session, guarded, &meta, &change_id).await
        }
        StatementKind::DropTable => {
            exec_drop_with_undo(conn, session, guarded, &meta, &change_id).await
        }
        StatementKind::Truncate => {
            exec_truncate_with_undo(conn, session, guarded, &meta, &change_id).await
        }
        StatementKind::Read | StatementKind::Other => Err(AppError::conflict(
            "undo_unavailable",
            "Undo is not supported for this statement",
        )),
    };
    release_change_lock(conn, &change_id).await;
    Ok((run_res?, Some(change_id), None))
}

async fn record_plain_change(
    conn: &mut Conn,
    session: &DbSession,
    guarded: &GuardedStatement,
    affected: u64,
    reason: Option<&str>,
) -> Result<Option<String>> {
    if !session.info().undo_ready {
        return Ok(None);
    }

    let change_id = random_hex_id()?;
    let kind_str = kind_to_db_str(guarded.kind);
    let target_db = guarded.target_db.as_deref().unwrap_or("");
    let target_table = guarded.target_table.as_deref().unwrap_or("");

    conn.exec_drop(
        "INSERT INTO `_whoopsql`.`changes`
         (`id`, `at`, `actor`, `session_id`, `kind`, `target_db`, `target_table`, `sql_text`, `row_count`, `state`, `reason`)
         VALUES (?, UTC_TIMESTAMP(6), ?, ?, ?, ?, ?, ?, ?, 'none', ?)",
        (
            &change_id,
            session.actor(),
            session.session_id(),
            kind_str,
            target_db,
            target_table,
            &guarded.original_sql,
            affected,
            reason,
        ),
    )
    .await?;

    Ok(Some(change_id))
}

async fn exec_update_with_undo(
    conn: &mut Conn,
    session: &DbSession,
    guarded: &GuardedStatement,
    meta: &TableMeta,
    change_id: &str,
) -> Result<u64> {
    let pk_cols: Vec<&ColumnMeta> = meta
        .primary_key
        .iter()
        .filter_map(|pk| meta.column(pk))
        .collect();
    if pk_cols.len() != meta.primary_key.len() {
        return Err(AppError::conflict(
            "undo_unavailable",
            "Primary key metadata is incomplete",
        ));
    }

    // Track both SET columns and ON UPDATE CURRENT_TIMESTAMP columns
    let mut tracked_cols: Vec<&ColumnMeta> = Vec::new();
    for col in &meta.columns {
        if col.generated {
            if !col.is_definitely_generated() {
                return Err(AppError::conflict(
                    "undo_unavailable",
                    format!("Column {} cannot be safely excluded from backup", col.name),
                ));
            }
            continue;
        }
        let is_set = guarded
            .set_columns
            .iter()
            .any(|s| s.eq_ignore_ascii_case(&col.name));
        if is_set || col.is_on_update_current_timestamp() {
            tracked_cols.push(col);
        }
    }

    if tracked_cols.is_empty() {
        return Err(AppError::conflict(
            "undo_unavailable",
            "No trackable columns found for UPDATE",
        ));
    }

    let trash_name = trash_table_name(change_id);
    let trash_fq = quote_side_table(&trash_name);
    let target_fq = quote_table(&meta.db, &meta.table);

    let mut col_defs = Vec::new();
    let mut pk_def_names = Vec::new();
    for (i, col) in pk_cols.iter().enumerate() {
        let cname = format!("__pk_{i}");
        col_defs.push(format!(
            "{} {}",
            quote_ident(&cname),
            col.trash_col_definition(false)
        ));
        pk_def_names.push(quote_ident(&cname));
    }
    for (i, col) in tracked_cols.iter().enumerate() {
        col_defs.push(format!(
            "{} {}",
            quote_ident(&format!("__old_{i}")),
            col.trash_col_definition(true)
        ));
    }
    for (i, col) in tracked_cols.iter().enumerate() {
        col_defs.push(format!(
            "{} {}",
            quote_ident(&format!("__new_{i}")),
            col.trash_col_definition(true)
        ));
    }
    col_defs.push("`__restored` TINYINT(1) NOT NULL DEFAULT 0".to_string());

    let comment = format_trash_comment(&meta.db, &meta.table, "update");
    let create_trash = format!(
        "CREATE TABLE {trash_fq} ({}, PRIMARY KEY ({})) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin COMMENT='{comment}'",
        col_defs.join(", "),
        pk_def_names.join(", ")
    );

    // DDL runs before transaction start because MySQL implicitly commits on DDL
    conn.query_drop(create_trash).await?;

    let backup_meta = BackupMeta {
        pk_columns: pk_cols.iter().map(|c| snapshot_col(c)).collect(),
        tracked_columns: tracked_cols.iter().map(|c| snapshot_col(c)).collect(),
    };
    let meta_json = serde_json::to_string(&backup_meta)
        .map_err(|e| AppError::internal("serialize_error", e.to_string()))?;

    let user_mode = get_session_sql_mode(conn).await?;
    let safe_mode = build_safe_sql_mode(&user_mode, false);

    let tx_res = run_update_tx(
        conn,
        session,
        guarded,
        meta,
        &pk_cols,
        &tracked_cols,
        change_id,
        &trash_name,
        &trash_fq,
        &target_fq,
        &safe_mode,
        &meta_json,
    )
    .await;

    match tx_res {
        Ok(affected) => Ok(affected),
        Err(err) => {
            let _ = conn.query_drop("ROLLBACK").await;
            let _ = conn
                .query_drop(format!("DROP TABLE IF EXISTS {trash_fq}"))
                .await;
            Err(err)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_update_tx(
    conn: &mut Conn,
    session: &DbSession,
    guarded: &GuardedStatement,
    meta: &TableMeta,
    pk_cols: &[&ColumnMeta],
    tracked_cols: &[&ColumnMeta],
    change_id: &str,
    trash_name: &str,
    trash_fq: &str,
    target_fq: &str,
    safe_mode: &str,
    meta_json: &str,
) -> Result<u64> {
    conn.exec_drop("SET SESSION sql_mode = ?", (safe_mode,))
        .await?;
    conn.query_drop("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .await?;
    conn.query_drop("START TRANSACTION").await?;

    let mut insert_cols = Vec::new();
    let mut select_cols = Vec::new();
    for (i, col) in pk_cols.iter().enumerate() {
        insert_cols.push(quote_ident(&format!("__pk_{i}")));
        select_cols.push(quote_ident(&col.name));
    }
    for (i, col) in tracked_cols.iter().enumerate() {
        insert_cols.push(quote_ident(&format!("__old_{i}")));
        select_cols.push(quote_ident(&col.name));
    }

    let mut backup_sql = format!(
        "INSERT INTO {trash_fq} ({}) SELECT {} FROM {}",
        insert_cols.join(", "),
        select_cols.join(", "),
        guarded.from_sql(target_fq)
    );
    if let Some(w) = guarded.where_sql.as_deref() {
        backup_sql.push_str(" WHERE ");
        backup_sql.push_str(w);
    }
    if let Some(ob) = guarded.order_by_sql.as_deref() {
        backup_sql.push_str(" ORDER BY ");
        backup_sql.push_str(ob);
    }
    if let Some(lim) = guarded.limit_sql.as_deref() {
        backup_sql.push_str(" LIMIT ");
        backup_sql.push_str(lim);
    }
    backup_sql.push_str(" FOR UPDATE");

    conn.query_drop(backup_sql).await?;
    let backup_count = conn.affected_rows();

    // Run the exact user SQL rather than a reconstructed query
    conn.query_drop(&guarded.original_sql).await?;
    let matched_count = conn.affected_rows();

    // CLIENT_FOUND_ROWS ensures matched_count equals backup_count when no row drifted
    if matched_count != backup_count {
        return Err(AppError::conflict(
            "undo_mismatch",
            format!(
                "Matched row count ({matched_count}) differed from backed up rows ({backup_count})"
            ),
        ));
    }

    let join_cond: Vec<String> = pk_cols
        .iter()
        .enumerate()
        .map(|(i, col)| {
            format!(
                "`t`.{} = `b`.{}",
                quote_ident(&col.name),
                quote_ident(&format!("__pk_{i}"))
            )
        })
        .collect();
    let set_new: Vec<String> = tracked_cols
        .iter()
        .enumerate()
        .map(|(i, col)| {
            format!(
                "`b`.{} = `t`.{}",
                quote_ident(&format!("__new_{i}")),
                quote_ident(&col.name)
            )
        })
        .collect();

    let capture_new_sql = format!(
        "UPDATE {trash_fq} AS `b` INNER JOIN {target_fq} AS `t` ON {} SET {}",
        join_cond.join(" AND "),
        set_new.join(", ")
    );
    conn.query_drop(capture_new_sql).await?;

    conn.exec_drop(
        "INSERT INTO `_whoopsql`.`changes`
         (`id`, `at`, `actor`, `session_id`, `kind`, `target_db`, `target_table`, `sql_text`, `row_count`, `state`, `trash_table`, `meta_json`, `expires_at`)
         VALUES (?, UTC_TIMESTAMP(6), ?, ?, 'update', ?, ?, ?, ?, 'undoable', ?, ?, DATE_ADD(UTC_TIMESTAMP(6), INTERVAL ? DAY))",
        (
            change_id,
            session.actor(),
            session.session_id(),
            &meta.db,
            &meta.table,
            &guarded.original_sql,
            matched_count,
            trash_name,
            meta_json,
            DEFAULT_RETENTION_DAYS,
        ),
    )
    .await?;
    record_warnings(conn, session, change_id, &meta.warnings).await?;

    conn.query_drop("COMMIT").await?;
    Ok(matched_count)
}

async fn exec_delete_with_undo(
    conn: &mut Conn,
    session: &DbSession,
    guarded: &GuardedStatement,
    meta: &TableMeta,
    change_id: &str,
) -> Result<u64> {
    let mut all_cols: Vec<&ColumnMeta> = Vec::with_capacity(meta.columns.len());
    for col in &meta.columns {
        if col.generated {
            if !col.is_definitely_generated() {
                return Err(AppError::conflict(
                    "undo_unavailable",
                    format!("Column {} cannot be safely excluded from backup", col.name),
                ));
            }
            continue;
        }
        all_cols.push(col);
    }
    let mut pk_indices = Vec::new();
    let mut pk_snapshots = Vec::new();
    for pk in &meta.primary_key {
        let Some((idx, col)) = all_cols
            .iter()
            .enumerate()
            .find(|(_, c)| c.name.eq_ignore_ascii_case(pk))
        else {
            return Err(AppError::conflict(
                "undo_unavailable",
                "Primary key column missing from non-generated columns",
            ));
        };
        pk_indices.push((idx, *col));
        pk_snapshots.push(snapshot_col(col));
    }

    let trash_name = trash_table_name(change_id);
    let trash_fq = quote_side_table(&trash_name);
    let target_fq = quote_table(&meta.db, &meta.table);

    let mut col_defs: Vec<String> = all_cols
        .iter()
        .enumerate()
        .map(|(i, col)| {
            let is_pk = pk_indices.iter().any(|(idx, _)| *idx == i);
            format!(
                "{} {}",
                quote_ident(&format!("__c_{i}")),
                col.trash_col_definition(!is_pk)
            )
        })
        .collect();
    col_defs.push("`__restored` TINYINT(1) NOT NULL DEFAULT 0".to_string());
    let pk_def_names: Vec<String> = pk_indices
        .iter()
        .map(|(idx, _)| quote_ident(&format!("__c_{idx}")))
        .collect();

    let comment = format_trash_comment(&meta.db, &meta.table, "delete");
    let create_trash = format!(
        "CREATE TABLE {trash_fq} ({}, PRIMARY KEY ({})) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin COMMENT='{comment}'",
        col_defs.join(", "),
        pk_def_names.join(", ")
    );
    conn.query_drop(create_trash).await?;

    let backup_meta = BackupMeta {
        pk_columns: pk_snapshots,
        tracked_columns: all_cols.iter().map(|c| snapshot_col(c)).collect(),
    };
    let meta_json = serde_json::to_string(&backup_meta)
        .map_err(|e| AppError::internal("serialize_error", e.to_string()))?;

    let user_mode = get_session_sql_mode(conn).await?;
    let safe_mode = build_safe_sql_mode(&user_mode, false);

    let tx_res = run_delete_tx(
        conn,
        session,
        guarded,
        meta,
        &all_cols,
        &pk_indices,
        change_id,
        &trash_name,
        &trash_fq,
        &target_fq,
        &safe_mode,
        &meta_json,
    )
    .await;

    match tx_res {
        Ok(affected) => Ok(affected),
        Err(err) => {
            let _ = conn.query_drop("ROLLBACK").await;
            let _ = conn
                .query_drop(format!("DROP TABLE IF EXISTS {trash_fq}"))
                .await;
            Err(err)
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_delete_tx(
    conn: &mut Conn,
    session: &DbSession,
    guarded: &GuardedStatement,
    meta: &TableMeta,
    all_cols: &[&ColumnMeta],
    pk_indices: &[(usize, &ColumnMeta)],
    change_id: &str,
    trash_name: &str,
    trash_fq: &str,
    target_fq: &str,
    safe_mode: &str,
    meta_json: &str,
) -> Result<u64> {
    conn.exec_drop("SET SESSION sql_mode = ?", (safe_mode,))
        .await?;
    conn.query_drop("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .await?;
    conn.query_drop("START TRANSACTION").await?;

    let insert_cols: Vec<String> = (0..all_cols.len())
        .map(|i| quote_ident(&format!("__c_{i}")))
        .collect();
    let select_cols: Vec<String> = all_cols.iter().map(|c| quote_ident(&c.name)).collect();

    let mut backup_sql = format!(
        "INSERT INTO {trash_fq} ({}) SELECT {} FROM {}",
        insert_cols.join(", "),
        select_cols.join(", "),
        guarded.from_sql(target_fq)
    );
    if let Some(w) = guarded.where_sql.as_deref() {
        backup_sql.push_str(" WHERE ");
        backup_sql.push_str(w);
    }
    if let Some(ob) = guarded.order_by_sql.as_deref() {
        backup_sql.push_str(" ORDER BY ");
        backup_sql.push_str(ob);
    }
    if let Some(lim) = guarded.limit_sql.as_deref() {
        backup_sql.push_str(" LIMIT ");
        backup_sql.push_str(lim);
    }
    backup_sql.push_str(" FOR UPDATE");

    conn.query_drop(backup_sql).await?;
    let backup_count = conn.affected_rows();

    conn.query_drop(&guarded.original_sql).await?;
    let deleted_count = conn.affected_rows();

    if deleted_count != backup_count {
        return Err(AppError::conflict(
            "undo_mismatch",
            format!(
                "Deleted row count ({deleted_count}) differed from backed up rows ({backup_count})"
            ),
        ));
    }

    // Verify none of the backed-up primary keys remain in the target table
    let join_cond: Vec<String> = pk_indices
        .iter()
        .map(|(idx, col)| {
            format!(
                "`t`.{} = `b`.{}",
                quote_ident(&col.name),
                quote_ident(&format!("__c_{idx}"))
            )
        })
        .collect();
    let verify_sql = format!(
        "SELECT COUNT(*) FROM {trash_fq} AS `b` INNER JOIN {target_fq} AS `t` ON {}",
        join_cond.join(" AND ")
    );
    let remaining_row: Option<mysql_async::Row> = conn.query_first(verify_sql).await?;
    let remaining = match remaining_row {
        Some(r) => row_opt_u64(&r, 0)?.unwrap_or(0),
        None => 0,
    };
    if remaining != 0 {
        return Err(AppError::conflict(
            "undo_mismatch",
            "Backed-up keys still exist in target table after DELETE",
        ));
    }

    conn.exec_drop(
        "INSERT INTO `_whoopsql`.`changes`
         (`id`, `at`, `actor`, `session_id`, `kind`, `target_db`, `target_table`, `sql_text`, `row_count`, `state`, `trash_table`, `meta_json`, `expires_at`)
         VALUES (?, UTC_TIMESTAMP(6), ?, ?, 'delete', ?, ?, ?, ?, 'undoable', ?, ?, DATE_ADD(UTC_TIMESTAMP(6), INTERVAL ? DAY))",
        (
            change_id,
            session.actor(),
            session.session_id(),
            &meta.db,
            &meta.table,
            &guarded.original_sql,
            deleted_count,
            trash_name,
            meta_json,
            DEFAULT_RETENTION_DAYS,
        ),
    )
    .await?;
    record_warnings(conn, session, change_id, &meta.warnings).await?;

    conn.query_drop("COMMIT").await?;
    Ok(deleted_count)
}

async fn exec_drop_with_undo(
    conn: &mut Conn,
    session: &DbSession,
    guarded: &GuardedStatement,
    meta: &TableMeta,
    change_id: &str,
) -> Result<u64> {
    let trash_name = trash_table_name(change_id);
    let trash_fq = quote_side_table(&trash_name);
    let target_fq = quote_table(&meta.db, &meta.table);

    let est_row: Option<mysql_async::Row> = conn
        .exec_first(
            "SELECT COALESCE(TABLE_ROWS, 0) FROM INFORMATION_SCHEMA.TABLES
             WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?",
            (&meta.db, &meta.table),
        )
        .await?;
    let est_rows = match est_row {
        Some(r) => row_opt_u64(&r, 0)?.unwrap_or(0),
        None => 0,
    };

    // Insert pending record first so source db and table name survive a crash during RENAME
    conn.exec_drop(
        "INSERT INTO `_whoopsql`.`changes`
         (`id`, `at`, `actor`, `session_id`, `kind`, `target_db`, `target_table`, `sql_text`, `row_count`, `state`, `trash_table`, `expires_at`)
         VALUES (?, UTC_TIMESTAMP(6), ?, ?, 'drop_table', ?, ?, ?, ?, 'pending', ?, DATE_ADD(UTC_TIMESTAMP(6), INTERVAL ? DAY))",
        (
            change_id,
            session.actor(),
            session.session_id(),
            &meta.db,
            &meta.table,
            &guarded.original_sql,
            est_rows,
            &trash_name,
            DEFAULT_RETENTION_DAYS,
        ),
    )
    .await?;
    record_warnings(conn, session, change_id, &meta.warnings).await?;

    let rename_sql = format!("RENAME TABLE {target_fq} TO {trash_fq}");
    if let Err(err) = conn.query_drop(rename_sql).await {
        let _ = conn
            .exec_drop(
                "DELETE FROM `_whoopsql`.`changes` WHERE `id` = ?",
                (change_id,),
            )
            .await;
        return Err(AppError::from_mysql(err));
    }

    conn.exec_drop(
        "UPDATE `_whoopsql`.`changes` SET `state` = 'undoable' WHERE `id` = ?",
        (change_id,),
    )
    .await?;

    Ok(est_rows)
}

async fn exec_truncate_with_undo(
    conn: &mut Conn,
    session: &DbSession,
    guarded: &GuardedStatement,
    meta: &TableMeta,
    change_id: &str,
) -> Result<u64> {
    let trash_name = trash_table_name(change_id);
    let stage_name = format!("stage_{change_id}");
    let trash_fq = quote_side_table(&trash_name);
    let stage_fq = quote_side_table(&stage_name);
    let target_fq = quote_table(&meta.db, &meta.table);

    let est_row: Option<mysql_async::Row> = conn
        .exec_first(
            "SELECT COALESCE(TABLE_ROWS, 0) FROM INFORMATION_SCHEMA.TABLES
             WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?",
            (&meta.db, &meta.table),
        )
        .await?;
    let est_rows = match est_row {
        Some(r) => row_opt_u64(&r, 0)?.unwrap_or(0),
        None => 0,
    };

    // Insert pending record first so source db and table name survive a crash during RENAME
    conn.exec_drop(
        "INSERT INTO `_whoopsql`.`changes`
         (`id`, `at`, `actor`, `session_id`, `kind`, `target_db`, `target_table`, `sql_text`, `row_count`, `state`, `trash_table`, `expires_at`)
         VALUES (?, UTC_TIMESTAMP(6), ?, ?, 'truncate', ?, ?, ?, ?, 'pending', ?, DATE_ADD(UTC_TIMESTAMP(6), INTERVAL ? DAY))",
        (
            change_id,
            session.actor(),
            session.session_id(),
            &meta.db,
            &meta.table,
            &guarded.original_sql,
            est_rows,
            &trash_name,
            DEFAULT_RETENTION_DAYS,
        ),
    )
    .await?;
    record_warnings(conn, session, change_id, &meta.warnings).await?;

    let create_like = format!("CREATE TABLE {stage_fq} LIKE {target_fq}");
    if let Err(err) = conn.query_drop(create_like).await {
        let _ = conn
            .exec_drop(
                "DELETE FROM `_whoopsql`.`changes` WHERE `id` = ?",
                (change_id,),
            )
            .await;
        return Err(AppError::from_mysql(err));
    }

    let swap_sql = format!("RENAME TABLE {target_fq} TO {trash_fq}, {stage_fq} TO {target_fq}");
    if let Err(err) = conn.query_drop(swap_sql).await {
        let _ = conn
            .query_drop(format!("DROP TABLE IF EXISTS {stage_fq}"))
            .await;
        let _ = conn
            .exec_drop(
                "DELETE FROM `_whoopsql`.`changes` WHERE `id` = ?",
                (change_id,),
            )
            .await;
        return Err(AppError::from_mysql(err));
    }

    conn.exec_drop(
        "UPDATE `_whoopsql`.`changes` SET `state` = 'undoable' WHERE `id` = ?",
        (change_id,),
    )
    .await?;

    Ok(est_rows)
}

fn snapshot_col(c: &ColumnMeta) -> ColumnSnapshot {
    ColumnSnapshot {
        name: c.name.clone(),
        column_type: c.column_type.clone(),
        character_set: c.character_set.clone(),
        needs_binary_compare: c.needs_binary_compare(),
    }
}

fn kind_to_db_str(kind: StatementKind) -> &'static str {
    match kind {
        StatementKind::Update => "update",
        StatementKind::Delete => "delete",
        StatementKind::DropTable => "drop_table",
        StatementKind::Truncate => "truncate",
        StatementKind::Read | StatementKind::Other => "other",
    }
}
