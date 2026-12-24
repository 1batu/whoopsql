mod common;

use common::{TEST_HOST, exec_raw, raw_conn, reset_env, send_http, spawn_server, test_port};
use mysql_async::prelude::*;
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use whoopsql::error::SecretString;
use whoopsql::http::{AppState, AuthMode, ServerConfig};

#[tokio::test]
async fn sessions_are_isolated_expire_and_are_limited() {
    let db = "wtest_sessions";
    let (setup_sess, _) = reset_env(db).await;
    exec_raw(
        db,
        "CREATE TABLE t (id INT PRIMARY KEY, v INT) ENGINE=InnoDB",
    )
    .await;
    exec_raw(db, "INSERT INTO t VALUES (1, 10)").await;
    let _ = setup_sess.disconnect().await;

    // Password mode: two cookies share neither connection, plans, history marks nor logout
    let mut cfg = ServerConfig::local_default();
    cfg.auth_mode = AuthMode::Password(SecretString::new("admin_pass_123".to_string()));
    let state = Arc::new(AppState::with_config(cfg, None));
    let (port, srv) = spawn_server(state.clone()).await;
    let host = format!("127.0.0.1:{port}");

    let login_body = json!({"password": "admin_pass_123"}).to_string();
    let ra = send_http(
        port,
        "POST",
        "/api/auth/login",
        Some(&host),
        None,
        true,
        Some(&login_body),
    )
    .await;
    assert_eq!(ra.status, 200);
    let cookie_a = ra
        .header("set-cookie")
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    let rb = send_http(
        port,
        "POST",
        "/api/auth/login",
        Some(&host),
        None,
        true,
        Some(&login_body),
    )
    .await;
    assert_eq!(rb.status, 200);
    let cookie_b = rb
        .header("set-cookie")
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    assert_ne!(cookie_a, cookie_b);

    // Cookie A connects to DB, Cookie B must not see A's connection
    let conn_body = json!({
        "host": TEST_HOST, "port": test_port(), "user": "root", "password": "",
        "database": common::session_db(db).await
    })
    .to_string();
    let rc = send_http(
        port,
        "POST",
        "/api/connect",
        Some(&host),
        Some(&cookie_a),
        true,
        Some(&conn_body),
    )
    .await;
    assert_eq!(rc.status, 200);

    let sess_b = send_http(
        port,
        "GET",
        "/api/session",
        Some(&host),
        Some(&cookie_b),
        false,
        None,
    )
    .await;
    assert_eq!(
        sess_b.status, 401,
        "Cookie B must not see Cookie A's DB connection"
    );

    // Cookie A plans an UPDATE
    let plan_a = send_http(
        port,
        "POST",
        "/api/plan",
        Some(&host),
        Some(&cookie_a),
        true,
        Some(&json!({"db": db, "sql": "UPDATE t SET v = 20 WHERE id = 1"}).to_string()),
    )
    .await;
    assert_eq!(plan_a.status, 200);
    let pa = plan_a.json();
    let plan_id_a = pa["planId"].as_str().unwrap();
    let stmt_id_a = pa["statements"][0]["id"].as_str().unwrap();

    // Cookie B connects independently and tries to run Cookie A's plan -> must fail (404)
    let rc_b = send_http(
        port,
        "POST",
        "/api/connect",
        Some(&host),
        Some(&cookie_b),
        true,
        Some(&conn_body),
    )
    .await;
    assert_eq!(rc_b.status, 200);
    let run_b_with_a_plan = send_http(
        port,
        "POST",
        "/api/run",
        Some(&host),
        Some(&cookie_b),
        true,
        Some(
            &json!({
                "planId": plan_id_a, "statementId": stmt_id_a,
                "withUndo": true, "accepted": true
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(
        run_b_with_a_plan.status, 404,
        "Cookie B must not access Cookie A's PlanStore"
    );

    // Cookie A runs its plan -> check `mine` flag for A (true) vs B (false)
    let run_a = send_http(
        port,
        "POST",
        "/api/run",
        Some(&host),
        Some(&cookie_a),
        true,
        Some(
            &json!({
                "planId": plan_id_a, "statementId": stmt_id_a,
                "withUndo": true, "accepted": true
            })
            .to_string(),
        ),
    )
    .await;
    assert_eq!(run_a.status, 200);

    let ch_a = send_http(
        port,
        "GET",
        "/api/changes",
        Some(&host),
        Some(&cookie_a),
        false,
        None,
    )
    .await
    .json();
    let ch_b = send_http(
        port,
        "GET",
        "/api/changes",
        Some(&host),
        Some(&cookie_b),
        false,
        None,
    )
    .await
    .json();
    assert_eq!(
        ch_a[0]["mine"],
        json!(true),
        "change must be mine=true for Cookie A"
    );
    assert_eq!(
        ch_b[0]["mine"],
        json!(false),
        "change must be mine=false for Cookie B"
    );

    // Cookie B logs out -> Cookie A stays connected
    let lo_b = send_http(
        port,
        "POST",
        "/api/auth/logout",
        Some(&host),
        Some(&cookie_b),
        true,
        None,
    )
    .await;
    assert_eq!(lo_b.status, 200);
    let sess_a_after = send_http(
        port,
        "GET",
        "/api/session",
        Some(&host),
        Some(&cookie_a),
        false,
        None,
    )
    .await;
    assert_eq!(
        sess_a_after.status, 200,
        "Cookie B logout must not affect Cookie A"
    );

    // A busy session survives the idle sweep, an idle one loses connection and cookie
    {
        let map = state.sessions.read().await;
        for s in map.values() {
            *s.last_seen.lock().unwrap() = Instant::now() - Duration::from_secs(31 * 60);
            s.active_ops.store(1, Ordering::Release);
        }
    }
    state.sweep_idle_sessions().await;
    assert_eq!(
        state.sessions.read().await.len(),
        1,
        "busy session (e.g. active export) must not be reaped"
    );

    {
        let map = state.sessions.read().await;
        for s in map.values() {
            s.active_ops.store(0, Ordering::Release);
            *s.last_seen.lock().unwrap() = Instant::now() - Duration::from_secs(31 * 60);
        }
    }
    state.sweep_idle_sessions().await;
    assert_eq!(
        state.sessions.read().await.len(),
        0,
        "idle password session must drop both DB and cookie"
    );
    let st_after = send_http(
        port,
        "GET",
        "/api/auth/status",
        Some(&host),
        Some(&cookie_a),
        false,
        None,
    )
    .await;
    assert_eq!(st_after.json()["authenticated"], json!(false));

    // With 32 busy sessions the next one gets 503
    let mut keys = Vec::new();
    for _ in 0..32 {
        let k = state.create_session().await.unwrap();
        keys.push(k);
    }
    {
        let map = state.sessions.read().await;
        for s in map.values() {
            s.active_ops.store(1, Ordering::Release);
        }
    }
    let err_503 = state
        .create_session()
        .await
        .expect_err("33rd session must return 503");
    assert_eq!(err_503.status, 503);
    assert_eq!(err_503.code, "too_many_sessions");

    // One idle session without a connection makes room for the next
    {
        let map = state.sessions.read().await;
        map.get(&keys[0])
            .unwrap()
            .active_ops
            .store(0, Ordering::Release);
    }
    let k33 = state
        .create_session()
        .await
        .expect("should evict idle db-less session");
    assert!(!k33.is_empty());
    srv.abort();

    // Token mode: an idle session loses its database connection but keeps its cookie
    let tok_state = Arc::new(AppState::new("tok_idle_test_0123456789".to_string()));
    let (port2, srv2) = spawn_server(tok_state.clone()).await;
    let host2 = format!("127.0.0.1:{port2}");
    let r_tok = send_http(
        port2,
        "GET",
        "/?token=tok_idle_test_0123456789",
        Some(&host2),
        None,
        false,
        None,
    )
    .await;
    assert_eq!(r_tok.status, 303);
    let tok_cookie = r_tok
        .header("set-cookie")
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    let rc2 = send_http(
        port2,
        "POST",
        "/api/connect",
        Some(&host2),
        Some(&tok_cookie),
        true,
        Some(&conn_body),
    )
    .await;
    assert_eq!(rc2.status, 200);
    // The server drops its guard just after sending the response
    tokio::time::sleep(Duration::from_millis(50)).await;

    {
        let map = tok_state.sessions.read().await;
        for s in map.values() {
            *s.last_seen.lock().unwrap() = Instant::now() - Duration::from_secs(31 * 60);
        }
    }
    tok_state.sweep_idle_sessions().await;

    // The cookie is still logged in
    let auth_st = send_http(
        port2,
        "GET",
        "/api/auth/status",
        Some(&host2),
        Some(&tok_cookie),
        false,
        None,
    )
    .await;
    assert_eq!(
        auth_st.json()["authenticated"],
        json!(true),
        "token-mode cookie must survive idle expiry"
    );
    let sess_st = send_http(
        port2,
        "GET",
        "/api/session",
        Some(&host2),
        Some(&tok_cookie),
        false,
        None,
    )
    .await;
    assert_eq!(
        sess_st.status, 401,
        "token-mode DB connection must be closed on idle expiry"
    );
    srv2.abort();
}

fn password_state() -> Arc<AppState> {
    let mut cfg = ServerConfig::local_default();
    cfg.auth_mode = AuthMode::Password(SecretString::new("pw".to_string()));
    Arc::new(AppState::with_config(cfg, None))
}

async fn login(port: u16, host: &str) -> String {
    let body = json!({"password": "pw"}).to_string();
    let r = send_http(
        port,
        "POST",
        "/api/auth/login",
        Some(host),
        None,
        true,
        Some(&body),
    )
    .await;
    assert_eq!(r.status, 200);
    r.header("set-cookie")
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string()
}

async fn active_ops(state: &AppState) -> usize {
    let map = state.sessions.read().await;
    map.values()
        .next()
        .unwrap()
        .active_ops
        .load(Ordering::Acquire)
}

/// The guard may drop just after the response is sent, so allow it a short moment.
async fn settles_to(state: &AppState, want: usize) -> usize {
    let mut got = active_ops(state).await;
    for _ in 0..100 {
        if got == want {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        got = active_ops(state).await;
    }
    got
}

#[tokio::test]
async fn active_ops_returns_to_zero_after_each_request() {
    let state = password_state();
    let (port, srv) = spawn_server(state.clone()).await;
    let host = format!("127.0.0.1:{port}");
    let cookie = login(port, &host).await;

    for n in 1..=3 {
        let r = send_http(
            port,
            "GET",
            "/api/session",
            Some(&host),
            Some(&cookie),
            false,
            None,
        )
        .await;
        assert_eq!(r.status, 401, "logged in but not connected to a database");
        assert_eq!(
            settles_to(&state, 0).await,
            0,
            "active_ops after request {n}"
        );
    }
    srv.abort();
}

async fn age_all(state: &AppState) {
    for s in state.sessions.read().await.values() {
        *s.last_seen.lock().unwrap() = Instant::now() - Duration::from_secs(31 * 60);
    }
}

#[tokio::test]
async fn idle_sessions_that_served_a_request_free_their_slots() {
    let state = password_state();
    let (port, srv) = spawn_server(state.clone()).await;
    let host = format!("127.0.0.1:{port}");
    for _ in 0..32 {
        let cookie = login(port, &host).await;
        send_http(
            port,
            "GET",
            "/api/session",
            Some(&host),
            Some(&cookie),
            false,
            None,
        )
        .await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    age_all(&state).await;

    let body = json!({"password": "pw"}).to_string();
    let r = send_http(
        port,
        "POST",
        "/api/auth/login",
        Some(&host),
        None,
        true,
        Some(&body),
    )
    .await;
    assert_eq!(
        r.status, 200,
        "32 idle sessions must not lock out a new login: {}",
        r.body
    );
    assert_eq!(
        state.sessions.read().await.len(),
        1,
        "idle sessions must be gone"
    );
    srv.abort();
}

/// A request may hold several guards, but a wrapped counter is never a real count.
fn is_busy_count(n: usize) -> bool {
    (1..100).contains(&n)
}

#[tokio::test]
async fn running_query_and_open_export_keep_session_busy() {
    let db = "wtest_busy_session";
    let (setup, _) = reset_env(db).await;
    let _ = setup.disconnect().await;
    exec_raw(db, "CREATE TABLE d (n INT PRIMARY KEY) ENGINE=InnoDB").await;
    exec_raw(
        db,
        "INSERT INTO d VALUES (0),(1),(2),(3),(4),(5),(6),(7),(8),(9)",
    )
    .await;
    exec_raw(
        db,
        "CREATE TABLE big (id INT PRIMARY KEY, pad MEDIUMTEXT) ENGINE=InnoDB",
    )
    .await;
    // Larger than any loopback socket buffer, so an unread export really stays open
    exec_raw(
        db,
        "INSERT INTO big SELECT a.n * 100 + b.n * 10 + c.n, REPEAT('x', 40000) FROM d a, d b, d c",
    )
    .await;

    let state = password_state();
    let (port, srv) = spawn_server(state.clone()).await;
    let host = format!("127.0.0.1:{port}");
    let cookie = login(port, &host).await;
    let conn = json!({
        "host": TEST_HOST, "port": test_port(), "user": "root", "password": "",
        "database": common::session_db(db).await
    })
    .to_string();
    let r = send_http(
        port,
        "POST",
        "/api/connect",
        Some(&host),
        Some(&cookie),
        true,
        Some(&conn),
    )
    .await;
    assert_eq!(r.status, 200);

    let plan = send_http(
        port,
        "POST",
        "/api/plan",
        Some(&host),
        Some(&cookie),
        true,
        Some(&json!({"db": db, "sql": "SELECT SLEEP(2)"}).to_string()),
    )
    .await
    .json();
    let run = json!({
        "planId": plan["planId"], "statementId": plan["statements"][0]["id"],
        "withUndo": false, "accepted": true
    })
    .to_string();
    let (h, c) = (host.clone(), cookie.clone());
    let running = tokio::spawn(async move {
        send_http(
            port,
            "POST",
            "/api/run",
            Some(&h),
            Some(&c),
            true,
            Some(&run),
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(700)).await;
    let during_run = active_ops(&state).await;
    assert_eq!(running.await.unwrap().status, 200);
    assert!(
        is_busy_count(during_run),
        "active_ops while a query runs: {during_run}"
    );
    assert_eq!(settles_to(&state, 0).await, 0, "active_ops after the query");

    let body = json!({"db": db, "name": "big", "format": "csv"}).to_string();
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let req = format!(
        "POST /api/export HTTP/1.1\r\nHost: {host}\r\nCookie: {cookie}\r\nX-Whoopsql: \
         1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut first = [0u8; 12];
    stream.read_exact(&mut first).await.unwrap();
    assert_eq!(&first, b"HTTP/1.1 200");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let during_export = active_ops(&state).await;
    assert!(
        is_busy_count(during_export),
        "active_ops while an export is open: {during_export}"
    );
    age_all(&state).await;
    state.sweep_idle_sessions().await;
    assert_eq!(
        state.sessions.read().await.len(),
        1,
        "open export must keep its session"
    );

    drop(stream);
    assert_eq!(
        settles_to(&state, 0).await,
        0,
        "active_ops after the export client left"
    );
    let mut watch = raw_conn(None).await;
    let mut left = 1;
    for _ in 0..100 {
        left = watch
            .query_first::<i64, _>(
                "SELECT COUNT(*) FROM information_schema.processlist
                 WHERE info LIKE '%`big`%' AND id <> CONNECTION_ID()",
            )
            .await
            .unwrap()
            .unwrap();
        if left == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(left, 0, "abandoned export must stop on the server");
    age_all(&state).await;
    state.sweep_idle_sessions().await;
    assert_eq!(
        state.sessions.read().await.len(),
        0,
        "session must expire once the export is over"
    );
    srv.abort();
}
