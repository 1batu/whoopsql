use crate::db::meta::{
    ColumnMeta, TableMeta, build_safe_sql_mode, fetch_table_meta, get_session_sql_mode,
    unverified_side_effects,
};
use crate::db::{
    DbSession, decode_hex, mysql_value_to_json, quote_ident, quote_table, random_hex_id,
    row_opt_u64,
};
use crate::error::{AppError, Result};
use crate::policy::{AccessContext, Action, authorize};
use crate::undo::plan::plan_warnings;
use crate::undo::{
    BackupMeta, ColumnSnapshot, DEFAULT_RETENTION_DAYS, cleanup_expired_backups,
    format_trash_comment, quote_side_table, record_warnings, release_change_lock, trash_table_name,
    try_change_lock,
};
use mysql_async::prelude::*;
use mysql_async::{Conn, Params, Value};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as JsonValue};
use std::time::Instant;

const MAX_EDIT_OPS: usize = 1000;

#[derive(Debug, Clone, Deserialize)]
pub struct EditUpdate {
    pub key: Vec<JsonValue>,
    pub set: Map<String, JsonValue>,
    #[serde(default)]
    pub original: Map<String, JsonValue>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct EditInsert {
    pub values: Map<String, JsonValue>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct EditDelete {
    pub key: Vec<JsonValue>,
    #[serde(default)]
    pub original: Map<String, JsonValue>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct EditBatchRequest {
    pub db: String,
    pub name: String,
    #[serde(default)]
    pub updates: Vec<EditUpdate>,
    #[serde(default)]
    pub inserts: Vec<EditInsert>,
    #[serde(default)]
    pub deletes: Vec<EditDelete>,
    #[serde(rename = "withUndo", default = "default_true")]
    pub with_undo: bool,
    #[serde(default)]
    pub accepted: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize)]
pub struct EditCounts {
    pub updates: usize,
    pub inserts: usize,
    pub deletes: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct EditPlanResponse {
    pub sql: Vec<String>,
    pub counts: EditCounts,
    pub undoable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<&'static str>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ColumnDiff {
    pub column: String,
    pub expected: JsonValue,
    pub actual: JsonValue,
}

#[derive(Debug, Clone, Serialize)]
pub struct EditConflict {
    pub op: &'static str,
    pub index: usize,
    pub key: Vec<JsonValue>,
    pub missing: bool,
    pub diffs: Vec<ColumnDiff>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EditApplyResponse {
    pub applied: bool,
    pub counts: EditCounts,
    #[serde(rename = "changeId", skip_serializing_if = "Option::is_none")]
    pub change_id: Option<String>,
    #[serde(rename = "historyMissing", skip_serializing_if = "Option::is_none")]
    pub history_missing: Option<bool>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<EditConflict>,
    pub ms: u64,
}

/// Validates a table edit batch and returns display-only SQL preview statements.
pub async fn plan_edit(session: &DbSession, req: &EditBatchRequest) -> Result<EditPlanResponse> {
    authorize(
        &AccessContext {
            read_only: session.is_read_only(),
            target_db: Some(req.db.clone()),
        },
        Action::Write,
    )?;

    let mut conn = session.get_conn_for_db(&req.db).await?;
    let meta = fetch_table_meta(&mut conn, &req.db, &req.name).await?;
    validate_edit_batch(&meta, req)?;

    let (undoable, reason) = evaluate_edit_undoability(session, &meta, req);
    let sql = build_preview_sql(&meta, req);
    let warnings = if undoable {
        plan_warnings(edit_warnings(&mut conn, &meta, req).await)
    } else {
        Vec::new()
    };

    Ok(EditPlanResponse {
        sql,
        counts: EditCounts {
            updates: req.updates.len(),
            inserts: req.inserts.len(),
            deletes: req.deletes.len(),
        },
        undoable,
        reason,
        warnings,
    })
}

async fn edit_warnings(
    conn: &mut Conn,
    meta: &TableMeta,
    req: &EditBatchRequest,
) -> Vec<&'static str> {
    let set_columns: Option<Vec<String>> =
        (req.inserts.is_empty() && req.deletes.is_empty()).then(|| {
            req.updates
                .iter()
                .flat_map(|u| u.set.keys().cloned())
                .collect()
        });
    unverified_side_effects(conn, meta, set_columns.as_deref()).await
}

/// Applies updates, inserts, and deletes in one transaction with optimistic locking and unified undo.
pub async fn apply_edit(session: &DbSession, req: &EditBatchRequest) -> Result<EditApplyResponse> {
    let started = Instant::now();
    authorize(
        &AccessContext {
            read_only: session.is_read_only(),
            target_db: Some(req.db.clone()),
        },
        Action::Write,
    )?;

    let counts = EditCounts {
        updates: req.updates.len(),
        inserts: req.inserts.len(),
        deletes: req.deletes.len(),
    };

    // Before taking a connection, since holding one while waiting for another can exhaust the pool
    let _ = cleanup_expired_backups(session).await;

    let mut conn = session.get_conn_for_db(&req.db).await?;
    let mut meta = fetch_table_meta(&mut conn, &req.db, &req.name).await?;
    validate_edit_batch(&meta, req)?;

    let (undoable, reason) = evaluate_edit_undoability(session, &meta, req);
    if req.with_undo && !undoable {
        return Err(AppError::conflict(
            "undo_unavailable",
            format!(
                "Undo is not available for this edit: {}",
                reason.as_deref().unwrap_or("unsupported")
            ),
        ));
    }
    if (!undoable || !req.with_undo) && !req.accepted {
        return Err(AppError::bad_request(
            "confirmation_required",
            "Explicit confirmation is required when undo is unavailable or turned off",
        ));
    }

    if req.with_undo {
        meta.warnings = edit_warnings(&mut conn, &meta, req).await;
    }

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

    let change_id = random_hex_id()?;
    let trash_name = trash_table_name(&change_id);
    let trash_fq = quote_side_table(&trash_name);

    let meta_json = if req.with_undo {
        if !try_change_lock(&mut conn, &change_id, 0).await? {
            return Err(AppError::conflict(
                "undo_unavailable",
                "Could not reserve the change for undo",
            ));
        }
        create_edit_trash_table(&mut conn, &meta, &all_cols, &trash_fq).await?;
        let backup_meta = BackupMeta {
            pk_columns: pk_cols.iter().map(|c| snapshot_col(c)).collect(),
            tracked_columns: all_cols.iter().map(|c| snapshot_col(c)).collect(),
        };
        Some(
            serde_json::to_string(&backup_meta)
                .map_err(|e| AppError::internal("serialize_error", e.to_string()))?,
        )
    } else {
        None
    };

    let preview_sql = build_preview_sql(&meta, req).join("\n");
    let user_mode = get_session_sql_mode(&mut conn).await?;
    let safe_mode = build_safe_sql_mode(&user_mode, false);

    let tx_res = run_edit_tx(
        &mut conn,
        session,
        req,
        &meta,
        &all_cols,
        &pk_cols,
        &change_id,
        &trash_name,
        &trash_fq,
        meta_json.as_deref(),
        &preview_sql,
        &safe_mode,
    )
    .await;

    let response = match tx_res {
        Ok(EditTxOutcome::Conflicts(conflicts)) => {
            let _ = conn.query_drop("ROLLBACK").await;
            if req.with_undo {
                let _ = conn
                    .query_drop(format!("DROP TABLE IF EXISTS {trash_fq}"))
                    .await;
            }
            Ok(EditApplyResponse {
                applied: false,
                counts,
                change_id: None,
                history_missing: None,
                conflicts,
                ms: started.elapsed().as_millis() as u64,
            })
        }
        Ok(EditTxOutcome::Applied {
            change_id,
            history_missing,
        }) => Ok(EditApplyResponse {
            applied: true,
            counts,
            change_id,
            history_missing,
            conflicts: Vec::new(),
            ms: started.elapsed().as_millis() as u64,
        }),
        Err(err) => {
            let _ = conn.query_drop("ROLLBACK").await;
            if req.with_undo {
                let _ = conn
                    .query_drop(format!("DROP TABLE IF EXISTS {trash_fq}"))
                    .await;
            }
            Err(err)
        }
    };
    if req.with_undo {
        release_change_lock(&mut conn, &change_id).await;
    }
    response
}

enum EditTxOutcome {
    Conflicts(Vec<EditConflict>),
    Applied {
        change_id: Option<String>,
        history_missing: Option<bool>,
    },
}

#[allow(clippy::too_many_arguments)]
async fn run_edit_tx(
    conn: &mut Conn,
    session: &DbSession,
    req: &EditBatchRequest,
    meta: &TableMeta,
    all_cols: &[&ColumnMeta],
    pk_cols: &[&ColumnMeta],
    change_id: &str,
    trash_name: &str,
    trash_fq: &str,
    meta_json: Option<&str>,
    preview_sql: &str,
    safe_mode: &str,
) -> Result<EditTxOutcome> {
    conn.exec_drop("SET SESSION sql_mode = ?", (safe_mode,))
        .await?;
    conn.query_drop("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .await?;
    conn.query_drop("START TRANSACTION").await?;

    // Lock and verify every target row against its original values before writing anything
    let mut conflicts = Vec::new();
    for (idx, upd) in req.updates.iter().enumerate() {
        if let Some(c) =
            check_row_original(conn, meta, pk_cols, "update", idx, &upd.key, &upd.original).await?
        {
            conflicts.push(c);
        }
    }
    for (idx, del) in req.deletes.iter().enumerate() {
        if let Some(c) =
            check_row_original(conn, meta, pk_cols, "delete", idx, &del.key, &del.original).await?
        {
            conflicts.push(c);
        }
    }

    if !conflicts.is_empty() {
        return Ok(EditTxOutcome::Conflicts(conflicts));
    }

    let target_fq = quote_table(&meta.db, &meta.table);
    let pk_where = pk_cols
        .iter()
        .map(|pk| format!("{} = ?", quote_ident(&pk.name)))
        .collect::<Vec<_>>()
        .join(" AND ");

    let all_col_select = all_cols
        .iter()
        .map(|c| quote_ident(&c.name))
        .collect::<Vec<_>>()
        .join(", ");
    let old_trash_cols = (0..all_cols.len())
        .map(|i| quote_ident(&format!("__c_{i}")))
        .collect::<Vec<_>>()
        .join(", ");
    let new_trash_cols = (0..all_cols.len())
        .map(|i| quote_ident(&format!("__n_{i}")))
        .collect::<Vec<_>>()
        .join(", ");

    for del in &req.deletes {
        let pk_params = encode_pk_params(pk_cols, &del.key)?;
        if req.with_undo {
            let backup_sql = format!(
                "INSERT INTO {trash_fq} (`__op`, {old_trash_cols}) SELECT 'delete', {all_col_select} FROM {target_fq} WHERE {pk_where}"
            );
            conn.exec_drop(backup_sql, Params::Positional(pk_params.clone()))
                .await?;
            if conn.affected_rows() != 1 {
                return Err(AppError::conflict(
                    "undo_mismatch",
                    "Failed to back up row before DELETE",
                ));
            }
        }

        let del_sql = format!("DELETE FROM {target_fq} WHERE {pk_where}");
        conn.exec_drop(del_sql, Params::Positional(pk_params))
            .await?;
        if conn.affected_rows() != 1 {
            return Err(AppError::conflict(
                "undo_mismatch",
                "DELETE did not affect exactly one row",
            ));
        }
    }

    for upd in &req.updates {
        let pk_params = encode_pk_params(pk_cols, &upd.key)?;
        let seq_id = if req.with_undo {
            let backup_sql = format!(
                "INSERT INTO {trash_fq} (`__op`, {old_trash_cols}) SELECT 'update', {all_col_select} FROM {target_fq} WHERE {pk_where}"
            );
            conn.exec_drop(backup_sql, Params::Positional(pk_params.clone()))
                .await?;
            if conn.affected_rows() != 1 {
                return Err(AppError::conflict(
                    "undo_mismatch",
                    "Failed to back up row before UPDATE",
                ));
            }
            conn.last_insert_id()
        } else {
            None
        };

        let mut set_parts = Vec::with_capacity(upd.set.len());
        let mut params = Vec::with_capacity(upd.set.len() + pk_params.len());
        for (col_name, val) in &upd.set {
            let cm = meta.column(col_name).ok_or_else(|| {
                AppError::bad_request("invalid_column", format!("Unknown column: {col_name}"))
            })?;
            set_parts.push(format!("{} = ?", quote_ident(&cm.name)));
            params.push(col_json_to_mysql_param(cm, val)?);
        }
        params.extend(pk_params.clone());

        let upd_sql = format!(
            "UPDATE {target_fq} SET {} WHERE {pk_where}",
            set_parts.join(", ")
        );
        conn.exec_drop(upd_sql, Params::Positional(params)).await?;
        if conn.affected_rows() != 1 {
            return Err(AppError::conflict(
                "undo_mismatch",
                "UPDATE did not match exactly one row",
            ));
        }

        if let Some(seq) = seq_id {
            // Capture the full post-update row including server-managed ON UPDATE columns
            let set_new: Vec<String> = all_cols
                .iter()
                .enumerate()
                .map(|(i, col)| {
                    format!(
                        "`b`.{} = `t`.{}",
                        quote_ident(&format!("__n_{i}")),
                        quote_ident(&col.name)
                    )
                })
                .collect();
            let mut pk_join = Vec::with_capacity(pk_cols.len());
            for pk in pk_cols {
                let idx = all_cols
                    .iter()
                    .position(|c| c.name.eq_ignore_ascii_case(&pk.name))
                    .ok_or_else(|| AppError::internal("corrupt_meta", "PK missing in columns"))?;
                pk_join.push(format!(
                    "`t`.{} = `b`.{}",
                    quote_ident(&pk.name),
                    quote_ident(&format!("__c_{idx}"))
                ));
            }
            let cap_sql = format!(
                "UPDATE {trash_fq} AS `b` INNER JOIN {target_fq} AS `t` ON {} SET {} WHERE `b`.`__seq` = ?",
                pk_join.join(" AND "),
                set_new.join(", ")
            );
            conn.exec_drop(cap_sql, (seq,)).await?;
        }
    }

    for ins in &req.inserts {
        let mut col_names = Vec::with_capacity(ins.values.len());
        let mut params = Vec::with_capacity(ins.values.len());
        for (col_name, val) in &ins.values {
            let cm = meta.column(col_name).ok_or_else(|| {
                AppError::bad_request("invalid_column", format!("Unknown column: {col_name}"))
            })?;
            col_names.push(quote_ident(&cm.name));
            params.push(col_json_to_mysql_param(cm, val)?);
        }

        let ins_sql = if col_names.is_empty() {
            format!("INSERT INTO {target_fq} () VALUES ()")
        } else {
            let placeholders = vec!["?"; col_names.len()].join(", ");
            format!(
                "INSERT INTO {target_fq} ({}) VALUES ({placeholders})",
                col_names.join(", ")
            )
        };
        conn.exec_drop(ins_sql, Params::Positional(params)).await?;
        let last_id = conn.last_insert_id();

        if req.with_undo {
            // Resolve inserted PK including AUTO_INCREMENT so server-filled defaults are read back
            let mut pk_params = Vec::with_capacity(pk_cols.len());
            for pk in pk_cols {
                if let Some((_, val)) = ins
                    .values
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(&pk.name))
                    && !val.is_null()
                {
                    pk_params.push(col_json_to_mysql_param(pk, val)?);
                } else if pk.extra.to_ascii_lowercase().contains("auto_increment")
                    && let Some(id) = last_id
                    && id > 0
                {
                    pk_params.push(Value::UInt(id));
                } else {
                    return Err(AppError::conflict(
                        "undo_mismatch",
                        format!("Could not determine inserted primary key for {}", pk.name),
                    ));
                }
            }

            let cap_sql = format!(
                "INSERT INTO {trash_fq} (`__op`, {new_trash_cols}) SELECT 'insert', {all_col_select} FROM {target_fq} WHERE {pk_where}"
            );
            conn.exec_drop(cap_sql, Params::Positional(pk_params))
                .await?;
            if conn.affected_rows() != 1 {
                return Err(AppError::conflict(
                    "undo_mismatch",
                    "Failed to read back inserted row for undo",
                ));
            }
        }
    }

    let total_rows = (req.updates.len() + req.inserts.len() + req.deletes.len()) as u64;

    if req.with_undo {
        conn.exec_drop(
            "INSERT INTO `_whoopsql`.`changes`
             (`id`, `at`, `actor`, `session_id`, `kind`, `target_db`, `target_table`, `sql_text`, `row_count`, `state`, `trash_table`, `meta_json`, `expires_at`)
             VALUES (?, UTC_TIMESTAMP(6), ?, ?, 'edit', ?, ?, ?, ?, 'undoable', ?, ?, DATE_ADD(UTC_TIMESTAMP(6), INTERVAL ? DAY))",
            (
                change_id,
                session.actor(),
                session.session_id(),
                &meta.db,
                &meta.table,
                preview_sql,
                total_rows,
                trash_name,
                meta_json.unwrap_or(""),
                DEFAULT_RETENTION_DAYS,
            ),
        )
        .await?;
        record_warnings(conn, session, change_id, &meta.warnings).await?;
        conn.query_drop("COMMIT").await?;
        return Ok(EditTxOutcome::Applied {
            change_id: Some(change_id.to_string()),
            history_missing: None,
        });
    }

    conn.query_drop("COMMIT").await?;

    if !session.info().undo_ready {
        return Ok(EditTxOutcome::Applied {
            change_id: None,
            history_missing: Some(true),
        });
    }

    let (_, reason) = evaluate_edit_undoability(session, meta, req);
    let reason_str = reason.as_deref().unwrap_or("turned_off");
    let rec = conn
        .exec_drop(
            "INSERT INTO `_whoopsql`.`changes`
             (`id`, `at`, `actor`, `session_id`, `kind`, `target_db`, `target_table`, `sql_text`, `row_count`, `state`, `reason`)
             VALUES (?, UTC_TIMESTAMP(6), ?, ?, 'edit', ?, ?, ?, ?, 'none', ?)",
            (
                change_id,
                session.actor(),
                session.session_id(),
                &meta.db,
                &meta.table,
                preview_sql,
                total_rows,
                reason_str,
            ),
        )
        .await;

    match rec {
        Ok(()) => Ok(EditTxOutcome::Applied {
            change_id: Some(change_id.to_string()),
            history_missing: None,
        }),
        Err(_) => Ok(EditTxOutcome::Applied {
            change_id: None,
            history_missing: Some(true),
        }),
    }
}

async fn check_row_original(
    conn: &mut Conn,
    meta: &TableMeta,
    pk_cols: &[&ColumnMeta],
    op: &'static str,
    index: usize,
    key: &[JsonValue],
    original: &Map<String, JsonValue>,
) -> Result<Option<EditConflict>> {
    let target_fq = quote_table(&meta.db, &meta.table);
    let pk_where = pk_cols
        .iter()
        .map(|pk| format!("{} = ?", quote_ident(&pk.name)))
        .collect::<Vec<_>>()
        .join(" AND ");
    let pk_params = encode_pk_params(pk_cols, key)?;

    if original.is_empty() {
        let sql = format!("SELECT 1 FROM {target_fq} WHERE {pk_where} FOR UPDATE");
        let found: Option<mysql_async::Row> =
            conn.exec_first(sql, Params::Positional(pk_params)).await?;
        if found.is_none() {
            return Ok(Some(EditConflict {
                op,
                index,
                key: key.to_vec(),
                missing: true,
                diffs: Vec::new(),
            }));
        }
        return Ok(None);
    }

    let mut cmp_exprs = Vec::with_capacity(original.len());
    let mut val_exprs = Vec::with_capacity(original.len());
    let mut cols_checked = Vec::with_capacity(original.len());
    let mut params = Vec::with_capacity(original.len() + pk_params.len());

    for (col_name, expected) in original {
        let cm = meta.column(col_name).ok_or_else(|| {
            AppError::bad_request("invalid_column", format!("Unknown column: {col_name}"))
        })?;
        let qcol = quote_ident(&cm.name);
        if cm.needs_binary_compare() {
            cmp_exprs.push(format!("(CAST({qcol} AS BINARY) <=> CAST(? AS BINARY))"));
        } else {
            cmp_exprs.push(format!("({qcol} <=> ?)"));
        }
        val_exprs.push(qcol);
        cols_checked.push((cm.name.clone(), expected.clone()));
        params.push(col_json_to_mysql_param(cm, expected)?);
    }
    params.extend(pk_params);

    let select_list = cmp_exprs
        .into_iter()
        .chain(val_exprs.into_iter())
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!("SELECT {select_list} FROM {target_fq} WHERE {pk_where} FOR UPDATE");
    let row_opt: Option<mysql_async::Row> =
        conn.exec_first(sql, Params::Positional(params)).await?;

    let Some(row) = row_opt else {
        return Ok(Some(EditConflict {
            op,
            index,
            key: key.to_vec(),
            missing: true,
            diffs: Vec::new(),
        }));
    };

    let n = cols_checked.len();
    let cols_meta = row.columns_ref();
    let mut diffs = Vec::new();
    for (i, (col_name, expected)) in cols_checked.into_iter().enumerate() {
        let matched = row_opt_u64(&row, i)?.unwrap_or(0) == 1;
        if !matched {
            let actual_raw = row.as_ref(n + i).cloned().unwrap_or(Value::NULL);
            let actual = if let Some(col) = cols_meta.get(n + i) {
                mysql_value_to_json(&actual_raw, col)
            } else {
                JsonValue::Null
            };
            diffs.push(ColumnDiff {
                column: col_name,
                expected,
                actual,
            });
        }
    }

    if diffs.is_empty() {
        Ok(None)
    } else {
        Ok(Some(EditConflict {
            op,
            index,
            key: key.to_vec(),
            missing: false,
            diffs,
        }))
    }
}

async fn create_edit_trash_table(
    conn: &mut Conn,
    meta: &TableMeta,
    all_cols: &[&ColumnMeta],
    trash_fq: &str,
) -> Result<()> {
    let mut col_defs = vec![
        "`__seq` INT UNSIGNED NOT NULL AUTO_INCREMENT".to_string(),
        "`__op` ENUM('update','insert','delete') NOT NULL".to_string(),
    ];
    for (i, col) in all_cols.iter().enumerate() {
        col_defs.push(format!(
            "{} {}",
            quote_ident(&format!("__c_{i}")),
            col.trash_col_definition(true)
        ));
    }
    for (i, col) in all_cols.iter().enumerate() {
        col_defs.push(format!(
            "{} {}",
            quote_ident(&format!("__n_{i}")),
            col.trash_col_definition(true)
        ));
    }
    col_defs.push("`__restored` TINYINT(1) NOT NULL DEFAULT 0".to_string());
    let comment = format_trash_comment(&meta.db, &meta.table, "edit");
    let ddl = format!(
        "CREATE TABLE {trash_fq} ({}, PRIMARY KEY (`__seq`)) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin COMMENT='{comment}'",
        col_defs.join(", ")
    );
    conn.query_drop(ddl).await?;
    Ok(())
}

fn validate_edit_batch(meta: &TableMeta, req: &EditBatchRequest) -> Result<()> {
    if !meta.exists {
        return Err(AppError::not_found("table_not_found", "Table not found"));
    }
    if meta.is_view() {
        return Err(AppError::bad_request(
            "is_view",
            "Views cannot be edited directly",
        ));
    }
    if meta.primary_key.is_empty() {
        return Err(AppError::bad_request(
            "no_primary_key",
            "Tables without a primary key cannot be edited",
        ));
    }

    let total = req.updates.len() + req.inserts.len() + req.deletes.len();
    if total == 0 {
        return Err(AppError::bad_request("empty_edit", "No changes to apply"));
    }
    if total > MAX_EDIT_OPS {
        return Err(AppError::bad_request(
            "too_many_rows",
            format!("Edit batch exceeds maximum of {MAX_EDIT_OPS} rows"),
        ));
    }

    let pk_len = meta.primary_key.len();
    for upd in &req.updates {
        if upd.key.len() != pk_len {
            return Err(AppError::bad_request(
                "invalid_key",
                "Update key length does not match primary key",
            ));
        }
        if upd.set.is_empty() {
            return Err(AppError::bad_request(
                "empty_update",
                "Update must set at least one column",
            ));
        }
        for (col_name, val) in &upd.set {
            let cm = meta.column(col_name).ok_or_else(|| {
                AppError::bad_request("invalid_column", format!("Unknown column: {col_name}"))
            })?;
            if cm.generated {
                return Err(AppError::bad_request(
                    "generated_column",
                    format!("Generated column cannot be edited: {}", cm.name),
                ));
            }
            if meta.is_pk_column(&cm.name) {
                return Err(AppError::bad_request(
                    "changes_key",
                    format!("Primary key column cannot be modified: {}", cm.name),
                ));
            }
            col_json_to_mysql_param(cm, val)?;
        }
        for (col_name, val) in &upd.original {
            let cm = meta.column(col_name).ok_or_else(|| {
                AppError::bad_request(
                    "invalid_column",
                    format!("Unknown column in original: {col_name}"),
                )
            })?;
            col_json_to_mysql_param(cm, val)?;
        }
    }

    for del in &req.deletes {
        if del.key.len() != pk_len {
            return Err(AppError::bad_request(
                "invalid_key",
                "Delete key length does not match primary key",
            ));
        }
        for (col_name, val) in &del.original {
            let cm = meta.column(col_name).ok_or_else(|| {
                AppError::bad_request(
                    "invalid_column",
                    format!("Unknown column in original: {col_name}"),
                )
            })?;
            col_json_to_mysql_param(cm, val)?;
        }
    }

    for ins in &req.inserts {
        for (col_name, val) in &ins.values {
            let cm = meta.column(col_name).ok_or_else(|| {
                AppError::bad_request("invalid_column", format!("Unknown column: {col_name}"))
            })?;
            if cm.generated {
                return Err(AppError::bad_request(
                    "generated_column",
                    format!("Generated column cannot be inserted: {}", cm.name),
                ));
            }
            col_json_to_mysql_param(cm, val)?;
        }
    }

    Ok(())
}

fn evaluate_edit_undoability(
    session: &DbSession,
    meta: &TableMeta,
    req: &EditBatchRequest,
) -> (bool, Option<String>) {
    if !session.info().undo_ready {
        let reason = session
            .info()
            .undo_reason
            .clone()
            .unwrap_or_else(|| "no_side_database".to_string());
        return (false, Some(reason));
    }
    if !meta.is_innodb() {
        return (false, Some("not_innodb".to_string()));
    }
    if meta
        .columns
        .iter()
        .any(|c| c.has_unknown_generated_extra() || (c.generated && !c.is_definitely_generated()))
    {
        return (false, Some("unsupported".to_string()));
    }

    if !req.updates.is_empty() {
        if meta.has_trigger_for("UPDATE") {
            return (false, Some("has_trigger".to_string()));
        }
        for upd in &req.updates {
            for col in upd.set.keys() {
                if meta.is_referenced_by_fk(col) {
                    return (false, Some("changes_key".to_string()));
                }
            }
        }
    }

    if !req.deletes.is_empty() {
        if meta.has_trigger_for("DELETE") || meta.has_trigger_for("INSERT") {
            return (false, Some("has_trigger".to_string()));
        }
        if meta.has_cascading_delete_fk() {
            return (false, Some("cascade".to_string()));
        }
    }

    if !req.inserts.is_empty() {
        if meta.has_trigger_for("INSERT") || meta.has_trigger_for("DELETE") {
            return (false, Some("has_trigger".to_string()));
        }
        if meta.has_cascading_delete_fk() {
            return (false, Some("cascade".to_string()));
        }
        // Every omitted PK column must be AUTO_INCREMENT so undo can identify the inserted row
        for ins in &req.inserts {
            for pk_name in &meta.primary_key {
                let provided = ins
                    .values
                    .iter()
                    .any(|(k, v)| k.eq_ignore_ascii_case(pk_name) && !v.is_null());
                if !provided {
                    let is_auto = meta
                        .column(pk_name)
                        .is_some_and(|c| c.extra.to_ascii_lowercase().contains("auto_increment"));
                    if !is_auto {
                        return (false, Some("no_primary_key".to_string()));
                    }
                }
            }
        }
    }

    (true, None)
}

/// Builds SQL for display only. Applying an edit always uses parameterized queries.
fn build_preview_sql(meta: &TableMeta, req: &EditBatchRequest) -> Vec<String> {
    let mut out = Vec::with_capacity(req.deletes.len() + req.updates.len() + req.inserts.len());
    let tbl = quote_ident(&meta.table);

    for del in &req.deletes {
        let where_sql = format_preview_pk(&meta.primary_key, &del.key);
        out.push(format!("DELETE FROM {tbl} WHERE {where_sql};"));
    }

    for upd in &req.updates {
        let sets: Vec<String> = upd
            .set
            .iter()
            .map(|(k, v)| format!("{} = {}", quote_ident(k), format_preview_literal(v)))
            .collect();
        let where_sql = format_preview_pk(&meta.primary_key, &upd.key);
        out.push(format!(
            "UPDATE {tbl} SET {} WHERE {where_sql};",
            sets.join(", ")
        ));
    }

    for ins in &req.inserts {
        if ins.values.is_empty() {
            out.push(format!("INSERT INTO {tbl} () VALUES ();"));
        } else {
            let cols: Vec<String> = ins.values.keys().map(|k| quote_ident(k)).collect();
            let vals: Vec<String> = ins.values.values().map(format_preview_literal).collect();
            out.push(format!(
                "INSERT INTO {tbl} ({}) VALUES ({});",
                cols.join(", "),
                vals.join(", ")
            ));
        }
    }

    out
}

fn format_preview_pk(pk_cols: &[String], key: &[JsonValue]) -> String {
    pk_cols
        .iter()
        .zip(key.iter())
        .map(|(c, v)| format!("{} = {}", quote_ident(c), format_preview_literal(v)))
        .collect::<Vec<_>>()
        .join(" AND ")
}

fn format_preview_literal(v: &JsonValue) -> String {
    match v {
        JsonValue::Null => "NULL".to_string(),
        JsonValue::Bool(b) => if *b { "1" } else { "0" }.to_string(),
        JsonValue::Number(n) => n.to_string(),
        JsonValue::String(s) => {
            let escaped = s.replace('\\', "\\\\").replace('\'', "\\'");
            format!("'{escaped}'")
        }
        JsonValue::Object(map)
            if map.len() == 1 && map.get("hex").and_then(|x| x.as_str()).is_some() =>
        {
            let hex = map.get("hex").and_then(|x| x.as_str()).unwrap_or("");
            format!("X'{hex}'")
        }
        other => {
            let escaped = other.to_string().replace('\\', "\\\\").replace('\'', "\\'");
            format!("'{escaped}'")
        }
    }
}

fn encode_pk_params(pk_cols: &[&ColumnMeta], key: &[JsonValue]) -> Result<Vec<Value>> {
    let mut out = Vec::with_capacity(pk_cols.len());
    for (pk, val) in pk_cols.iter().zip(key.iter()) {
        out.push(col_json_to_mysql_param(pk, val)?);
    }
    Ok(out)
}

/// Converts a JSON value to a MySQL parameter, preserving binary hex and exact FLOAT/DOUBLE.
fn col_json_to_mysql_param(cm: &ColumnMeta, v: &JsonValue) -> Result<Value> {
    if cm.is_binary_data_type() {
        if v.is_null() {
            return Ok(Value::NULL);
        }
        let Some(map) = v.as_object() else {
            return Err(AppError::bad_request(
                "invalid_binary",
                format!(
                    "Binary column {} requires {{\"hex\":\"...\"}} or null",
                    cm.name
                ),
            ));
        };
        let Some(hex_str) = map.get("hex").and_then(|x| x.as_str()) else {
            return Err(AppError::bad_request(
                "invalid_binary",
                format!(
                    "Binary column {} requires {{\"hex\":\"...\"}} or null",
                    cm.name
                ),
            ));
        };
        let bytes = decode_hex(hex_str)
            .filter(|_| map.len() == 1)
            .ok_or_else(|| {
                AppError::bad_request(
                    "invalid_binary",
                    format!("Invalid hex value for binary column {}", cm.name),
                )
            })?;
        return Ok(Value::Bytes(bytes));
    }

    // Bind FLOAT and DOUBLE as native IEEE values so string widening never causes false mismatches
    if !v.is_null() {
        if cm.data_type.eq_ignore_ascii_case("float") {
            let parsed = match v {
                JsonValue::String(s) => s.trim().parse::<f32>().ok(),
                JsonValue::Number(n) => n.as_f64().map(|f| f as f32),
                _ => None,
            };
            if let Some(f) = parsed
                && f.is_finite()
            {
                return Ok(Value::Float(f));
            }
        } else if cm.data_type.eq_ignore_ascii_case("double") {
            let parsed = match v {
                JsonValue::String(s) => s.trim().parse::<f64>().ok(),
                JsonValue::Number(n) => n.as_f64(),
                _ => None,
            };
            if let Some(d) = parsed
                && d.is_finite()
            {
                return Ok(Value::Double(d));
            }
        }
    }

    Ok(json_to_mysql_param(v))
}

fn json_to_mysql_param(v: &JsonValue) -> Value {
    match v {
        JsonValue::Null => Value::NULL,
        JsonValue::Bool(b) => Value::Int(i64::from(*b)),
        JsonValue::Number(n) => {
            if let Some(i) = n.as_i64() {
                Value::Int(i)
            } else if let Some(u) = n.as_u64() {
                Value::UInt(u)
            } else if let Some(f) = n.as_f64() {
                Value::Double(f)
            } else {
                Value::Bytes(n.to_string().into_bytes())
            }
        }
        JsonValue::String(s) => Value::Bytes(s.as_bytes().to_vec()),
        other => Value::Bytes(other.to_string().into_bytes()),
    }
}

fn snapshot_col(c: &ColumnMeta) -> ColumnSnapshot {
    ColumnSnapshot {
        name: c.name.clone(),
        column_type: c.column_type.clone(),
        character_set: c.character_set.clone(),
        needs_binary_compare: c.needs_binary_compare(),
    }
}
