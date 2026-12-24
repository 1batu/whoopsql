use crate::db::{
    column_kind, decode_hex, mysql_value_to_json, quote_ident, quote_table, row_bool_flag,
    row_opt_i64, row_opt_string, row_opt_u64, row_string, stream_query,
};
use crate::error::{AppError, Result};
use crate::policy::SIDE_DB;
use futures_util::StreamExt;
use mysql_async::consts::{ColumnFlags, ColumnType};
use mysql_async::prelude::*;
use mysql_async::{Column, Conn, Params, Value};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ColumnMeta {
    pub name: String,
    pub column_type: String,
    pub data_type: String,
    pub nullable: bool,
    pub key: String,
    pub default: Option<String>,
    pub extra: String,
    pub character_set: Option<String>,
    pub collation: Option<String>,
    pub generated: bool,
    pub generation_expression: Option<String>,
}

impl ColumnMeta {
    /// Returns true only when the column is definitively a server-computed generated column.
    pub fn is_definitely_generated(&self) -> bool {
        is_generated_column(&self.extra, self.generation_expression.as_deref())
    }

    /// Returns true if EXTRA contains an unrecognized GENERATED modifier we cannot safely classify.
    pub fn has_unknown_generated_extra(&self) -> bool {
        let upper = self.extra.to_ascii_uppercase();
        let cleaned = upper
            .replace("DEFAULT_GENERATED", "")
            .replace("VIRTUAL GENERATED", "")
            .replace("STORED GENERATED", "")
            .replace("PERSISTENT GENERATED", "");
        cleaned.contains("GENERATED")
    }
    pub fn is_on_update_current_timestamp(&self) -> bool {
        let lower = self.extra.to_ascii_lowercase();
        lower.contains("on update current_timestamp")
    }

    /// Returns true for binary or blob data types that require hex encoding in JSON edits.
    pub fn is_binary_data_type(&self) -> bool {
        matches!(
            self.data_type.to_ascii_lowercase().as_str(),
            "binary"
                | "varbinary"
                | "tinyblob"
                | "blob"
                | "mediumblob"
                | "longblob"
                | "bit"
                | "geometry"
        )
    }

    /// Returns true for types that require byte-exact CAST AS BINARY comparison.
    pub fn needs_binary_compare(&self) -> bool {
        matches!(
            self.data_type.to_ascii_lowercase().as_str(),
            "char"
                | "varchar"
                | "tinytext"
                | "text"
                | "mediumtext"
                | "longtext"
                | "enum"
                | "set"
                | "json"
                | "binary"
                | "varbinary"
                | "tinyblob"
                | "blob"
                | "mediumblob"
                | "longblob"
                | "bit"
                | "geometry"
        )
    }

    /// Builds a column definition suitable for a trash backup table.
    pub fn trash_col_definition(&self, nullable: bool) -> String {
        let mut def = self.column_type.clone();
        if let Some(cs) = self.character_set.as_deref()
            && !cs.is_empty()
            && is_textual_type(&self.data_type)
        {
            def.push_str(" CHARACTER SET ");
            def.push_str(cs);
            if let Some(col) = self.collation.as_deref()
                && !col.is_empty()
            {
                def.push_str(" COLLATE ");
                def.push_str(col);
            }
        }
        if nullable {
            def.push_str(" NULL");
        } else {
            def.push_str(" NOT NULL");
        }
        def
    }
}

fn is_generated_column(extra: &str, gen_expr: Option<&str>) -> bool {
    if gen_expr.is_some_and(|g| !g.trim().is_empty()) {
        return true;
    }
    let upper = extra.to_ascii_uppercase();
    upper.contains("VIRTUAL GENERATED")
        || upper.contains("STORED GENERATED")
        || upper.contains("PERSISTENT GENERATED")
}

fn is_textual_type(data_type: &str) -> bool {
    matches!(
        data_type.to_ascii_lowercase().as_str(),
        "char" | "varchar" | "tinytext" | "text" | "mediumtext" | "longtext" | "enum" | "set"
    )
}

#[derive(Debug, Clone)]
pub struct TriggerMeta {
    pub name: String,
    pub event: String,
}

#[derive(Debug, Clone)]
pub struct ForeignKeyMeta {
    pub constraint_name: String,
    pub table_schema: String,
    pub table_name: String,
    pub column_name: String,
    pub referenced_db: String,
    pub referenced_table: String,
    pub referenced_column: String,
    pub delete_rule: String,
    pub update_rule: String,
}

#[derive(Debug, Clone)]
pub struct TableMeta {
    pub db: String,
    pub table: String,
    pub exists: bool,
    pub table_type: String,
    pub engine: Option<String>,
    pub columns: Vec<ColumnMeta>,
    pub primary_key: Vec<String>,
    pub triggers: Vec<TriggerMeta>,
    pub incoming_fks: Vec<ForeignKeyMeta>,
    pub outgoing_fks: Vec<ForeignKeyMeta>,
    pub indexed_columns: Vec<String>,
    /// Side effects that this account cannot rule out. Filled when a change is planned.
    pub warnings: Vec<&'static str>,
}

impl TableMeta {
    pub fn is_view(&self) -> bool {
        self.table_type.eq_ignore_ascii_case("VIEW")
    }

    pub fn is_innodb(&self) -> bool {
        self.engine
            .as_deref()
            .is_some_and(|e| e.eq_ignore_ascii_case("InnoDB"))
    }

