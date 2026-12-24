pub mod meta;
pub mod query;
pub mod tls;

use self::tls::{TlsConfig, TlsMode};
use crate::error::{AppError, Result, SecretString};
use futures_util::StreamExt;
use mysql_async::consts::{ColumnFlags, ColumnType};
use mysql_async::prelude::*;
use mysql_async::{Column, Conn, Opts, OptsBuilder, Pool, PoolConstraints, PoolOpts, Value};
use serde::Serialize;
use serde_json::{Value as JsonValue, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const MAX_POOL_CONNS: usize = 3;
const CELL_PREVIEW_LIMIT: usize = 1024;
const BINARY_CHARSET_ID: u16 = 63;

#[derive(Debug, Clone)]
pub struct ConnectConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: SecretString,
    pub database: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SessionInfo {
    pub server: String,
    pub version: String,
    pub user: String,
    #[serde(rename = "readOnly")]
    pub read_only: bool,
    #[serde(rename = "undoReady")]
    pub undo_ready: bool,
    #[serde(rename = "undoReason", skip_serializing_if = "Option::is_none")]
    pub undo_reason: Option<String>,
    #[serde(
        rename = "otherDatabasesHidden",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub other_databases_hidden: bool,
    pub encrypted: bool,
    /// The address typed in is not this machine.
    pub remote: bool,
}

#[derive(Clone)]
pub struct DbSession {
    pool: Pool,
    info: SessionInfo,
    session_id: String,
    stores_warnings: bool,
    running: Arc<Mutex<HashMap<(String, String), u32>>>,
    opts: Opts,
    cancel_slot: Arc<tokio::sync::Mutex<()>>,
}

/// Owns the connection of a cancellable query. If the browser leaves midway, dropping this
/// stops the query on the server, and only then lets the connection go.
pub struct RunningQuery {
    session: DbSession,
    key: Option<(String, String)>,
    conn: Option<Conn>,
    finished: bool,
}

impl RunningQuery {
    pub fn conn(&mut self) -> Result<&mut Conn> {
        self.conn
            .as_mut()
            .ok_or_else(|| AppError::internal("db_error", "Connection is gone"))
    }

    pub fn finish(mut self) {
        self.finished = true;
    }
}

impl Drop for RunningQuery {
    fn drop(&mut self) {
        let Some(conn) = self.conn.take() else {
            return;
        };
        let id = conn.id();
        if let Some(key) = self.key.take()
            && let Ok(mut running) = self.session.running.lock()
            && running.get(&key) == Some(&id)
        {
            running.remove(&key);
        }
        if !self.finished
            && let Ok(rt) = tokio::runtime::Handle::try_current()
        {
            let session = self.session.clone();
            rt.spawn(async move {
                let _ = session.kill_query(|| Some(id)).await;
                drop(conn);
            });
        }
    }
}

impl DbSession {
    pub async fn connect(cfg: ConnectConfig) -> Result<Self> {
        Self::connect_with(cfg, &TlsConfig::default()).await
    }

    pub async fn connect_with(cfg: ConnectConfig, tls: &TlsConfig) -> Result<Self> {
        let constraints = PoolConstraints::new(0, MAX_POOL_CONNS)
            .ok_or_else(|| AppError::internal("pool_config", "Invalid pool constraints"))?;
        let pool_opts = PoolOpts::default()
            .with_constraints(constraints)
            .with_reset_connection(true);

        let mut opts = OptsBuilder::default()
            .ip_or_hostname(cfg.host.clone())
            .tcp_port(cfg.port)
            .user(Some(cfg.user.clone()))
            .pass(Some(cfg.password.expose().to_string()))
            .client_found_rows(true)
            // The driver would try the server's socket path on this machine, even for a remote
            // server, and could end up in a different local database
            .prefer_socket(false)
            .pool_opts(pool_opts);

        if let Some(db) = cfg.database.as_deref()
            && !db.is_empty()
        {
            opts = opts.db_name(Some(db.to_string()));
        }

        let plain = opts.clone();
        let mut opts = Opts::from(opts.ssl_opts(tls.ssl_opts()));
        let mut pool = Pool::new(opts.clone());
        let mut conn = match pool.get_conn().await {
            // Only a server that says it has no TLS gets a plain connection, never a failed handshake
            Err(err) if tls.mode == TlsMode::Preferred && tls::server_has_no_tls(&err) => {
                opts = Opts::from(plain);
                pool = Pool::new(opts.clone());
                pool.get_conn().await
            }
            other => other,
        }
        .map_err(|err| tls::connect_error(err, tls.mode))?;

        let row: mysql_async::Row = conn
            .query_first("SELECT VERSION(), USER()")
            .await?
            .ok_or_else(|| AppError::internal("db_error", "Failed to read server version"))?;
        let version = row_string(&row, 0)?;
        let actor = row_string(&row, 1)?;

        let cipher: Option<mysql_async::Row> = conn
            .query_first("SHOW SESSION STATUS LIKE 'Ssl_cipher'")
            .await?;
        let encrypted = match cipher {
            Some(r) => row_opt_string(&r, 1)?.is_some_and(|c| !c.is_empty()),
            None => false,
        };

        let server = if version.to_ascii_lowercase().contains("mariadb") {
            "MariaDB".to_string()
        } else {
            "MySQL".to_string()
        };

        let read_only = meta::detect_read_only(&mut conn).await?;
        let (undo_ready, undo_reason, stores_warnings) = if read_only {
            (false, Some("no_privilege".to_string()), false)
        } else {
            meta::ensure_side_db(&mut conn).await
        };

        let other_databases_hidden = undo_ready && meta::other_databases_hidden(&mut conn).await;

        drop(conn);

        let info = SessionInfo {
            server,
            version,
            user: actor,
            read_only,
            undo_ready,
            undo_reason,
            other_databases_hidden,
            encrypted,
            remote: !is_loopback_host(&cfg.host),
        };

        let session_id = random_hex_id()?;

        Ok(Self {
            pool,
            info,
            session_id,
            stores_warnings,
            running: Arc::new(Mutex::new(HashMap::new())),
            opts,
            cancel_slot: Arc::default(),
        })
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn info(&self) -> &SessionInfo {
        &self.info
    }

    /// False when an older history table could not get its warnings column.
    pub fn stores_warnings(&self) -> bool {
        self.stores_warnings
    }

    pub fn is_read_only(&self) -> bool {
        self.info.read_only
    }

    pub fn actor(&self) -> &str {
        &self.info.user
    }

    pub async fn get_conn(&self) -> Result<Conn> {
        self.pool.get_conn().await.map_err(AppError::from_mysql)
    }

    pub async fn get_conn_for_db(&self, db: &str) -> Result<Conn> {
        let mut conn = self.get_conn().await?;
        let sql = format!("USE {}", quote_ident(db));
        conn.query_drop(sql).await?;
        Ok(conn)
    }

    /// Current server clock as plain text. None when no connection frees up quickly.
    pub async fn server_now(&self) -> Option<String> {
        let read = async {
            let mut conn = self.get_conn().await.ok()?;
            conn.query_first::<String, _>("SELECT DATE_FORMAT(NOW(), '%Y-%m-%d %H:%i:%s')")
                .await
                .ok()?
        };
        tokio::time::timeout(Duration::from_secs(2), read)
            .await
            .ok()
            .flatten()
    }

    pub async fn disconnect(self) -> Result<()> {
        self.pool.disconnect().await.map_err(AppError::from_mysql)
    }

    /// Takes over a connection for one query and lists it under `key` for /cancel.
    pub fn track(&self, conn: Conn, key: Option<(&str, &str)>) -> RunningQuery {
        let key = key.map(|(a, b)| (a.to_string(), b.to_string()));
        if let Some(k) = key.clone()
            && let Ok(mut running) = self.running.lock()
        {
            running.insert(k, conn.id());
        }
        RunningQuery {
            session: self.clone(),
            key,
            conn: Some(conn),
            finished: false,
        }
    }

    pub async fn cancel_query(&self, plan_id: &str, statement_id: &str) -> Result<bool> {
        let key = (plan_id.to_string(), statement_id.to_string());
        let find = || self.running.lock().ok().and_then(|r| r.get(&key).copied());
        if find().is_none() {
            return Ok(false);
        }
        self.kill_query(find).await
    }

    /// Kills through one short connection outside the pool, which may be full of the queries to stop.
    /// The target is looked up last, so a query that ended meanwhile is not mistaken for a new one.
    async fn kill_query(&self, target: impl FnOnce() -> Option<u32>) -> Result<bool> {
        let _slot = self.cancel_slot.lock().await;
        let mut conn = tokio::time::timeout(Duration::from_secs(5), Conn::new(self.opts.clone()))
            .await
            .map_err(|_| AppError::internal("db_error", "Cancel connection timed out"))??;
        let killed = match target() {
            Some(id) => conn.query_drop(format!("KILL QUERY {id}")).await.is_ok(),
            None => false,
        };
        let _ = conn.disconnect().await;
        Ok(killed)
    }
}

fn is_loopback_host(host: &str) -> bool {
    let host = host.trim();
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.to_canonical().is_loopback())
}

/// Quotes a MySQL identifier by doubling internal backticks.
pub fn quote_ident(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 2);
    out.push('`');
    for ch in name.chars() {
        if ch == '`' {
            out.push('`');
        }
        out.push(ch);
    }
    out.push('`');
    out
}

