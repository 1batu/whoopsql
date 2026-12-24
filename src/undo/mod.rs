pub mod edit;
pub mod exec;
pub mod plan;
pub mod restore;

use crate::db::meta::{decode_cursor, encode_cursor, fetch_table_meta};
use crate::db::query::{
    MAX_PAGE_LIMIT, OrderKey, SortDir, build_keyset_predicate, run_rows_read_only,
};
use crate::db::{
    DbSession, quote_ident, quote_table, random_hex_id, row_opt_i64, row_opt_string, row_opt_u64,
    row_string,
};
use crate::error::{AppError, Result};
use crate::policy::{AccessContext, Action, SIDE_DB, authorize};
use mysql_async::Conn;
use mysql_async::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

pub const DEFAULT_RETENTION_DAYS: i64 = 7;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ColumnSnapshot {
    pub name: String,
    pub column_type: String,
    pub character_set: Option<String>,
    pub needs_binary_compare: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BackupMeta {
    pub pk_columns: Vec<ColumnSnapshot>,
    pub tracked_columns: Vec<ColumnSnapshot>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChangeRecord {
    pub id: String,
    pub at: String,
    pub actor: String,
    pub mine: bool,
    pub kind: String,
    pub db: String,
    pub table: String,
    pub sql: String,
    pub rows: u64,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(rename = "undoOf", skip_serializing_if = "Option::is_none")]
    pub undo_of: Option<String>,
    #[serde(rename = "undoneBy", skip_serializing_if = "Option::is_none")]
    pub undone_by: Option<String>,
    #[serde(rename = "undoneAt", skip_serializing_if = "Option::is_none")]
    pub undone_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restored: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflicts: Option<u64>,
    #[serde(rename = "expiresAt", skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct TrashComment {
    db: Option<String>,
    table: Option<String>,
    kind: Option<String>,
}

/// Tries the lock that a change or its undo holds while it runs. Other connections leave
/// the tables of a locked change alone, however long it takes.
pub async fn try_change_lock(conn: &mut Conn, change_id: &str, wait_secs: u32) -> Result<bool> {
    let row: Option<mysql_async::Row> = conn
        .exec_first(
            "SELECT GET_LOCK(?, ?)",
            (change_lock_name(change_id), wait_secs),
        )
        .await?;
    Ok(match row {
        Some(r) => row_opt_i64(&r, 0)? == Some(1),
        None => false,
    })
}

pub async fn release_change_lock(conn: &mut Conn, change_id: &str) {
    let _ = conn
        .exec_drop("SELECT RELEASE_LOCK(?)", (change_lock_name(change_id),))
        .await;
}

fn change_lock_name(change_id: &str) -> String {
    format!("whoopsql_undo_{change_id}")
}

/// Notes on a fresh history row what could not be checked, when the table has room for it.
pub async fn record_warnings(
    conn: &mut Conn,
    session: &DbSession,
    change_id: &str,
    warnings: &[&str],
) -> Result<()> {
    if warnings.is_empty() || !session.stores_warnings() {
        return Ok(());
    }
    conn.exec_drop(
        "UPDATE `_whoopsql`.`changes` SET `warnings` = ? WHERE `id` = ?",
        (warnings.join(","), change_id),
    )
    .await?;
    Ok(())
}

/// Reconciles pending DROP or TRUNCATE rows left by a crash between DDL and state update.
pub async fn reconcile_pending(session: &DbSession) -> Result<usize> {
    if !session.info().undo_ready || session.is_read_only() {
        return Ok(0);
    }

    let mut conn = session.get_conn().await?;
    let rows: Vec<mysql_async::Row> = conn
        .query(
            "SELECT `id`, `kind`, `trash_table`
             FROM `_whoopsql`.`changes`
             WHERE `state` = 'pending'",
        )
        .await?;

    let mut fixed = 0usize;
    for r in &rows {
        let id = row_string(r, 0)?;
        // A held lock means the DROP or TRUNCATE is still running
        if !try_change_lock(&mut conn, &id, 0).await.unwrap_or(false) {
            continue;
        }
        let kind = row_string(r, 1)?;
        let res = reconcile_one(&mut conn, &id, &kind, row_opt_string(r, 2)?).await;
        release_change_lock(&mut conn, &id).await;
        fixed += usize::from(res?);
    }

    Ok(fixed)
}

async fn reconcile_one(
    conn: &mut Conn,
    id: &str,
    kind: &str,
    trash_opt: Option<String>,
) -> Result<bool> {
    // It may have finished between listing and locking
    let still_pending: Option<mysql_async::Row> = conn
        .exec_first(
            "SELECT 1 FROM `_whoopsql`.`changes` WHERE `id` = ? AND `state` = 'pending'",
            (id,),
        )
        .await?;
    if still_pending.is_none() {
        return Ok(false);
    }

    let trash_exists = if let Some(ref trash_name) = trash_opt {
        let found: Option<mysql_async::Row> = conn
            .exec_first(
                "SELECT 1 FROM INFORMATION_SCHEMA.TABLES
                 WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?",
                (SIDE_DB, trash_name),
            )
            .await?;
        found.is_some()
    } else {
        false
    };

    if trash_exists {
        // The rename completed before the crash so the backup is valid and undoable
        conn.exec_drop(
            "UPDATE `_whoopsql`.`changes`
             SET `state` = 'undoable'
             WHERE `id` = ?",
            (id,),
        )
        .await?;
    } else {
        // The rename never happened before the crash so mark aborted and clean any staging table
        if kind == "truncate" {
            let stage_fq = quote_side_table(&format!("stage_{id}"));
            let _ = conn
                .query_drop(format!("DROP TABLE IF EXISTS {stage_fq}"))
                .await;
        }
        conn.exec_drop(
            "UPDATE `_whoopsql`.`changes`
             SET `state` = 'none', `reason` = 'aborted', `trash_table` = NULL
             WHERE `id` = ?",
            (id,),
        )
        .await?;
    }
    Ok(true)
}

const UNREGISTERED_BACKUPS: &str = "SELECT t.TABLE_NAME, COALESCE(t.TABLE_COMMENT, '')
     FROM INFORMATION_SCHEMA.TABLES t
     WHERE t.TABLE_SCHEMA = ?
       AND (t.TABLE_NAME LIKE 'trash_%' OR t.TABLE_NAME LIKE 'swap_%')
       AND NOT EXISTS (
         SELECT 1 FROM `_whoopsql`.`changes` c
         WHERE c.trash_table = t.TABLE_NAME
       )";

/// Records backup tables that no history row knows and no running change holds as orphans.
pub async fn scan_orphans(session: &DbSession) -> Result<usize> {
    if !session.info().undo_ready {
        return Ok(0);
    }

    let mut conn = session.get_conn().await?;
    let rows: Vec<mysql_async::Row> = conn.exec(UNREGISTERED_BACKUPS, (SIDE_DB,)).await?;

    let mut recorded = 0usize;
    for r in &rows {
        let trash_name = row_string(r, 0)?;
        let change_id = trash_name
            .split_once('_')
            .map_or("", |(_, id)| id)
            .to_string();
        if !try_change_lock(&mut conn, &change_id, 0)
            .await
            .unwrap_or(false)
        {
            continue;
        }
        let res = record_orphan(&mut conn, session, &trash_name).await;
        release_change_lock(&mut conn, &change_id).await;
        recorded += usize::from(res?);
    }

    Ok(recorded)
}

async fn record_orphan(conn: &mut Conn, session: &DbSession, trash_name: &str) -> Result<bool> {
    // The change may have finished between listing and locking, so look again
    let row: Option<mysql_async::Row> = conn
        .exec_first(
            format!("{UNREGISTERED_BACKUPS} AND t.TABLE_NAME = ?"),
            (SIDE_DB, trash_name),
        )
        .await?;
    let Some(r) = row else {
        return Ok(false);
    };
    let comment = row_opt_string(&r, 1)?.unwrap_or_default();
    let parsed = serde_json::from_str::<TrashComment>(&comment).ok();
    let target_db = parsed
        .as_ref()
        .and_then(|p| p.db.clone())
        .unwrap_or_default();
    let target_table = parsed
        .as_ref()
        .and_then(|p| p.table.clone())
        .unwrap_or_else(|| trash_name.to_string());
    let note = parsed
        .as_ref()
        .and_then(|p| p.kind.as_deref())
        .map(|k| format!("orphan:{k}"))
        .unwrap_or_else(|| "orphan".to_string());

    conn.exec_drop(
        "INSERT INTO `_whoopsql`.`changes`
         (`id`, `at`, `actor`, `kind`, `target_db`, `target_table`, `sql_text`, `row_count`, `state`, `reason`, `trash_table`)
         VALUES (?, UTC_TIMESTAMP(6), ?, 'orphan', ?, ?, ?, 0, 'none', ?, ?)",
        (
            random_hex_id()?,
            session.actor(),
            target_db,
            target_table,
            format!("-- orphan backup table {trash_name}"),
            note,
            trash_name,
        ),
    )
    .await?;
    Ok(true)
}

/// Drops expired trash tables and marks their history rows as expired.
pub async fn cleanup_expired_backups(session: &DbSession) -> Result<usize> {
    if !session.info().undo_ready || session.is_read_only() {
        return Ok(0);
    }

    let mut conn = session.get_conn().await?;
    let expired: Vec<mysql_async::Row> = conn
        .query(
            "SELECT `id`, `trash_table`
             FROM `_whoopsql`.`changes`
             WHERE `state` IN ('undoable', 'partial')
               AND `expires_at` IS NOT NULL
               AND `expires_at` < UTC_TIMESTAMP(6)",
        )
        .await?;

    let mut cleaned = 0usize;
    for r in &expired {
        let id = row_string(r, 0)?;
        let trash_opt = row_opt_string(r, 1)?;
        if let Some(trash_name) = trash_opt {
            let drop_sql = format!("DROP TABLE IF EXISTS {}", quote_table(SIDE_DB, &trash_name));
            conn.query_drop(drop_sql).await?;
        }
        conn.exec_drop(
            "UPDATE `_whoopsql`.`changes`
             SET `state` = 'expired', `trash_table` = NULL
             WHERE `id` = ? AND `state` IN ('undoable', 'partial')",
            (id,),
        )
        .await?;
        cleaned += 1;
    }

    Ok(cleaned)
}

/// Manually deletes a change's backup table while preserving the history record.
pub async fn delete_backup(session: &DbSession, change_id: &str) -> Result<()> {
    authorize(
        &AccessContext {
            read_only: session.is_read_only(),
            target_db: None,
        },
        Action::DeleteBackup,
    )?;

    if !session.info().undo_ready {
        return Err(AppError::conflict(
            "no_side_database",
            "Undo database is not available",
        ));
    }

    let mut conn = session.get_conn().await?;
    let row: Option<mysql_async::Row> = conn
        .exec_first(
            "SELECT `trash_table` FROM `_whoopsql`.`changes` WHERE `id` = ?",
            (change_id,),
        )
        .await?;

    let Some(r) = row else {
        return Err(AppError::not_found(
            "change_not_found",
            "Change record not found",
        ));
    };
    let trash_opt = row_opt_string(&r, 0)?;

    if let Some(trash_name) = trash_opt {
        let drop_sql = format!("DROP TABLE IF EXISTS {}", quote_table(SIDE_DB, &trash_name));
        conn.query_drop(drop_sql).await?;
    }

    // Decide from the current state, because an undo may have finished while DROP waited for its lock
    conn.exec_drop(
        "UPDATE `_whoopsql`.`changes`
         SET `state` = IF(`state` IN ('undoable', 'partial'), 'deleted', `state`), `trash_table` = NULL
         WHERE `id` = ?",
        (change_id,),
    )
    .await?;

    Ok(())
}

/// Lists change history records in reverse chronological order with cursor pagination.
pub async fn list_changes(
    session: &DbSession,
    before_id: Option<&str>,
    limit: u32,
) -> Result<Vec<ChangeRecord>> {
    if !session.info().undo_ready {
        return Ok(Vec::new());
    }

    let page_size = limit.clamp(1, 50);
    let mut conn = session.get_conn().await?;

    let warnings_col = if session.stores_warnings() {
        "`warnings`"
    } else {
        "NULL"
    };
    let rows: Vec<mysql_async::Row> = if let Some(bid) = before_id {
        let cursor_row: Option<mysql_async::Row> = conn
            .exec_first(
                "SELECT DATE_FORMAT(`at`, '%Y-%m-%d %H:%i:%s.%f'), `seq`
                 FROM `_whoopsql`.`changes`
                 WHERE `id` = ?",
                (bid,),
            )
            .await?;

        let Some(cr) = cursor_row else {
            return Ok(Vec::new());
        };
        let Some(cursor_at) = row_opt_string(&cr, 0)? else {
            return Ok(Vec::new());
        };
        let Some(cursor_seq) = row_opt_u64(&cr, 1)? else {
            return Ok(Vec::new());
        };

        conn.exec(
            format!(
                "SELECT `id`,
                    DATE_FORMAT(`at`, '%Y-%m-%dT%H:%i:%sZ'),
                    `actor`, `session_id`, `kind`, `target_db`, `target_table`, `sql_text`,
                    `row_count`, `state`, `reason`, `undo_of`, `undone_by`,
                    IF(`undone_at` IS NULL, NULL, DATE_FORMAT(`undone_at`, '%Y-%m-%dT%H:%i:%sZ')),
                    `restored`, `conflicts`,
                    IF(`expires_at` IS NULL, NULL, DATE_FORMAT(`expires_at`, '%Y-%m-%dT%H:%i:%sZ')),
                    {warnings_col}
             FROM `_whoopsql`.`changes`
             WHERE (`at` < ? OR (`at` = ? AND `seq` < ?))
             ORDER BY `at` DESC, `seq` DESC
             LIMIT ?"
            ),
            (&cursor_at, &cursor_at, cursor_seq, page_size),
        )
        .await?
    } else {
        conn.exec(
            format!(
                "SELECT `id`,
                    DATE_FORMAT(`at`, '%Y-%m-%dT%H:%i:%sZ'),
                    `actor`, `session_id`, `kind`, `target_db`, `target_table`, `sql_text`,
                    `row_count`, `state`, `reason`, `undo_of`, `undone_by`,
                    IF(`undone_at` IS NULL, NULL, DATE_FORMAT(`undone_at`, '%Y-%m-%dT%H:%i:%sZ')),
                    `restored`, `conflicts`,
                    IF(`expires_at` IS NULL, NULL, DATE_FORMAT(`expires_at`, '%Y-%m-%dT%H:%i:%sZ')),
                    {warnings_col}
             FROM `_whoopsql`.`changes`
             ORDER BY `at` DESC, `seq` DESC
             LIMIT ?"
            ),
            (page_size,),
        )
        .await?
    };

    let current_sid = session.session_id();
    let mut out = Vec::with_capacity(rows.len());
    for row in &rows {
        let row_sid = row_opt_string(row, 3)?;
        out.push(ChangeRecord {
            id: row_opt_string(row, 0)?.unwrap_or_default(),
            at: row_opt_string(row, 1)?.unwrap_or_default(),
            actor: row_opt_string(row, 2)?.unwrap_or_default(),
            mine: row_sid.as_deref() == Some(current_sid),
            kind: row_opt_string(row, 4)?.unwrap_or_default(),
            db: row_opt_string(row, 5)?.unwrap_or_default(),
            table: row_opt_string(row, 6)?.unwrap_or_default(),
            sql: row_opt_string(row, 7)?.unwrap_or_default(),
            rows: row_opt_u64(row, 8)?.unwrap_or(0),
            state: row_opt_string(row, 9)?.unwrap_or_default(),
            reason: row_opt_string(row, 10)?,
            undo_of: row_opt_string(row, 11)?,
            undone_by: row_opt_string(row, 12)?,
            undone_at: row_opt_string(row, 13)?,
            restored: row_opt_u64(row, 14)?,
            conflicts: row_opt_u64(row, 15)?,
            expires_at: row_opt_string(row, 16)?,
            warnings: row_opt_string(row, 17)?
                .map(|w| w.split(',').map(ToString::to_string).collect())
                .unwrap_or_default(),
        });
    }
    Ok(out)
}

#[derive(Debug, Clone, Serialize)]
pub struct ChangeRowsResponse {
    pub columns: Vec<String>,
    pub types: Vec<String>,
    #[serde(rename = "primaryKey")]
    pub primary_key: Vec<String>,
    pub rows: Vec<Vec<JsonValue>>,
    pub next: Option<String>,
}

/// Pages through the pre-change values still held in a change's backup table.
pub async fn change_rows(
    session: &DbSession,
    change_id: &str,
    limit: Option<usize>,
    after: Option<&str>,
) -> Result<ChangeRowsResponse> {
    authorize(
        &AccessContext {
            read_only: session.is_read_only(),
            target_db: None,
        },
        Action::Read,
    )?;
    if !session.info().undo_ready {
        return Err(AppError::conflict(
            "no_side_database",
            "Undo database is not available",
        ));
    }

    let mut conn = session.get_conn().await?;
    let row: Option<mysql_async::Row> = conn
        .exec_first(
            "SELECT `kind`, `state`, `trash_table`, `meta_json`
             FROM `_whoopsql`.`changes` WHERE `id` = ?",
            (change_id,),
        )
        .await?;
    let Some(r) = row else {
        return Err(AppError::not_found(
            "change_not_found",
            "Change record not found",
        ));
    };
    let kind = row_string(&r, 0)?;
    let state = row_string(&r, 1)?;
    let trash_name = match row_opt_string(&r, 2)? {
        Some(name) if state == "undoable" || state == "partial" => name,
        _ => {
            return Err(AppError::conflict(
                "not_undoable",
                "Backup table is no longer present",
            ));
        }
    };
    let trash_fq = quote_side_table(&trash_name);

    // Give backup columns their real names, so paging and output work as for a normal table
    let (source, keys) = if kind == "drop_table" || kind == "truncate" {
        let meta = fetch_table_meta(&mut conn, SIDE_DB, &trash_name).await?;
        let keys: Vec<(String, String)> = meta
            .primary_key
            .iter()
            .filter_map(|pk| meta.column(pk))
            .map(|c| (c.name.clone(), c.data_type.clone()))
            .collect();
        (trash_fq, keys)
    } else {
        let meta_json = row_opt_string(&r, 3)?
            .ok_or_else(|| AppError::internal("corrupt_meta", "Missing backup metadata"))?;
        let backup: BackupMeta = serde_json::from_str(&meta_json)
            .map_err(|e| AppError::internal("corrupt_meta", e.to_string()))?;
        let alias = |prefix: &str, cols: &[ColumnSnapshot]| -> Vec<String> {
            cols.iter()
                .enumerate()
                .map(|(i, c)| {
                    format!(
                        "{} AS {}",
                        quote_ident(&format!("{prefix}{i}")),
                        quote_ident(&c.name)
                    )
                })
                .collect()
        };
        let (cols, only) = match kind.as_str() {
            "update" => {
                let mut cols = alias("__pk_", &backup.pk_columns);
                cols.extend(alias("__old_", &backup.tracked_columns));
                (cols, "")
            }
            // Inserted rows have no earlier values
            "edit" => (
                alias("__c_", &backup.tracked_columns),
                " WHERE `__op` <> 'insert'",
            ),
            _ => (alias("__c_", &backup.tracked_columns), ""),
        };
        let keys = backup
            .pk_columns
            .iter()
            .map(|c| {
                let base = c.column_type.split(['(', ' ']).next().unwrap_or_default();
                (c.name.clone(), base.to_string())
            })
            .collect();
        (
            format!("(SELECT {} FROM {trash_fq}{only})", cols.join(", ")),
            keys,
        )
    };
    let order_keys: Vec<OrderKey> = keys
        .into_iter()
        .map(|(col_name, data_type)| OrderKey {
            col_name,
            data_type,
            dir: SortDir::Asc,
        })
        .collect();
    if order_keys.is_empty() {
        return Err(AppError::internal(
            "corrupt_meta",
            "Backup has no primary key",
        ));
    }

    let page_limit = limit.unwrap_or(100).clamp(1, MAX_PAGE_LIMIT);
    let mut sql = format!("SELECT * FROM {source} AS `b`");
    let mut params = Vec::new();
    if let Some(cursor) = after.filter(|s| !s.is_empty()) {
        let vals = decode_cursor(cursor, order_keys.len())?;
        let (predicate, p) = build_keyset_predicate(&order_keys, &vals);
        sql.push_str(&format!(" WHERE {predicate}"));
        params = p;
    }
    let order_by: Vec<String> = order_keys
        .iter()
        .map(|k| quote_ident(&k.col_name))
        .collect();
    sql.push_str(&format!(
        " ORDER BY {} LIMIT {}",
        order_by.join(", "),
        page_limit + 1
    ));

    let (columns, types, rows, key_tuples, has_more) = run_rows_read_only(
        &mut conn,
        session.info().server.as_str(),
        &sql,
        params,
        page_limit,
        &order_keys,
    )
    .await?;
    let next = match key_tuples.last() {
        Some(k) if has_more => Some(encode_cursor(k)?),
        _ => None,
    };

    Ok(ChangeRowsResponse {
        columns,
        types,
        primary_key: order_keys.into_iter().map(|k| k.col_name).collect(),
        rows,
        next,
    })
}

pub fn format_trash_comment(db: &str, table: &str, kind: &str) -> String {
    let json = serde_json::json!({
        "db": db,
        "table": table,
        "kind": kind
    })
    .to_string();
    json.replace('\'', "''")
}

pub fn trash_table_name(change_id: &str) -> String {
    format!("trash_{change_id}")
}

pub fn quote_side_table(name: &str) -> String {
    format!("{}.{}", quote_ident(SIDE_DB), quote_ident(name))
}