    pub fn column(&self, name: &str) -> Option<&ColumnMeta> {
        self.columns
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(name))
    }

    pub fn has_trigger_for(&self, event: &str) -> bool {
        self.triggers
            .iter()
            .any(|t| t.event.eq_ignore_ascii_case(event))
    }

    pub fn is_pk_column(&self, name: &str) -> bool {
        self.primary_key
            .iter()
            .any(|pk| pk.eq_ignore_ascii_case(name))
    }

    pub fn is_referenced_by_fk(&self, col_name: &str) -> bool {
        self.incoming_fks
            .iter()
            .any(|fk| fk.referenced_column.eq_ignore_ascii_case(col_name))
    }

    pub fn has_self_fk(&self) -> bool {
        self.outgoing_fks.iter().any(|fk| {
            fk.referenced_db.eq_ignore_ascii_case(&self.db)
                && fk.referenced_table.eq_ignore_ascii_case(&self.table)
        })
    }

    pub fn has_cascading_delete_fk(&self) -> bool {
        self.incoming_fks.iter().any(|fk| {
            fk.delete_rule.eq_ignore_ascii_case("CASCADE")
                || fk.delete_rule.eq_ignore_ascii_case("SET NULL")
        })
    }
}

pub async fn get_session_sql_mode(conn: &mut Conn) -> Result<String> {
    let row: Option<mysql_async::Row> = conn.query_first("SELECT @@SESSION.sql_mode").await?;
    match row {
        Some(r) => Ok(row_opt_string(&r, 0)?.unwrap_or_default()),
        None => Ok(String::new()),
    }
}

pub fn sql_mode_blocks_parsing(sql_mode: &str) -> bool {
    sql_mode.split(',').any(|m| {
        let t = m.trim();
        t.eq_ignore_ascii_case("ANSI_QUOTES") || t.eq_ignore_ascii_case("NO_BACKSLASH_ESCAPES")
    })
}

/// Builds a safe sql_mode for backup SELECT and restore operations.
pub fn build_safe_sql_mode(user_mode: &str, for_restore: bool) -> String {
    let mut modes: Vec<String> = user_mode
        .split(',')
        .map(str::trim)
        .filter(|m| {
            !m.is_empty()
                && !m.eq_ignore_ascii_case("NO_ZERO_DATE")
                && !m.eq_ignore_ascii_case("NO_ZERO_IN_DATE")
        })
        .map(ToString::to_string)
        .collect();

    if !modes
        .iter()
        .any(|m| m.eq_ignore_ascii_case("STRICT_TRANS_TABLES"))
    {
        modes.push("STRICT_TRANS_TABLES".to_string());
    }

    if for_restore
        && !modes
            .iter()
            .any(|m| m.eq_ignore_ascii_case("NO_AUTO_VALUE_ON_ZERO"))
    {
        modes.push("NO_AUTO_VALUE_ON_ZERO".to_string());
    }

    modes.join(",")
}

/// Kept in history only, since /session already says it once.
pub const OTHER_DATABASES_HIDDEN: &str = "other_databases_hidden";

/// The server lists foreign keys only for tables where the account holds one of these.
const FK_VISIBLE_WITH: &[&str] = &["INSERT", "UPDATE", "DELETE", "REFERENCES"];

/// True when tables of other databases, and so their foreign keys, may be hidden from this account.
pub async fn other_databases_hidden(conn: &mut Conn) -> bool {
    let grants = read_grants(conn).await.unwrap_or_default();
    !has_grant(&grants, FK_VISIBLE_WITH, GrantTarget::Server)
}

/// True when the account can move a table to the side database and back, as undo of DROP and
/// TRUNCATE does. RENAME needs ALTER and DROP on the old name, CREATE and INSERT on the new one.
pub async fn can_move_to_side_db(conn: &mut Conn, db: &str, table: &str) -> Result<bool> {
    let grants = read_grants(conn).await?;
    Ok(["ALTER", "DROP", "CREATE", "INSERT"].iter().all(|p| {
        has_grant(&grants, &[*p], GrantTarget::Table(db, table))
            && has_grant(&grants, &[*p], GrantTarget::Database(SIDE_DB))
    }))
}

/// Lists side effects the server hides from this account, so undo never passes over them in silence.
/// `set_columns` is given only when the change does nothing but update those columns.
pub async fn unverified_side_effects(
    conn: &mut Conn,
    meta: &TableMeta,
    set_columns: Option<&[String]>,
) -> Vec<&'static str> {
    let grants = read_grants(conn).await.unwrap_or_default();
    let mut out = Vec::new();
    if !has_grant(
        &grants,
        &["TRIGGER"],
        GrantTarget::Table(&meta.db, &meta.table),
    ) {
        out.push("triggers_unverified");
    }
    // InnoDB only lets foreign keys point at indexed columns
    let may_be_referenced = set_columns.is_none_or(|cols| {
        cols.iter().any(|c| {
            meta.indexed_columns
                .iter()
                .any(|i| i.eq_ignore_ascii_case(c))
        })
    });
    if may_be_referenced {
        if !has_grant(&grants, FK_VISIBLE_WITH, GrantTarget::Database(&meta.db)) {
            out.push("foreign_keys_unverified");
        }
        if !has_grant(&grants, FK_VISIBLE_WITH, GrantTarget::Server) {
            out.push(OTHER_DATABASES_HIDDEN);
        }
    }
    out
}

async fn read_grants(conn: &mut Conn) -> Result<Vec<String>> {
    // Servers without roles do not know this function
    let role: Option<mysql_async::Row> = conn
        .query_first("SELECT CURRENT_ROLE()")
        .await
        .unwrap_or(None);
    let role = match role {
        Some(r) => row_opt_string(&r, 0)?.filter(|s| !s.is_empty() && s != "NONE"),
        None => None,
    };
    // MySQL returns a quoted role list that USING accepts, MariaDB lists active roles by itself
    let sql = match role {
        Some(r) if r.starts_with('`') => format!("SHOW GRANTS FOR CURRENT_USER() USING {r}"),
        _ => "SHOW GRANTS".to_string(),
    };
    let rows: Vec<mysql_async::Row> = conn.query(sql).await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        out.extend(row_opt_string(r, 0)?);
    }
    Ok(out)
}

#[derive(Clone, Copy)]
enum GrantTarget<'a> {
    Server,
    Database(&'a str),
    Table(&'a str, &'a str),
}

