//! Tests that need their own MariaDB, with chosen certificates and socket path.
//! Needs `mariadbd`, `mariadb-install-db` and `openssl` on PATH. Run with --test-threads=1.

use mysql_async::prelude::*;
use serde_json::{Value as JsonValue, json};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use whoopsql::db::tls::{TlsConfig, TlsMode};
use whoopsql::db::{ConnectConfig, DbSession};
use whoopsql::error::{AppError, SecretString};
use whoopsql::undo::exec::{RunRequest, run_planned_statement};
use whoopsql::undo::plan::{PlanStore, plan_sql};

const PORT: u16 = 33971;

fn run(cmd: &str, args: &[&str], dir: &Path) {
    let out = Command::new(cmd)
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap_or_else(|e| panic!("{cmd} is needed on PATH: {e}"));
    assert!(
        out.status.success(),
        "{cmd} {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// One data folder and one set of certificates for the whole file.
fn workdir() -> &'static PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("own");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        run(
            "mariadb-install-db",
            &[
                "--no-defaults",
                &format!("--datadir={}", dir.join("data").display()),
                "--auth-root-authentication-method=normal",
                "--skip-name-resolve",
                "--skip-test-db",
            ],
            &dir,
        );
        std::fs::write(dir.join("san"), "subjectAltName=DNS:localhost\n").unwrap();
        for ca in ["ca", "other"] {
            run(
                "openssl",
                &[
                    "req",
                    "-x509",
                    "-newkey",
                    "rsa:2048",
                    "-nodes",
                    "-days",
                    "2",
                    "-subj",
                    &format!("/CN=whoopsql test {ca}"),
                    "-keyout",
                    &format!("{ca}.key"),
                    "-out",
                    &format!("{ca}.pem"),
                ],
                &dir,
            );
        }
        run(
            "openssl",
            &[
                "req",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-subj",
                "/CN=localhost",
                "-keyout",
                "srv.key",
                "-out",
                "srv.csr",
            ],
            &dir,
        );
        run(
            "openssl",
            &[
                "x509",
                "-req",
                "-in",
                "srv.csr",
                "-CA",
                "ca.pem",
                "-CAkey",
                "ca.key",
                "-CAcreateserial",
                "-days",
                "2",
                "-extfile",
                "san",
                "-out",
                "srv.pem",
            ],
            &dir,
        );
        dir
    })
}

async fn connect(host: &str, mode: TlsMode, ca: Option<&str>) -> Result<bool, AppError> {
    let ca = ca.map(|name| std::fs::read(workdir().join(name)).unwrap());
    let cfg = ConnectConfig {
        host: host.to_string(),
        port: PORT,
        user: "root".to_string(),
        password: SecretString::new(String::new()),
        database: None,
    };
    let session = DbSession::connect_with(cfg, &TlsConfig { mode, ca }).await?;
    let encrypted = session.info().encrypted;
    // Every pooled connection must match what the session reports
    let mut held = Vec::new();
    for _ in 0..3 {
        let mut c = session.get_conn().await?;
        let row: Option<(String, String)> = c
            .query_first("SHOW SESSION STATUS LIKE 'Ssl_cipher'")
            .await
            .unwrap();
        assert_eq!(!row.unwrap().1.is_empty(), encrypted);
        held.push(c);
    }
    drop(held);
    let _ = session.disconnect().await;
    Ok(encrypted)
}

