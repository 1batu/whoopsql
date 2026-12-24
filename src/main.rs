use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use whoopsql::db::tls::{TlsConfig, TlsMode};
use whoopsql::error::SecretString;
use whoopsql::http::{
    AppState, AuthMode, DbDefaults, NetworkConfig, ServerConfig, build_router, extract_hostname,
    generate_secret_token, spawn_idle_reaper,
};

const DEFAULT_LISTEN: &str = "127.0.0.1:8306";
const DEFAULT_DB_PORT: u16 = 3306;

fn main() {
    let cli = match parse_cli() {
        Ok(c) => c,
        Err(msg) => {
            eprintln!("whoopsql argument error: {msg}");
            std::process::exit(2);
        }
    };

    if cli.health {
        let listen = resolve_listen_addr(&cli);
        std::process::exit(run_health_check(listen.port()));
    }

    let listen = resolve_listen_addr(&cli);
    let (config, network) = match load_server_config().and_then(|c| Ok((c, load_network_config()?)))
    {
        Ok(c) => c,
        Err(msg) => {
            eprintln!("whoopsql config error: {msg}");
            std::process::exit(1);
        }
    };

    // Limit tokio to 2 worker threads to keep idle RAM and CPU minimal
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("Failed to build tokio runtime");

    rt.block_on(async move {
        if let Err(err) = serve(listen, config, network).await {
            eprintln!("whoopsql error: {err}");
            std::process::exit(1);
        }
    });
}

async fn serve(
    addr: SocketAddr,
    config: ServerConfig,
    network: NetworkConfig,
) -> std::io::Result<()> {
    let startup_token = match config.auth_mode {
        AuthMode::Token => {
            let tok = generate_secret_token().expect("Failed to generate startup token");
            Some(tok)
        }
        AuthMode::Password(_) => None,
    };

    let state =
        Arc::new(AppState::with_config(config, startup_token.clone()).with_network(network));
    spawn_idle_reaper(state.clone());
    let app = build_router(state);

    let listener = TcpListener::bind(addr).await?;

    if let Some(tok) = startup_token {
        let display_host = if addr.ip().is_unspecified() {
            "127.0.0.1".to_string()
        } else {
            addr.ip().to_string()
        };
        println!(
            "WhoopSQL listening on http://{display_host}:{}/?token={tok}",
            addr.port()
        );
    } else {
        println!("WhoopSQL listening on http://{addr} (password login enabled)");
    }

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

struct CliArgs {
    health: bool,
    port: Option<u16>,
    listen: Option<String>,
}

fn parse_cli() -> Result<CliArgs, String> {
    let mut out = CliArgs {
        health: false,
        port: None,
        listen: None,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--version" {
            println!("whoopsql {}", env!("CARGO_PKG_VERSION"));
            std::process::exit(0);
        } else if arg == "--health" {
            out.health = true;
        } else if arg == "--port" {
            let val = args
                .next()
                .ok_or_else(|| "--port requires a port number".to_string())?;
            let p = val
                .parse::<u16>()
                .map_err(|_| format!("Invalid port value: {val}"))?;
            out.port = Some(p);
        } else if let Some(val) = arg.strip_prefix("--port=") {
            let p = val
                .parse::<u16>()
                .map_err(|_| format!("Invalid port value: {val}"))?;
            out.port = Some(p);
        } else if arg == "--listen" {
            let val = args
                .next()
                .ok_or_else(|| "--listen requires an ip:port address".to_string())?;
            out.listen = Some(val);
        } else if let Some(val) = arg.strip_prefix("--listen=") {
            if val.is_empty() {
                return Err("--listen cannot be empty".to_string());
            }
            out.listen = Some(val.to_string());
        } else {
            return Err(format!("Unknown argument: {arg}"));
        }
    }
    Ok(out)
}

fn resolve_listen_addr(cli: &CliArgs) -> SocketAddr {
    let base = cli
        .listen
        .clone()
        .or_else(|| std::env::var("WHOOPSQL_LISTEN").ok())
        .unwrap_or_else(|| DEFAULT_LISTEN.to_string());

    let mut addr: SocketAddr = base.parse().unwrap_or_else(|_| {
        eprintln!("Invalid listen address: {base}");
        std::process::exit(1);
    });

    if let Some(p) = cli.port {
        addr.set_port(p);
    }
    addr
}

fn load_server_config() -> Result<ServerConfig, String> {
    let allowed_hosts = parse_allowed_hosts()?;

    let password = read_password_from_env()?;
    let auth_mode = if let Some(pw) = password {
        AuthMode::Password(SecretString::new(pw))
    } else {
        AuthMode::Token
    };

    let secure_cookie = env_bool("WHOOPSQL_SECURE_COOKIE");
    let db_host = non_empty_env("WHOOPSQL_DB_HOST");
    let mut db_port = match non_empty_env("WHOOPSQL_DB_PORT") {
        Some(raw) => Some(
            raw.parse::<u16>()
                .map_err(|_| format!("Invalid WHOOPSQL_DB_PORT: {raw}"))?,
        ),
        None => None,
    };
    let db_user = non_empty_env("WHOOPSQL_DB_USER");
    let locked = env_bool("WHOOPSQL_DB_LOCK");

    if locked {
        if db_host.is_none() {
            return Err("WHOOPSQL_DB_LOCK=1 requires WHOOPSQL_DB_HOST to be set".to_string());
        }
        // Lock port to 3306 by default when WHOOPSQL_DB_PORT is omitted
        if db_port.is_none() {
            db_port = Some(DEFAULT_DB_PORT);
        }
    }

    Ok(ServerConfig {
        allowed_hosts,
        auth_mode,
        secure_cookie,
        db_defaults: DbDefaults {
            host: db_host,
            port: db_port,
            user: db_user,
            locked,
        },
    })
}