pub fn quote_table(db: &str, table: &str) -> String {
    format!("{}.{}", quote_ident(db), quote_ident(table))
}

#[derive(Debug, Clone, Serialize)]
pub struct QueryRows {
    pub columns: Vec<String>,
    pub types: Vec<String>,
    pub rows: Vec<Vec<JsonValue>>,
    pub truncated: bool,
}

/// Streams a read query and stops after max_rows to bound memory use.
pub async fn stream_query(conn: &mut Conn, sql: &str, max_rows: usize) -> Result<QueryRows> {
    let mut result = conn.query_iter(sql).await?;
    let columns_meta: Vec<Column> = result.columns_ref().to_vec();
    let columns: Vec<String> = columns_meta
        .iter()
        .map(|c| c.name_str().into_owned())
        .collect();
    let types: Vec<String> = columns_meta
        .iter()
        .map(|c| column_kind(c).to_string())
        .collect();

    let mut rows = Vec::new();
    let mut truncated = false;

    if let Some(mut stream) = result.stream::<mysql_async::Row>().await? {
        while let Some(row_res) = stream.next().await {
            let row = row_res?;
            if rows.len() >= max_rows {
                truncated = true;
                break;
            }
            let mut vals = Vec::with_capacity(columns_meta.len());
            for (idx, col) in columns_meta.iter().enumerate() {
                let raw = row.as_ref(idx).cloned().unwrap_or(Value::NULL);
                vals.push(mysql_value_to_json(&raw, col));
            }
            rows.push(vals);
        }
    }

    drop(result);
    Ok(QueryRows {
        columns,
        types,
        rows,
        truncated,
    })
}