/// Checks SHOW GRANTS lines for any of `privs` on the whole target.
fn has_grant(grants: &[String], privs: &[&str], target: GrantTarget) -> bool {
    let covers = |line: &str, verb: &str, end: &str| {
        let Some((list, rest)) = line.strip_prefix(verb).and_then(|l| l.split_once(" ON ")) else {
            return false;
        };
        let scope = rest.split(end).next().unwrap_or_default();
        list.split(',').map(str::trim).any(|p| {
            p.eq_ignore_ascii_case("ALL PRIVILEGES")
                || privs.iter().any(|want| p.eq_ignore_ascii_case(want))
        }) && scope_covers(scope, target)
    };
    // A partial revoke anywhere hides something, so it counts against a server-wide grant too
    let revoked = grants.iter().any(|g| match target {
        GrantTarget::Server => g.starts_with("REVOKE "),
        _ => covers(g, "REVOKE ", " FROM "),
    });
    !revoked && grants.iter().any(|g| covers(g, "GRANT ", " TO "))
}

fn scope_covers(scope: &str, target: GrantTarget) -> bool {
    if scope == "*.*" {
        return true;
    }
    let (db, table) = match target {
        GrantTarget::Server => return false,
        GrantTarget::Database(db) => (db, None),
        GrantTarget::Table(db, table) => (db, Some(table)),
    };
    let unquote = |s: &str| s.replace("``", "`");
    let Some(inner) = scope.strip_prefix('`') else {
        return false;
    };
    if let Some(pattern) = inner.strip_suffix("`.*") {
        let pattern: Vec<char> = unquote(pattern).chars().collect();
        return like_matches(&pattern, &db.chars().collect::<Vec<_>>());
    }
    inner
        .strip_suffix('`')
        .and_then(|s| s.split_once("`.`"))
        .is_some_and(|(d, t)| unquote(d) == db && Some(unquote(t).as_str()) == table)
}

/// Database names in grants are LIKE patterns.
fn like_matches(pattern: &[char], text: &[char]) -> bool {
    match pattern {
        [] => text.is_empty(),
        ['%', rest @ ..] => (0..=text.len()).any(|i| like_matches(rest, &text[i..])),
        ['\\', c, rest @ ..] => text.first() == Some(c) && like_matches(rest, &text[1..]),
        ['_', rest @ ..] => !text.is_empty() && like_matches(rest, &text[1..]),
        [c, rest @ ..] => text.first() == Some(c) && like_matches(rest, &text[1..]),
    }
}

pub async fn detect_read_only(conn: &mut Conn) -> Result<bool> {
    let row: Option<mysql_async::Row> = conn
        .query_first("SELECT @@GLOBAL.read_only, @@SESSION.transaction_read_only")
        .await?;
    if let Some(r) = row
        && (row_bool_flag(&r, 0)? || row_bool_flag(&r, 1)?)
    {
        return Ok(true);
    }

    let grants = read_grants(conn).await?;
    let has_write = grants.iter().any(|g| {
        let Some((list, _)) = g.strip_prefix("GRANT ").and_then(|l| l.split_once(" ON ")) else {
            return false;
        };
        // The stock PUBLIC grant on the test database does not make an account a writer
        !g.ends_with(" TO PUBLIC")
            && list.split(',').any(|p| {
                [
                    "ALL PRIVILEGES",
                    "INSERT",
                    "UPDATE",
                    "DELETE",
                    "DROP",
                    "ALTER",
                    "CREATE",
                ]
                .iter()
                .any(|w| p.trim_start().starts_with(w))
            })
    });
    Ok(!has_write)
}