impl Server {
    async fn start(extra: &[&str]) -> Self {
        let dir = workdir();
        // A server left by someone else must never be mistaken for ours
        drop(TcpListener::bind(("127.0.0.1", PORT)).expect("port 33971 must be free"));
        let child = Command::new("mariadbd")
            .args([
                "--no-defaults",
                &format!("--datadir={}", dir.join("data").display()),
                "--bind-address=127.0.0.1",
                "--pid-file=../db.pid",
                "--log-error=../db.log",
                "--innodb-buffer-pool-size=32M",
                "--skip-name-resolve",
                &format!("--port={PORT}"),
                &format!("--socket={}", dir.join("db.sock").display()),
            ])
            .args(extra)
            .current_dir(dir)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("mariadbd is needed on PATH");
        let mut server = Self(child);
        for _ in 0..200 {
            if TcpStream::connect(("127.0.0.1", PORT)).is_ok() {
                return server;
            }
            if server.0.try_wait().unwrap().is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let log = std::fs::read_to_string(dir.join("db.log")).unwrap_or_default();
        panic!(
            "private server did not start with {extra:?}: {}",
            &log[log.len().saturating_sub(1500)..]
        );
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = Command::new("kill").arg(self.0.id().to_string()).status();
        let _ = self.0.wait();
    }
}

struct Server(Child);

fn code(r: Result<bool, AppError>) -> String {
    match r {
        Ok(encrypted) => format!("connected, encrypted={encrypted}"),
        Err(e) => e.code.to_string(),
    }
}

const OWN_CERT: [&str; 2] = ["--ssl-cert=../srv.pem", "--ssl-key=../srv.key"];

#[tokio::test]
async fn verify_checks_the_authority_and_the_name() {
    let _server = Server::start(&OWN_CERT).await;
    for (host, ca, want) in [
        ("localhost", Some("ca.pem"), "connected, encrypted=true"),
        ("localhost", Some("other.pem"), "tls_untrusted"),
        ("localhost", None, "tls_untrusted"),
        // The certificate names localhost only
        ("127.0.0.1", Some("ca.pem"), "tls_untrusted"),
    ] {
        assert_eq!(
            code(connect(host, TlsMode::Verify, ca).await),
            want,
            "{host} {ca:?}"
        );
    }
    assert_eq!(
        code(connect("127.0.0.1", TlsMode::Required, None).await),
        "connected, encrypted=true"
    );
}

#[tokio::test]
async fn only_preferred_and_off_accept_a_server_without_tls() {
    let _server = Server::start(&["--skip-ssl"]).await;
    for (mode, want) in [
        (TlsMode::Off, "connected, encrypted=false"),
        (TlsMode::Preferred, "connected, encrypted=false"),
        (TlsMode::Required, "tls_unavailable"),
        (TlsMode::Verify, "tls_unavailable"),
    ] {
        assert_eq!(
            code(connect("127.0.0.1", mode, None).await),
            want,
            "{mode:?}"
        );
    }
}

#[tokio::test]
async fn failed_handshake_never_falls_back_to_plain() {
    let dir = workdir();
    run(
        "openssl",
        &[
            "req",
            "-x509",
            "-x509v1",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-days",
            "2",
            "-subj",
            "/CN=localhost",
            "-keyout",
            "v1.key",
            "-out",
            "v1.pem",
        ],
        dir,
    );
    let old_cert = ["--ssl-cert=../v1.pem", "--ssl-key=../v1.key"];
    let old_tls = [
        OWN_CERT[0],
        OWN_CERT[1],
        "--tls-version=TLSv1.1",
        "--ssl-cipher=ALL:@SECLEVEL=0",
    ];
    for args in [&old_cert[..], &old_tls[..]] {
        let _server = Server::start(args).await;
        assert_eq!(
            code(connect("127.0.0.1", TlsMode::Off, None).await),
            "connected, encrypted=false",
            "{args:?}"
        );
        for mode in [TlsMode::Preferred, TlsMode::Required] {
            assert_eq!(
                code(connect("127.0.0.1", mode, None).await),
                "tls_failed",
                "{mode:?} {args:?}"
            );
        }
    }
}

/// Sends one request and returns status, cookie and JSON body.
fn http(
    port: u16,
    method: &str,
    path: &str,
    cookie: &str,
    body: &JsonValue,
) -> (u16, String, JsonValue) {
    let body = body.to_string();
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nX-Whoopsql: \
         1\r\nCookie: {cookie}\r\nContent-Type: application/json\r\nContent-Length: \
         {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut text = String::new();
    s.read_to_string(&mut text).unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    let cookie = head
        .lines()
        .find_map(|l| {
            l.to_ascii_lowercase()
                .starts_with("set-cookie:")
                .then(|| l[11..].trim())
        })
        .map_or(String::new(), |c| c.split(';').next().unwrap().to_string());
    (
        status,
        cookie,
        serde_json::from_str(body).unwrap_or(JsonValue::Null),
    )
}

#[tokio::test]
async fn program_reads_the_authority_file() {
    let _server = Server::start(&OWN_CERT).await;
    for (ca, want) in [("ca.pem", 200), ("other.pem", 400)] {
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let mut app = Command::new(env!("CARGO_BIN_EXE_whoopsql"))
            .env("WHOOPSQL_LISTEN", format!("127.0.0.1:{port}"))
            .env("WHOOPSQL_PASSWORD", "pw")
            .env("WHOOPSQL_DB_TLS", "verify")
            .env("WHOOPSQL_DB_TLS_CA", workdir().join(ca))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        for _ in 0..100 {
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let result = std::panic::catch_unwind(|| {
            let (status, cookie, _) = http(
                port,
                "POST",
                "/api/auth/login",
                "",
                &json!({"password": "pw"}),
            );
            assert_eq!(status, 200);
            let body = json!({"host": "localhost", "port": PORT, "user": "root", "password": ""});
            http(port, "POST", "/api/connect", &cookie, &body)
        });
        let _ = app.kill();
        let _ = app.wait();
        let (status, _, body) = result.unwrap();
        assert_eq!(status, want, "{ca}: {body}");
        if want == 200 {
            assert_eq!(body["encrypted"], json!(true), "{body}");
        } else {
            assert_eq!(body["error"]["code"], "tls_untrusted", "{body}");
        }
    }
}

#[tokio::test]
async fn never_moves_to_the_socket_path_of_the_server() {
    let _server = Server::start(&[]).await;
    // Another program now owns the path that the server reports as its socket
    let path = workdir().join("db.sock");
    std::fs::remove_file(&path).unwrap();
    let decoy = UnixListener::bind(&path).unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let seen = hits.clone();
    std::thread::spawn(move || {
        for _ in decoy.incoming() {
            seen.fetch_add(1, Ordering::SeqCst);
        }
    });

    for mode in [TlsMode::Off, TlsMode::Required] {
        let cfg = ConnectConfig {
            host: "127.0.0.1".to_string(),
            port: PORT,
            user: "root".to_string(),
            password: SecretString::new(String::new()),
            database: None,
        };
        let session = DbSession::connect_with(cfg, &TlsConfig { mode, ca: None })
            .await
            .unwrap();
        let mut c = session.get_conn().await.unwrap();
        let socket: Option<String> = c.query_first("SELECT @@socket").await.unwrap();
        assert_eq!(
            socket.as_deref(),
            path.to_str(),
            "the server must report the path under test"
        );
        drop(c);

        // Cancel opens its own connection outside the pool
        let store = Arc::new(PlanStore::new());
        let plan = plan_sql(&session, &store, None, "SELECT SLEEP(10)")
            .await
            .unwrap();
        let req = RunRequest {
            plan_id: plan.plan_id.clone(),
            statement_id: plan.statements[0].id.clone(),
            with_undo: false,
            accepted: true,
        };
        let (plan_id, statement_id) = (req.plan_id.clone(), req.statement_id.clone());
        let (s2, st2) = (session.clone(), store.clone());
        let started = std::time::Instant::now();
        let running =
            tokio::spawn(async move { run_planned_statement(&s2, &st2, &req).await.is_ok() });
        tokio::time::sleep(Duration::from_millis(500)).await;
        session.cancel_query(&plan_id, &statement_id).await.unwrap();
        let _ = running.await.unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "cancel must reach the right server"
        );
        let _ = session.disconnect().await;
    }
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "a connection went to the socket path"
    );
}