/// Maps a MySQL column type to the simplified UI type tag.
pub fn column_kind(col: &Column) -> &'static str {
    match col.column_type() {
        ColumnType::MYSQL_TYPE_JSON => "json",
        ColumnType::MYSQL_TYPE_TINY
        | ColumnType::MYSQL_TYPE_SHORT
        | ColumnType::MYSQL_TYPE_LONG
        | ColumnType::MYSQL_TYPE_LONGLONG
        | ColumnType::MYSQL_TYPE_INT24
        | ColumnType::MYSQL_TYPE_FLOAT
        | ColumnType::MYSQL_TYPE_DOUBLE
        | ColumnType::MYSQL_TYPE_DECIMAL
        | ColumnType::MYSQL_TYPE_NEWDECIMAL
        | ColumnType::MYSQL_TYPE_YEAR => "number",
        ColumnType::MYSQL_TYPE_DATE
        | ColumnType::MYSQL_TYPE_NEWDATE
        | ColumnType::MYSQL_TYPE_DATETIME
        | ColumnType::MYSQL_TYPE_DATETIME2
        | ColumnType::MYSQL_TYPE_TIMESTAMP
        | ColumnType::MYSQL_TYPE_TIMESTAMP2
        | ColumnType::MYSQL_TYPE_TIME
        | ColumnType::MYSQL_TYPE_TIME2 => "date",
        _ if is_binary_column(col) => "binary",
        _ => "text",
    }
}

