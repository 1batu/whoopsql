pub mod routes;

use crate::db::tls::{TlsConfig, TlsMode};
use crate::db::{DbSession, random_hex_id};
use crate::error::{AppError, SecretString};
use crate::undo::plan::PlanStore;
use axum::Router;
use axum::extract::{Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{delete, get, post};
use rust_embed::Embed;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, RwLock};

const SESSION_COOKIE_NAME: &str = "whoopsql_session";
const IDLE_SESSION_TTL: Duration = Duration::from_secs(30 * 60);
const MAX_SESSIONS: usize = 32;
const LOGIN_WINDOW: Duration = Duration::from_secs(60);
const MAX_LOGIN_FAILURES: usize = 5;
const MAX_TRACKED_LOGIN_IPS: usize = 1024;

#[derive(Embed)]
#[folder = "ui/dist"]
struct UiAssets;

#[derive(Debug, Clone, Serialize)]
pub struct DbDefaults {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    pub locked: bool,
}

#[derive(Clone)]
pub enum AuthMode {
    Token,
    Password(SecretString),
}

#[derive(Clone)]
pub struct ServerConfig {
    pub allowed_hosts: Vec<String>,
    pub auth_mode: AuthMode,
    pub secure_cookie: bool,
    pub db_defaults: DbDefaults,
}

impl ServerConfig {
    pub fn local_default() -> Self {
        Self {
            allowed_hosts: vec!["127.0.0.1".to_string(), "localhost".to_string()],
            auth_mode: AuthMode::Token,
            secure_cookie: false,
            db_defaults: DbDefaults {
                host: None,
                port: None,
                user: None,
                locked: false,
            },
        }
    }
}

/// How the server talks to the database and which proxies it believes.
#[derive(Debug, Clone, Default)]
pub struct NetworkConfig {
    pub db_tls: TlsConfig,
    /// True when the operator set the mode. Users may then only choose a stricter one.
    pub db_tls_set: bool,
    pub trusted_proxies: Vec<IpAddr>,
}

impl NetworkConfig {
    pub fn tls_for(&self, asked: Option<TlsMode>) -> Result<TlsConfig, AppError> {
        let mode = asked.unwrap_or(self.db_tls.mode);
        if self.db_tls_set && mode < self.db_tls.mode {
            return Err(AppError::forbidden(
                "tls_locked",
                "The server configuration requires stronger encryption",
            ));
        }
        Ok(TlsConfig {
            mode,
            ca: self.db_tls.ca.clone(),
        })
    }

    /// Address that counts for the login limit. The last X-Forwarded-For entry is the one the
    /// trusted proxy wrote itself, anything before it may come from the visitor.
    pub fn client_ip(&self, peer: IpAddr, headers: &HeaderMap) -> IpAddr {
        let peer = peer.to_canonical();
        if !self.trusted_proxies.contains(&peer) {
            return peer;
        }
        headers
            .get_all("x-forwarded-for")
            .iter()
            .next_back()
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.rsplit(',').next())
            .and_then(|v| v.trim().parse::<IpAddr>().ok())
            .map_or(peer, |ip| ip.to_canonical())
    }
}

/// Tracks active in-flight work on a session so long queries and exports are never reaped.
/// Not Clone on purpose: each guard counts once, so share it through an Arc.
pub struct ActiveOpGuard {
    counter: Arc<AtomicUsize>,
    last_seen: Arc<Mutex<Instant>>,
    notify: Arc<Notify>,
}

impl ActiveOpGuard {
    fn acquire(
        counter: Arc<AtomicUsize>,
        last_seen: Arc<Mutex<Instant>>,
        notify: Arc<Notify>,
    ) -> Self {
        counter.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut ts) = last_seen.lock() {
            *ts = Instant::now();
        }
        Self {
            counter,
            last_seen,
            notify,
        }
    }
}

impl Drop for ActiveOpGuard {
    fn drop(&mut self) {
        if let Ok(mut ts) = self.last_seen.lock() {
            *ts = Instant::now();
        }
        let prev = self.counter.fetch_sub(1, Ordering::AcqRel);
        if prev == 1 {
            self.notify.notify_one();
        }
    }
}

pub struct ClientSession {
    pub db: Option<DbSession>,
    pub plan_store: Arc<PlanStore>,
    pub last_seen: Arc<Mutex<Instant>>,
    pub active_ops: Arc<AtomicUsize>,
}

