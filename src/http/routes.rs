use crate::db::meta::{
    BrowseRowsResponse, CellResponse, DatabaseEntry, SchemaResponse, TableStructure, TableSummary,
    browse_rows, fetch_cell, get_db_schema, get_table_structure, list_databases, list_tables,
};
use crate::db::query::{
    CountQueryRequest, CountQueryResponse, ExportRequest, RowsQueryRequest, RowsQueryResponse,
    count_rows, query_rows, start_export_stream,
};
use crate::db::tls::TlsMode;
use crate::db::{ConnectConfig, DbSession, SessionInfo};
use crate::error::{AppError, Result, SecretString};
use crate::guard::StatementKind;
use crate::http::{ActiveOpGuard, AppState, DbDefaults, SessionKey};
use crate::undo::edit::{
    EditApplyResponse, EditBatchRequest, EditPlanResponse, apply_edit, plan_edit,
};
use crate::undo::exec::{RunRequest, RunResponse, run_planned_statement};
use crate::undo::plan::{PlanResponse, PlanStore, plan_sql};
use crate::undo::restore::{UndoRequest, UndoResult, undo_change_with};
use crate::undo::{
    ChangeRecord, ChangeRowsResponse, change_rows as load_change_rows, cleanup_expired_backups,
    delete_backup as run_delete_backup, list_changes, reconcile_pending, scan_orphans,
};
use axum::Json;
use axum::body::Body;
use axum::extract::{ConnectInfo, Extension, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use futures_util::stream;
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

#[derive(Deserialize)]
pub struct ConnectBody {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub database: Option<String>,
    pub tls: Option<TlsMode>,
}

#[derive(Serialize)]
pub struct OkResponse {
    pub ok: bool,
}

#[derive(Serialize)]
pub struct SessionResponse {
    #[serde(flatten)]
    pub info: SessionInfo,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub now: Option<String>,
}

impl SessionResponse {
    async fn of(sess: &DbSession) -> Self {
        Self {
            info: sess.info().clone(),
            now: sess.server_now().await,
        }
    }
}

#[derive(Serialize)]
pub struct AuthStatusResponse {
    pub authenticated: bool,
    pub mode: &'static str,
    pub defaults: LoginDefaults,
}

#[derive(Serialize)]
pub struct LoginDefaults {
    #[serde(flatten)]
    pub db: DbDefaults,
    pub tls: TlsMode,
    /// True when the operator set `tls`, which is then the loosest mode accepted.
    #[serde(rename = "tlsFixed")]
    pub tls_fixed: bool,
}

#[derive(Deserialize)]
pub struct LoginBody {
    pub password: String,
}

#[derive(Deserialize)]
pub struct DbQuery {
    pub db: String,
}

#[derive(Deserialize)]
pub struct TableQuery {
    pub db: String,
    pub name: String,
}

#[derive(Deserialize)]
pub struct RowsQuery {
    pub db: String,
    pub name: String,
    pub limit: Option<usize>,
    pub after: Option<String>,
}

#[derive(Deserialize)]
pub struct CellQuery {
    pub db: String,
    pub name: String,
    pub key: String,
    pub column: String,
}

#[derive(Deserialize)]
pub struct PlanBody {
    pub db: Option<String>,
    pub sql: String,
}

#[derive(Deserialize)]
pub struct CancelBody {
    #[serde(rename = "planId")]
    pub plan_id: Option<String>,
    #[serde(rename = "statementId")]
    pub statement_id: Option<String>,
    #[serde(rename = "queryId")]
    pub query_id: Option<String>,
}

#[derive(Serialize)]
pub struct CancelResponse {
    pub cancelled: bool,
}

#[derive(Deserialize)]
pub struct ChangesQuery {
    pub before: Option<String>,
}

#[derive(Deserialize)]
pub struct ChangeRowsQuery {
    pub limit: Option<usize>,
    pub after: Option<String>,
}

async fn current_db(state: &AppState, key: &SessionKey) -> Result<(DbSession, Arc<PlanStore>)> {
    let map = state.sessions.read().await;
    let client = map
        .get(&key.0)
        .ok_or_else(|| AppError::unauthorized("unauthorized", "Session expired"))?;
    let db = client
        .db
        .clone()
        .ok_or_else(|| AppError::unauthorized("not_connected", "No active database connection"))?;
    Ok((db, client.plan_store.clone()))
}

/// Runs a write to its end even if the browser drops the request halfway,
/// so a finished change is never left without its history row.
async fn run_detached<T: Send + 'static>(
    guard: Arc<ActiveOpGuard>,
    work: impl Future<Output = Result<T>> + Send + 'static,
) -> Result<T> {
    tokio::spawn(async move {
        let _guard = guard;
        work.await
    })
    .await
    .map_err(|_| AppError::internal("task_failed", "The operation stopped unexpectedly"))?
}

