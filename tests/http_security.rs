mod common;

use common::{TEST_HOST, exec_raw, raw_conn, send_http, snapshot_table, spawn_server, test_port};
use mysql_async::prelude::*;
use serde_json::json;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use whoopsql::error::SecretString;
use whoopsql::http::{AppState, AuthMode, DbDefaults, ServerConfig, build_router};

#[tokio::test]
async fn host_cookie_csrf_and_confirmation_are_enforced() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let token = "test_one_time_token_0123456789abcdef".to_string();
    let state = Arc::new(AppState::new(token.clone()));
    let app = build_router(state);

    let server = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    let valid_host = format!("127.0.0.1:{port}");

    // Wrong Host header (DNS rebinding) -> 403
    let r_evil = send_http(
        port,
        "GET",
        "/api/session",
        Some("evil.com"),
        None,
        false,
        None,
    )
    .await;
    assert_eq!(r_evil.status, 403);
    assert_eq!(r_evil.json()["error"]["code"], "invalid_host");

    // No cookie -> 401
    let r_nocookie = send_http(
        port,
        "GET",
        "/api/session",
        Some(&valid_host),
        None,
        false,
        None,
    )
    .await;
    assert_eq!(r_nocookie.status, 401);
    assert_eq!(r_nocookie.json()["error"]["code"], "unauthorized");

    // The one-time token sets an HttpOnly SameSite=Strict cookie and works only once
    let r_tok = send_http(
        port,
        "GET",
        &format!("/?token={token}"),
        Some(&valid_host),
        None,
        false,
        None,
    )
    .await;
    assert_eq!(r_tok.status, 303);
    let set_cookie = r_tok.header("set-cookie").expect("Set-Cookie header");
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("SameSite=Strict"));
    let cookie_pair = set_cookie.split(';').next().unwrap().to_string();

    let r_tok2 = send_http(
        port,
        "GET",
        &format!("/?token={token}"),
        Some(&valid_host),
        None,
        false,
        None,
    )
    .await;
    assert_eq!(r_tok2.status, 401);

    // Write request without X-Whoopsql: 1 header -> 403
    let r_nocsrf = send_http(
        port,
        "POST",
        "/api/connect",
        Some(&valid_host),
        Some(&cookie_pair),
        false,
        Some("{}"),
    )
    .await;
    assert_eq!(r_nocsrf.status, 403);
    assert_eq!(r_nocsrf.json()["error"]["code"], "csrf_header_required");

    // Wrong password -> error response must never contain the password
    let secret_pw = "SuperSecretPass_998877";
    let bad_connect = json!({
        "host": TEST_HOST,
        "port": test_port(),
        "user": "nonexistent_whoopsql_user",
        "password": secret_pw
    })
    .to_string();
    let r_badpw = send_http(
        port,
        "POST",
        "/api/connect",
        Some(&valid_host),
        Some(&cookie_pair),
        true,
        Some(&bad_connect),
    )
    .await;
    assert!(r_badpw.status >= 400);
    assert!(
        !r_badpw.body.contains(secret_pw),
        "password leaked in error response: {}",
        r_badpw.body
    );

    // Connect cleanly and verify non-undoable operation without accepted:true is rejected
    let db = "wtest_http";
    let mut c = raw_conn(None).await;
    c.query_drop("DROP DATABASE IF EXISTS `_whoopsql`")
        .await
        .unwrap();
    c.query_drop(format!("DROP DATABASE IF EXISTS `{db}`"))
        .await
        .unwrap();
    c.query_drop(format!("CREATE DATABASE `{db}`"))
        .await
        .unwrap();
    drop(c);
    exec_raw(
        db,
        "CREATE TABLE myisam_t (id INT PRIMARY KEY, v INT) ENGINE=MyISAM",
    )
    .await;
    exec_raw(db, "INSERT INTO myisam_t VALUES (1, 10)").await;
    let snap_init = snapshot_table(db, "myisam_t").await;

    let ok_connect = json!({
        "host": TEST_HOST,
        "port": test_port(),
        "user": "root",
        "password": "",
        "database": common::session_db(db).await
    })
    .to_string();
    let r_conn = send_http(
        port,
        "POST",
        "/api/connect",
        Some(&valid_host),
        Some(&cookie_pair),
        true,
        Some(&ok_connect),
    )
    .await;
    assert_eq!(r_conn.status, 200, "connect failed: {}", r_conn.body);

    let plan_body = json!({
        "db": db,
        "sql": "UPDATE myisam_t SET v = 99 WHERE id = 1"
    })
    .to_string();
    let r_plan = send_http(
        port,
        "POST",
        "/api/plan",
        Some(&valid_host),
        Some(&cookie_pair),
        true,
        Some(&plan_body),
    )
    .await;
    assert_eq!(r_plan.status, 200, "plan failed: {}", r_plan.body);
    let pj = r_plan.json();
    assert_eq!(pj["statements"][0]["undoable"], false);

    let run_body = json!({
        "planId": pj["planId"],
        "statementId": pj["statements"][0]["id"],
        "withUndo": false,
        "accepted": false
    })
    .to_string();
    let r_run = send_http(
        port,
        "POST",
        "/api/run",
        Some(&valid_host),
        Some(&cookie_pair),
        true,
        Some(&run_body),
    )
    .await;
    assert!(
        r_run.status >= 400,
        "expected rejection without accepted:true"
    );
    assert_eq!(r_run.json()["error"]["code"], "confirmation_required");
    assert_eq!(
        snapshot_table(db, "myisam_t").await,
        snap_init,
        "rejected non-undoable write must not modify table"
    );

    server.abort();
}

