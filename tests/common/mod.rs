#![allow(dead_code)]

use mysql_async::prelude::*;
use mysql_async::{Conn, OptsBuilder, Row, Value};
use serde_json::{Map, Value as JsonValue, json};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use whoopsql::db::{ConnectConfig, DbSession, quote_ident, quote_table};
use whoopsql::error::SecretString;
use whoopsql::http::{AppState, build_router};
use whoopsql::undo::exec::{RunRequest, RunResponse, run_planned_statement};
use whoopsql::undo::plan::{PlanResponse, PlanStore, plan_sql};

pub const TEST_HOST: &str = "127.0.0.1";

/// Only the two throwaway servers are accepted, because tests drop whole databases.
pub fn test_port() -> u16 {
    let port = std::env::var("WHOOPSQL_TEST_PORT").unwrap_or_else(|_| "3397".to_string());
    match port.as_str() {
        "3397" => 3397,
        "3398" => 3398,
        other => panic!("WHOOPSQL_TEST_PORT must be 3397 or 3398, got {other}"),
    }
}

pub const OTHER_DB: &str = "wtest_other_db";

/// Database picked at connect time: the test database, none, or an unrelated one.
pub async fn session_db(db: &str) -> Option<String> {
    match std::env::var("WHOOPSQL_TEST_SESSION_DB").as_deref() {
        Err(_) => Some(db.to_string()),
        Ok("none") => None,
        Ok("other") => {
            let mut conn = raw_conn(None).await;
            conn.query_drop(format!("CREATE DATABASE IF NOT EXISTS {OTHER_DB}"))
                .await
                .expect("create unrelated db");
            Some(OTHER_DB.to_string())
        }
        Ok(mode) => panic!("unknown WHOOPSQL_TEST_SESSION_DB: {mode}"),
    }
}

/// Reruns this whole test file without a selected database and with an unrelated one selected.
#[test]
fn session_db_modes() {
    let mut failures = String::new();
    for mode in ["none", "other"] {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--test-threads=1", "--skip", "session_db_modes"])
            .env("WHOOPSQL_TEST_SESSION_DB", mode)
            .output()
            .expect("rerun test file");
        if !out.status.success() {
            failures.push_str(&format!(
                "\n===== session database: {mode} =====\n{}",
                String::from_utf8_lossy(&out.stdout)
            ));
        }
    }
    assert!(failures.is_empty(), "{failures}");
}

/// The server is shared, so its time zone is restored even when an assertion fails.
pub async fn restoring_time_zone(check: impl Future<Output = ()> + Send + 'static) {
    let outcome = tokio::spawn(check).await;
    let mut admin = raw_conn(None).await;
    admin
        .query_drop("SET GLOBAL time_zone = 'SYSTEM'")
        .await
        .unwrap();
    outcome.unwrap();
}

pub type TableSnapshot = Vec<Vec<Option<Vec<u8>>>>;

pub async fn raw_conn(db: Option<&str>) -> Conn {
    let mut opts = OptsBuilder::default()
        .ip_or_hostname(TEST_HOST)
        .tcp_port(test_port())
        .user(Some("root"))
        .pass(Some(""))
        // The driver would otherwise move to the server's socket path on this machine
        .prefer_socket(false);
    if let Some(name) = db {
        opts = opts.db_name(Some(name));
    }
    Conn::new(opts)
        .await
        .unwrap_or_else(|e| panic!("connect to test DB on port {}: {e}", test_port()))
}

pub async fn connect_root(db: Option<&str>) -> DbSession {
    DbSession::connect(ConnectConfig {
        host: TEST_HOST.to_string(),
        port: test_port(),
        user: "root".to_string(),
        password: SecretString::new(String::new()),
        database: db.map(ToString::to_string),
    })
    .await
    .unwrap_or_else(|e| panic!("DbSession::connect on port {} failed: {e}", test_port()))
}

pub async fn reset_env(db: &str) -> (DbSession, PlanStore) {
    let mut conn = raw_conn(None).await;
    conn.query_drop("DROP DATABASE IF EXISTS `_whoopsql`")
        .await
        .expect("drop _whoopsql");
    conn.query_drop(format!("DROP DATABASE IF EXISTS {}", quote_ident(db)))
        .await
        .expect("drop test db");
    conn.query_drop(format!(
        "CREATE DATABASE {} CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci",
        quote_ident(db)
    ))
    .await
    .expect("create test db");
    drop(conn);

    let session = connect_root(session_db(db).await.as_deref()).await;
    assert!(
        session.info().undo_ready,
        "undo must be ready for root: {:?}",
        session.info().undo_reason
    );
    (session, PlanStore::new())
}

pub async fn exec_raw(db: &str, sql: &str) {
    let mut conn = raw_conn(Some(db)).await;
    conn.query_drop(sql)
        .await
        .unwrap_or_else(|e| panic!("raw SQL failed:\n{sql}\nerr: {e}"));
}