pub async fn auth_status(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Json<AuthStatusResponse> {
    state.sweep_idle_sessions().await;
    let authenticated = state.has_live_cookie(&headers).await;
    Json(AuthStatusResponse {
        authenticated,
        mode: state.auth_mode_name(),
        defaults: LoginDefaults {
            db: state.config.db_defaults.clone(),
            tls: state.network.db_tls.mode,
            tls_fixed: state.network.db_tls_set,
        },
    })
}

pub async fn auth_login(
    State(state): State<Arc<AppState>>,
    peer: Option<Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Json(body): Json<LoginBody>,
) -> Result<Response> {
    let ip = peer
        .map(|Extension(ConnectInfo(addr))| addr.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
    let ip = state.network.client_ip(ip, &headers);
    let cookie_val = state.login_with_password(ip, &body.password).await?;
    let cookie = state.format_session_cookie(&cookie_val);
    let mut resp = Json(OkResponse { ok: true }).into_response();
    if let Ok(hv) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, hv);
    }
    Ok(resp)
}

pub async fn auth_logout(
    State(state): State<Arc<AppState>>,
    Extension(key): Extension<SessionKey>,
) -> Result<Response> {
    let removed = {
        let mut map = state.sessions.write().await;
        map.remove(&key.0)
    };
    if let Some(client) = removed
        && let Some(db) = client.db
    {
        let _ = db.disconnect().await;
    }

    let clear = state.format_clear_cookie();
    let mut resp = Json(OkResponse { ok: true }).into_response();
    if let Ok(hv) = HeaderValue::from_str(&clear) {
        resp.headers_mut().insert(header::SET_COOKIE, hv);
    }
    Ok(resp)
}

pub async fn connect(
    State(state): State<Arc<AppState>>,
    Extension(key): Extension<SessionKey>,
    Json(body): Json<ConnectBody>,
) -> Result<Json<SessionResponse>> {
    // Enforce WHOOPSQL_DB_LOCK server-side so the panel cannot probe internal hosts
    if state.config.db_defaults.locked {
        let Some(allowed_host) = state.config.db_defaults.host.as_deref() else {
            return Err(AppError::forbidden(
                "host_locked",
                "Database host is locked by server configuration",
            ));
        };
        if !body.host.trim().eq_ignore_ascii_case(allowed_host) {
            return Err(AppError::forbidden(
                "host_locked",
                "Connecting to another host is not allowed",
            ));
        }
        if let Some(allowed_port) = state.config.db_defaults.port
            && body.port != allowed_port
        {
            return Err(AppError::forbidden(
                "host_locked",
                "Connecting to another port is not allowed",
            ));
        }
    }

    let tls = state.network.tls_for(body.tls)?;
    let cfg = ConnectConfig {
        host: body.host,
        port: body.port,
        user: body.user,
        password: SecretString::new(body.password),
        database: body.database,
    };

    let new_session = DbSession::connect_with(cfg, &tls).await?;
    let _ = reconcile_pending(&new_session).await;
    let _ = scan_orphans(&new_session).await;
    let _ = cleanup_expired_backups(&new_session).await;

    let info = SessionResponse::of(&new_session).await;
    let old = {
        let mut map = state.sessions.write().await;
        let client = map
            .get_mut(&key.0)
            .ok_or_else(|| AppError::unauthorized("unauthorized", "Session expired"))?;
        client.plan_store = Arc::new(PlanStore::new());
        client.db.replace(new_session)
    };
    if let Some(prev) = old {
        let _ = prev.disconnect().await;
    }
    state.sweep_notify.notify_one();

    Ok(Json(info))
}

pub async fn session(
    State(state): State<Arc<AppState>>,
    Extension(key): Extension<SessionKey>,
) -> Result<Json<SessionResponse>> {
    let (sess, _) = current_db(&state, &key).await?;
    Ok(Json(SessionResponse::of(&sess).await))
}

pub async fn disconnect(
    State(state): State<Arc<AppState>>,
    Extension(key): Extension<SessionKey>,
) -> Result<Json<OkResponse>> {
    let old = {
        let mut map = state.sessions.write().await;
        if let Some(client) = map.get_mut(&key.0) {
            client.plan_store = Arc::new(PlanStore::new());
            client.db.take()
        } else {
            None
        }
    };
    if let Some(prev) = old {
        let _ = prev.disconnect().await;
    }
    Ok(Json(OkResponse { ok: true }))
}