#[tokio::test]
async fn login_limit_database_lock_and_startup_settings() {
    // Login limit, X-Whoopsql header, locked database and Host header
    let cfg = ServerConfig {
        allowed_hosts: vec!["127.0.0.1".to_string(), "localhost".to_string()],
        auth_mode: AuthMode::Password(SecretString::new("correct_pw".to_string())),
        secure_cookie: false,
        db_defaults: DbDefaults {
            host: Some(TEST_HOST.to_string()),
            port: Some(test_port()),
            user: Some("root".to_string()),
            locked: true,
        },
    };
    let state = Arc::new(AppState::with_config(cfg, None));
    let (port, srv) = spawn_server(state.clone()).await;
    let host = format!("127.0.0.1:{port}");

    // Bad Host header -> 403
    let r_host = send_http(
        port,
        "GET",
        "/api/auth/status",
        Some("evil.example:8306"),
        None,
        false,
        None,
    )
    .await;
    assert_eq!(r_host.status, 403);
    assert_eq!(r_host.json()["error"]["code"], "invalid_host");

    // Login without X-Whoopsql: 1 -> 403
    let r_nocsrf = send_http(
        port,
        "POST",
        "/api/auth/login",
        Some(&host),
        None,
        false,
        Some(&json!({"password": "correct_pw"}).to_string()),
    )
    .await;
    assert_eq!(r_nocsrf.status, 403);
    assert_eq!(r_nocsrf.json()["error"]["code"], "csrf_header_required");

    // 5 wrong passwords -> 401, 6th -> 429 too_many_attempts
    let bad_body = json!({"password": "wrong"}).to_string();
    for _ in 0..5 {
        let r = send_http(
            port,
            "POST",
            "/api/auth/login",
            Some(&host),
            None,
            true,
            Some(&bad_body),
        )
        .await;
        assert_eq!(r.status, 401);
        assert_eq!(r.json()["error"]["code"], "invalid_password");
    }
    let r_429 = send_http(
        port,
        "POST",
        "/api/auth/login",
        Some(&host),
        None,
        true,
        Some(&json!({"password": "correct_pw"}).to_string()),
    )
    .await;
    assert_eq!(r_429.status, 429);
    assert_eq!(r_429.json()["error"]["code"], "too_many_attempts");
    srv.abort();

    // Fresh server for DB_LOCK verification
    let state2 = Arc::new(AppState::with_config(
        ServerConfig {
            allowed_hosts: vec!["127.0.0.1".to_string(), "localhost".to_string()],
            auth_mode: AuthMode::Password(SecretString::new("correct_pw".to_string())),
            secure_cookie: false,
            db_defaults: DbDefaults {
                host: Some(TEST_HOST.to_string()),
                port: Some(test_port()),
                user: Some("root".to_string()),
                locked: true,
            },
        },
        None,
    ));
    let (port2, srv2) = spawn_server(state2).await;
    let host2 = format!("127.0.0.1:{port2}");

    let r_ok = send_http(
        port2,
        "POST",
        "/api/auth/login",
        Some(&host2),
        None,
        true,
        Some(&json!({"password": "correct_pw"}).to_string()),
    )
    .await;
    assert_eq!(r_ok.status, 200);
    let cookie = r_ok
        .header("set-cookie")
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();

    // Wrong DB host -> 403 host_locked
    let r_lock_h = send_http(
        port2,
        "POST",
        "/api/connect",
        Some(&host2),
        Some(&cookie),
        true,
        Some(
            &json!({"host": "127.0.0.2", "port": test_port(), "user": "root", "password": ""})
                .to_string(),
        ),
    )
    .await;
    assert_eq!(r_lock_h.status, 403);
    assert_eq!(r_lock_h.json()["error"]["code"], "host_locked");

    // Wrong DB port -> 403 host_locked
    let r_lock_p = send_http(
        port2,
        "POST",
        "/api/connect",
        Some(&host2),
        Some(&cookie),
        true,
        Some(
            &json!({"host": TEST_HOST, "port": test_port() + 1, "user": "root", "password": ""})
                .to_string(),
        ),
    )
    .await;
    assert_eq!(r_lock_p.status, 403);
    assert_eq!(r_lock_p.json()["error"]["code"], "host_locked");

    // Exact locked host + port -> 200
    let r_lock_ok = send_http(
        port2,
        "POST",
        "/api/connect",
        Some(&host2),
        Some(&cookie),
        true,
        Some(
            &json!({"host": TEST_HOST, "port": test_port(), "user": "root", "password": ""})
                .to_string(),
        ),
    )
    .await;
    assert_eq!(r_lock_ok.status, 200);
    srv2.abort();

    // The real program refuses WHOOPSQL_ALLOWED_HOSTS=* and reads WHOOPSQL_PASSWORD_FILE
    let bin = env!("CARGO_BIN_EXE_whoopsql");
    let out_wild = std::process::Command::new(bin)
        .env("WHOOPSQL_ALLOWED_HOSTS", "*")
        .env("WHOOPSQL_LISTEN", "127.0.0.1:0")
        .output()
        .expect("run whoopsql binary");
    let wild_err = String::from_utf8_lossy(&out_wild.stderr).to_string();
    assert!(
        !out_wild.status.success(),
        "WHOOPSQL_ALLOWED_HOSTS=* must be rejected at startup"
    );
    assert!(
        wild_err.contains("WHOOPSQL_ALLOWED_HOSTS"),
        "startup must fail because of the wildcard, not another setting: {wild_err}"
    );

    let secret_path =
        std::env::temp_dir().join(format!("whoopsql_secret_{}.txt", std::process::id()));
    std::fs::write(&secret_path, "file_secret_pw_99\n").unwrap();

    // Pick a free port for the binary
    let tmp_l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bin_port = tmp_l.local_addr().unwrap().port();
    drop(tmp_l);

    let mut child = std::process::Command::new(bin)
        .env("WHOOPSQL_LISTEN", format!("127.0.0.1:{bin_port}"))
        .env("WHOOPSQL_PASSWORD_FILE", &secret_path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn whoopsql with WHOOPSQL_PASSWORD_FILE");

    let mut logged_in = false;
    let bin_host = format!("127.0.0.1:{bin_port}");
    for _ in 0..30 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if let Ok(s) = TcpStream::connect(("127.0.0.1", bin_port)).await {
            drop(s);
            let bad = send_http(
                bin_port,
                "POST",
                "/api/auth/login",
                Some(&bin_host),
                None,
                true,
                Some(&json!({"password": "not_the_secret"}).to_string()),
            )
            .await;
            assert_eq!(
                bad.status, 401,
                "a password other than the file secret must be refused"
            );
            let r = send_http(
                bin_port,
                "POST",
                "/api/auth/login",
                Some(&bin_host),
                None,
                true,
                Some(&json!({"password": "file_secret_pw_99"}).to_string()),
            )
            .await;
            assert_eq!(
                r.status, 200,
                "login with WHOOPSQL_PASSWORD_FILE secret must succeed"
            );
            logged_in = true;
            break;
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    let _ = std::fs::remove_file(&secret_path);
    assert!(
        logged_in,
        "whoopsql binary with WHOOPSQL_PASSWORD_FILE did not respond in time"
    );
}