impl ClientSession {
    fn new() -> Self {
        Self {
            db: None,
            plan_store: Arc::new(PlanStore::new()),
            last_seen: Arc::new(Mutex::new(Instant::now())),
            active_ops: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn last_seen_at(&self) -> Instant {
        self.last_seen
            .lock()
            .map(|g| *g)
            .unwrap_or_else(|_| Instant::now())
    }

    fn is_busy(&self) -> bool {
        self.active_ops.load(Ordering::Acquire) > 0
    }
}

/// Request extension carrying the authenticated browser session key.
#[derive(Debug, Clone)]
pub struct SessionKey(pub String);

pub struct AppState {
    pub sessions: RwLock<HashMap<String, ClientSession>>,
    pub config: ServerConfig,
    pub network: NetworkConfig,
    pub sweep_notify: Arc<Notify>,
    one_time_token: Mutex<Option<String>>,
    login_failures: Mutex<HashMap<IpAddr, VecDeque<Instant>>>,
}

impl AppState {
    pub fn new(one_time_token: String) -> Self {
        Self::with_config(ServerConfig::local_default(), Some(one_time_token))
    }

    pub fn with_config(config: ServerConfig, one_time_token: Option<String>) -> Self {
        Self {
            sessions: RwLock::new(HashMap::new()),
            config,
            network: NetworkConfig::default(),
            sweep_notify: Arc::new(Notify::new()),
            one_time_token: Mutex::new(one_time_token),
            login_failures: Mutex::new(HashMap::new()),
        }
    }

    pub fn with_network(mut self, network: NetworkConfig) -> Self {
        self.network = network;
        self
    }

    pub fn is_allowed_host(&self, host_header: &str) -> bool {
        let hostname = extract_hostname(host_header);
        if hostname.is_empty() {
            return false;
        }
        self.config
            .allowed_hosts
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(hostname))
    }

    pub fn auth_mode_name(&self) -> &'static str {
        match self.config.auth_mode {
            AuthMode::Token => "token",
            AuthMode::Password(_) => "password",
        }
    }

    pub fn is_token_mode(&self) -> bool {
        matches!(self.config.auth_mode, AuthMode::Token)
    }

    pub fn format_session_cookie(&self, value: &str) -> String {
        if self.config.secure_cookie {
            format!("{SESSION_COOKIE_NAME}={value}; HttpOnly; SameSite=Strict; Path=/; Secure")
        } else {
            format!("{SESSION_COOKIE_NAME}={value}; HttpOnly; SameSite=Strict; Path=/")
        }
    }

    pub fn format_clear_cookie(&self) -> String {
        if self.config.secure_cookie {
            format!("{SESSION_COOKIE_NAME}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0; Secure")
        } else {
            format!("{SESSION_COOKIE_NAME}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0")
        }
    }

    /// Expires idle database connections and (in password mode) idle browser sessions.
    pub async fn sweep_idle_sessions(&self) {
        let now = Instant::now();
        let token_mode = self.is_token_mode();

        let expired_dbs: Vec<DbSession> = {
            let mut map = self.sessions.write().await;
            let mut dbs = Vec::new();
            let mut remove_keys = Vec::new();

            for (k, s) in map.iter_mut() {
                if s.is_busy() {
                    continue;
                }
                if now.duration_since(s.last_seen_at()) < IDLE_SESSION_TTL {
                    continue;
                }
                if token_mode {
                    // In token mode keep the browser cookie alive and only close the idle DB pool
                    if let Some(db) = s.db.take() {
                        s.plan_store = Arc::new(PlanStore::new());
                        dbs.push(db);
                    }
                } else {
                    remove_keys.push(k.clone());
                }
            }

            for k in remove_keys {
                if let Some(s) = map.remove(&k)
                    && let Some(db) = s.db
                {
                    dbs.push(db);
                }
            }
            dbs
        };

        for db in expired_dbs {
            let _ = db.disconnect().await;
        }
    }

    /// Computes the earliest upcoming idle expiry instant, or None if nothing needs reaping.
    pub async fn next_expiry_deadline(&self) -> Option<Instant> {
        let token_mode = self.is_token_mode();
        let map = self.sessions.read().await;
        let mut earliest: Option<Instant> = None;

        for s in map.values() {
            if s.is_busy() {
                continue;
            }
            if token_mode && s.db.is_none() {
                continue;
            }
            let due = s.last_seen_at() + IDLE_SESSION_TTL;
            earliest = Some(match earliest {
                Some(cur) if cur <= due => cur,
                _ => due,
            });
        }
        earliest
    }