pub fn mysql_value_to_json(val: &Value, col: &Column) -> JsonValue {
    match val {
        Value::NULL => JsonValue::Null,
        // Return all numeric values as strings so JSON preserves exact precision
        Value::Int(v) => JsonValue::String(v.to_string()),
        Value::UInt(v) => JsonValue::String(v.to_string()),
        Value::Float(v) => JsonValue::String(v.to_string()),
        Value::Double(v) => JsonValue::String(v.to_string()),
        Value::Date(y, m, d, h, min, s, us) => {
            JsonValue::String(format_mysql_date(col, *y, *m, *d, *h, *min, *s, *us))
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
        Value::Bytes(bytes) => format_bytes_value(bytes, col),
    }
}

fn is_binary_column(col: &Column) -> bool {
    match col.column_type() {
        ColumnType::MYSQL_TYPE_JSON => false,
        ColumnType::MYSQL_TYPE_BIT | ColumnType::MYSQL_TYPE_GEOMETRY => true,
        ColumnType::MYSQL_TYPE_TINY_BLOB
        | ColumnType::MYSQL_TYPE_MEDIUM_BLOB
        | ColumnType::MYSQL_TYPE_LONG_BLOB
        | ColumnType::MYSQL_TYPE_BLOB
        | ColumnType::MYSQL_TYPE_VAR_STRING
        | ColumnType::MYSQL_TYPE_STRING
        | ColumnType::MYSQL_TYPE_VARCHAR => {
            col.character_set() == BINARY_CHARSET_ID
                && col.flags().contains(ColumnFlags::BINARY_FLAG)
        }
        _ => false,
    }
}

fn is_numeric_string_column(col: &Column) -> bool {
    matches!(
        col.column_type(),
        ColumnType::MYSQL_TYPE_DECIMAL | ColumnType::MYSQL_TYPE_NEWDECIMAL
    )
}

fn format_bytes_value(bytes: &[u8], col: &Column) -> JsonValue {
    if is_numeric_string_column(col) {
        return JsonValue::String(String::from_utf8_lossy(bytes).into_owned());
    }

    if matches!(
        col.column_type(),
        ColumnType::MYSQL_TYPE_TIMESTAMP
            | ColumnType::MYSQL_TYPE_TIMESTAMP2
            | ColumnType::MYSQL_TYPE_DATETIME
            | ColumnType::MYSQL_TYPE_DATETIME2
            | ColumnType::MYSQL_TYPE_DATE
            | ColumnType::MYSQL_TYPE_NEWDATE
            | ColumnType::MYSQL_TYPE_TIME
            | ColumnType::MYSQL_TYPE_TIME2
    ) {
        return JsonValue::String(String::from_utf8_lossy(bytes).into_owned());
    }

    if is_binary_column(col) {
        let preview_len = bytes.len().min(64);
        let mut hex = String::with_capacity(preview_len * 2);
        for b in &bytes[..preview_len] {
            use std::fmt::Write;
            let _ = write!(&mut hex, "{b:02x}");
        }
        return json!({
            "preview": hex,
            "bytes": bytes.len(),
            "binary": true
        });
    }

    match std::str::from_utf8(bytes) {
        Ok(text) => {
            if bytes.len() > CELL_PREVIEW_LIMIT {
                let mut end = CELL_PREVIEW_LIMIT.min(text.len());
                while end > 0 && !text.is_char_boundary(end) {
                    end -= 1;
                }
                json!({
                    "preview": &text[..end],
                    "bytes": bytes.len(),
                    "binary": false
                })
            } else {
                JsonValue::String(text.to_string())
            }
        }
        Err(_) => {
            let preview_len = bytes.len().min(64);
            let mut hex = String::with_capacity(preview_len * 2);
            for b in &bytes[..preview_len] {
                use std::fmt::Write;
                let _ = write!(&mut hex, "{b:02x}");
            }
            json!({
                "preview": hex,
                "bytes": bytes.len(),
                "binary": true
            })
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn format_mysql_date(col: &Column, y: u16, m: u8, d: u8, h: u8, min: u8, s: u8, us: u32) -> String {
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

/// Generates a random 16-byte lowercase hex identifier using OS entropy.
pub fn random_hex_id() -> Result<String> {
    let mut buf = [0u8; 16];
    getrandom::fill(&mut buf)
        .map_err(|_| AppError::internal("rng_error", "Failed to generate random identifier"))?;
    let mut out = String::with_capacity(32);
    for b in buf {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

/// Decodes hex text, returning None for any malformed input.
pub fn decode_hex(s: &str) -> Option<Vec<u8>> {
    // Checking digits first also keeps the slicing below on char boundaries
    if !s.len().is_multiple_of(2) || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

/// Decodes a required text column without panicking on unexpected wire types.
pub fn row_string(row: &mysql_async::Row, idx: usize) -> Result<String> {
    row_opt_string(row, idx)?
        .ok_or_else(|| AppError::internal("db_decode", format!("Unexpected NULL at column {idx}")))
}

/// Decodes an optional text column without panicking on unexpected wire types.
pub fn row_opt_string(row: &mysql_async::Row, idx: usize) -> Result<Option<String>> {
    match row.as_ref(idx) {
        None | Some(Value::NULL) => Ok(None),
        Some(Value::Bytes(b)) => Ok(Some(String::from_utf8_lossy(b).into_owned())),
        Some(Value::Int(v)) => Ok(Some(v.to_string())),
        Some(Value::UInt(v)) => Ok(Some(v.to_string())),
        Some(Value::Float(v)) => Ok(Some(v.to_string())),
        Some(Value::Double(v)) => Ok(Some(v.to_string())),
        Some(other) => Err(AppError::internal(
            "db_decode",
            format!("Cannot decode column {idx} as string: {other:?}"),
        )),
    }
}

/// Decodes an optional unsigned integer without panicking on string or signed wire values.
pub fn row_opt_u64(row: &mysql_async::Row, idx: usize) -> Result<Option<u64>> {
    match row.as_ref(idx) {
        None | Some(Value::NULL) => Ok(None),
        Some(Value::UInt(v)) => Ok(Some(*v)),
        Some(Value::Int(v)) => u64::try_from(*v)
            .map(Some)
            .map_err(|_| AppError::internal("db_decode", format!("Negative u64 at column {idx}"))),
        Some(Value::Bytes(b)) => {
            let s = std::str::from_utf8(b)
                .map_err(|_| {
                    AppError::internal("db_decode", format!("Invalid UTF-8 at column {idx}"))
                })?
                .trim();
            s.parse::<u64>().map(Some).map_err(|_| {
                AppError::internal("db_decode", format!("Invalid u64 at column {idx}: {s}"))
            })
        }
        Some(other) => Err(AppError::internal(
            "db_decode",
            format!("Cannot decode column {idx} as u64: {other:?}"),
        )),
    }
}

/// Decodes an optional signed integer without panicking.
pub fn row_opt_i64(row: &mysql_async::Row, idx: usize) -> Result<Option<i64>> {
    match row.as_ref(idx) {
        None | Some(Value::NULL) => Ok(None),
        Some(Value::Int(v)) => Ok(Some(*v)),
        Some(Value::UInt(v)) => i64::try_from(*v)
            .map(Some)
            .map_err(|_| AppError::internal("db_decode", format!("Overflow i64 at column {idx}"))),
        Some(Value::Bytes(b)) => {
            let s = std::str::from_utf8(b)
                .map_err(|_| {
                    AppError::internal("db_decode", format!("Invalid UTF-8 at column {idx}"))
                })?
                .trim();
            s.parse::<i64>().map(Some).map_err(|_| {
                AppError::internal("db_decode", format!("Invalid i64 at column {idx}: {s}"))
            })
        }
        Some(other) => Err(AppError::internal(
            "db_decode",
            format!("Cannot decode column {idx} as i64: {other:?}"),
        )),
    }
}

/// Decodes a MySQL or MariaDB boolean system variable (0, 1, ON, OFF) without panicking.
pub fn row_bool_flag(row: &mysql_async::Row, idx: usize) -> Result<bool> {
    match row.as_ref(idx) {
        None | Some(Value::NULL) => Ok(false),
        Some(Value::Int(v)) => Ok(*v != 0),
        Some(Value::UInt(v)) => Ok(*v != 0),
        Some(Value::Bytes(b)) => {
            let s = String::from_utf8_lossy(b);
            let t = s.trim();
            Ok(t.eq_ignore_ascii_case("ON") || t.eq_ignore_ascii_case("TRUE") || t == "1")
        }
        Some(other) => Err(AppError::internal(
            "db_decode",
            format!("Cannot decode column {idx} as boolean flag: {other:?}"),
        )),
    }
}

pub fn row_opt_string_by_name(row: &mysql_async::Row, name: &str) -> Result<Option<String>> {
    let Some(idx) = row
        .columns_ref()
        .iter()
        .position(|c| c.name_str().eq_ignore_ascii_case(name))
    else {
        return Ok(None);
    };
    row_opt_string(row, idx)
}

pub fn row_opt_u64_by_name(row: &mysql_async::Row, name: &str) -> Result<Option<u64>> {
    let Some(idx) = row
        .columns_ref()
        .iter()
        .position(|c| c.name_str().eq_ignore_ascii_case(name))
    else {
        return Ok(None);
    };
    row_opt_u64(row, idx)
}
