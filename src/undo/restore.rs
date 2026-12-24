use crate::db::meta::{TableMeta, build_safe_sql_mode, fetch_table_meta, get_session_sql_mode};
use crate::db::{
    DbSession, mysql_value_to_json, quote_ident, quote_table, random_hex_id, row_bool_flag,
    row_opt_string, row_opt_u64, row_string,
};
use crate::error::{AppError, Result};
use crate::policy::{AccessContext, Action, SIDE_DB, authorize};
use crate::undo::{
    BackupMeta, ColumnSnapshot, quote_side_table, release_change_lock, try_change_lock,
};
use mysql_async::prelude::*;
use mysql_async::{Conn, Value};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

const MAX_CONFLICT_KEYS: usize = 100;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct UndoRequest {
    #[serde(rename = "skipConflicts", default)]
    pub skip_conflicts: bool,
    #[serde(rename = "acceptTriggers", default)]
    pub accept_triggers: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct UndoResult {
    pub applied: bool,
    pub restored: u64,
    pub conflicts: u64,
    #[serde(rename = "conflictKeys")]
    pub conflict_keys: Vec<Vec<JsonValue>>,
}

const FK_CHECKS_STUCK: &str = "fk_checks_stuck";

pub async fn undo_change(
    session: &DbSession,
    change_id: &str,
    skip_conflicts: bool,
) -> Result<UndoResult> {
    let req = UndoRequest {
        skip_conflicts,
        ..Default::default()
    };
    undo_change_with(session, change_id, &req).await
}

/// Restores a recorded change with conflict detection and atomic rollback on conflict.
pub async fn undo_change_with(
    session: &DbSession,
    change_id: &str,
    req: &UndoRequest,
) -> Result<UndoResult> {
    authorize(
        &AccessContext {
            read_only: session.is_read_only(),
            target_db: None,
        },
        Action::Undo,
    )?;

    if !session.info().undo_ready {
        return Err(AppError::conflict(
            "no_side_database",
            "Undo database is not available",
        ));
    }

    let mut conn = session.get_conn().await?;

    // Hold the change lock so DDL-based undos cannot race across implicit commits
    if !try_change_lock(&mut conn, change_id, 5).await? {
        return Err(AppError::conflict(
            "already_undone",
            "Undo is already in progress for this change",
        ));
    }

    let result = undo_change_locked(&mut conn, session, change_id, req).await;
    if matches!(&result, Err(e) if e.code == FK_CHECKS_STUCK) {
        // Never hand this connection to anyone else, closing it also rolls back
        let _ = conn.disconnect().await;
        return result;
    }
    release_change_lock(&mut conn, change_id).await;
    result
}

async fn undo_change_locked(
    conn: &mut Conn,
    session: &DbSession,
    change_id: &str,
    req: &UndoRequest,
) -> Result<UndoResult> {
    conn.query_drop("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .await?;
    conn.query_drop("START TRANSACTION").await?;

    // Lock the history row so concurrent undo calls serialize cleanly
    let row: Option<mysql_async::Row> = conn
        .exec_first(
            "SELECT `kind`, `target_db`, `target_table`, `state`, `trash_table`, `meta_json`
             FROM `_whoopsql`.`changes`
             WHERE `id` = ?
             FOR UPDATE",
            (change_id,),
        )
        .await?;

    let Some(r) = row else {
        let _ = conn.query_drop("ROLLBACK").await;
        return Err(AppError::not_found(
            "change_not_found",
            "Change record not found",
        ));
    };
    let kind = row_string(&r, 0)?;
    let target_db = row_string(&r, 1)?;
    let target_table = row_string(&r, 2)?;
    let state = row_string(&r, 3)?;
    let trash_opt = row_opt_string(&r, 4)?;
    let meta_json_opt = row_opt_string(&r, 5)?;

    if state == "undone" {
        let _ = conn.query_drop("ROLLBACK").await;
        return Err(AppError::conflict(
            "already_undone",
            "Change was already undone",
        ));
    }
    if state != "undoable" && state != "partial" {
        let _ = conn.query_drop("ROLLBACK").await;
        return Err(AppError::conflict(
            "not_undoable",
            "Change cannot be undone",
        ));
    }
    let Some(trash_name) = trash_opt else {
        let _ = conn.query_drop("ROLLBACK").await;
        return Err(AppError::conflict(
            "not_undoable",
            "Backup table is no longer present",
        ));
    };

    match kind.as_str() {
        "update" => {
            let meta_json = meta_json_opt.ok_or_else(|| {
                AppError::internal("corrupt_meta", "Missing backup metadata for UPDATE")
            })?;
            let backup_meta: BackupMeta = serde_json::from_str(&meta_json)
                .map_err(|e| AppError::internal("corrupt_meta", e.to_string()))?;
            undo_update(
                conn,
                session,
                change_id,
                &target_db,
                &target_table,
                &trash_name,
                &backup_meta,
                req,
            )
            .await
        }
        "delete" => {
            let meta_json = meta_json_opt.ok_or_else(|| {
                AppError::internal("corrupt_meta", "Missing backup metadata for DELETE")
            })?;
            let backup_meta: BackupMeta = serde_json::from_str(&meta_json)
                .map_err(|e| AppError::internal("corrupt_meta", e.to_string()))?;
            undo_delete(
                conn,
                session,
                change_id,
                &target_db,
                &target_table,
                &trash_name,
                &backup_meta,
                req,
            )
            .await
        }
        "drop_table" => {
            undo_drop(
                conn,
                session,
                change_id,
                &target_db,
                &target_table,
                &trash_name,
            )
            .await
        }
        "truncate" => {
            undo_truncate(
                conn,
                session,
                change_id,
                &target_db,
                &target_table,
                &trash_name,
            )
            .await
        }
        "edit" => {
            let meta_json = meta_json_opt.ok_or_else(|| {
                AppError::internal("corrupt_meta", "Missing backup metadata for edit")
            })?;
            let backup_meta: BackupMeta = serde_json::from_str(&meta_json)
                .map_err(|e| AppError::internal("corrupt_meta", e.to_string()))?;
            undo_edit(
                conn,
                session,
                change_id,
                &target_db,
                &target_table,
                &trash_name,
                &backup_meta,
                req,
            )
            .await
        }
        _ => {
            let _ = conn.query_drop("ROLLBACK").await;
            Err(AppError::conflict(
                "not_undoable",
                "Unsupported change kind for undo",
            ))
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn undo_update(
    conn: &mut Conn,
    session: &DbSession,
    change_id: &str,
    target_db: &str,
    target_table: &str,
    trash_name: &str,
    backup_meta: &BackupMeta,
    req: &UndoRequest,
) -> Result<UndoResult> {
    let trash_fq = quote_side_table(trash_name);
    let target_fq = quote_table(target_db, target_table);

    let join_cond: Vec<String> = backup_meta
        .pk_columns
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
    let join_sql = join_cond.join(" AND ");

    // Lock target rows before any plain read so MVCC snapshot cannot hide concurrent commits
    conn.query_drop(format!(
        "SELECT 1 FROM {target_fq} AS `t` INNER JOIN {trash_fq} AS `b` ON {join_sql} FOR UPDATE"
    ))
    .await?;

    let table_meta = fetch_table_meta(conn, target_db, target_table).await?;
    if let Err(err) = verify_schema(&table_meta, backup_meta)
        .and_then(|()| verify_triggers(&table_meta, &["UPDATE"], req))
    {
        let _ = conn.query_drop("ROLLBACK").await;
        return Err(err);
    }

    let user_mode = get_session_sql_mode(conn).await?;
    let restore_mode = build_safe_sql_mode(&user_mode, true);
    conn.exec_drop("SET SESSION sql_mode = ?", (&restore_mode,))
        .await?;

    let total_count =
        query_count(conn, &format!("SELECT COUNT(*) FROM {trash_fq} FOR UPDATE")).await?;

    let match_conds: Vec<String> = backup_meta
        .tracked_columns
        .iter()
        .enumerate()
        .map(|(i, col)| {
            let t_col = format!("`t`.{}", quote_ident(&col.name));
            let b_col = format!("`b`.{}", quote_ident(&format!("__new_{i}")));
            if col.needs_binary_compare {
                format!("CAST({t_col} AS BINARY) <=> CAST({b_col} AS BINARY)")
            } else {
                format!("{t_col} <=> {b_col}")
            }
        })
        .collect();
    let all_match_sql = match_conds.join(" AND ");
    let first_pk = quote_ident(&backup_meta.pk_columns[0].name);

    let conflict_where = format!("`t`.{first_pk} IS NULL OR NOT ({all_match_sql})");
    // Use locking reads so conflict count and keys always observe the latest committed rows
    let conflict_count = query_count(
        conn,
        &format!(
            "SELECT COUNT(*) FROM {trash_fq} AS `b` LEFT JOIN {target_fq} AS `t` ON {join_sql} WHERE {conflict_where} FOR UPDATE"
        ),
    )
    .await?;

    let conflict_keys = if conflict_count > 0 {
        let pk_select: Vec<String> = (0..backup_meta.pk_columns.len())
            .map(|i| format!("`b`.{}", quote_ident(&format!("__pk_{i}"))))
            .collect();
        fetch_conflict_keys(
            conn,
            &format!(
                "SELECT {} FROM {trash_fq} AS `b` LEFT JOIN {target_fq} AS `t` ON {join_sql} WHERE {conflict_where} LIMIT {MAX_CONFLICT_KEYS} FOR UPDATE",
                pk_select.join(", ")
            ),
        )
        .await?
    } else {
        Vec::new()
    };

    if conflict_count > 0 && !req.skip_conflicts {
        let _ = conn.query_drop("ROLLBACK").await;
        return Ok(UndoResult {
            applied: false,
            restored: 0,
            conflicts: conflict_count,
            conflict_keys,
        });
    }

    // Mark non-conflicting rows before restoring so partial cleanup deletes only restored rows
    conn.query_drop(format!(
        "UPDATE {trash_fq} AS `b` INNER JOIN {target_fq} AS `t` ON {join_sql} SET `b`.`__restored` = 1 WHERE {all_match_sql}"
    ))
    .await?;

    let set_old: Vec<String> = backup_meta
        .tracked_columns
        .iter()
        .enumerate()
        .map(|(i, col)| {
            format!(
                "`t`.{} = `b`.{}",
                quote_ident(&col.name),
                quote_ident(&format!("__old_{i}"))
            )
        })
        .collect();

    let restore_sql = format!(
        "UPDATE {target_fq} AS `t` INNER JOIN {trash_fq} AS `b` ON {join_sql} SET {} WHERE `b`.`__restored` = 1",
        set_old.join(", ")
    );

    if let Err(err) = conn.query_drop(restore_sql).await {
        let _ = conn.query_drop("ROLLBACK").await;
        return Err(map_undo_mysql_error(err));
    }

    let restored = conn.affected_rows();
    let expected_restored = total_count.saturating_sub(conflict_count);
    if restored != expected_restored {
        let _ = conn.query_drop("ROLLBACK").await;
        return Err(AppError::conflict(
            "undo_mismatch",
            format!("Restored row count ({restored}) differed from expected ({expected_restored})"),
        ));
    }

    if conflict_count == 0 {
        finalize_full_undo(
            conn,
            session,
            change_id,
            target_db,
            target_table,
            trash_name,
            restored,
        )
        .await?;
    } else {
        conn.query_drop(format!("DELETE FROM {trash_fq} WHERE `__restored` = 1"))
            .await?;

        finalize_partial_undo(
            conn,
            session,
            change_id,
            target_db,
            target_table,
            restored,
            conflict_count,
        )
        .await?;
    }

    Ok(UndoResult {
        applied: true,
        restored,
        conflicts: conflict_count,
        conflict_keys,
    })
}

#[allow(clippy::too_many_arguments)]
async fn undo_delete(
    conn: &mut Conn,
    session: &DbSession,
    change_id: &str,
    target_db: &str,
    target_table: &str,
    trash_name: &str,
    backup_meta: &BackupMeta,
    req: &UndoRequest,
) -> Result<UndoResult> {
    let trash_fq = quote_side_table(trash_name);
    let target_fq = quote_table(target_db, target_table);

    let mut pk_indices = Vec::new();
    for pk in &backup_meta.pk_columns {
        let Some(idx) = backup_meta
            .tracked_columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case(&pk.name))
        else {
            let _ = conn.query_drop("ROLLBACK").await;
            return Err(AppError::internal(
                "corrupt_meta",
                "Primary key column missing from backup metadata",
            ));
        };
        pk_indices.push((idx, pk));
    }

    let join_cond: Vec<String> = pk_indices
        .iter()
        .map(|(idx, pk)| {
            format!(
                "`t`.{} = `b`.{}",
                quote_ident(&pk.name),
                quote_ident(&format!("__c_{idx}"))
            )
        })
        .collect();
    let join_sql = join_cond.join(" AND ");

    // Lock conflicting target rows before any plain read to avoid stale MVCC snapshots
    let conflict_count = query_count(
        conn,
        &format!(
            "SELECT COUNT(*) FROM {trash_fq} AS `b` INNER JOIN {target_fq} AS `t` ON {join_sql} FOR UPDATE"
        ),
    )
    .await?;

    let table_meta = fetch_table_meta(conn, target_db, target_table).await?;
    if let Err(err) = verify_schema(&table_meta, backup_meta)
        .and_then(|()| verify_triggers(&table_meta, &["INSERT"], req))
    {
        let _ = conn.query_drop("ROLLBACK").await;
        return Err(err);
    }

    let user_mode = get_session_sql_mode(conn).await?;
    let restore_mode = build_safe_sql_mode(&user_mode, true);
    conn.exec_drop("SET SESSION sql_mode = ?", (&restore_mode,))
        .await?;

    let total_count =
        query_count(conn, &format!("SELECT COUNT(*) FROM {trash_fq} FOR UPDATE")).await?;

    let conflict_keys = if conflict_count > 0 {
        let pk_select: Vec<String> = pk_indices
            .iter()
            .map(|(idx, _)| format!("`b`.{}", quote_ident(&format!("__c_{idx}"))))
            .collect();
        fetch_conflict_keys(
            conn,
            &format!(
                "SELECT {} FROM {trash_fq} AS `b` INNER JOIN {target_fq} AS `t` ON {join_sql} LIMIT {MAX_CONFLICT_KEYS} FOR UPDATE",
                pk_select.join(", ")
            ),
        )
        .await?
    } else {
        Vec::new()
    };

    if conflict_count > 0 && !req.skip_conflicts {
        let _ = conn.query_drop("ROLLBACK").await;
        return Ok(UndoResult {
            applied: false,
            restored: 0,
            conflicts: conflict_count,
            conflict_keys,
        });
    }

    let target_cols: Vec<String> = backup_meta
        .tracked_columns
        .iter()
        .map(|c| quote_ident(&c.name))
        .collect();
    let backup_cols: Vec<String> = (0..backup_meta.tracked_columns.len())
        .map(|i| format!("`b`.{}", quote_ident(&format!("__c_{i}"))))
        .collect();
    let first_pk = quote_ident(&pk_indices[0].1.name);

    // Mark non-conflicting rows before re-inserting so partial cleanup never guesses
    conn.query_drop(format!(
        "UPDATE {trash_fq} AS `b` LEFT JOIN {target_fq} AS `t` ON {join_sql} SET `b`.`__restored` = 1 WHERE `t`.{first_pk} IS NULL"
    ))
    .await?;

    let insert_sql = format!(
        "INSERT INTO {target_fq} ({}) SELECT {} FROM {trash_fq} AS `b` WHERE `b`.`__restored` = 1",
        target_cols.join(", "),
        backup_cols.join(", ")
    );

    let restored_rows = format!(
        "{trash_fq} AS `b` INNER JOIN {target_fq} AS `t` ON {join_sql} AND `b`.`__restored` = 1"
    );
    let restored = match insert_deleted(conn, &table_meta, &insert_sql, &restored_rows).await {
        Ok(n) => n,
        Err(err) => {
            let _ = conn.query_drop("ROLLBACK").await;
            return Err(err);
        }
    };
    let expected_restored = total_count.saturating_sub(conflict_count);
    if restored != expected_restored {
        let _ = conn.query_drop("ROLLBACK").await;
        return Err(AppError::conflict(
            "undo_mismatch",
            format!("Restored row count ({restored}) differed from expected ({expected_restored})"),
        ));
    }

    if conflict_count == 0 {
        finalize_full_undo(
            conn,
            session,
            change_id,
            target_db,
            target_table,
            trash_name,
            restored,
        )
        .await?;
    } else {
        conn.query_drop(format!("DELETE FROM {trash_fq} WHERE `__restored` = 1"))
            .await?;

        finalize_partial_undo(
            conn,
            session,
            change_id,
            target_db,
            target_table,
            restored,
            conflict_count,
        )
        .await?;
    }

    Ok(UndoResult {
        applied: true,
        restored,
        conflicts: conflict_count,
        conflict_keys,
    })
}

async fn undo_drop(
    conn: &mut Conn,
    session: &DbSession,
    change_id: &str,
    target_db: &str,
    target_table: &str,
    trash_name: &str,
) -> Result<UndoResult> {
    let exists: Option<mysql_async::Row> = conn
        .exec_first(
            "SELECT 1 FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?",
            (target_db, target_table),
        )
        .await?;
    if exists.is_some() {
        let _ = conn.query_drop("ROLLBACK").await;
        return Err(AppError::conflict(
            "table_exists",
            "A table with the same name already exists",
        ));
    }

    let trash_fq = quote_side_table(trash_name);
    let target_fq = quote_table(target_db, target_table);

    // RENAME TABLE is DDL and implicitly commits the active lock transaction
    conn.query_drop(format!("RENAME TABLE {trash_fq} TO {target_fq}"))
        .await?;

    let undo_id = random_hex_id()?;
    conn.exec_drop(
        "UPDATE `_whoopsql`.`changes`
         SET `state` = 'undone', `undone_by` = ?, `undone_at` = UTC_TIMESTAMP(6), `conflicts` = 0, `trash_table` = NULL
         WHERE `id` = ?",
        (session.actor(), change_id),
    )
    .await?;

    conn.exec_drop(
        "INSERT INTO `_whoopsql`.`changes`
         (`id`, `at`, `actor`, `session_id`, `kind`, `target_db`, `target_table`, `sql_text`, `row_count`, `state`, `undo_of`)
         VALUES (?, UTC_TIMESTAMP(6), ?, ?, 'undo', ?, ?, ?, 0, 'none', ?)",
        (
            undo_id,
            session.actor(),
            session.session_id(),
            target_db,
            target_table,
            "",
            change_id,
        ),
    )
    .await?;

    Ok(UndoResult {
        applied: true,
        restored: 0,
        conflicts: 0,
        conflict_keys: Vec::new(),
    })
}

async fn undo_truncate(
    conn: &mut Conn,
    session: &DbSession,
    change_id: &str,
    target_db: &str,
    target_table: &str,
    trash_name: &str,
) -> Result<UndoResult> {
    let target_fq = quote_table(target_db, target_table);
    let has_rows: Option<mysql_async::Row> = conn
        .query_first(format!("SELECT 1 FROM {target_fq} LIMIT 1"))
        .await?;
    if has_rows.is_some() {
        let _ = conn.query_drop("ROLLBACK").await;
        return Err(AppError::conflict(
            "not_empty",
            "Target table is not empty and cannot be replaced safely",
        ));
    }

    let trash_fq = quote_side_table(trash_name);

    // The swap discards the current table, so a structure changed since TRUNCATE must not be lost
    let live = fetch_table_meta(conn, target_db, target_table).await?;
    let saved = fetch_table_meta(conn, SIDE_DB, trash_name).await?;
    let same_columns = live.columns.len() == saved.columns.len()
        && live.columns.iter().zip(&saved.columns).all(|(a, b)| {
            a.name == b.name && a.column_type == b.column_type && a.character_set == b.character_set
        });
    if !same_columns
        || !live.triggers.is_empty()
        || !live.incoming_fks.is_empty()
        || !live.outgoing_fks.is_empty()
    {
        let _ = conn.query_drop("ROLLBACK").await;
        return Err(AppError::conflict(
            "schema_changed",
            "Table structure changed after TRUNCATE",
        ));
    }

    // Named after the change, so the orphan scan sees that its lock is held
    let swap_name = format!("swap_{change_id}");
    let swap_fq = quote_side_table(&swap_name);

    // Atomic swap puts the original table back while moving the replacement aside
    conn.query_drop(format!(
        "RENAME TABLE {target_fq} TO {swap_fq}, {trash_fq} TO {target_fq}"
    ))
    .await?;

    // Check the swapped-out table for rows inserted concurrently before the rename
    let swap_has_rows: Option<mysql_async::Row> = conn
        .query_first(format!("SELECT 1 FROM {swap_fq} LIMIT 1"))
        .await?;
    if swap_has_rows.is_some() {
        // Keep the non-empty swapped table and record it as an orphan so no data is lost
        let orphan_id = random_hex_id()?;
        conn.exec_drop(
            "INSERT INTO `_whoopsql`.`changes`
             (`id`, `at`, `actor`, `kind`, `target_db`, `target_table`, `sql_text`, `row_count`, `state`, `reason`, `trash_table`)
             VALUES (?, UTC_TIMESTAMP(6), ?, 'orphan', ?, ?, ?, 0, 'none', 'concurrent_insert', ?)",
            (
                orphan_id,
                session.actor(),
                target_db,
                target_table,
                format!("-- concurrent rows preserved in {swap_name}"),
                &swap_name,
            ),
        )
        .await?;
    } else {
        let _ = conn
            .query_drop(format!("DROP TABLE IF EXISTS {swap_fq}"))
            .await;
    }

    let undo_id = random_hex_id()?;
    conn.exec_drop(
        "UPDATE `_whoopsql`.`changes`
         SET `state` = 'undone', `undone_by` = ?, `undone_at` = UTC_TIMESTAMP(6), `conflicts` = 0, `trash_table` = NULL
         WHERE `id` = ?",
        (session.actor(), change_id),
    )
    .await?;

    conn.exec_drop(
        "INSERT INTO `_whoopsql`.`changes`
         (`id`, `at`, `actor`, `session_id`, `kind`, `target_db`, `target_table`, `sql_text`, `row_count`, `state`, `undo_of`)
         VALUES (?, UTC_TIMESTAMP(6), ?, ?, 'undo', ?, ?, ?, 0, 'none', ?)",
        (
            undo_id,
            session.actor(),
            session.session_id(),
            target_db,
            target_table,
            "",
            change_id,
        ),
    )
    .await?;

    Ok(UndoResult {
        applied: true,
        restored: 0,
        conflicts: 0,
        conflict_keys: Vec::new(),
    })
}

#[allow(clippy::too_many_arguments)]
async fn undo_edit(
    conn: &mut Conn,
    session: &DbSession,
    change_id: &str,
    target_db: &str,
    target_table: &str,
    trash_name: &str,
    backup_meta: &BackupMeta,
    req: &UndoRequest,
) -> Result<UndoResult> {
    let trash_fq = quote_side_table(trash_name);
    let target_fq = quote_table(target_db, target_table);

    let mut pk_indices = Vec::new();
    for pk in &backup_meta.pk_columns {
        let Some(idx) = backup_meta
            .tracked_columns
            .iter()
            .position(|c| c.name.eq_ignore_ascii_case(&pk.name))
        else {
            let _ = conn.query_drop("ROLLBACK").await;
            return Err(AppError::internal(
                "corrupt_meta",
                "Primary key column missing from backup metadata",
            ));
        };
        pk_indices.push((idx, pk));
    }

    let join_c: String = pk_indices
        .iter()
        .map(|(idx, pk)| {
            format!(
                "`t`.{} = `b`.{}",
                quote_ident(&pk.name),
                quote_ident(&format!("__c_{idx}"))
            )
        })
        .collect::<Vec<_>>()
        .join(" AND ");
    let join_n: String = pk_indices
        .iter()
        .map(|(idx, pk)| {
            format!(
                "`t`.{} = `b`.{}",
                quote_ident(&pk.name),
                quote_ident(&format!("__n_{idx}"))
            )
        })
        .collect::<Vec<_>>()
        .join(" AND ");

    // Lock matching target rows before any plain read to prevent stale MVCC snapshots
    conn.query_drop(format!(
        "SELECT 1 FROM {target_fq} AS `t` INNER JOIN {trash_fq} AS `b` ON ({join_c}) WHERE `b`.`__op` IN ('update', 'delete') FOR UPDATE"
    ))
    .await?;
    conn.query_drop(format!(
        "SELECT 1 FROM {target_fq} AS `t` INNER JOIN {trash_fq} AS `b` ON ({join_n}) WHERE `b`.`__op` = 'insert' FOR UPDATE"
    ))
    .await?;

    let table_meta = fetch_table_meta(conn, target_db, target_table).await?;
    let ops: Vec<String> = conn
        .query(format!(
            "SELECT DISTINCT CAST(`__op` AS CHAR) FROM {trash_fq}"
        ))
        .await?;
    let events: Vec<&str> = ops
        .iter()
        .map(|op| match op.as_str() {
            "insert" => "DELETE",
            "delete" => "INSERT",
            _ => "UPDATE",
        })
        .collect();
    if let Err(err) = verify_schema(&table_meta, backup_meta)
        .and_then(|()| verify_triggers(&table_meta, &events, req))
    {
        let _ = conn.query_drop("ROLLBACK").await;
        return Err(err);
    }

    let user_mode = get_session_sql_mode(conn).await?;
    let restore_mode = build_safe_sql_mode(&user_mode, true);
    conn.exec_drop("SET SESSION sql_mode = ?", (&restore_mode,))
        .await?;

    let total_count =
        query_count(conn, &format!("SELECT COUNT(*) FROM {trash_fq} FOR UPDATE")).await?;

    let match_new: String = backup_meta
        .tracked_columns
        .iter()
        .enumerate()
        .map(|(i, col)| {
            let t_col = format!("`t`.{}", quote_ident(&col.name));
            let b_col = format!("`b`.{}", quote_ident(&format!("__n_{i}")));
            if col.needs_binary_compare {
                format!("CAST({t_col} AS BINARY) <=> CAST({b_col} AS BINARY)")
            } else {
                format!("{t_col} <=> {b_col}")
            }
        })
        .collect::<Vec<_>>()
        .join(" AND ");
    let first_pk = quote_ident(&pk_indices[0].1.name);

    let upd_conflict_where =
        format!("`b`.`__op` = 'update' AND (`t`.{first_pk} IS NULL OR NOT ({match_new}))");
    let ins_conflict_where =
        format!("`b`.`__op` = 'insert' AND (`t`.{first_pk} IS NULL OR NOT ({match_new}))");

    let upd_conflicts = query_count(
        conn,
        &format!(
            "SELECT COUNT(*) FROM {trash_fq} AS `b` LEFT JOIN {target_fq} AS `t` ON {join_c} WHERE {upd_conflict_where} FOR UPDATE"
        ),
    )
    .await?;
    let ins_conflicts = query_count(
        conn,
        &format!(
            "SELECT COUNT(*) FROM {trash_fq} AS `b` LEFT JOIN {target_fq} AS `t` ON {join_n} WHERE {ins_conflict_where} FOR UPDATE"
        ),
    )
    .await?;
    let del_conflicts = query_count(
        conn,
        &format!(
            "SELECT COUNT(*) FROM {trash_fq} AS `b` INNER JOIN {target_fq} AS `t` ON {join_c} WHERE `b`.`__op` = 'delete' FOR UPDATE"
        ),
    )
    .await?;

    let conflict_count = upd_conflicts + ins_conflicts + del_conflicts;
    let mut conflict_keys = Vec::new();
    if conflict_count > 0 {
        let pk_c_sel: String = pk_indices
            .iter()
            .map(|(idx, _)| format!("`b`.{}", quote_ident(&format!("__c_{idx}"))))
            .collect::<Vec<_>>()
            .join(", ");
        let pk_n_sel: String = pk_indices
            .iter()
            .map(|(idx, _)| format!("`b`.{}", quote_ident(&format!("__n_{idx}"))))
            .collect::<Vec<_>>()
            .join(", ");

        if upd_conflicts > 0 && conflict_keys.len() < MAX_CONFLICT_KEYS {
            let rem = MAX_CONFLICT_KEYS - conflict_keys.len();
            conflict_keys.extend(
                fetch_conflict_keys(
                    conn,
                    &format!(
                        "SELECT {pk_c_sel} FROM {trash_fq} AS `b` LEFT JOIN {target_fq} AS `t` ON {join_c} WHERE {upd_conflict_where} LIMIT {rem} FOR UPDATE"
                    ),
                )
                .await?,
            );
        }
        if ins_conflicts > 0 && conflict_keys.len() < MAX_CONFLICT_KEYS {
            let rem = MAX_CONFLICT_KEYS - conflict_keys.len();
            conflict_keys.extend(
                fetch_conflict_keys(
                    conn,
                    &format!(
                        "SELECT {pk_n_sel} FROM {trash_fq} AS `b` LEFT JOIN {target_fq} AS `t` ON {join_n} WHERE {ins_conflict_where} LIMIT {rem} FOR UPDATE"
                    ),
                )
                .await?,
            );
        }
        if del_conflicts > 0 && conflict_keys.len() < MAX_CONFLICT_KEYS {
            let rem = MAX_CONFLICT_KEYS - conflict_keys.len();
            conflict_keys.extend(
                fetch_conflict_keys(
                    conn,
                    &format!(
                        "SELECT {pk_c_sel} FROM {trash_fq} AS `b` INNER JOIN {target_fq} AS `t` ON {join_c} WHERE `b`.`__op` = 'delete' LIMIT {rem} FOR UPDATE"
                    ),
                )
                .await?,
            );
        }
    }

    if conflict_count > 0 && !req.skip_conflicts {
        let _ = conn.query_drop("ROLLBACK").await;
        return Ok(UndoResult {
            applied: false,
            restored: 0,
            conflicts: conflict_count,
            conflict_keys,
        });
    }

    // Mark exact non-conflicting entries before restoring so partial cleanup never drops conflicts
    conn.query_drop(format!(
        "UPDATE {trash_fq} AS `b` INNER JOIN {target_fq} AS `t` ON {join_n} SET `b`.`__restored` = 1 WHERE `b`.`__op` = 'insert' AND {match_new}"
    ))
    .await?;
    conn.query_drop(format!(
        "UPDATE {trash_fq} AS `b` INNER JOIN {target_fq} AS `t` ON {join_c} SET `b`.`__restored` = 1 WHERE `b`.`__op` = 'update' AND {match_new}"
    ))
    .await?;
    conn.query_drop(format!(
        "UPDATE {trash_fq} AS `b` LEFT JOIN {target_fq} AS `t` ON {join_c} SET `b`.`__restored` = 1 WHERE `b`.`__op` = 'delete' AND `t`.{first_pk} IS NULL"
    ))
    .await?;

    let mut restored_total: u64 = 0;

    // No alias on the target here, because the server looks up a bare DELETE alias
    // in the selected database and fails with 1046 when there is none
    let join_del: String = pk_indices
        .iter()
        .map(|(idx, pk)| {
            format!(
                "{target_fq}.{} = `b`.{}",
                quote_ident(&pk.name),
                quote_ident(&format!("__n_{idx}"))
            )
        })
        .collect::<Vec<_>>()
        .join(" AND ");
    let del_ins_sql = format!(
        "DELETE {target_fq} FROM {target_fq} INNER JOIN {trash_fq} AS `b` ON {join_del} WHERE `b`.`__op` = 'insert' AND `b`.`__restored` = 1"
    );
    if let Err(err) = conn.query_drop(del_ins_sql).await {
        let _ = conn.query_drop("ROLLBACK").await;
        return Err(map_undo_mysql_error(err));
    }
    restored_total += conn.affected_rows();

    let set_old: String = backup_meta
        .tracked_columns
        .iter()
        .enumerate()
        .map(|(i, col)| {
            format!(
                "`t`.{} = `b`.{}",
                quote_ident(&col.name),
                quote_ident(&format!("__c_{i}"))
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let upd_rev_sql = format!(
        "UPDATE {target_fq} AS `t` INNER JOIN {trash_fq} AS `b` ON {join_c} SET {set_old} WHERE `b`.`__op` = 'update' AND `b`.`__restored` = 1"
    );
    if let Err(err) = conn.query_drop(upd_rev_sql).await {
        let _ = conn.query_drop("ROLLBACK").await;
        return Err(map_undo_mysql_error(err));
    }
    restored_total += conn.affected_rows();

    let target_cols: String = backup_meta
        .tracked_columns
        .iter()
        .map(|c| quote_ident(&c.name))
        .collect::<Vec<_>>()
        .join(", ");
    let backup_cols: String = (0..backup_meta.tracked_columns.len())
        .map(|i| format!("`b`.{}", quote_ident(&format!("__c_{i}"))))
        .collect::<Vec<_>>()
        .join(", ");
    let ins_rev_sql = format!(
        "INSERT INTO {target_fq} ({target_cols}) SELECT {backup_cols} FROM {trash_fq} AS `b` WHERE `b`.`__op` = 'delete' AND `b`.`__restored` = 1"
    );
    let restored_rows = format!(
        "{trash_fq} AS `b` INNER JOIN {target_fq} AS `t` ON {join_c} AND `b`.`__op` = 'delete' AND `b`.`__restored` = 1"
    );
    match insert_deleted(conn, &table_meta, &ins_rev_sql, &restored_rows).await {
        Ok(n) => restored_total += n,
        Err(err) => {
            let _ = conn.query_drop("ROLLBACK").await;
            return Err(err);
        }
    }

    let expected_restored = total_count.saturating_sub(conflict_count);
    if restored_total != expected_restored {
        let _ = conn.query_drop("ROLLBACK").await;
        return Err(AppError::conflict(
            "undo_mismatch",
            format!(
                "Restored row count ({restored_total}) differed from expected ({expected_restored})"
            ),
        ));
    }

    if conflict_count == 0 {
        finalize_full_undo(
            conn,
            session,
            change_id,
            target_db,
            target_table,
            trash_name,
            restored_total,
        )
        .await?;
    } else {
        conn.query_drop(format!("DELETE FROM {trash_fq} WHERE `__restored` = 1"))
            .await?;

        finalize_partial_undo(
            conn,
            session,
            change_id,
            target_db,
            target_table,
            restored_total,
            conflict_count,
        )
        .await?;
    }

    Ok(UndoResult {
        applied: true,
        restored: restored_total,
        conflicts: conflict_count,
        conflict_keys,
    })
}

async fn finalize_full_undo(
    conn: &mut Conn,
    session: &DbSession,
    change_id: &str,
    target_db: &str,
    target_table: &str,
    trash_name: &str,
    restored: u64,
) -> Result<()> {
    let undo_id = random_hex_id()?;
    conn.exec_drop(
        "UPDATE `_whoopsql`.`changes`
         SET `state` = 'undone',
             `undone_by` = ?,
             `undone_at` = UTC_TIMESTAMP(6),
             `restored` = COALESCE(`restored`, 0) + ?,
             `conflicts` = 0,
             `trash_table` = NULL
         WHERE `id` = ?",
        (session.actor(), restored, change_id),
    )
    .await?;

    conn.exec_drop(
        "INSERT INTO `_whoopsql`.`changes`
         (`id`, `at`, `actor`, `session_id`, `kind`, `target_db`, `target_table`, `sql_text`, `row_count`, `state`, `undo_of`, `restored`, `conflicts`)
         VALUES (?, UTC_TIMESTAMP(6), ?, ?, 'undo', ?, ?, ?, ?, 'none', ?, ?, 0)",
        (
            undo_id,
            session.actor(),
            session.session_id(),
            target_db,
            target_table,
            "",
            restored,
            change_id,
            restored,
        ),
    )
    .await?;

    conn.query_drop("COMMIT").await?;

    // Drop trash table immediately after full undo commits
    let trash_fq = quote_side_table(trash_name);
    let _ = conn
        .query_drop(format!("DROP TABLE IF EXISTS {trash_fq}"))
        .await;
    Ok(())
}

async fn finalize_partial_undo(
    conn: &mut Conn,
    session: &DbSession,
    change_id: &str,
    target_db: &str,
    target_table: &str,
    restored: u64,
    conflicts: u64,
) -> Result<()> {
    let undo_id = random_hex_id()?;
    conn.exec_drop(
        "UPDATE `_whoopsql`.`changes`
         SET `state` = 'partial',
             `undone_by` = ?,
             `undone_at` = UTC_TIMESTAMP(6),
             `restored` = COALESCE(`restored`, 0) + ?,
             `conflicts` = ?
         WHERE `id` = ?",
        (session.actor(), restored, conflicts, change_id),
    )
    .await?;

    conn.exec_drop(
        "INSERT INTO `_whoopsql`.`changes`
         (`id`, `at`, `actor`, `session_id`, `kind`, `target_db`, `target_table`, `sql_text`, `row_count`, `state`, `undo_of`, `restored`, `conflicts`)
         VALUES (?, UTC_TIMESTAMP(6), ?, ?, 'undo', ?, ?, ?, ?, 'none', ?, ?, ?)",
        (
            undo_id,
            session.actor(),
            session.session_id(),
            target_db,
            target_table,
            "",
            restored,
            change_id,
            restored,
            conflicts,
        ),
    )
    .await?;

    conn.query_drop("COMMIT").await?;
    Ok(())
}

/// Puts deleted rows back. Rows of a table that points at itself may come before their parent,
/// so there the keys are checked once after the insert instead of row by row.
async fn insert_deleted(
    conn: &mut Conn,
    meta: &TableMeta,
    insert_sql: &str,
    restored_rows: &str,
) -> Result<u64> {
    if !meta.has_self_fk() {
        conn.query_drop(insert_sql)
            .await
            .map_err(map_undo_mysql_error)?;
        return Ok(conn.affected_rows());
    }

    let row: Option<mysql_async::Row> = conn
        .query_first("SELECT @@SESSION.foreign_key_checks")
        .await?;
    let before = match row {
        Some(r) => row_bool_flag(&r, 0)?,
        None => true,
    };
    conn.query_drop("SET SESSION foreign_key_checks = 0")
        .await?;
    let res = insert_and_check_parents(conn, meta, insert_sql, restored_rows).await;
    let reset = format!("SET SESSION foreign_key_checks = {}", u8::from(before));
    if conn.query_drop(reset).await.is_err() {
        return Err(AppError::internal(
            FK_CHECKS_STUCK,
            "Undo was rolled back because foreign key checks could not be turned back on",
        ));
    }
    res
}

async fn insert_and_check_parents(
    conn: &mut Conn,
    meta: &TableMeta,
    insert_sql: &str,
    restored_rows: &str,
) -> Result<u64> {
    conn.query_drop(insert_sql)
        .await
        .map_err(map_undo_mysql_error)?;
    let inserted = conn.affected_rows();

    let mut names: Vec<&str> = meta
        .outgoing_fks
        .iter()
        .map(|f| f.constraint_name.as_str())
        .collect();
    names.sort_unstable();
    names.dedup();
    for name in names {
        let cols: Vec<_> = meta
            .outgoing_fks
            .iter()
            .filter(|f| f.constraint_name == name)
            .collect();
        let parent = quote_table(&cols[0].referenced_db, &cols[0].referenced_table);
        let on: Vec<String> = cols
            .iter()
            .map(|f| {
                format!(
                    "`p`.{} = `t`.{}",
                    quote_ident(&f.referenced_column),
                    quote_ident(&f.column_name)
                )
            })
            .collect();
        // A key with any NULL column points nowhere and is valid
        let set: Vec<String> = cols
            .iter()
            .map(|f| format!("`t`.{} IS NOT NULL", quote_ident(&f.column_name)))
            .collect();
        // The shared lock keeps a found parent from being deleted before we commit
        let missing = query_count(
            conn,
            &format!(
                "SELECT COUNT(*) FROM {restored_rows} LEFT JOIN {parent} AS `p` ON {} WHERE {} AND `p`.{} IS NULL LOCK IN SHARE MODE",
                on.join(" AND "),
                set.join(" AND "),
                quote_ident(&cols[0].referenced_column)
            ),
        )
        .await?;
        if missing > 0 {
            return Err(AppError::conflict(
                "undo_fk_conflict",
                format!("{missing} restored rows would point at a missing parent row"),
            ));
        }
    }
    Ok(inserted)
}

/// Undo only exists for tables without these triggers, so any found now was added later.
fn verify_triggers(meta: &TableMeta, events: &[&str], req: &UndoRequest) -> Result<()> {
    if req.accept_triggers {
        return Ok(());
    }
    let names: Vec<&str> = meta
        .triggers
        .iter()
        .filter(|t| events.iter().any(|e| t.event.eq_ignore_ascii_case(e)))
        .map(|t| t.name.as_str())
        .collect();
    if names.is_empty() {
        return Ok(());
    }
    Err(AppError::conflict(
        "triggers_added",
        format!(
            "Undo would run triggers added after the change: {}",
            names.join(", ")
        ),
    ))
}

fn verify_schema(table_meta: &TableMeta, backup_meta: &BackupMeta) -> Result<()> {
    if !table_meta.exists || table_meta.is_view() {
        return Err(AppError::conflict(
            "schema_changed",
            "Target table no longer exists or changed type",
        ));
    }

    for expected in backup_meta
        .pk_columns
        .iter()
        .chain(backup_meta.tracked_columns.iter())
    {
        check_column_snapshot(table_meta, expected)?;
    }

    Ok(())
}

fn check_column_snapshot(table_meta: &TableMeta, expected: &ColumnSnapshot) -> Result<()> {
    let Some(actual) = table_meta.column(&expected.name) else {
        return Err(AppError::conflict(
            "schema_changed",
            format!("Column {} no longer exists", expected.name),
        ));
    };

    if !actual
        .column_type
        .eq_ignore_ascii_case(&expected.column_type)
    {
        return Err(AppError::conflict(
            "schema_changed",
            format!("Column {} type changed", expected.name),
        ));
    }

    let charset_matches = match (&actual.character_set, &expected.character_set) {
        (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
        (None, None) => true,
        _ => false,
    };
    if !charset_matches {
        return Err(AppError::conflict(
            "schema_changed",
            format!("Column {} character set changed", expected.name),
        ));
    }

    Ok(())
}

async fn query_count(conn: &mut Conn, sql: &str) -> Result<u64> {
    let row: Option<mysql_async::Row> = conn.query_first(sql).await?;
    match row {
        Some(r) => Ok(row_opt_u64(&r, 0)?.unwrap_or(0)),
        None => Ok(0),
    }
}

async fn fetch_conflict_keys(conn: &mut Conn, sql: &str) -> Result<Vec<Vec<JsonValue>>> {
    let rows: Vec<mysql_async::Row> = conn.query(sql).await?;
    let mut keys = Vec::with_capacity(rows.len());
    for row in rows {
        let cols = row.columns_ref();
        let mut tuple = Vec::with_capacity(cols.len());
        for (i, col) in cols.iter().enumerate() {
            let val = row.as_ref(i).cloned().unwrap_or(Value::NULL);
            tuple.push(mysql_value_to_json(&val, col));
        }
        keys.push(tuple);
    }
    Ok(keys)
}

fn map_undo_mysql_error(err: mysql_async::Error) -> AppError {
    if let mysql_async::Error::Server(ref srv) = err {
        match srv.code {
            1062 => {
                return AppError::conflict(
                    "undo_unique_conflict",
                    "Undo failed due to a unique index conflict",
                );
            }
            1451 | 1452 => {
                return AppError::conflict(
                    "undo_fk_conflict",
                    "Undo failed due to a foreign key constraint",
                );
            }
            _ => {}
        }
    }
    AppError::from_mysql(err)
}