    pub async fn create_session(&self) -> Result<String, AppError> {
        self.sweep_idle_sessions().await;
        let cookie_val = generate_secret_token()
            .ok_or_else(|| AppError::internal("rng_error", "Failed to create session"))?;

        {
            let mut map = self.sessions.write().await;
            if map.len() >= MAX_SESSIONS {
                // Evict only an idle session without an active database connection
                let evict_key = map
                    .iter()
                    .filter(|(_, s)| !s.is_busy() && s.db.is_none())
                    .min_by_key(|(_, s)| s.last_seen_at())
                    .map(|(k, _)| k.clone());

                if let Some(k) = evict_key {
                    map.remove(&k);
                } else {
                    return Err(AppError::new(
                        503,
                        "too_many_sessions",
                        "Maximum number of active sessions reached",
                    ));
                }
            }
            map.insert(cookie_val.clone(), ClientSession::new());
        }

        self.sweep_notify.notify_one();
        Ok(cookie_val)
    }

    async fn redeem_token(&self, candidate: &str) -> Result<String, AppError> {
        if !matches!(self.config.auth_mode, AuthMode::Token) {
            return Err(AppError::unauthorized(
                "invalid_token",
                "Token login is not enabled",
            ));
        }
        {
            let mut tok_guard = self
                .one_time_token
                .lock()
                .map_err(|_| AppError::internal("lock_error", "Token lock poisoned"))?;
            let Some(expected) = tok_guard.as_deref() else {
                return Err(AppError::unauthorized(
                    "invalid_token",
                    "One-time token is invalid or used",
                ));
            };
            if !constant_time_eq(expected.as_bytes(), candidate.as_bytes()) {
                return Err(AppError::unauthorized(
                    "invalid_token",
                    "One-time token is invalid or used",
                ));
            }
            *tok_guard = None;
        }
        self.create_session().await
    }

    pub async fn login_with_password(
        &self,
        client_ip: IpAddr,
        candidate: &str,
    ) -> Result<String, AppError> {
        let expected = match &self.config.auth_mode {
            AuthMode::Password(secret) => secret.expose(),
            AuthMode::Token => {
                return Err(AppError::bad_request(
                    "password_login_disabled",
                    "Password login is not enabled",
                ));
            }
        };

        {
            let mut by_ip = self
                .login_failures
                .lock()
                .map_err(|_| AppError::internal("lock_error", "Auth lock poisoned"))?;
            let now = Instant::now();

            // Prune stale IP entries when table grows so memory stays bounded
            if by_ip.len() >= MAX_TRACKED_LOGIN_IPS {
                by_ip.retain(|_, q| {
                    while let Some(&front) = q.front() {
                        if now.duration_since(front) >= LOGIN_WINDOW {
                            q.pop_front();
                        } else {
                            break;
                        }
                    }
                    !q.is_empty()
                });
            }

            let failures = by_ip.entry(client_ip).or_default();
            while let Some(&front) = failures.front() {
                if now.duration_since(front) >= LOGIN_WINDOW {
                    failures.pop_front();
                } else {
                    break;
                }
            }
            if failures.len() >= MAX_LOGIN_FAILURES {
                return Err(AppError::new(
                    429,
                    "too_many_attempts",
                    "Too many failed login attempts. Try again in a minute.",
                ));
            }

            if !constant_time_eq(expected.as_bytes(), candidate.as_bytes()) {
                failures.push_back(now);
                return Err(AppError::unauthorized(
                    "invalid_password",
                    "Invalid password",
                ));
            }
            by_ip.remove(&client_ip);
        }

        self.create_session().await
    }

    pub async fn authenticate_cookie(
        &self,
        headers: &HeaderMap,
    ) -> Option<(String, Arc<ActiveOpGuard>)> {
        let candidate = extract_cookie_value(headers, SESSION_COOKIE_NAME)?;
        let now = Instant::now();
        let token_mode = self.is_token_mode();

        let mut map = self.sessions.write().await;
        // Compare keys in constant time, because a map lookup could leak timing
        let found = map
            .keys()
            .find(|k| constant_time_eq(k.as_bytes(), candidate.as_bytes()))
            .cloned()?;

        let expired = {
            let sess = map.get(&found)?;
            !sess.is_busy() && now.duration_since(sess.last_seen_at()) >= IDLE_SESSION_TTL
        };

        if expired {
            if token_mode {
                if let Some(sess) = map.get_mut(&found)
                    && let Some(db) = sess.db.take()
                {
                    sess.plan_store = Arc::new(PlanStore::new());
                    tokio::spawn(async move {
                        let _ = db.disconnect().await;
                    });
                }
            } else {
                if let Some(removed) = map.remove(&found)
                    && let Some(db) = removed.db
                {
                    tokio::spawn(async move {
                        let _ = db.disconnect().await;
                    });
                }
                return None;
            }
        }

        let sess = map.get(&found)?;
        let guard = ActiveOpGuard::acquire(
            sess.active_ops.clone(),
            sess.last_seen.clone(),
            self.sweep_notify.clone(),
        );
        Some((found, Arc::new(guard)))
    }

