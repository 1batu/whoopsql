mod common;

use axum::http::{HeaderMap, HeaderValue};
use common::{Api, TOKEN, send_http, spawn_server, test_port};
use serde_json::{Value as JsonValue, json};
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;
use whoopsql::db::tls::{TlsConfig, TlsMode};
use whoopsql::error::SecretString;
use whoopsql::http::{AppState, AuthMode, NetworkConfig, ServerConfig};

/// Logged in, but not connected to a database yet.
async fn api_with(network: NetworkConfig) -> Api {
    let state = AppState::new(TOKEN.to_string()).with_network(network);
    let (port, server) = spawn_server(Arc::new(state)).await;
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
    Api {
        port,
        host,
        cookie,
        server,
    }
}

fn connect_body(host: &str, tls: Option<&str>) -> JsonValue {
    let mut body = json!({"host": host, "port": test_port(), "user": "root", "password": ""});
    if let Some(tls) = tls {
        body["tls"] = json!(tls);
    }
    body
}

#[tokio::test]
async fn tls_choice_encrypted_and_remote() {
    let api = api_with(NetworkConfig::default()).await;
    let status = api.get("/api/auth/status").await.json();
    assert_eq!(status["defaults"]["tls"], json!("preferred"), "{status}");
    assert_eq!(status["defaults"]["tlsFixed"], json!(false), "{status}");

    // 0.0.0.0 reaches this machine too, but is not a loopback name
    for (tls, host, encrypted, remote) in [
        (Some("off"), "127.0.0.1", false, false),
        (Some("preferred"), "127.0.0.1", true, false),
        (Some("required"), "127.0.0.1", true, false),
        (None, "127.0.0.1", true, false),
        (Some("off"), "0.0.0.0", false, true),
        (Some("required"), "0.0.0.0", true, true),
    ] {
        let r = api.post("/api/connect", connect_body(host, tls)).await;
        assert_eq!(r.status, 200, "{tls:?} {host}: {}", r.body);
        for info in [r.json(), api.get("/api/session").await.json()] {
            assert_eq!(
                info["encrypted"],
                json!(encrypted),
                "{tls:?} {host}: {info}"
            );
            assert_eq!(info["remote"], json!(remote), "{tls:?} {host}: {info}");
        }
    }

    // Both servers made their own certificate, so nobody vouches for it
    let r = api
        .post("/api/connect", connect_body("127.0.0.1", Some("verify")))
        .await;
    assert_eq!(
        (r.status, r.json()["error"]["code"].clone()),
        (400, json!("tls_untrusted")),
        "{}",
        r.body
    );
    let r = api
        .post("/api/connect", connect_body("127.0.0.1", Some("maybe")))
        .await;
    assert!((400..500).contains(&r.status), "{}", r.body);
}

fn fixed_tls(mode: TlsMode) -> NetworkConfig {
    NetworkConfig {
        db_tls: TlsConfig { mode, ca: None },
        db_tls_set: true,
        ..Default::default()
    }
}

#[tokio::test]
async fn operator_tls_setting_can_only_be_tightened() {
    for (mode, name, locked) in [
        (TlsMode::Preferred, "preferred", vec!["off"]),
        (TlsMode::Required, "required", vec!["off", "preferred"]),
        (
            TlsMode::Verify,
            "verify",
            vec!["off", "preferred", "required"],
        ),
    ] {
        let api = api_with(fixed_tls(mode)).await;
        let status = api.get("/api/auth/status").await.json();
        assert_eq!(status["defaults"]["tls"], json!(name), "{status}");
        assert_eq!(status["defaults"]["tlsFixed"], json!(true), "{status}");

        for asked in ["off", "preferred", "required", "verify"] {
            let r = api
                .post("/api/connect", connect_body("127.0.0.1", Some(asked)))
                .await;
            let label = format!("{asked} under {name}: {}", r.body);
            if locked.contains(&asked) {
                assert_eq!(r.status, 403, "{label}");
                assert_eq!(r.json()["error"]["code"], "tls_locked", "{label}");
            } else if asked == "verify" {
                assert_eq!(r.json()["error"]["code"], "tls_untrusted", "{label}");
            } else {
                assert_eq!(r.status, 200, "{label}");
                assert_eq!(r.json()["encrypted"], json!(true), "{label}");
            }
        }
        // Leaving the field out means the operator's mode, not the built in default
        let r = api
            .post("/api/connect", connect_body("127.0.0.1", None))
            .await;
        if mode == TlsMode::Verify {
            assert_eq!(r.json()["error"]["code"], "tls_untrusted", "{}", r.body);
        } else {
            assert_eq!(r.json()["encrypted"], json!(true), "{}", r.body);
        }
    }
}