pub async fn databases(
    State(state): State<Arc<AppState>>,
    Extension(key): Extension<SessionKey>,
) -> Result<Json<Vec<DatabaseEntry>>> {
    let (sess, _) = current_db(&state, &key).await?;
    let mut conn = sess.get_conn().await?;
    let dbs = list_databases(&mut conn).await?;
    Ok(Json(dbs))
}

pub async fn tables(
    State(state): State<Arc<AppState>>,
    Extension(key): Extension<SessionKey>,
    Query(q): Query<DbQuery>,
) -> Result<Json<Vec<TableSummary>>> {
    let (sess, _) = current_db(&state, &key).await?;
    let mut conn = sess.get_conn().await?;
    let list = list_tables(&mut conn, &q.db).await?;
    Ok(Json(list))
}

pub async fn schema(
    State(state): State<Arc<AppState>>,
    Extension(key): Extension<SessionKey>,
    Query(q): Query<DbQuery>,
) -> Result<Json<SchemaResponse>> {
    let (sess, _) = current_db(&state, &key).await?;
    let mut conn = sess.get_conn().await?;
    let data = get_db_schema(&mut conn, &q.db).await?;
    Ok(Json(data))
}

pub async fn table(
    State(state): State<Arc<AppState>>,
    Extension(key): Extension<SessionKey>,
    Query(q): Query<TableQuery>,
) -> Result<Json<TableStructure>> {
    let (sess, _) = current_db(&state, &key).await?;
    let mut conn = sess.get_conn().await?;
    let details = get_table_structure(&mut conn, &q.db, &q.name).await?;
    Ok(Json(details))
}

pub async fn rows(
    State(state): State<Arc<AppState>>,
    Extension(key): Extension<SessionKey>,
    Query(q): Query<RowsQuery>,
) -> Result<Json<BrowseRowsResponse>> {
    let (sess, _) = current_db(&state, &key).await?;
    let mut conn = sess.get_conn().await?;
    let limit = q.limit.unwrap_or(200);
    let data = browse_rows(&mut conn, &q.db, &q.name, limit, q.after.as_deref()).await?;
    Ok(Json(data))
}

pub async fn rows_query(
    State(state): State<Arc<AppState>>,
    Extension(key): Extension<SessionKey>,
    Json(body): Json<RowsQueryRequest>,
) -> Result<Json<RowsQueryResponse>> {
    let (sess, _) = current_db(&state, &key).await?;
    let data = query_rows(&sess, &body).await?;
    Ok(Json(data))
}

pub async fn count(
    State(state): State<Arc<AppState>>,
    Extension(key): Extension<SessionKey>,
    Json(body): Json<CountQueryRequest>,
) -> Result<Json<CountQueryResponse>> {
    let (sess, _) = current_db(&state, &key).await?;
    let data = count_rows(&sess, &body).await?;
    Ok(Json(data))
}

pub async fn export(
    State(state): State<Arc<AppState>>,
    Extension(key): Extension<SessionKey>,
    Extension(active_guard): Extension<Arc<ActiveOpGuard>>,
    Json(body): Json<ExportRequest>,
) -> Result<Response> {
    let (sess, _) = current_db(&state, &key).await?;
    let (format, filename, rx) = start_export_stream(&sess, &body).await?;

    // Hold active_guard inside the stream state so the session cannot be reaped mid-export
    let byte_stream = stream::unfold((rx, active_guard), |(mut rx, guard)| async move {
        rx.recv().await.map(|item| (item, (rx, guard)))
    });

    let mut resp = Response::new(Body::from_stream(byte_stream));
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(format.content_type()),
    );
    if let Ok(disp) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
        resp.headers_mut().insert(header::CONTENT_DISPOSITION, disp);
    }
    resp.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Ok(resp)
}

pub async fn edit_plan(
    State(state): State<Arc<AppState>>,
    Extension(key): Extension<SessionKey>,
    Json(body): Json<EditBatchRequest>,
) -> Result<Json<EditPlanResponse>> {
    let (sess, _) = current_db(&state, &key).await?;
    let resp = plan_edit(&sess, &body).await?;
    Ok(Json(resp))
}