/// Ensures _whoopsql database and changes table exist and are writable.
/// The last value tells whether the history can hold warnings.
pub async fn ensure_side_db(conn: &mut Conn) -> (bool, Option<String>, bool) {
    let create_db = format!(
        "CREATE DATABASE IF NOT EXISTS {} CHARACTER SET utf8mb4 COLLATE utf8mb4_bin",
        quote_ident(SIDE_DB)
    );
    if let Err(err) = conn.query_drop(create_db).await {
        return (false, Some(classify_side_db_error(&err)), false);
    }

    let create_changes = format!(
        "CREATE TABLE IF NOT EXISTS {}.`changes` (
            `seq` BIGINT UNSIGNED NOT NULL AUTO_INCREMENT,
            `id` VARCHAR(36) NOT NULL,
            `at` DATETIME(6) NOT NULL,
            `actor` VARCHAR(255) NOT NULL,
            `session_id` VARCHAR(36) NULL,
            `kind` ENUM('update','delete','drop_table','truncate','edit','other','undo','orphan') NOT NULL,
            `target_db` VARCHAR(64) NOT NULL,
            `target_table` VARCHAR(64) NOT NULL,
            `sql_text` LONGTEXT NOT NULL,
            `row_count` BIGINT UNSIGNED NOT NULL DEFAULT 0,
            `state` ENUM('pending','undoable','undone','partial','expired','deleted','none') NOT NULL,
            `reason` VARCHAR(64) NULL,
            `undo_of` VARCHAR(36) NULL,
            `undone_by` VARCHAR(255) NULL,
            `undone_at` DATETIME(6) NULL,
            `restored` BIGINT UNSIGNED NULL,
            `conflicts` BIGINT UNSIGNED NULL,
            `trash_table` VARCHAR(64) NULL,
            `meta_json` LONGTEXT NULL,
            `expires_at` DATETIME(6) NULL,
            `warnings` VARCHAR(255) NULL,
            PRIMARY KEY (`id`),
            UNIQUE KEY `idx_changes_seq` (`seq`),
            INDEX `idx_changes_at` (`at` DESC, `seq` DESC),
            INDEX `idx_changes_expires` (`state`, `expires_at`)
        ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin",
        quote_ident(SIDE_DB)
    );

    if let Err(err) = conn.query_drop(create_changes).await {
        return (false, Some(classify_side_db_error(&err)), false);
    }

    // Upgrade existing changes table columns when created by an earlier version
    let col_rows: Vec<mysql_async::Row> = conn
        .exec(
            "SELECT COLUMN_NAME, COLUMN_TYPE FROM INFORMATION_SCHEMA.COLUMNS
             WHERE TABLE_SCHEMA = ? AND TABLE_NAME = 'changes'",
            (SIDE_DB,),
        )
        .await
        .unwrap_or_default();
    let mut has_session_id = false;
    let mut has_seq = false;
    let mut has_warnings = false;
    for r in &col_rows {
        let Ok(Some(cname)) = row_opt_string(r, 0) else {
            continue;
        };
        let ctype = row_opt_string(r, 1).ok().flatten().unwrap_or_default();
        if cname.eq_ignore_ascii_case("session_id") {
            has_session_id = true;
        } else if cname.eq_ignore_ascii_case("seq") {
            has_seq = true;
        } else if cname.eq_ignore_ascii_case("warnings") {
            has_warnings = true;
        } else if cname.eq_ignore_ascii_case("state")
            && (!ctype.contains("'pending'") || !ctype.contains("'deleted'"))
        {
            let alter = format!(
                "ALTER TABLE {}.`changes` MODIFY COLUMN `state` ENUM('pending','undoable','undone','partial','expired','deleted','none') NOT NULL",
                quote_ident(SIDE_DB)
            );
            let _ = conn.query_drop(alter).await;
        } else if cname.eq_ignore_ascii_case("kind")
            && (!ctype.contains("'other'") || !ctype.contains("'edit'"))
        {
            let alter = format!(
                "ALTER TABLE {}.`changes` MODIFY COLUMN `kind` ENUM('update','delete','drop_table','truncate','edit','other','undo','orphan') NOT NULL",
                quote_ident(SIDE_DB)
            );
            let _ = conn.query_drop(alter).await;
        }
    }
    if !col_rows.is_empty() && !has_session_id {
        let alter = format!(
            "ALTER TABLE {}.`changes` ADD COLUMN `session_id` VARCHAR(36) NULL AFTER `actor`",
            quote_ident(SIDE_DB)
        );
        let _ = conn.query_drop(alter).await;
    }
    if !col_rows.is_empty() && !has_warnings {
        let alter = format!(
            "ALTER TABLE {}.`changes` ADD COLUMN `warnings` VARCHAR(255) NULL",
            quote_ident(SIDE_DB)
        );
        // Without ALTER privilege the history keeps working and only lacks the warnings
        has_warnings = conn.query_drop(alter).await.is_ok();
    }
    if !col_rows.is_empty() && !has_seq {
        let alter = format!(
            "ALTER TABLE {}.`changes` ADD COLUMN `seq` BIGINT UNSIGNED NOT NULL AUTO_INCREMENT FIRST, ADD UNIQUE KEY `idx_changes_seq` (`seq`)",
            quote_ident(SIDE_DB)
        );
        let _ = conn.query_drop(alter).await;
    }

    (true, None, has_warnings)
}

fn classify_side_db_error(err: &mysql_async::Error) -> String {
    if let mysql_async::Error::Server(srv) = err
        && matches!(srv.code, 1044 | 1045 | 1142 | 1143 | 1227)
    {
        return "no_privilege".to_string();
    }
    "no_side_database".to_string()
}