/// Captures exact wire bytes for every cell of every row using text protocol.
pub async fn snapshot_table(db: &str, table: &str) -> TableSnapshot {
    let mut conn = raw_conn(Some(db)).await;
    let sql = format!("SELECT * FROM {}", quote_table(db, table));
    let rows: Vec<Row> = conn
        .query(sql)
        .await
        .unwrap_or_else(|e| panic!("snapshot failed for {db}.{table}: {e}"));

    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let mut cells = Vec::with_capacity(row.len());
        for i in 0..row.len() {
            let val = match row.as_ref(i) {
                Some(Value::NULL) | None => None,
                Some(Value::Bytes(b)) => Some(b.clone()),
                Some(other) => Some(format!("{other:?}").into_bytes()),
            };
            cells.push(val);
        }
        out.push(cells);
    }
    // Sort rows by raw bytes so comparison is collation-independent
    out.sort();
    out
}

pub async fn plan_one(session: &DbSession, store: &PlanStore, db: &str, sql: &str) -> PlanResponse {
    let resp = plan_sql(session, store, Some(db), sql)
        .await
        .unwrap_or_else(|e| panic!("plan_sql failed for `{sql}`: {e}"));
    assert_eq!(resp.statements.len(), 1, "expected 1 statement for `{sql}`");
    resp
}

pub async fn run_undoable(
    session: &DbSession,
    store: &PlanStore,
    db: &str,
    sql: &str,
) -> (String, RunResponse) {
    let plan = plan_one(session, store, db, sql).await;
    let stmt = &plan.statements[0];
    assert!(
        stmt.undoable,
        "expected undoable=true for `{sql}`, got reason={:?}",
        stmt.reason
    );
    let resp = run_planned_statement(
        session,
        store,
        &RunRequest {
            plan_id: plan.plan_id,
            statement_id: stmt.id.clone(),
            with_undo: true,
            accepted: true,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("run_planned_statement failed for `{sql}`: {e}"));
    let change_id = resp
        .change_id
        .clone()
        .unwrap_or_else(|| panic!("expected changeId for `{sql}`"));
    (change_id, resp)
}

pub async fn table_exists(db: &str, table: &str) -> bool {
    let mut conn = raw_conn(None).await;
    let count: u64 = conn
        .exec_first(
            "SELECT COUNT(*) FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_SCHEMA = ? AND \
             TABLE_NAME = ?",
            (db, table),
        )
        .await
        .expect("check table exists")
        .unwrap_or(0);
    count > 0
}

pub struct HttpResp {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl HttpResp {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn json(&self) -> JsonValue {
        serde_json::from_str(&self.body)
            .unwrap_or_else(|e| panic!("invalid JSON ({e}): {}", self.body))
    }
}

pub async fn send_http(
    port: u16,
    method: &str,
    path: &str,
    host: Option<&str>,
    cookie: Option<&str>,
    csrf: bool,
    body: Option<&str>,
) -> HttpResp {
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect to local test http server");

    let body_str = body.unwrap_or("");
    let mut req = format!("{method} {path} HTTP/1.1\r\nConnection: close\r\n");
    if let Some(h) = host {
        req.push_str(&format!("Host: {h}\r\n"));
    }
    if let Some(c) = cookie {
        req.push_str(&format!("Cookie: {c}\r\n"));
    }
    if csrf {
        req.push_str("X-Whoopsql: 1\r\n");
    }
    if body.is_some() {
        req.push_str("Content-Type: application/json\r\n");
        req.push_str(&format!("Content-Length: {}\r\n", body_str.len()));
    }
    req.push_str("\r\n");
    req.push_str(body_str);

    stream.write_all(req.as_bytes()).await.unwrap();
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await.unwrap();
    let text = String::from_utf8_lossy(&raw).to_string();

    let (head, resp_body) = text
        .split_once("\r\n\r\n")
        .unwrap_or_else(|| panic!("malformed HTTP response: {text}"));
    let mut lines = head.lines();
    let status: u16 = lines
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();

    let mut headers = Vec::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    let chunked = headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("transfer-encoding") && v.eq_ignore_ascii_case("chunked")
    });
    let body = if chunked {
        let start = raw.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        String::from_utf8_lossy(&join_chunks(&raw[start..])).into_owned()
    } else {
        resp_body.to_string()
    };
    HttpResp {
        status,
        headers,
        body,
    }
}

/// Joins HTTP chunks, stopping early when the server aborted the stream.
fn join_chunks(mut rest: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(eol) = rest.windows(2).position(|w| w == b"\r\n") {
        let size = std::str::from_utf8(&rest[..eol]).ok();
        let size = size
            .and_then(|t| usize::from_str_radix(t.trim(), 16).ok())
            .expect("chunk size");
        let data = &rest[eol + 2..];
        if size == 0 || data.len() < size + 2 {
            break;
        }
        out.extend_from_slice(&data[..size]);
        rest = &data[size + 2..];
    }
    out
}

pub async fn spawn_server(state: Arc<AppState>) -> (u16, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = build_router(state);
    let handle = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    (port, handle)
}

pub struct Rng(pub u64);

impl Rng {
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub fn range(&mut self, n: usize) -> usize {
        (self.next_u64() as usize) % n
    }
}