pub async fn edit_apply(
    State(state): State<Arc<AppState>>,
    Extension(key): Extension<SessionKey>,
    Extension(active_guard): Extension<Arc<ActiveOpGuard>>,
    Json(body): Json<EditBatchRequest>,
) -> Result<Json<EditApplyResponse>> {
    let (sess, _) = current_db(&state, &key).await?;
    let resp = run_detached(active_guard, async move { apply_edit(&sess, &body).await }).await?;
    Ok(Json(resp))
}

pub async fn cell(
    State(state): State<Arc<AppState>>,
    Extension(key): Extension<SessionKey>,
    Query(q): Query<CellQuery>,
) -> Result<Json<CellResponse>> {
    let (sess, _) = current_db(&state, &key).await?;
    let mut conn = sess.get_conn().await?;
    let data = fetch_cell(&mut conn, &q.db, &q.name, &q.key, &q.column).await?;
    Ok(Json(data))
}

pub async fn plan(
    State(state): State<Arc<AppState>>,
    Extension(key): Extension<SessionKey>,
    Json(body): Json<PlanBody>,
) -> Result<Json<PlanResponse>> {
    let (sess, plan_store) = current_db(&state, &key).await?;
    let resp = plan_sql(&sess, &plan_store, body.db.as_deref(), &body.sql).await?;
    Ok(Json(resp))
}

pub async fn run(
    State(state): State<Arc<AppState>>,
    Extension(key): Extension<SessionKey>,
    Extension(active_guard): Extension<Arc<ActiveOpGuard>>,
    Json(body): Json<RunRequest>,
) -> Result<Json<RunResponse>> {
    let (sess, plan_store) = current_db(&state, &key).await?;
    let stored = plan_store.get_statement(&body.plan_id, &body.statement_id)?;
    let resp = if stored.guarded.kind == StatementKind::Read {
        run_planned_statement(&sess, &plan_store, &body).await?
    } else {
        run_detached(active_guard, async move {
            run_planned_statement(&sess, &plan_store, &body).await
        })
        .await?
    };
    Ok(Json(resp))
}

pub async fn cancel(
    State(state): State<Arc<AppState>>,
    Extension(key): Extension<SessionKey>,
    Json(body): Json<CancelBody>,
) -> Result<Json<CancelResponse>> {
    let (sess, _) = current_db(&state, &key).await?;
    let cancelled = if let Some(qid) = body.query_id.as_deref() {
        sess.cancel_query("query", qid).await?
    } else if let (Some(pid), Some(sid)) = (body.plan_id.as_deref(), body.statement_id.as_deref()) {
        sess.cancel_query(pid, sid).await?
    } else {
        return Err(AppError::bad_request(
            "invalid_cancel",
            "Provide queryId or planId and statementId",
        ));
    };
    Ok(Json(CancelResponse { cancelled }))
}

pub async fn changes(
    State(state): State<Arc<AppState>>,
    Extension(key): Extension<SessionKey>,
    Query(q): Query<ChangesQuery>,
) -> Result<Json<Vec<ChangeRecord>>> {
    let (sess, _) = current_db(&state, &key).await?;
    let list = list_changes(&sess, q.before.as_deref(), 50).await?;
    Ok(Json(list))
}

pub async fn change_rows(
    State(state): State<Arc<AppState>>,
    Extension(key): Extension<SessionKey>,
    Path(id): Path<String>,
    Query(q): Query<ChangeRowsQuery>,
) -> Result<Json<ChangeRowsResponse>> {
    let (sess, _) = current_db(&state, &key).await?;
    let data = load_change_rows(&sess, &id, q.limit, q.after.as_deref()).await?;
    Ok(Json(data))
}

pub async fn undo_change(
    State(state): State<Arc<AppState>>,
    Extension(key): Extension<SessionKey>,
    Extension(active_guard): Extension<Arc<ActiveOpGuard>>,
    Path(id): Path<String>,
    body: Option<Json<UndoRequest>>,
) -> Result<Json<UndoResult>> {
    let (sess, _) = current_db(&state, &key).await?;
    let req = body.map(|b| b.0).unwrap_or_default();
    let res = run_detached(active_guard, async move {
        undo_change_with(&sess, &id, &req).await
    })
    .await?;
    Ok(Json(res))
}

pub async fn delete_backup(
    State(state): State<Arc<AppState>>,
    Extension(key): Extension<SessionKey>,
    Extension(active_guard): Extension<Arc<ActiveOpGuard>>,
    Path(id): Path<String>,
) -> Result<Json<OkResponse>> {
    let (sess, _) = current_db(&state, &key).await?;
    run_detached(
        active_guard,
        async move { run_delete_backup(&sess, &id).await },
    )
    .await?;
    Ok(Json(OkResponse { ok: true }))
}