fn load_network_config() -> Result<NetworkConfig, String> {
    let mode = match non_empty_env("WHOOPSQL_DB_TLS") {
        Some(raw) => Some(TlsMode::parse(&raw).ok_or_else(|| {
            format!("Invalid WHOOPSQL_DB_TLS: {raw}. Use off, preferred, required or verify")
        })?),
        None => None,
    };

    let ca = match non_empty_env("WHOOPSQL_DB_TLS_CA") {
        Some(path) => {
            if mode != Some(TlsMode::Verify) {
                return Err("WHOOPSQL_DB_TLS_CA requires WHOOPSQL_DB_TLS=verify".to_string());
            }
            let pem = std::fs::read(&path)
                .map_err(|e| format!("Failed to read WHOOPSQL_DB_TLS_CA: {e}"))?;
            if !String::from_utf8_lossy(&pem).contains("-----BEGIN CERTIFICATE-----") {
                return Err("WHOOPSQL_DB_TLS_CA has no PEM certificate in it".to_string());
            }
            Some(pem)
        }
        None => None,
    };

    let mut trusted_proxies = Vec::new();
    for entry in non_empty_env("WHOOPSQL_TRUSTED_PROXY")
        .unwrap_or_default()
        .split(',')
    {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let ip: IpAddr = entry
            .parse()
            .map_err(|_| format!("Invalid address in WHOOPSQL_TRUSTED_PROXY: {entry}"))?;
        trusted_proxies.push(ip.to_canonical());
    }

    Ok(NetworkConfig {
        db_tls: TlsConfig {
            mode: mode.unwrap_or_default(),
            ca,
        },
        db_tls_set: mode.is_some(),
        trusted_proxies,
    })
}

fn parse_allowed_hosts() -> Result<Vec<String>, String> {
    let mut hosts = vec!["127.0.0.1".to_string(), "localhost".to_string()];
    let Some(raw) = non_empty_env("WHOOPSQL_ALLOWED_HOSTS") else {
        return Ok(hosts);
    };

    hosts.clear();
    for entry in raw.split(',') {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.contains('*') {
            return Err("Wildcards are not allowed in WHOOPSQL_ALLOWED_HOSTS".to_string());
        }
        let host = extract_hostname(trimmed);
        if host.is_empty() {
            return Err(format!("Invalid host in WHOOPSQL_ALLOWED_HOSTS: {trimmed}"));
        }
        if !hosts.iter().any(|h| h.eq_ignore_ascii_case(host)) {
            hosts.push(host.to_string());
        }
    }

    if hosts.is_empty() {
        return Err("WHOOPSQL_ALLOWED_HOSTS cannot be empty".to_string());
    }

    // Always keep loopback allowed so local health checks succeed
    if !hosts.iter().any(|h| h == "127.0.0.1") {
        hosts.push("127.0.0.1".to_string());
    }
    Ok(hosts)
}

fn read_password_from_env() -> Result<Option<String>, String> {
    if let Some(path) = non_empty_env("WHOOPSQL_PASSWORD_FILE") {
        let content = std::fs::read_to_string(&path)
            .map_err(|e| format!("Failed to read WHOOPSQL_PASSWORD_FILE: {e}"))?;
        let trimmed = content.trim_end_matches(&['\r', '\n'][..]).to_string();
        if trimmed.is_empty() {
            return Err("WHOOPSQL_PASSWORD_FILE is empty".to_string());
        }
        return Ok(Some(trimmed));
    }

    Ok(non_empty_env("WHOOPSQL_PASSWORD"))
}

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn env_bool(name: &str) -> bool {
    matches!(
        non_empty_env(name).as_deref(),
        Some("1" | "true" | "TRUE" | "yes" | "YES")
    )
}

/// Checks local server health over loopback without requiring curl or a shell.
fn run_health_check(port: u16) -> i32 {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let timeout = Duration::from_secs(2);
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, timeout) else {
        return 1;
    };
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    let req =
        format!("GET /health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    if stream.write_all(req.as_bytes()).is_err() {
        return 1;
    }

    let mut buf = [0u8; 64];
    let Ok(n) = stream.read(&mut buf) else {
        return 1;
    };
    let head = String::from_utf8_lossy(&buf[..n]);
    if head.starts_with("HTTP/1.1 200") || head.starts_with("HTTP/1.0 200") {
        0
    } else {
        1
    }
}