    /// Checks whether the cookie maps to a live session without counting as an active operation.
    pub async fn has_live_cookie(&self, headers: &HeaderMap) -> bool {
        let Some(candidate) = extract_cookie_value(headers, SESSION_COOKIE_NAME) else {
            return false;
        };
        let map = self.sessions.read().await;
        map.keys()
            .any(|k| constant_time_eq(k.as_bytes(), candidate.as_bytes()))
    }
}

/// Spawns a single event-driven timer task that reaps idle sessions without polling.
pub fn spawn_idle_reaper(state: Arc<AppState>) {
    tokio::spawn(async move {
        loop {
            let next = state.next_expiry_deadline().await;
            match next {
                None => {
                    state.sweep_notify.notified().await;
                }
                Some(deadline) => {
                    let target = tokio::time::Instant::from_std(deadline);
                    tokio::select! {
                        _ = tokio::time::sleep_until(target) => {
                            state.sweep_idle_sessions().await;
                        }
                        _ = state.sweep_notify.notified() => {}
                    }
                }
            }
        }
    });
}

pub fn generate_secret_token() -> Option<String> {
    let mut buf = [0u8; 32];
    getrandom::fill(&mut buf).ok()?;
    let mut out = String::with_capacity(64);
    for b in buf {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    Some(out)
}

fn extract_cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    let prefix = format!("{name}=");
    for part in raw.split(';') {
        if let Some(val) = part.trim().strip_prefix(&prefix) {
            return Some(val);
        }
    }
    None
}

/// Extracts the bare hostname from a Host header by stripping any optional port.
pub fn extract_hostname(host: &str) -> &str {
    let trimmed = host.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        return rest.split(']').next().unwrap_or("");
    }
    trimmed.split(':').next().unwrap_or("")
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        (status, axum::Json(self.to_payload())).into_response()
    }
}

pub fn build_router(state: Arc<AppState>) -> Router {
    let public_api = Router::new()
        .route("/auth/status", get(routes::auth_status))
        .route(
            "/auth/login",
            post(routes::auth_login).layer(middleware::from_fn(csrf_header_middleware)),
        );

    let protected_api = Router::new()
        .route("/auth/logout", post(routes::auth_logout))
        .route("/connect", post(routes::connect))
        .route("/session", get(routes::session))
        .route("/disconnect", post(routes::disconnect))
        .route("/databases", get(routes::databases))
        .route("/tables", get(routes::tables))
        .route("/schema", get(routes::schema))
        .route("/table", get(routes::table))
        .route("/rows", get(routes::rows).post(routes::rows_query))
        .route("/count", post(routes::count))
        .route("/export", post(routes::export))
        .route("/edit/plan", post(routes::edit_plan))
        .route("/edit/apply", post(routes::edit_apply))
        .route("/cell", get(routes::cell))
        .route("/plan", post(routes::plan))
        .route("/run", post(routes::run))
        .route("/cancel", post(routes::cancel))
        .route("/changes", get(routes::changes))
        .route("/changes/{id}/rows", get(routes::change_rows))
        .route("/changes/{id}/undo", post(routes::undo_change))
        .route("/changes/{id}/backup", delete(routes::delete_backup))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            api_auth_middleware,
        ));

    Router::new()
        .route("/health", get(health_handler))
        .nest("/api", public_api.merge(protected_api))
        .route("/", get(index_handler))
        .fallback(get(static_handler))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            host_guard_middleware,
        ))
        .with_state(state)
}

async fn health_handler() -> &'static str {
    "ok"
}