#[test]
fn forwarded_address_is_read_only_from_a_trusted_proxy() {
    let ip = |s: &str| s.parse::<IpAddr>().unwrap();
    let headers = |values: &[&str]| {
        let mut h = HeaderMap::new();
        for v in values {
            h.append("x-forwarded-for", HeaderValue::from_str(v).unwrap());
        }
        h
    };
    let proxy = "10.0.0.1";
    let net = NetworkConfig {
        trusted_proxies: vec![ip(proxy)],
        ..Default::default()
    };
    for (values, want) in [
        (vec!["203.0.113.7"], "203.0.113.7"),
        (vec!["1.1.1.1, 203.0.113.7"], "203.0.113.7"),
        (vec!["1.1.1.1", "203.0.113.7"], "203.0.113.7"),
        (vec!["2001:db8::7"], "2001:db8::7"),
        (vec!["::ffff:203.0.113.7"], "203.0.113.7"),
        (vec![], proxy),
        (vec![""], proxy),
        (vec!["203.0.113.7:4711"], proxy),
        (vec!["203.0.113.7, "], proxy),
        (vec!["203.0.113.7, unknown"], proxy),
    ] {
        assert_eq!(
            net.client_ip(ip(proxy), &headers(&values)),
            ip(want),
            "{values:?}"
        );
    }
    let forged = headers(&["203.0.113.7"]);
    assert_eq!(
        net.client_ip(ip("10.0.0.2"), &forged),
        ip("10.0.0.2"),
        "address not on the list"
    );
    assert_eq!(
        net.client_ip(ip("::ffff:10.0.0.1"), &forged),
        ip("203.0.113.7"),
        "mapped proxy address"
    );
    assert_eq!(
        NetworkConfig::default().client_ip(ip(proxy), &forged),
        ip(proxy),
        "no setting"
    );
}

/// Tries to log in with one X-Forwarded-For value and returns the status.
async fn login_from(port: u16, forwarded: &str, password: &str) -> u16 {
    // The cookie value carries the extra header line, since the shared helper takes no headers
    let extra = format!("x=1\r\nX-Forwarded-For: {forwarded}");
    let body = json!({"password": password}).to_string();
    let host = format!("127.0.0.1:{port}");
    send_http(
        port,
        "POST",
        "/api/auth/login",
        Some(&host),
        Some(&extra),
        true,
        Some(&body),
    )
    .await
    .status
}

#[tokio::test]
async fn login_limit_counts_the_visitor_behind_the_proxy() {
    let start = |proxies: &[&str]| {
        let mut cfg = ServerConfig::local_default();
        cfg.auth_mode = AuthMode::Password(SecretString::new("pw".to_string()));
        let trusted_proxies = proxies.iter().map(|p| p.parse().unwrap()).collect();
        let net = NetworkConfig {
            trusted_proxies,
            ..Default::default()
        };
        spawn_server(Arc::new(AppState::with_config(cfg, None).with_network(net)))
    };

    let (port, srv) = start(&["127.0.0.1"]).await;
    for n in 0..5 {
        // A visitor may invent the first value, but the proxy appends the real one
        assert_eq!(
            login_from(port, &format!("198.51.100.{n}, 203.0.113.7"), "bad").await,
            401
        );
    }
    assert_eq!(
        login_from(port, "198.51.100.99, 203.0.113.7", "pw").await,
        429,
        "forged value escaped the limit"
    );
    assert_eq!(
        login_from(port, "203.0.113.8", "pw").await,
        200,
        "another visitor must not be locked out"
    );
    srv.abort();

    for proxies in [vec![], vec!["10.0.0.1"]] {
        let (port, srv) = start(&proxies).await;
        for n in 0..5 {
            assert_eq!(
                login_from(port, &format!("203.0.113.{n}"), "bad").await,
                401
            );
        }
        assert_eq!(
            login_from(port, "203.0.113.99", "pw").await,
            429,
            "header was believed with {proxies:?}"
        );
        srv.abort();
    }
}

#[test]
fn bad_network_settings_stop_the_program() {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"));
    let not_pem = dir.join("not_a_cert.pem");
    std::fs::write(&not_pem, "hello").unwrap();
    let missing = dir.join("no_such_file.pem");
    let (not_pem, missing) = (not_pem.to_str().unwrap(), missing.to_str().unwrap());

    for (env, named) in [
        (
            vec![("WHOOPSQL_DB_TLS", "maybe")],
            "Invalid WHOOPSQL_DB_TLS",
        ),
        (
            vec![
                ("WHOOPSQL_DB_TLS", "required"),
                ("WHOOPSQL_DB_TLS_CA", not_pem),
            ],
            "requires WHOOPSQL_DB_TLS=verify",
        ),
        (
            vec![
                ("WHOOPSQL_DB_TLS", "verify"),
                ("WHOOPSQL_DB_TLS_CA", not_pem),
            ],
            "no PEM certificate",
        ),
        (
            vec![
                ("WHOOPSQL_DB_TLS", "verify"),
                ("WHOOPSQL_DB_TLS_CA", missing),
            ],
            "Failed to read WHOOPSQL_DB_TLS_CA",
        ),
        (
            vec![("WHOOPSQL_TRUSTED_PROXY", "10.0.0.0/8")],
            "WHOOPSQL_TRUSTED_PROXY",
        ),
        (
            vec![("WHOOPSQL_TRUSTED_PROXY", "127.0.0.1, proxy")],
            "WHOOPSQL_TRUSTED_PROXY",
        ),
    ] {
        let mut child = std::process::Command::new(env!("CARGO_BIN_EXE_whoopsql"))
            .env("WHOOPSQL_LISTEN", "127.0.0.1:0")
            .envs(env.clone())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut waited = 0;
        while child.try_wait().unwrap().is_none() && waited < 100 {
            std::thread::sleep(Duration::from_millis(50));
            waited += 1;
        }
        let _ = child.kill();
        let out = child.wait_with_output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.code().is_some_and(|c| c != 0),
            "{env:?} must stop the program: {err}"
        );
        assert!(err.contains(named), "{env:?}: {err}");
    }
}