pub fn jmap(pairs: &[(&str, JsonValue)]) -> Map<String, JsonValue> {
    let mut m = Map::new();
    for (k, v) in pairs {
        m.insert((*k).to_string(), v.clone());
    }
    m
}

pub const TOKEN: &str = "test_token_0123456789";

/// A logged in and connected browser session with its own WhoopSQL server.
pub struct Api {
    pub port: u16,
    pub host: String,
    pub cookie: String,
    pub server: tokio::task::JoinHandle<()>,
}

impl Drop for Api {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Api {
    pub async fn connect(db: &str) -> Self {
        Self::connect_as(session_db(db).await, "root", "").await
    }

    pub async fn connect_as(database: Option<String>, user: &str, password: &str) -> Self {
        let (port, server) = spawn_server(Arc::new(AppState::new(TOKEN.to_string()))).await;
        let host = format!("127.0.0.1:{port}");
        let r = send_http(
            port,
            "GET",
            &format!("/?token={TOKEN}"),
            Some(&host),
            None,
            false,
            None,
        )
        .await;
        let cookie = r
            .header("set-cookie")
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let api = Self {
            port,
            host,
            cookie,
            server,
        };
        let r = api
            .post(
                "/api/connect",
                json!({
                    "host": TEST_HOST, "port": test_port(), "user": user, "password": password,
                    "database": database
                }),
            )
            .await;
        assert_eq!(r.status, 200, "{}", r.body);
        api
    }

    pub async fn get(&self, path: &str) -> HttpResp {
        send_http(
            self.port,
            "GET",
            path,
            Some(&self.host),
            Some(&self.cookie),
            false,
            None,
        )
        .await
    }

    pub async fn post(&self, path: &str, body: JsonValue) -> HttpResp {
        let body = body.to_string();
        send_http(
            self.port,
            "POST",
            path,
            Some(&self.host),
            Some(&self.cookie),
            true,
            Some(&body),
        )
        .await
    }

    pub async fn plan(&self, db: &str, sql: &str, with_undo: bool) -> JsonValue {
        let r = self.post("/api/plan", json!({"db": db, "sql": sql})).await;
        assert_eq!(r.status, 200, "{sql}: {}", r.body);
        let p = r.json();
        json!({
            "planId": p["planId"], "statementId": p["statements"][0]["id"],
            "withUndo": with_undo, "accepted": true
        })
    }

    pub async fn run(&self, db: &str, sql: &str) -> String {
        let body = self.plan(db, sql, true).await;
        let r = self.post("/api/run", body).await;
        assert_eq!(r.status, 200, "{sql}: {}", r.body);
        r.json()["changeId"].as_str().unwrap().to_string()
    }

    pub async fn undo(&self, id: &str, skip: bool) -> HttpResp {
        self.post(
            &format!("/api/changes/{id}/undo"),
            json!({"skipConflicts": skip}),
        )
        .await
    }
}

/// Creates a limited account that can use the undo database.
pub async fn limited_user(name: &str, grants: &[String]) {
    let mut c = raw_conn(None).await;
    c.query_drop(format!("DROP USER IF EXISTS '{name}'@'%'"))
        .await
        .unwrap();
    c.query_drop(format!("CREATE USER '{name}'@'%' IDENTIFIED BY 'lim_pw'"))
        .await
        .unwrap();
    for g in grants {
        c.query_drop(format!("GRANT {g} TO '{name}'@'%'"))
            .await
            .unwrap_or_else(|e| panic!("{g}: {e}"));
    }
}

pub async fn drop_account(user: &str, role: Option<&str>) {
    let mut c = raw_conn(None).await;
    c.query_drop(format!("DROP USER IF EXISTS '{user}'@'%'"))
        .await
        .unwrap();
    if let Some(role) = role {
        c.query_drop(format!("DROP ROLE IF EXISTS {role}"))
            .await
            .unwrap();
    }
}

pub async fn grant_role(role: &str, user: &str, grants: &[String]) {
    let mut c = raw_conn(None).await;
    let version: String = c.query_first("SELECT VERSION()").await.unwrap().unwrap();
    c.query_drop(format!("DROP ROLE IF EXISTS {role}"))
        .await
        .unwrap();
    c.query_drop(format!("CREATE ROLE {role}")).await.unwrap();
    for g in grants {
        c.query_drop(format!("GRANT {g} TO {role}"))
            .await
            .unwrap_or_else(|e| panic!("{g}: {e}"));
    }
    c.query_drop(format!("GRANT {role} TO '{user}'@'%'"))
        .await
        .unwrap();
    let word = if version.contains("MariaDB") {
        "FOR"
    } else {
        "TO"
    };
    c.query_drop(format!("SET DEFAULT ROLE {role} {word} '{user}'@'%'"))
        .await
        .unwrap();
}

pub async fn trash_table_count() -> u64 {
    let mut conn = raw_conn(None).await;
    conn.query_first(
        "SELECT COUNT(*) FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_SCHEMA = '_whoopsql' AND \
         TABLE_NAME LIKE 'trash_%'",
    )
    .await
    .unwrap()
    .unwrap_or(0)
}