pub async fn fetch_table_meta(conn: &mut Conn, db: &str, table: &str) -> Result<TableMeta> {
    let table_row: Option<mysql_async::Row> = conn
        .exec_first(
            "SELECT TABLE_TYPE, ENGINE
             FROM INFORMATION_SCHEMA.TABLES
             WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?",
            (db, table),
        )
        .await?;

    let Some(trow) = table_row else {
        return Ok(TableMeta {
            db: db.to_string(),
            table: table.to_string(),
            exists: false,
            table_type: String::new(),
            engine: None,
            columns: Vec::new(),
            primary_key: Vec::new(),
            triggers: Vec::new(),
            incoming_fks: Vec::new(),
            outgoing_fks: Vec::new(),
            indexed_columns: Vec::new(),
            warnings: Vec::new(),
        });
    };
    let table_type = row_opt_string(&trow, 0)?.unwrap_or_default();
    let engine = row_opt_string(&trow, 1)?;

    let col_rows: Vec<mysql_async::Row> = conn
        .exec(
            "SELECT COLUMN_NAME, COLUMN_TYPE, DATA_TYPE, IS_NULLABLE, COLUMN_KEY,
                    COLUMN_DEFAULT, EXTRA, CHARACTER_SET_NAME, COLLATION_NAME,
                    GENERATION_EXPRESSION
             FROM INFORMATION_SCHEMA.COLUMNS
             WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?
             ORDER BY ORDINAL_POSITION",
            (db, table),
        )
        .await?;

    let mut columns = Vec::with_capacity(col_rows.len());
    for r in &col_rows {
        let extra = row_opt_string(r, 6)?.unwrap_or_default();
        let gen_expr = row_opt_string(r, 9)?;
        let generated = is_generated_column(&extra, gen_expr.as_deref());
        columns.push(ColumnMeta {
            name: row_string(r, 0)?,
            column_type: row_string(r, 1)?,
            data_type: row_string(r, 2)?,
            nullable: row_opt_string(r, 3)?
                .unwrap_or_default()
                .eq_ignore_ascii_case("YES"),
            key: row_opt_string(r, 4)?.unwrap_or_default(),
            default: row_opt_string(r, 5)?,
            extra,
            character_set: row_opt_string(r, 7)?,
            collation: row_opt_string(r, 8)?,
            generated,
            generation_expression: gen_expr,
        });
    }

    let index_rows: Vec<mysql_async::Row> = conn
        .exec(
            "SELECT COLUMN_NAME, INDEX_NAME
             FROM INFORMATION_SCHEMA.STATISTICS
             WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?
             ORDER BY INDEX_NAME, SEQ_IN_INDEX",
            (db, table),
        )
        .await?;
    let mut primary_key = Vec::new();
    let mut indexed_columns = Vec::new();
    for r in &index_rows {
        // Expression indexes have no column name
        let Some(col) = row_opt_string(r, 0)? else {
            continue;
        };
        if row_string(r, 1)? == "PRIMARY" {
            primary_key.push(col.clone());
        }
        indexed_columns.push(col);
    }

    let trig_rows: Vec<mysql_async::Row> = conn
        .exec(
            "SELECT TRIGGER_NAME, EVENT_MANIPULATION
             FROM INFORMATION_SCHEMA.TRIGGERS
             WHERE EVENT_OBJECT_SCHEMA = ? AND EVENT_OBJECT_TABLE = ?",
            (db, table),
        )
        .await?;
    let mut triggers = Vec::with_capacity(trig_rows.len());
    for r in &trig_rows {
        triggers.push(TriggerMeta {
            name: row_string(r, 0)?,
            event: row_string(r, 1)?,
        });
    }

    let incoming_rows: Vec<mysql_async::Row> = conn
        .exec(
            "SELECT kcu.CONSTRAINT_NAME, kcu.TABLE_SCHEMA, kcu.TABLE_NAME,
                    kcu.COLUMN_NAME, kcu.REFERENCED_COLUMN_NAME,
                    rc.DELETE_RULE, rc.UPDATE_RULE,
                    kcu.REFERENCED_TABLE_SCHEMA, kcu.REFERENCED_TABLE_NAME
             FROM INFORMATION_SCHEMA.KEY_COLUMN_USAGE kcu
             INNER JOIN INFORMATION_SCHEMA.REFERENTIAL_CONSTRAINTS rc
               ON rc.CONSTRAINT_SCHEMA = kcu.CONSTRAINT_SCHEMA
              AND rc.CONSTRAINT_NAME = kcu.CONSTRAINT_NAME
              AND rc.TABLE_NAME = kcu.TABLE_NAME
             WHERE kcu.REFERENCED_TABLE_SCHEMA = ?
               AND kcu.REFERENCED_TABLE_NAME = ?",
            (db, table),
        )
        .await?;
    let mut incoming_fks = Vec::with_capacity(incoming_rows.len());
    for r in &incoming_rows {
        incoming_fks.push(ForeignKeyMeta {
            constraint_name: row_string(r, 0)?,
            table_schema: row_string(r, 1)?,
            table_name: row_string(r, 2)?,
            column_name: row_string(r, 3)?,
            referenced_db: row_opt_string(r, 7)?.unwrap_or_default(),
            referenced_table: row_opt_string(r, 8)?.unwrap_or_default(),
            referenced_column: row_opt_string(r, 4)?.unwrap_or_default(),
            delete_rule: row_opt_string(r, 5)?.unwrap_or_default(),
            update_rule: row_opt_string(r, 6)?.unwrap_or_default(),
        });
    }

    let outgoing_rows: Vec<mysql_async::Row> = conn
        .exec(
            "SELECT kcu.CONSTRAINT_NAME, kcu.TABLE_SCHEMA, kcu.TABLE_NAME,
                    kcu.COLUMN_NAME, kcu.REFERENCED_COLUMN_NAME,
                    rc.DELETE_RULE, rc.UPDATE_RULE,
                    kcu.REFERENCED_TABLE_SCHEMA, kcu.REFERENCED_TABLE_NAME
             FROM INFORMATION_SCHEMA.KEY_COLUMN_USAGE kcu
             INNER JOIN INFORMATION_SCHEMA.REFERENTIAL_CONSTRAINTS rc
               ON rc.CONSTRAINT_SCHEMA = kcu.CONSTRAINT_SCHEMA
              AND rc.CONSTRAINT_NAME = kcu.CONSTRAINT_NAME
              AND rc.TABLE_NAME = kcu.TABLE_NAME
             WHERE kcu.TABLE_SCHEMA = ?
               AND kcu.TABLE_NAME = ?
               AND kcu.REFERENCED_TABLE_NAME IS NOT NULL",
            (db, table),
        )
        .await?;
    let mut outgoing_fks = Vec::with_capacity(outgoing_rows.len());
    for r in &outgoing_rows {
        outgoing_fks.push(ForeignKeyMeta {
            constraint_name: row_string(r, 0)?,
            table_schema: row_string(r, 1)?,
            table_name: row_string(r, 2)?,
            column_name: row_string(r, 3)?,
            referenced_db: row_opt_string(r, 7)?.unwrap_or_default(),
            referenced_table: row_opt_string(r, 8)?.unwrap_or_default(),
            referenced_column: row_opt_string(r, 4)?.unwrap_or_default(),
            delete_rule: row_opt_string(r, 5)?.unwrap_or_default(),
            update_rule: row_opt_string(r, 6)?.unwrap_or_default(),
        });
    }

    Ok(TableMeta {
        db: db.to_string(),
        table: table.to_string(),
        exists: true,
        table_type,
        engine,
        columns,
        primary_key,
        triggers,
        incoming_fks,
        outgoing_fks,
        indexed_columns,
        warnings: Vec::new(),
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct DatabaseEntry {
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct TableSummary {
    pub name: String,
    pub kind: String,
    #[serde(rename = "rowsEstimate")]
    pub rows_estimate: u64,
    pub bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct TableColumnView {
    pub name: String,
    #[serde(rename = "type")]
    pub col_type: String,
    pub nullable: bool,
    pub key: String,
    pub default: Option<String>,
    pub extra: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct TableIndexView {
    pub name: String,
    pub unique: bool,
    pub columns: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ForeignKeyView {
    pub name: String,
    pub columns: Vec<String>,
    #[serde(rename = "refDb")]
    pub ref_db: String,
    #[serde(rename = "refTable")]
    pub ref_table: String,
    #[serde(rename = "refColumns")]
    pub ref_columns: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReferencedByView {
    pub name: String,
    pub db: String,
    pub table: String,
    pub columns: Vec<String>,
    #[serde(rename = "refColumns")]
    pub ref_columns: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TableStructure {
    pub columns: Vec<TableColumnView>,
    pub indexes: Vec<TableIndexView>,
    #[serde(rename = "primaryKey")]
    pub primary_key: Vec<String>,
    #[serde(rename = "foreignKeys")]
    pub foreign_keys: Vec<ForeignKeyView>,
    #[serde(rename = "referencedBy")]
    pub referenced_by: Vec<ReferencedByView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SchemaTable {
    pub name: String,
    pub columns: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SchemaResponse {
    pub tables: Vec<SchemaTable>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct BrowseRowsResponse {
    pub columns: Vec<String>,
    pub types: Vec<String>,
    pub rows: Vec<Vec<JsonValue>>,
    pub next: Option<String>,
    pub pageable: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct CellResponse {
    pub value: JsonValue,
    pub bytes: usize,
    pub binary: bool,
}

pub async fn list_databases(conn: &mut Conn) -> Result<Vec<DatabaseEntry>> {
    let rows: Vec<mysql_async::Row> = conn.query("SHOW DATABASES").await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        out.push(DatabaseEntry {
            name: row_string(r, 0)?,
        });
    }
    Ok(out)
}

pub async fn list_tables(conn: &mut Conn, db: &str) -> Result<Vec<TableSummary>> {
    let rows: Vec<mysql_async::Row> = conn
        .exec(
            "SELECT TABLE_NAME,
                    TABLE_TYPE,
                    COALESCE(TABLE_ROWS, 0),
                    COALESCE(DATA_LENGTH, 0) + COALESCE(INDEX_LENGTH, 0)
             FROM INFORMATION_SCHEMA.TABLES
             WHERE TABLE_SCHEMA = ?
             ORDER BY TABLE_NAME",
            (db,),
        )
        .await?;

    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        let name = row_string(r, 0)?;
        let table_type = row_opt_string(r, 1)?.unwrap_or_default();
        let rows_estimate = row_opt_u64(r, 2)?.unwrap_or(0);
        let bytes = row_opt_u64(r, 3)?.unwrap_or(0);
        out.push(TableSummary {
            name,
            kind: if table_type.eq_ignore_ascii_case("VIEW") {
                "view".to_string()
            } else {
                "table".to_string()
            },
            rows_estimate,
            bytes,
        });
    }
    Ok(out)
}

pub async fn get_table_structure(conn: &mut Conn, db: &str, table: &str) -> Result<TableStructure> {
    let meta = fetch_table_meta(conn, db, table).await?;
    if !meta.exists {
        return Err(AppError::not_found("table_not_found", "Table not found"));
    }

    let idx_rows: Vec<mysql_async::Row> = conn
        .exec(
            "SELECT INDEX_NAME, NON_UNIQUE, COLUMN_NAME
             FROM INFORMATION_SCHEMA.STATISTICS
             WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?
             ORDER BY INDEX_NAME, SEQ_IN_INDEX",
            (db, table),
        )
        .await?;

    let mut indexes: Vec<TableIndexView> = Vec::new();
    for r in &idx_rows {
        let idx_name = row_string(r, 0)?;
        let non_unique = row_opt_i64(r, 1)?.unwrap_or(1);
        let col_name = row_string(r, 2)?;
        if let Some(last) = indexes.last_mut()
            && last.name == idx_name
        {
            last.columns.push(col_name);
        } else {
            indexes.push(TableIndexView {
                name: idx_name,
                unique: non_unique == 0,
                columns: vec![col_name],
            });
        }
    }

    let columns = meta
        .columns
        .into_iter()
        .map(|c| TableColumnView {
            name: c.name,
            col_type: c.column_type,
            nullable: c.nullable,
            key: c.key,
            default: c.default,
            extra: c.extra,
        })
        .collect();

    let fk_out_rows: Vec<mysql_async::Row> = conn
        .exec(
            "SELECT CONSTRAINT_NAME, COLUMN_NAME, REFERENCED_TABLE_SCHEMA,
                    REFERENCED_TABLE_NAME, REFERENCED_COLUMN_NAME
             FROM INFORMATION_SCHEMA.KEY_COLUMN_USAGE
             WHERE TABLE_SCHEMA = ?
               AND TABLE_NAME = ?
               AND REFERENCED_TABLE_NAME IS NOT NULL
             ORDER BY CONSTRAINT_NAME, ORDINAL_POSITION",
            (db, table),
        )
        .await?;

    let mut foreign_keys: Vec<ForeignKeyView> = Vec::new();
    for r in &fk_out_rows {
        let cname = row_string(r, 0)?;
        let col = row_string(r, 1)?;
        let ref_db = row_opt_string(r, 2)?.unwrap_or_default();
        let ref_table = row_opt_string(r, 3)?.unwrap_or_default();
        let ref_col = row_opt_string(r, 4)?.unwrap_or_default();
        if let Some(last) = foreign_keys.last_mut()
            && last.name == cname
        {
            last.columns.push(col);
            last.ref_columns.push(ref_col);
        } else {
            foreign_keys.push(ForeignKeyView {
                name: cname,
                columns: vec![col],
                ref_db,
                ref_table,
                ref_columns: vec![ref_col],
            });
        }
    }

    let fk_in_rows: Vec<mysql_async::Row> = conn
        .exec(
            "SELECT CONSTRAINT_NAME, TABLE_SCHEMA, TABLE_NAME,
                    COLUMN_NAME, REFERENCED_COLUMN_NAME
             FROM INFORMATION_SCHEMA.KEY_COLUMN_USAGE
             WHERE REFERENCED_TABLE_SCHEMA = ?
               AND REFERENCED_TABLE_NAME = ?
             ORDER BY TABLE_SCHEMA, TABLE_NAME, CONSTRAINT_NAME, ORDINAL_POSITION",
            (db, table),
        )
        .await?;

    let mut referenced_by: Vec<ReferencedByView> = Vec::new();
    for r in &fk_in_rows {
        let cname = row_string(r, 0)?;
        let child_db = row_string(r, 1)?;
        let child_table = row_string(r, 2)?;
        let child_col = row_string(r, 3)?;
        let ref_col = row_opt_string(r, 4)?.unwrap_or_default();
        if let Some(last) = referenced_by.last_mut()
            && last.name == cname
            && last.db == child_db
            && last.table == child_table
        {
            last.columns.push(child_col);
            last.ref_columns.push(ref_col);
        } else {
            referenced_by.push(ReferencedByView {
                name: cname,
                db: child_db,
                table: child_table,
                columns: vec![child_col],
                ref_columns: vec![ref_col],
            });
        }
    }

    Ok(TableStructure {
        columns,
        indexes,
        primary_key: meta.primary_key,
        foreign_keys,
        referenced_by,
    })
}

const MAX_SCHEMA_COLUMNS: usize = 10_000;

/// Fetches table and column names for SQL autocomplete in a single bounded query.
pub async fn get_db_schema(conn: &mut Conn, db: &str) -> Result<SchemaResponse> {
    let limit = (MAX_SCHEMA_COLUMNS + 1) as u64;
    let rows: Vec<mysql_async::Row> = conn
        .exec(
            "SELECT TABLE_NAME, COLUMN_NAME
             FROM INFORMATION_SCHEMA.COLUMNS
             WHERE TABLE_SCHEMA = ?
             ORDER BY TABLE_NAME, ORDINAL_POSITION
             LIMIT ?",
            (db, limit),
        )
        .await?;

    let truncated = rows.len() > MAX_SCHEMA_COLUMNS;
    let mut tables: Vec<SchemaTable> = Vec::new();
    for r in rows.iter().take(MAX_SCHEMA_COLUMNS) {
        let tname = row_string(r, 0)?;
        let cname = row_string(r, 1)?;
        if let Some(last) = tables.last_mut()
            && last.name == tname
        {
            last.columns.push(cname);
        } else {
            tables.push(SchemaTable {
                name: tname,
                columns: vec![cname],
            });
        }
    }

    Ok(SchemaResponse { tables, truncated })
}

/// Browses table rows with keyset pagination and no OFFSET.
pub async fn browse_rows(
    conn: &mut Conn,
    db: &str,
    table: &str,
    limit: usize,
    after: Option<&str>,
) -> Result<BrowseRowsResponse> {
    let meta = fetch_table_meta(conn, db, table).await?;
    if !meta.exists {
        return Err(AppError::not_found("table_not_found", "Table not found"));
    }

    let page_limit = limit.clamp(1, 500);
    let fq = quote_table(db, table);

    if meta.is_view() || meta.primary_key.is_empty() {
        let sql = format!("SELECT * FROM {fq} LIMIT {page_limit}");
        let qr = stream_query(conn, &sql, page_limit).await?;
        return Ok(BrowseRowsResponse {
            columns: qr.columns,
            types: qr.types,
            rows: qr.rows,
            next: None,
            pageable: false,
        });
    }

    let pk_quoted: Vec<String> = meta.primary_key.iter().map(|c| quote_ident(c)).collect();
    let order_by = pk_quoted
        .iter()
        .map(|c| format!("{c} ASC"))
        .collect::<Vec<_>>()
        .join(", ");

    let fetch_limit = page_limit + 1;
    let (sql, params) = if let Some(cursor) = after
        && !cursor.is_empty()
    {
        let key_vals = decode_cursor(cursor, meta.primary_key.len())?;
        let placeholders = vec!["?"; meta.primary_key.len()].join(", ");
        let where_clause = format!("({}) > ({placeholders})", pk_quoted.join(", "));
        (
            format!(
                "SELECT * FROM {fq} WHERE {where_clause} ORDER BY {order_by} LIMIT {fetch_limit}"
            ),
            Params::Positional(key_vals.iter().map(json_to_mysql_param).collect()),
        )
    } else {
        (
            format!("SELECT * FROM {fq} ORDER BY {order_by} LIMIT {fetch_limit}"),
            Params::Empty,
        )
    };

    let mut result = conn.exec_iter(sql, params).await?;
    let columns_meta: Vec<Column> = result.columns_ref().to_vec();
    let columns: Vec<String> = columns_meta
        .iter()
        .map(|c| c.name_str().into_owned())
        .collect();
    let types: Vec<String> = columns_meta
        .iter()
        .map(|c| column_kind(c).to_string())
        .collect();

    let pk_col_indices: Vec<usize> = meta
        .primary_key
        .iter()
        .filter_map(|pk| columns.iter().position(|c| c.eq_ignore_ascii_case(pk)))
        .collect();

    let mut rows = Vec::new();
    let mut last_pk_raw: Option<Vec<JsonValue>> = None;
    let mut has_more = false;

    if let Some(mut stream) = result.stream::<mysql_async::Row>().await? {
        while let Some(row_res) = stream.next().await {
            let row = row_res?;
            if rows.len() >= page_limit {
                has_more = true;
                break;
            }
            let mut vals = Vec::with_capacity(columns_meta.len());
            for (idx, col) in columns_meta.iter().enumerate() {
                let raw = row.as_ref(idx).cloned().unwrap_or(Value::NULL);
                vals.push(mysql_value_to_json(&raw, col));
            }
            if pk_col_indices.len() == meta.primary_key.len() {
                let mut key_tuple = Vec::with_capacity(pk_col_indices.len());
                for &pk_i in &pk_col_indices {
                    let raw = row.as_ref(pk_i).cloned().unwrap_or(Value::NULL);
                    key_tuple.push(raw_pk_to_cursor_json(&raw));
                }
                last_pk_raw = Some(key_tuple);
            }
            rows.push(vals);
        }
    }

    drop(result);

    let next = if has_more {
        last_pk_raw.and_then(|k| encode_cursor(&k).ok())
    } else {
        None
    };

    Ok(BrowseRowsResponse {
        columns,
        types,
        rows,
        next,
        pageable: true,
    })
}

/// Fetches the full un-truncated value of a single cell by primary key.
pub async fn fetch_cell(
    conn: &mut Conn,
    db: &str,
    table: &str,
    key_json: &str,
    column: &str,
) -> Result<CellResponse> {
    let meta = fetch_table_meta(conn, db, table).await?;
    if !meta.exists {
        return Err(AppError::not_found("table_not_found", "Table not found"));
    }
    if meta.primary_key.is_empty() {
        return Err(AppError::bad_request(
            "no_primary_key",
            "Table has no primary key",
        ));
    }
    let Some(col_meta) = meta.column(column) else {
        return Err(AppError::not_found("column_not_found", "Column not found"));
    };

    let parsed_keys: Vec<JsonValue> = serde_json::from_str(key_json)
        .map_err(|_| AppError::bad_request("invalid_key", "Key must be a JSON array"))?;
    if parsed_keys.len() != meta.primary_key.len() {
        return Err(AppError::bad_request(
            "invalid_key",
            "Key length does not match primary key",
        ));
    }

    let params: Vec<Value> = parsed_keys.iter().map(json_to_mysql_param).collect();
    let where_parts: Vec<String> = meta
        .primary_key
        .iter()
        .map(|pk| format!("{} = ?", quote_ident(pk)))
        .collect();

    let sql = format!(
        "SELECT {} FROM {} WHERE {} LIMIT 1",
        quote_ident(&col_meta.name),
        quote_table(db, table),
        where_parts.join(" AND ")
    );

    let row_opt: Option<mysql_async::Row> =
        conn.exec_first(sql, Params::Positional(params)).await?;
    let Some(row) = row_opt else {
        return Err(AppError::not_found("row_not_found", "Row not found"));
    };

    let col = row
        .columns_ref()
        .first()
        .ok_or_else(|| AppError::internal("db_error", "Missing column metadata"))?;
    let raw = row.as_ref(0).cloned().unwrap_or(Value::NULL);

    match raw {
        Value::NULL => Ok(CellResponse {
            value: JsonValue::Null,
            bytes: 0,
            binary: false,
        }),
        Value::Bytes(bytes) => {
            let is_bin = is_binary_col(col) || std::str::from_utf8(&bytes).is_err();
            let len = bytes.len();
            if is_bin {
                let mut hex = String::with_capacity(len * 2);
                for b in &bytes {
                    use std::fmt::Write;
                    let _ = write!(&mut hex, "{b:02x}");
                }
                Ok(CellResponse {
                    value: JsonValue::String(hex),
                    bytes: len,
                    binary: true,
                })
            } else {
                let s = String::from_utf8_lossy(&bytes).into_owned();
                Ok(CellResponse {
                    value: JsonValue::String(s),
                    bytes: len,
                    binary: false,
                })
            }
        }
        other => {
            let v = mysql_value_to_json(&other, col);
            let len = v.to_string().len();
            Ok(CellResponse {
                value: v,
                bytes: len,
                binary: false,
            })
        }
    }
}

fn is_binary_col(col: &Column) -> bool {
    if matches!(col.column_type(), ColumnType::MYSQL_TYPE_JSON) {
        return false;
    }
    matches!(
        col.column_type(),
        ColumnType::MYSQL_TYPE_BIT | ColumnType::MYSQL_TYPE_GEOMETRY
    ) || (col.character_set() == 63 && col.flags().contains(ColumnFlags::BINARY_FLAG))
}

pub(crate) fn raw_pk_to_cursor_json(val: &Value) -> JsonValue {
    match val {
        Value::NULL => JsonValue::Null,
        Value::Int(v) => JsonValue::String(v.to_string()),
        Value::UInt(v) => JsonValue::String(v.to_string()),
        Value::Float(v) => JsonValue::String(v.to_string()),
        Value::Double(v) => JsonValue::String(v.to_string()),
        // Lossy text would move the cursor of a binary key and silently skip rows
        Value::Bytes(b) => match std::str::from_utf8(b) {
            Ok(text) => JsonValue::String(text.to_string()),
            Err(_) => serde_json::json!({ "hex": bytes_to_hex(b) }),
        },
        Value::Date(y, m, d, h, min, s, us) => {
            if *us > 0 {
                JsonValue::String(format!(
                    "{y:04}-{m:02}-{d:02} {h:02}:{min:02}:{s:02}.{us:06}"
                ))
            } else {
                JsonValue::String(format!("{y:04}-{m:02}-{d:02} {h:02}:{min:02}:{s:02}"))
            }
        }
        Value::Time(neg, days, h, m, s, us) => {
            let total_h = u64::from(*days) * 24 + u64::from(*h);
            let sign = if *neg { "-" } else { "" };
            JsonValue::String(format!("{sign}{total_h:02}:{m:02}:{s:02}.{us:06}"))
        }
    }
}

pub(crate) fn bytes_to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub(crate) fn encode_cursor(keys: &[JsonValue]) -> Result<String> {
    let raw =
        serde_json::to_vec(keys).map_err(|e| AppError::internal("cursor_error", e.to_string()))?;
    Ok(bytes_to_hex(&raw))
}

pub(crate) fn decode_cursor(cursor: &str, expected_len: usize) -> Result<Vec<JsonValue>> {
    let bytes = decode_hex(cursor)
        .ok_or_else(|| AppError::bad_request("invalid_cursor", "Malformed cursor"))?;
    let arr: Vec<JsonValue> = serde_json::from_slice(&bytes)
        .map_err(|_| AppError::bad_request("invalid_cursor", "Malformed cursor"))?;
    if arr.len() != expected_len {
        return Err(AppError::bad_request(
            "invalid_cursor",
            "Cursor length does not match active sort order",
        ));
    }
    Ok(arr)
}

pub(crate) fn json_to_mysql_param(v: &JsonValue) -> Value {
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
        other => {
            let hex = other
                .get("hex")
                .and_then(JsonValue::as_str)
                .and_then(decode_hex);
            Value::Bytes(hex.unwrap_or_else(|| other.to_string().into_bytes()))
        }
    }
}