async fn host_guard_middleware(
    State(state): State<Arc<AppState>>,
    req: Request,
    next: Next,
) -> Response {
    // Reject unexpected Host headers to block DNS rebinding attacks
    let Some(host) = req
        .headers()
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
    else {
        return AppError::forbidden("invalid_host", "Missing Host header").into_response();
    };
    if !state.is_allowed_host(host) {
        return AppError::forbidden("invalid_host", "Host header is not allowed").into_response();
    }
    next.run(req).await
}

async fn csrf_header_middleware(req: Request, next: Next) -> Response {
    let valid_csrf = req
        .headers()
        .get("x-whoopsql")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == "1");
    if !valid_csrf {
        return AppError::forbidden("csrf_header_required", "Missing required X-Whoopsql header")
            .into_response();
    }
    next.run(req).await
}

async fn api_auth_middleware(
    State(state): State<Arc<AppState>>,
    mut req: Request,
    next: Next,
) -> Response {
    let Some((session_key, active_guard)) = state.authenticate_cookie(req.headers()).await else {
        return AppError::unauthorized("unauthorized", "Valid session cookie is required")
            .into_response();
    };

    let method = req.method().clone();
    if !matches!(method, Method::GET | Method::HEAD | Method::OPTIONS) {
        let valid_csrf = req
            .headers()
            .get("x-whoopsql")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v == "1");
        if !valid_csrf {
            return AppError::forbidden(
                "csrf_header_required",
                "Missing required X-Whoopsql header",
            )
            .into_response();
        }
    }

    req.extensions_mut().insert(SessionKey(session_key));
    req.extensions_mut().insert(active_guard.clone());
    let resp = next.run(req).await;
    drop(active_guard);
    resp
}

#[derive(Deserialize)]
struct IndexQuery {
    token: Option<String>,
}

async fn index_handler(
    State(state): State<Arc<AppState>>,
    Query(q): Query<IndexQuery>,
) -> Response {
    if let Some(tok) = q.token.as_deref() {
        let cookie_val = match state.redeem_token(tok).await {
            Ok(v) => v,
            Err(err) => return err.into_response(),
        };
        let cookie = state.format_session_cookie(&cookie_val);
        let mut resp = Redirect::to("/").into_response();
        if let Ok(hv) = HeaderValue::from_str(&cookie) {
            resp.headers_mut().insert(header::SET_COOKIE, hv);
        }
        return resp;
    }

    serve_index_html()
}

async fn static_handler(req: Request) -> Response {
    let path = req.uri().path().trim_start_matches('/');
    if path.is_empty() || !path.contains('.') {
        return serve_index_html();
    }

    let Some(asset) = UiAssets::get(path) else {
        return StatusCode::NOT_FOUND.into_response();
    };

    let mime = mime_for_path(path);
    let mut resp = Response::new(axum::body::Body::from(asset.data.into_owned()));
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    resp.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    resp
}

fn serve_index_html() -> Response {
    let Some(asset) = UiAssets::get("index.html") else {
        return (StatusCode::NOT_FOUND, "UI assets not embedded").into_response();
    };

    let nonce = random_hex_id().unwrap_or_else(|_| "0000000000000000".to_string());
    let raw = String::from_utf8_lossy(&asset.data);
    let html = inject_csp_nonce(&raw, &nonce);

    let csp = format!(
        "default-src 'self'; script-src 'self' 'nonce-{nonce}'; style-src 'self' 'nonce-{nonce}'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'"
    );

    let mut resp = Response::new(axum::body::Body::from(html));
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    if let Ok(hv) = HeaderValue::from_str(&csp) {
        resp.headers_mut()
            .insert(header::CONTENT_SECURITY_POLICY, hv);
    }
    resp.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    resp
}

fn inject_csp_nonce(html: &str, nonce: &str) -> String {
    if html.contains("__CSP_NONCE__") {
        return html.replace("__CSP_NONCE__", nonce);
    }

    let meta = format!("<meta property=\"csp-nonce\" nonce=\"{nonce}\">");
    let with_meta = if let Some(idx) = html.find("<head>") {
        let pos = idx + "<head>".len();
        format!("{}{meta}{}", &html[..pos], &html[pos..])
    } else {
        format!("{meta}{html}")
    };

    with_meta
        .replace("<script ", &format!("<script nonce=\"{nonce}\" "))
        .replace("<style>", &format!("<style nonce=\"{nonce}\">"))
        .replace("<style ", &format!("<style nonce=\"{nonce}\" "))
}

fn mime_for_path(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "json" | "map" => "application/json; charset=utf-8",
        _ => "application/octet-stream",
    }
}
