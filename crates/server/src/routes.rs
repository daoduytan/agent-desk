use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard, mpsc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agent_desk_core::AppInfo;
use agent_desk_core::acp::{AcpEvent, AcpManager, AgentModelInfo, PendingPermissionInfo};
use agent_desk_core::auto_approve::{
    AutoApproveConfig, AutoApproveManager, AutoApproveScope, AutoApproveVerdict,
    evaluate_auto_approve,
};
use agent_desk_core::gitdiff::{
    collect_session_diff_scope, compute_workspace_diff_summary, compute_workspace_file_diff,
};
use agent_desk_core::hooks::{
    HookEventPayload, fallback_hook_response, should_intercept_pre_tool_use,
};
use agent_desk_core::keepawake::KeepAwakeManager;
use agent_desk_core::models::{AgentType, ChatMessage, CoreError, Project, Session};
use agent_desk_core::network::AccessEndpoint;
use agent_desk_core::questions::{
    AskQuestionAnswer, AskQuestionItem, format_ask_question_hook_reason, is_ask_tool,
    parse_ask_question_items,
};
use agent_desk_core::settings_store::SettingsStore;
use agent_desk_core::skills::{SkillInfo, discover_installed_skills, skills_for_workspace};
use agent_desk_core::workspace::{WorkspacePaths, load_session_messages, load_workspace_snapshot};
use axum::body::Bytes;
use axum::extract::rejection::{ExtensionRejection, JsonRejection, QueryRejection};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, Path as AxumPath, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc as tokio_mpsc, watch};

use crate::ServerConfig;
use crate::auth::{
    build_auth_cookie_header, build_clear_auth_cookie_header, constant_time_eq, is_authorized,
};
use crate::hook_bridge::{HookBridge, HookDecision};
use crate::live::{ServerLiveState, ServerStreamingTurn, WsServerMessage};
use crate::push::{PushPayload, PushService, PushSubscription};
use crate::static_ui;

const DEFAULT_MESSAGES_LIMIT: usize = 30;
const MIN_MESSAGES_LIMIT: usize = 1;
const MAX_MESSAGES_LIMIT: usize = 200;
const WS_PING_INTERVAL: Duration = Duration::from_secs(30);

/// Out-of-band server events delivered to the desktop GPUI shell over `std::sync::mpsc`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerUiEvent {
    KeepAwakeChanged(bool),
    AccessUrlsUpdated(Vec<AccessEndpoint>),
    AutoApproveChanged(AutoApproveConfig),
    HookPermissionRequested(PendingPermissionInfo),
    HookPermissionResolved { perm_id: String, session_id: String },
}

/// Shared state passed to every Axum HTTP and WebSocket route handler.
pub struct AppServerState {
    pub config: ServerConfig,
    pub paths: WorkspacePaths,
    pub acp: Arc<AcpManager>,
    pub app_info: AppInfo,
    pub live: Arc<RwLock<ServerLiveState>>,
    pub ws_tx: broadcast::Sender<WsServerMessage>,
    pub shutdown_rx: watch::Receiver<bool>,
    pub keep_awake: Arc<KeepAwakeManager>,
    pub settings_store: Option<Arc<SettingsStore>>,
    pub access_urls: Arc<RwLock<Vec<AccessEndpoint>>>,
    pub ui_event_tx: Arc<Mutex<Vec<mpsc::Sender<ServerUiEvent>>>>,
    pub push: Option<Arc<PushService>>,
    pub push_tx: Option<tokio_mpsc::UnboundedSender<PushPayload>>,
    pub hook_bridge: Arc<HookBridge>,
    pub auto_approve: Arc<AutoApproveManager>,
}

impl AppServerState {
    /// Pushes a [`ServerUiEvent`] to all live desktop UI subscribers, pruning closed channels.
    pub fn emit_ui_event(&self, event: ServerUiEvent) {
        emit_ui_event_to(&self.ui_event_tx, event);
    }
}

pub(crate) fn emit_ui_event_to(
    senders: &Mutex<Vec<mpsc::Sender<ServerUiEvent>>>,
    event: ServerUiEvent,
) {
    let mut guard = match senders.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    guard.retain(|tx| tx.send(event.clone()).is_ok());
}

/// Builds the complete Axum router with public and PIN-protected REST/WebSocket routes.
pub fn build_router(state: Arc<AppServerState>) -> Router {
    let protected = Router::new()
        .route("/api/state", get(get_state))
        .route("/api/skills", get(get_skills))
        .route("/api/settings/keep-awake", post(set_keep_awake))
        .route("/api/settings/remote-intercept", post(set_remote_intercept))
        .route("/api/settings/auto-approve", post(set_auto_approve))
        .route("/api/push/vapid-public-key", get(get_push_vapid_public_key))
        .route("/api/push/subscribe", post(subscribe_push))
        .route("/api/push/unsubscribe", post(unsubscribe_push))
        .route("/api/push/test", post(test_push))
        .route("/api/push/presence", post(report_push_presence))
        .route("/api/sessions", post(create_session))
        .route(
            "/api/sessions/{id}/messages",
            get(get_session_messages).post(send_session_prompt),
        )
        .route("/api/sessions/{id}/prompt", post(send_session_prompt))
        .route("/api/sessions/{id}/stop", post(stop_session))
        .route("/api/sessions/{id}/diff", get(get_session_diff))
        .route("/api/sessions/{id}/diff/file", get(get_session_diff_file))
        .route("/api/permissions/{id}/decide", post(decide_permission))
        .route("/ws", get(ws_upgrade))
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            require_auth,
        ));

    Router::new()
        .route("/api/health", get(get_health))
        .route("/api/auth/verify", post(verify_auth))
        .route("/api/auth/logout", post(logout_auth))
        .route(
            "/hook/{event}",
            post(handle_hook).fallback(static_ui::serve_static_asset),
        )
        .merge(protected)
        .fallback(static_ui::serve_static_asset)
        .with_state(state)
}

#[derive(Debug)]
struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    fn unauthorized() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "unauthorized")
    }

    fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, message)
    }

    fn conflict(message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, message)
    }

    fn service_unavailable(message: impl Into<String>) -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, message)
    }

    fn internal(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, message)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "error": self.message }))).into_response()
    }
}

#[derive(Debug, Default, Deserialize)]
struct AuthQuery {
    token: Option<String>,
}

async fn require_auth(
    State(state): State<Arc<AppServerState>>,
    headers: HeaderMap,
    auth_query: Result<Query<AuthQuery>, QueryRejection>,
    request: Request,
    next: Next,
) -> Response {
    let query_token = auth_query.ok().and_then(|Query(q)| q.token);
    if !is_authorized(
        state.config.normalized_access_token(),
        &headers,
        query_token.as_deref(),
    ) {
        return ApiError::unauthorized().into_response();
    }
    next.run(request).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HealthResponse {
    ok: bool,
    app: AppInfo,
    auth_required: bool,
}

async fn get_health(State(state): State<Arc<AppServerState>>) -> Json<HealthResponse> {
    Json(HealthResponse {
        ok: true,
        app: state.app_info.clone(),
        auth_required: state.config.has_auth_token(),
    })
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VerifyAuthRequest {
    #[serde(default)]
    token: Option<String>,
}

async fn verify_auth(
    State(state): State<Arc<AppServerState>>,
    payload: Result<Json<VerifyAuthRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(body) = payload.map_err(|err| ApiError::bad_request(err.body_text()))?;
    let mut headers = HeaderMap::new();

    if let Some(expected) = state.config.normalized_access_token() {
        let provided = body.token.as_deref().unwrap_or("");
        if !constant_time_eq(provided.as_bytes(), expected.as_bytes()) {
            return Err(ApiError::unauthorized());
        }
        let cookie_str = build_auth_cookie_header(expected);
        let cookie_val = HeaderValue::from_str(&cookie_str)
            .map_err(|err| ApiError::internal(format!("failed to format auth cookie: {err}")))?;
        headers.insert(header::SET_COOKIE, cookie_val);
    }

    Ok((StatusCode::OK, headers, Json(json!({ "ok": true }))).into_response())
}

async fn logout_auth() -> Result<Response, ApiError> {
    let mut headers = HeaderMap::new();
    let cookie_str = build_clear_auth_cookie_header();
    let cookie_val = HeaderValue::from_str(&cookie_str)
        .map_err(|err| ApiError::internal(format!("failed to format clear cookie: {err}")))?;
    headers.insert(header::SET_COOKIE, cookie_val);
    Ok((StatusCode::OK, headers, Json(json!({ "ok": true }))).into_response())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetKeepAwakeRequest {
    enabled: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct KeepAwakeResponse {
    keep_awake: bool,
}

async fn set_keep_awake(
    State(state): State<Arc<AppServerState>>,
    payload: Result<Json<SetKeepAwakeRequest>, JsonRejection>,
) -> Result<Json<KeepAwakeResponse>, ApiError> {
    let Json(body) = payload.map_err(|err| ApiError::bad_request(err.body_text()))?;
    let keep_awake = Arc::clone(&state.keep_awake);
    let settings_store = state.settings_store.clone();

    let enabled = tokio::task::spawn_blocking(move || {
        keep_awake.set_enabled_persisted(body.enabled, settings_store.as_deref())
    })
    .await
    .map_err(|err| ApiError::internal(format!("keep-awake task failed: {err}")))?
    .map_err(ApiError::internal)?;

    let _ = state.ws_tx.send(WsServerMessage::KeepAwakeChanged {
        keep_awake: enabled,
    });
    state.emit_ui_event(ServerUiEvent::KeepAwakeChanged(enabled));

    Ok(Json(KeepAwakeResponse {
        keep_awake: enabled,
    }))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetRemoteInterceptRequest {
    enabled: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RemoteInterceptResponse {
    remote_intercept: bool,
}

async fn set_remote_intercept(
    State(state): State<Arc<AppServerState>>,
    payload: Result<Json<SetRemoteInterceptRequest>, JsonRejection>,
) -> Result<Json<RemoteInterceptResponse>, ApiError> {
    let Json(body) = payload.map_err(|err| ApiError::bad_request(err.body_text()))?;
    let hook_bridge = Arc::clone(&state.hook_bridge);
    let settings_store = state.settings_store.clone();

    let enabled = tokio::task::spawn_blocking(move || {
        hook_bridge.set_remote_intercept_persisted(body.enabled, settings_store.as_deref())
    })
    .await
    .map_err(|err| ApiError::internal(format!("remote-intercept task failed: {err}")))?
    .map_err(ApiError::internal)?;

    let _ = state.ws_tx.send(WsServerMessage::RemoteInterceptChanged {
        remote_intercept: enabled,
    });

    Ok(Json(RemoteInterceptResponse {
        remote_intercept: enabled,
    }))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetAutoApproveRequest {
    scope: AutoApproveScope,
    #[serde(default)]
    target: Option<String>,
    enabled: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AutoApproveResponse {
    auto_approve: AutoApproveConfig,
}

async fn set_auto_approve(
    State(state): State<Arc<AppServerState>>,
    payload: Result<Json<SetAutoApproveRequest>, JsonRejection>,
) -> Result<Json<AutoApproveResponse>, ApiError> {
    let Json(body) = payload.map_err(|err| ApiError::bad_request(err.body_text()))?;
    let auto_approve = Arc::clone(&state.auto_approve);
    let settings_store = state.settings_store.clone();

    let next_cfg = tokio::task::spawn_blocking(move || {
        auto_approve.set_scope_persisted(
            body.scope,
            body.target.as_deref(),
            body.enabled,
            settings_store.as_deref(),
        )
    })
    .await
    .map_err(|err| ApiError::internal(format!("auto-approve task failed: {err}")))?
    .map_err(|err| {
        if err.starts_with("failed to persist") {
            ApiError::internal(err)
        } else {
            ApiError::bad_request(err)
        }
    })?;

    if body.enabled {
        let paths = state.paths.clone();
        let now_ms = now_epoch_ms();
        let mut session_projects =
            tokio::task::spawn_blocking(move || match load_workspace_snapshot(&paths, now_ms) {
                Ok(snapshot) => snapshot
                    .sessions
                    .into_iter()
                    .filter_map(|sess| {
                        let project = sess.project_name.trim().to_string();
                        (!project.is_empty()).then_some((sess.id, project))
                    })
                    .collect::<HashMap<String, String>>(),
                Err(_) => HashMap::new(),
            })
            .await
            .unwrap_or_default();

        {
            let live = read_unpoisoned(&state.live);
            for (sid, synth) in &live.synthetic_sessions {
                let project = synth.project_name.trim();
                if !project.is_empty() {
                    session_projects
                        .entry(sid.clone())
                        .or_insert_with(|| project.to_string());
                }
            }
        }

        let _ = sweep_pending_permissions_for_auto_approve(
            &state.acp,
            &state.hook_bridge,
            &state.live,
            &state.ws_tx,
            &state.ui_event_tx,
            &next_cfg,
            &session_projects,
        );
    }

    let _ = state.ws_tx.send(WsServerMessage::AutoApproveChanged {
        auto_approve: next_cfg.clone(),
    });
    state.emit_ui_event(ServerUiEvent::AutoApproveChanged(next_cfg.clone()));

    Ok(Json(AutoApproveResponse {
        auto_approve: next_cfg,
    }))
}

pub(crate) fn resolve_hook_permission_in_live(
    live: &mut ServerLiveState,
    ws_tx: &broadcast::Sender<WsServerMessage>,
    ui_event_tx: &Mutex<Vec<mpsc::Sender<ServerUiEvent>>>,
    perm_id: &str,
    session_id: String,
) {
    live.pending_permissions.remove(perm_id);
    let _ = ws_tx.send(WsServerMessage::AcpEvent {
        event: AcpEvent::PermissionResolved {
            perm_id: perm_id.to_string(),
            session_id: session_id.clone(),
        },
    });
    emit_ui_event_to(
        ui_event_tx,
        ServerUiEvent::HookPermissionResolved {
            perm_id: perm_id.to_string(),
            session_id,
        },
    );
}

pub(crate) fn sweep_pending_permissions_for_auto_approve(
    acp: &AcpManager,
    hook_bridge: &HookBridge,
    live: &RwLock<ServerLiveState>,
    ws_tx: &broadcast::Sender<WsServerMessage>,
    ui_event_tx: &Mutex<Vec<mpsc::Sender<ServerUiEvent>>>,
    cfg: &AutoApproveConfig,
    session_projects: &HashMap<String, String>,
) -> usize {
    let acp_count = acp.sweep_auto_approve_pending(cfg, session_projects);
    let hook_count = {
        let mut live_guard = write_unpoisoned(live);
        let resolved_hooks = hook_bridge.sweep_auto_approve_pending(cfg, session_projects);
        let count = resolved_hooks.len();
        for info in resolved_hooks {
            resolve_hook_permission_in_live(
                &mut live_guard,
                ws_tx,
                ui_event_tx,
                &info.id,
                info.session_id,
            );
        }
        count
    };
    acp_count.saturating_add(hook_count)
}

async fn get_push_vapid_public_key(
    State(state): State<Arc<AppServerState>>,
) -> Result<Json<Value>, ApiError> {
    let push = state
        .push
        .as_ref()
        .ok_or_else(|| ApiError::service_unavailable("web push is unavailable"))?;
    Ok(Json(json!({ "publicKey": push.public_key() })))
}

async fn subscribe_push(
    State(state): State<Arc<AppServerState>>,
    headers: HeaderMap,
    payload: Result<Json<PushSubscription>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let push = state
        .push
        .as_ref()
        .cloned()
        .ok_or_else(|| ApiError::service_unavailable("web push is unavailable"))?;
    let Json(mut sub) = payload.map_err(|err| ApiError::bad_request(err.body_text()))?;

    if sub.user_agent.trim().is_empty()
        && let Some(ua) = headers
            .get(header::USER_AGENT)
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|ua| !ua.is_empty())
    {
        sub.user_agent = ua.to_string();
    }
    if sub.created_at.trim().is_empty() {
        sub.created_at = now_epoch_ms().to_string();
    }

    tokio::task::spawn_blocking(move || push.subscribe(sub))
        .await
        .map_err(|err| ApiError::internal(format!("push subscribe task failed: {err}")))?
        .map_err(|err| {
            if err.starts_with("failed to persist") || err.starts_with("failed to serialize") {
                ApiError::internal(err)
            } else {
                ApiError::bad_request(err)
            }
        })?;

    Ok(Json(json!({ "ok": true })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UnsubscribePushRequest {
    #[serde(default)]
    endpoint: String,
}

async fn unsubscribe_push(
    State(state): State<Arc<AppServerState>>,
    payload: Result<Json<UnsubscribePushRequest>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let push = state
        .push
        .as_ref()
        .cloned()
        .ok_or_else(|| ApiError::service_unavailable("web push is unavailable"))?;
    let Json(body) = payload.map_err(|err| ApiError::bad_request(err.body_text()))?;
    let endpoint = body.endpoint.trim().to_string();
    if endpoint.is_empty() {
        return Err(ApiError::bad_request("endpoint must not be empty"));
    }

    tokio::task::spawn_blocking(move || push.unsubscribe(&endpoint))
        .await
        .map_err(|err| ApiError::internal(format!("push unsubscribe task failed: {err}")))?
        .map_err(|err| {
            if err.starts_with("push endpoint must not be empty") {
                ApiError::bad_request(err)
            } else {
                ApiError::internal(err)
            }
        })?;

    Ok(Json(json!({ "ok": true })))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PushTestResponse {
    ok: bool,
    sent: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

async fn test_push(
    State(state): State<Arc<AppServerState>>,
) -> Result<Json<PushTestResponse>, ApiError> {
    let push = state
        .push
        .as_ref()
        .cloned()
        .ok_or_else(|| ApiError::service_unavailable("web push is unavailable"))?;

    let payload = PushPayload {
        title: "Agent Desk".to_string(),
        body: "Thông báo đẩy hoạt động bình thường!".to_string(),
        tag: "agent-desk-test".to_string(),
        url: "/#/".to_string(),
        kind: "test".to_string(),
        session_id: String::new(),
    };
    let report = push.send_all(payload, true).await;

    Ok(Json(PushTestResponse {
        ok: true,
        sent: report.sent,
        error: report.last_error,
    }))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PushPresenceRequest {
    #[serde(default)]
    endpoint: String,
    #[serde(default)]
    visible: bool,
}

async fn report_push_presence(
    State(state): State<Arc<AppServerState>>,
    payload: Result<Json<PushPresenceRequest>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let Json(body) = payload.map_err(|err| ApiError::bad_request(err.body_text()))?;
    if let Some(push) = &state.push {
        push.set_client_visibility(&body.endpoint, body.visible);
    }
    Ok(Json(json!({ "ok": true })))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StateResponse {
    app: AppInfo,
    sessions: Vec<Session>,
    projects: Vec<Project>,
    pending_permissions: Vec<PendingPermissionInfo>,
    streaming_turns: Vec<ServerStreamingTurn>,
    available_models: Vec<AgentModelInfo>,
    default_model_id: Option<String>,
    session_errors: HashMap<String, String>,
    warnings: Vec<String>,
    keep_awake: bool,
    remote_intercept: bool,
    auto_approve: AutoApproveConfig,
    push_supported: bool,
    access_urls: Vec<AccessEndpoint>,
}

async fn get_state(
    State(state): State<Arc<AppServerState>>,
    headers: HeaderMap,
) -> Result<Json<StateResponse>, ApiError> {
    if let Some(push) = &state.push
        && headers
            .get("x-app-visible")
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            == Some("1")
        && let Some(endpoint) = headers
            .get("x-push-endpoint")
            .and_then(|value| value.to_str().ok())
            .map(str::trim)
            .filter(|ep| !ep.is_empty())
    {
        push.set_client_visibility(endpoint, true);
    }

    let paths = state.paths.clone();
    let now_ms = now_epoch_ms();
    let snapshot = tokio::task::spawn_blocking(move || load_workspace_snapshot(&paths, now_ms))
        .await
        .map_err(|err| ApiError::internal(format!("snapshot task failed: {err}")))?
        .map_err(|err| ApiError::internal(err.to_string()))?;

    let disk_ids: HashSet<String> = snapshot
        .sessions
        .iter()
        .map(|sess| sess.id.clone())
        .collect();

    let (
        sessions,
        pending_permissions,
        streaming_turns,
        available_models,
        default_model_id,
        session_errors,
    ) = {
        let mut live = write_unpoisoned(&state.live);
        live.prune_known_sessions(&disk_ids);
        let sessions = live.merge_sessions(snapshot.sessions);
        let pending_permissions = live.sorted_pending_permissions();
        let streaming_turns = live.sorted_streaming_turns();
        let available_models = live.available_models.clone();
        let default_model_id = live.default_model_id.clone();
        let session_errors = live.session_errors.clone();
        (
            sessions,
            pending_permissions,
            streaming_turns,
            available_models,
            default_model_id,
            session_errors,
        )
    };

    let keep_awake = state.keep_awake.is_enabled();
    let remote_intercept = state.hook_bridge.is_remote_intercept();
    let auto_approve = state.auto_approve.snapshot();
    let push_supported = state.push.is_some();
    let access_urls = read_unpoisoned(&state.access_urls).clone();

    Ok(Json(StateResponse {
        app: state.app_info.clone(),
        sessions,
        projects: snapshot.projects,
        pending_permissions,
        streaming_turns,
        available_models,
        default_model_id,
        session_errors,
        warnings: snapshot.warnings,
        keep_awake,
        remote_intercept,
        auto_approve,
        push_supported,
        access_urls,
    }))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SkillsQuery {
    workspace_path: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SkillsResponse {
    skills: Vec<SkillInfo>,
}

async fn get_skills(
    State(state): State<Arc<AppServerState>>,
    query: Result<Query<SkillsQuery>, QueryRejection>,
) -> Result<Json<SkillsResponse>, ApiError> {
    let Query(params) = query.map_err(|err| ApiError::bad_request(err.body_text()))?;
    let requested_ws = params
        .workspace_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if let Some(ref ws) = requested_ws
        && ws.contains('\0')
    {
        return Err(ApiError::bad_request(
            "invalid workspacePath: contains NUL byte",
        ));
    }

    let home_dir = state.config.home_dir.clone();
    let allowed_roots = state.config.allowed_roots.clone();
    let paths = state.paths.clone();

    let skills = tokio::task::spawn_blocking(move || -> Result<Vec<SkillInfo>, ApiError> {
        if let Some(ws) = requested_ws {
            if let Some(ref roots) = allowed_roots {
                validate_workspace_dir(&ws, Some(roots.as_slice()))?;
            }
            let ws_paths = vec![PathBuf::from(&ws)];
            let all = discover_installed_skills(home_dir.as_deref(), &ws_paths);
            let filtered: Vec<SkillInfo> = skills_for_workspace(&all, &ws)
                .into_iter()
                .cloned()
                .collect();
            return Ok(filtered);
        }

        let mut ws_paths = Vec::new();
        let mut seen = HashSet::new();
        if let Ok(snapshot) = load_workspace_snapshot(&paths, now_epoch_ms()) {
            for raw in snapshot
                .projects
                .into_iter()
                .map(|p| p.path)
                .chain(snapshot.sessions.into_iter().map(|s| s.workspace_path))
            {
                let trimmed = raw.trim();
                if trimmed.is_empty() || trimmed.contains('\0') {
                    continue;
                }
                if let Some(ref roots) = allowed_roots
                    && validate_workspace_dir(trimmed, Some(roots.as_slice())).is_err()
                {
                    continue;
                }
                if seen.insert(trimmed.to_string()) {
                    ws_paths.push(PathBuf::from(trimmed));
                }
            }
        }

        Ok(discover_installed_skills(home_dir.as_deref(), &ws_paths))
    })
    .await
    .map_err(|err| ApiError::internal(format!("skills task failed: {err}")))??;

    Ok(Json(SkillsResponse { skills }))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateSessionRequest {
    #[serde(default)]
    workspace_path: String,
    #[serde(default)]
    prompt: String,
    #[serde(default)]
    model: Option<String>,
}

async fn create_session(
    State(state): State<Arc<AppServerState>>,
    payload: Result<Json<CreateSessionRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(body) = payload.map_err(|err| ApiError::bad_request(err.body_text()))?;
    if body.prompt.trim().is_empty() {
        return Err(ApiError::bad_request("prompt must not be empty"));
    }

    let raw_ws = body.workspace_path;
    let allowed_roots = state.config.allowed_roots.clone();
    let canonical_ws = tokio::task::spawn_blocking(move || {
        validate_workspace_dir(&raw_ws, allowed_roots.as_deref())
    })
    .await
    .map_err(|err| ApiError::internal(format!("workspace validation task failed: {err}")))??;

    let normalized_model = body
        .model
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty());

    state
        .acp
        .start_session_with_model(
            canonical_ws.to_string_lossy().into_owned(),
            body.prompt,
            normalized_model,
        )
        .map_err(map_acp_error)?;

    Ok((StatusCode::ACCEPTED, Json(json!({ "accepted": true }))).into_response())
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MessagesQueryRaw {
    limit: Option<String>,
    before_step: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MessagesResponse {
    session: Session,
    messages: Vec<ChatMessage>,
    has_more: bool,
    next_before_step: Option<i64>,
}

async fn get_session_messages(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
    query: Result<Query<MessagesQueryRaw>, QueryRejection>,
) -> Result<Json<MessagesResponse>, ApiError> {
    let Query(raw_query) = query.map_err(|err| ApiError::bad_request(err.body_text()))?;
    let limit = parse_limit_param(raw_query.limit.as_deref())?;
    let before_step = parse_before_step_param(raw_query.before_step.as_deref())?;

    let session = resolve_session(&state, &session_id).await?;
    let paths = state.paths.clone();
    let session_for_load = session.clone();
    let loaded =
        tokio::task::spawn_blocking(move || load_session_messages(&paths, &session_for_load))
            .await
            .map_err(|err| ApiError::internal(format!("messages task failed: {err}")))?
            .map_err(|err| ApiError::internal(err.to_string()))?;

    let (messages, has_more, next_before_step) = paginate_messages_tail(loaded, limit, before_step);

    Ok(Json(MessagesResponse {
        session,
        messages,
        has_more,
        next_before_step,
    }))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SendPromptRequest {
    #[serde(default)]
    prompt: String,
    #[serde(default)]
    model: Option<String>,
}

async fn send_session_prompt(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
    payload: Result<Json<SendPromptRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(body) = payload.map_err(|err| ApiError::bad_request(err.body_text()))?;
    if body.prompt.trim().is_empty() {
        return Err(ApiError::bad_request("prompt must not be empty"));
    }

    let session = resolve_session(&state, &session_id).await?;
    if session.agent_type != AgentType::Antigravity
        || session.is_multi_agent
        || session.workspace_path.trim().is_empty()
    {
        return Err(ApiError::bad_request(
            "only single-agent Antigravity sessions with a workspace path support prompts",
        ));
    }

    let normalized_model = body
        .model
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty());

    state
        .acp
        .send_prompt_with_model(
            session.id,
            session.workspace_path,
            body.prompt,
            normalized_model,
        )
        .map_err(map_acp_error)?;

    Ok((StatusCode::ACCEPTED, Json(json!({ "accepted": true }))).into_response())
}

async fn stop_session(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    state
        .acp
        .cancel_session(&session_id)
        .map_err(map_acp_error)?;
    Ok(Json(json!({ "ok": true })))
}

async fn get_session_diff(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
) -> Result<Response, ApiError> {
    let session = resolve_session(&state, &session_id).await?;
    if session.workspace_path.trim().is_empty() {
        return Err(ApiError::bad_request(
            "session does not have a workspace path",
        ));
    }

    let paths = state.paths.clone();
    let allowed_roots = state.config.allowed_roots.clone();
    let summary = tokio::task::spawn_blocking(move || {
        let scope = collect_session_diff_scope(&paths, &session, None);
        compute_workspace_diff_summary(
            &session.id,
            Path::new(&session.workspace_path),
            allowed_roots.as_deref(),
            &scope,
        )
    })
    .await
    .map_err(|err| ApiError::internal(format!("diff summary task failed: {err}")))?
    .map_err(map_git_error)?;

    Ok(Json(summary).into_response())
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiffFileQuery {
    path: Option<String>,
}

async fn get_session_diff_file(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
    query: Result<Query<DiffFileQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let Query(params) = query.map_err(|err| ApiError::bad_request(err.body_text()))?;
    let raw_path = params
        .path
        .as_deref()
        .ok_or_else(|| ApiError::bad_request("missing required path query parameter"))?;
    let clean_path = validate_fast_rel_path(raw_path)?;

    let session = resolve_session(&state, &session_id).await?;
    if session.workspace_path.trim().is_empty() {
        return Err(ApiError::bad_request(
            "session does not have a workspace path",
        ));
    }

    let paths = state.paths.clone();
    let allowed_roots = state.config.allowed_roots.clone();
    let file_diff = tokio::task::spawn_blocking(move || {
        let ws = Path::new(&session.workspace_path);
        let scope = collect_session_diff_scope(&paths, &session, None);
        let summary =
            compute_workspace_diff_summary(&session.id, ws, allowed_roots.as_deref(), &scope)?;
        let old_path = summary
            .files
            .iter()
            .find(|file| file.path == clean_path)
            .map(|file| file.old_path.clone())
            .filter(|old| !old.is_empty());

        compute_workspace_file_diff(
            ws,
            allowed_roots.as_deref(),
            &clean_path,
            old_path.as_deref(),
            summary.committed_range.as_ref(),
        )
    })
    .await
    .map_err(|err| ApiError::internal(format!("file diff task failed: {err}")))?
    .map_err(map_git_error)?;

    Ok(Json(file_diff).into_response())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DecidePermissionRequest {
    allow: bool,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    answers: Option<Vec<AskQuestionAnswer>>,
}

async fn decide_permission(
    State(state): State<Arc<AppServerState>>,
    AxumPath(perm_id): AxumPath<String>,
    payload: Result<Json<DecidePermissionRequest>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let Json(body) = payload.map_err(|err| ApiError::bad_request(err.body_text()))?;
    let hook_resolved = {
        let mut live = write_unpoisoned(&state.live);
        if let Some(info) = state.hook_bridge.decide_with_answers(
            &perm_id,
            HookDecision {
                allow: body.allow,
                reason: body.reason,
                answers: body.answers,
            },
        ) {
            resolve_hook_permission_in_live(
                &mut live,
                &state.ws_tx,
                &state.ui_event_tx,
                &perm_id,
                info.session_id,
            );
            true
        } else {
            false
        }
    };
    if hook_resolved {
        return Ok(Json(json!({ "ok": true })));
    }

    state
        .acp
        .decide_permission(&perm_id, body.allow)
        .map_err(map_acp_error)?;
    Ok(Json(json!({ "ok": true })))
}

struct PendingHookGuard {
    perm_id: String,
    hook_bridge: Arc<HookBridge>,
    live: Arc<RwLock<ServerLiveState>>,
    ws_tx: broadcast::Sender<WsServerMessage>,
    ui_event_tx: Arc<Mutex<Vec<mpsc::Sender<ServerUiEvent>>>>,
}

impl Drop for PendingHookGuard {
    fn drop(&mut self) {
        let mut live = write_unpoisoned(&self.live);
        if let Some(info) = self.hook_bridge.cancel_pending(&self.perm_id) {
            resolve_hook_permission_in_live(
                &mut live,
                &self.ws_tx,
                &self.ui_event_tx,
                &self.perm_id,
                info.session_id,
            );
        }
    }
}

async fn handle_hook(
    State(state): State<Arc<AppServerState>>,
    AxumPath(event): AxumPath<String>,
    connect_info: Result<ConnectInfo<SocketAddr>, ExtensionRejection>,
    body: Bytes,
) -> Response {
    let is_loopback = connect_info
        .ok()
        .is_some_and(|ConnectInfo(addr)| is_loopback_ip(addr.ip()));
    if !is_loopback {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "hook endpoint is loopback-only" })),
        )
            .into_response();
    }

    if body.is_empty() {
        return raw_json_ok(fallback_hook_response(&event));
    }

    let Ok(payload) = serde_json::from_slice::<HookEventPayload>(&body) else {
        return raw_json_ok(fallback_hook_response(&event));
    };

    match event.as_str() {
        "PreToolUse" => handle_pre_tool_use_hook(state, payload).await,
        "Stop" => raw_json_ok(r#"{"decision":"allow"}"#),
        "PostToolUse" | "PostInvocation" | "SessionStart" => raw_json_ok("{}"),
        _ => raw_json_ok("{}"),
    }
}

async fn handle_pre_tool_use_hook(
    state: Arc<AppServerState>,
    payload: HookEventPayload,
) -> Response {
    if !should_intercept_pre_tool_use(&payload) {
        return raw_json_ok(r#"{"decision":"allow"}"#);
    }

    let session_id = payload.conversation_id.trim();
    if session_id.is_empty() {
        return raw_json_ok(r#"{"decision":"ask"}"#);
    }

    let Some(tool_call) = payload.tool_call.as_ref() else {
        return raw_json_ok(r#"{"decision":"allow"}"#);
    };
    let tool_name = tool_call.name.trim();
    let is_ask = is_ask_tool(tool_name);
    let questions = if is_ask {
        parse_ask_question_items(&tool_call.args)
    } else {
        Vec::new()
    };

    let path_project_name = payload
        .workspace_paths
        .iter()
        .find_map(|path| extract_project_name_from_path(path))
        .or_else(|| extract_project_name_from_path(&payload.cwd));
    let auto_cfg = state.auto_approve.snapshot();
    let (is_acp, synth_project_name) = {
        let live = read_unpoisoned(&state.live);
        let is_acp = live.streaming_turns.contains_key(session_id);
        let synth_proj = if path_project_name.is_none() {
            live.synthetic_sessions
                .get(session_id)
                .map(|s| s.project_name.trim().to_string())
                .filter(|name| !name.is_empty())
        } else {
            None
        };
        (is_acp, synth_proj)
    };
    let project_name = path_project_name.or(synth_project_name);

    if is_acp && !is_ask {
        return raw_json_ok(r#"{"decision":"ask"}"#);
    }

    match evaluate_auto_approve(
        &auto_cfg,
        session_id,
        project_name.as_deref(),
        tool_name,
        &questions,
    ) {
        AutoApproveVerdict::ApproveTool => {
            return (
                StatusCode::OK,
                Json(json!({
                    "decision": "allow",
                    "reason": "Auto-approved by Agent Desk"
                })),
            )
                .into_response();
        }
        AutoApproveVerdict::ApproveAskQuestions(answers) => {
            let reason = format_ask_question_hook_reason(
                true,
                Some("Auto-approved (recommended)"),
                Some(&answers),
            );
            return (
                StatusCode::OK,
                Json(json!({
                    "decision": "deny",
                    "reason": reason
                })),
            )
                .into_response();
        }
        AutoApproveVerdict::Manual => {
            if !is_acp && !state.hook_bridge.is_remote_intercept() {
                return raw_json_ok(r#"{"decision":"ask"}"#);
            }
        }
    }

    let mut shutdown_rx = state.shutdown_rx.clone();
    if *shutdown_rx.borrow() {
        return raw_json_ok(r#"{"decision":"ask"}"#);
    }

    let summary =
        build_hook_permission_summary_with_questions(tool_name, &tool_call.args, &questions);
    let args_json = serde_json::to_string(&tool_call.args).unwrap_or_else(|_| "{}".to_string());
    let (info, decision_rx) = {
        let mut live = write_unpoisoned(&state.live);
        let (info, decision_rx) = state.hook_bridge.register_permission(
            session_id.to_string(),
            project_name,
            tool_name.to_string(),
            summary,
            args_json,
            questions,
            now_epoch_ms(),
        );
        live.pending_permissions
            .insert(info.id.clone(), info.clone());
        let _ = state.ws_tx.send(WsServerMessage::AcpEvent {
            event: AcpEvent::PermissionRequested(info.clone()),
        });
        state.emit_ui_event(ServerUiEvent::HookPermissionRequested(info.clone()));
        (info, decision_rx)
    };

    let _guard = PendingHookGuard {
        perm_id: info.id.clone(),
        hook_bridge: Arc::clone(&state.hook_bridge),
        live: Arc::clone(&state.live),
        ws_tx: state.ws_tx.clone(),
        ui_event_tx: Arc::clone(&state.ui_event_tx),
    };

    if *shutdown_rx.borrow() {
        return raw_json_ok(r#"{"decision":"ask"}"#);
    }

    if let Some(push_tx) = &state.push_tx {
        let _ = push_tx.send(build_permission_push_payload(&info));
    }

    tokio::select! {
        res = decision_rx => match res {
            Ok(decision) => {
                if is_ask {
                    let reason = format_ask_question_hook_reason(
                        decision.allow,
                        decision.reason.as_deref(),
                        decision.answers.as_deref(),
                    );
                    (
                        StatusCode::OK,
                        Json(json!({
                            "decision": "deny",
                            "reason": reason
                        })),
                    )
                        .into_response()
                } else if decision.allow {
                    let reason = decision
                        .reason
                        .as_deref()
                        .map(str::trim)
                        .filter(|r| !r.is_empty())
                        .unwrap_or("Approved via Agent Desk")
                        .to_string();
                    (
                        StatusCode::OK,
                        Json(json!({
                            "decision": "allow",
                            "reason": reason
                        })),
                    )
                        .into_response()
                } else {
                    let reason = decision
                        .reason
                        .as_deref()
                        .map(str::trim)
                        .filter(|r| !r.is_empty())
                        .unwrap_or("Denied via Agent Desk")
                        .to_string();
                    (
                        StatusCode::OK,
                        Json(json!({
                            "decision": "deny",
                            "reason": reason
                        })),
                    )
                        .into_response()
                }
            }
            Err(_) => raw_json_ok(r#"{"decision":"ask"}"#),
        },
        _ = tokio::time::sleep(state.hook_bridge.decision_timeout()) => {
            raw_json_ok(r#"{"decision":"ask"}"#)
        }
        _ = wait_for_shutdown(&mut shutdown_rx) => {
            raw_json_ok(r#"{"decision":"ask"}"#)
        }
    }
}

fn is_loopback_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

fn extract_project_name_from_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return None;
    }
    Path::new(trimmed)
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
}

fn build_hook_permission_summary_with_questions(
    tool_name: &str,
    args: &Value,
    questions: &[AskQuestionItem],
) -> String {
    if tool_name.eq_ignore_ascii_case("run_command")
        && let Some(cmd) = args
            .get("CommandLine")
            .or_else(|| args.get("command"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|cmd| !cmd.is_empty())
    {
        return cmd.to_string();
    }
    if is_ask_tool(tool_name) {
        if let Some(first) = questions
            .first()
            .map(|item| item.question.trim())
            .filter(|q| !q.is_empty())
        {
            return first.to_string();
        }
        if let Some(first) = parse_ask_question_items(args).into_iter().next() {
            return first.question;
        }
    }
    if tool_name.is_empty() {
        "tool".to_string()
    } else {
        tool_name.to_string()
    }
}

#[cfg(test)]
fn build_hook_permission_summary(tool_name: &str, args: &Value) -> String {
    build_hook_permission_summary_with_questions(tool_name, args, &[])
}

fn raw_json_ok(body: &'static str) -> Response {
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )],
        body,
    )
        .into_response()
}

pub(crate) fn build_permission_push_payload(info: &PendingPermissionInfo) -> PushPayload {
    PushPayload {
        title: "⚡ Cần duyệt lệnh".to_string(),
        body: info.summary.clone(),
        tag: format!("perm-{}", info.id),
        url: format!("/#/session/{}", info.session_id),
        kind: "warn".to_string(),
        session_id: info.session_id.clone(),
    }
}

pub(crate) async fn wait_for_shutdown(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
}

async fn ws_upgrade(ws: WebSocketUpgrade, State(state): State<Arc<AppServerState>>) -> Response {
    ws.on_upgrade(move |socket| handle_ws_socket(socket, state))
}

async fn handle_ws_socket(mut socket: WebSocket, state: Arc<AppServerState>) {
    let mut shutdown_rx = state.shutdown_rx.clone();

    if *shutdown_rx.borrow() {
        let _ = socket.send(Message::Close(None)).await;
        return;
    }

    // Take the `hello` snapshot and subscribe to `ws_tx` under the same `live` read lock
    // (matching the bridge thread's `live -> ws_tx` lock order), subscribing before reading
    // `keep_awake.is_enabled()` and `hook_bridge.is_remote_intercept()` so clients get zero missed events.
    let (hello, mut ws_rx) = {
        let live = read_unpoisoned(&state.live);
        let ws_rx = state.ws_tx.subscribe();
        let keep_awake = state.keep_awake.is_enabled();
        let remote_intercept = state.hook_bridge.is_remote_intercept();
        let auto_approve = state.auto_approve.snapshot();
        let hello = live.hello_message(&state.app_info, keep_awake, remote_intercept, auto_approve);
        (hello, ws_rx)
    };
    if send_ws_json(&mut socket, &hello).await.is_err() {
        return;
    }

    let mut ping_interval = tokio::time::interval_at(
        tokio::time::Instant::now() + WS_PING_INTERVAL,
        WS_PING_INTERVAL,
    );
    ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            recv = ws_rx.recv() => {
                match recv {
                    Ok(msg) => {
                        if send_ws_json(&mut socket, &msg).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        if send_ws_json(&mut socket, &WsServerMessage::Resync).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            incoming = socket.recv() => {
                match incoming {
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(_)) => {}
                }
            }
            _ = ping_interval.tick() => {
                if socket.send(Message::Ping(Bytes::new())).await.is_err() {
                    break;
                }
            }
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    let _ = socket.send(Message::Close(None)).await;
                    break;
                }
            }
        }
    }
}

async fn send_ws_json(socket: &mut WebSocket, msg: &WsServerMessage) -> Result<(), ()> {
    let serialized = serde_json::to_string(msg).map_err(|_| ())?;
    socket
        .send(Message::Text(serialized.into()))
        .await
        .map_err(|_| ())
}

async fn resolve_session(
    state: &Arc<AppServerState>,
    session_id: &str,
) -> Result<Session, ApiError> {
    let trimmed = session_id.trim();
    if trimmed.is_empty() {
        return Err(ApiError::not_found("session not found"));
    }

    let paths = state.paths.clone();
    let now_ms = now_epoch_ms();
    let snapshot = tokio::task::spawn_blocking(move || load_workspace_snapshot(&paths, now_ms))
        .await
        .map_err(|err| ApiError::internal(format!("snapshot task failed: {err}")))?
        .map_err(|err| ApiError::internal(err.to_string()))?;

    let merged = {
        let live = read_unpoisoned(&state.live);
        live.merge_sessions(snapshot.sessions)
    };

    merged
        .into_iter()
        .find(|session| session.id == trimmed)
        .ok_or_else(|| ApiError::not_found("session not found"))
}

fn validate_workspace_dir(
    raw_workspace: &str,
    allowed_roots: Option<&[PathBuf]>,
) -> Result<PathBuf, ApiError> {
    let trimmed = raw_workspace.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err(ApiError::bad_request(
            "invalid workspacePath: path must not be empty or contain NUL",
        ));
    }

    let canonical = std::fs::canonicalize(Path::new(trimmed))
        .map_err(|err| ApiError::bad_request(format!("invalid workspacePath: {err}")))?;
    if !canonical.is_dir() {
        return Err(ApiError::bad_request(
            "invalid workspacePath: must be an existing directory",
        ));
    }

    if let Some(roots) = allowed_roots
        && !is_within_any_allowed_root(&canonical, roots)
    {
        return Err(ApiError::bad_request(
            "workspacePath is outside configured allowed roots",
        ));
    }

    Ok(canonical)
}

fn is_within_any_allowed_root(resolved_target: &Path, allowed_roots: &[PathBuf]) -> bool {
    for root in allowed_roots {
        let raw = root.as_os_str();
        if raw.is_empty() || raw.as_encoded_bytes().contains(&0) {
            continue;
        }
        let Ok(resolved_root) = std::fs::canonicalize(root) else {
            continue;
        };
        if resolved_target.starts_with(&resolved_root) {
            return true;
        }
    }
    false
}

fn validate_fast_rel_path(rel_path: &str) -> Result<String, ApiError> {
    if rel_path.trim().is_empty() || rel_path.contains('\0') {
        return Err(ApiError::bad_request(
            "invalid diff path: empty or contains NUL",
        ));
    }
    if rel_path.starts_with('/') || rel_path.starts_with('\\') || Path::new(rel_path).is_absolute()
    {
        return Err(ApiError::bad_request(
            "invalid diff path: absolute path is not allowed",
        ));
    }

    let mut segments = Vec::new();
    for part in rel_path.split(['/', '\\']) {
        if part.is_empty() {
            continue;
        }
        if part == "." || part == ".." {
            return Err(ApiError::bad_request(
                "invalid diff path: '.' and '..' segments are not allowed",
            ));
        }
        segments.push(part);
    }

    if segments.is_empty() {
        return Err(ApiError::bad_request("invalid diff path: no path segments"));
    }

    let cleaned = segments.join("/");
    for comp in Path::new(&cleaned).components() {
        if !matches!(comp, Component::Normal(_)) {
            return Err(ApiError::bad_request(
                "invalid diff path: non-normal path component",
            ));
        }
    }

    Ok(cleaned)
}

fn parse_limit_param(raw: Option<&str>) -> Result<usize, ApiError> {
    match raw {
        None => Ok(DEFAULT_MESSAGES_LIMIT),
        Some(value) => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return Err(ApiError::bad_request("invalid limit query parameter"));
            }
            let parsed = trimmed
                .parse::<usize>()
                .map_err(|_| ApiError::bad_request("invalid limit query parameter"))?;
            Ok(parsed.clamp(MIN_MESSAGES_LIMIT, MAX_MESSAGES_LIMIT))
        }
    }
}

fn parse_before_step_param(raw: Option<&str>) -> Result<Option<i64>, ApiError> {
    match raw {
        None => Ok(None),
        Some(value) => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return Err(ApiError::bad_request("invalid beforeStep query parameter"));
            }
            let parsed = trimmed
                .parse::<i64>()
                .map_err(|_| ApiError::bad_request("invalid beforeStep query parameter"))?;
            Ok(Some(parsed))
        }
    }
}

fn paginate_messages_tail(
    messages: Vec<ChatMessage>,
    limit: usize,
    before_step: Option<i64>,
) -> (Vec<ChatMessage>, bool, Option<i64>) {
    let clamped_limit = limit.clamp(MIN_MESSAGES_LIMIT, MAX_MESSAGES_LIMIT);
    let filtered: Vec<ChatMessage> = match before_step {
        Some(step) => messages
            .into_iter()
            .filter(|msg| msg.step_index < step)
            .collect(),
        None => messages,
    };
    let has_more = filtered.len() > clamped_limit;
    let start = filtered.len().saturating_sub(clamped_limit);
    let page: Vec<ChatMessage> = filtered.into_iter().skip(start).collect();
    let next_before_step = page.first().map(|msg| msg.step_index);
    (page, has_more, next_before_step)
}

fn map_acp_error(err: CoreError) -> ApiError {
    match err {
        CoreError::Acp(msg) => {
            let lower = msg.to_ascii_lowercase();
            if lower.contains("already has an active turn") {
                ApiError::conflict(msg)
            } else if lower.contains("acp manager closed") {
                ApiError::service_unavailable(msg)
            } else if lower.contains("not found")
                || lower.contains("already resolved")
                || lower.contains("no active turn")
            {
                ApiError::not_found(msg)
            } else if lower.contains("must not be empty") {
                ApiError::bad_request(msg)
            } else {
                ApiError::internal(msg)
            }
        }
        other => ApiError::internal(other.to_string()),
    }
}

fn map_git_error(err: CoreError) -> ApiError {
    match err {
        CoreError::Git(msg) => {
            if msg.starts_with("diff file not found") {
                ApiError::not_found(msg)
            } else if msg.starts_with("invalid workspace path")
                || msg.starts_with("workspace path is outside configured allowed roots")
                || msg.starts_with("workspace is not a Git repository")
                || msg.starts_with("invalid diff path")
                || msg.starts_with("invalid git ref")
            {
                ApiError::bad_request(msg)
            } else {
                ApiError::internal(msg)
            }
        }
        other => ApiError::internal(other.to_string()),
    }
}

pub(crate) fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

pub(crate) fn read_unpoisoned<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    match lock.read() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

pub(crate) fn write_unpoisoned<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    match lock.write() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paginate_messages_tail_handles_empty_clamping_and_before_step() {
        let (empty, has_more, next) = paginate_messages_tail(Vec::new(), 30, None);
        assert!(empty.is_empty());
        assert!(!has_more);
        assert_eq!(next, None);

        let msgs: Vec<ChatMessage> = (1..=5)
            .map(|step| ChatMessage {
                id: format!("m-{step}"),
                step_index: step,
                ..ChatMessage::default()
            })
            .collect();

        let (page, has_more, next) = paginate_messages_tail(msgs.clone(), 2, None);
        assert_eq!(
            page.iter().map(|m| m.step_index).collect::<Vec<_>>(),
            vec![4, 5]
        );
        assert!(has_more);
        assert_eq!(next, Some(4));

        let (older, has_more, next) = paginate_messages_tail(msgs, 2, Some(4));
        assert_eq!(
            older.iter().map(|m| m.step_index).collect::<Vec<_>>(),
            vec![2, 3]
        );
        assert!(has_more);
        assert_eq!(next, Some(2));
    }

    #[test]
    fn validate_fast_rel_path_rejects_traversal_absolute_and_nul() {
        assert_eq!(validate_fast_rel_path("src/lib.rs").unwrap(), "src/lib.rs");
        assert!(validate_fast_rel_path("").is_err());
        assert!(validate_fast_rel_path("   ").is_err());
        assert!(validate_fast_rel_path("/etc/passwd").is_err());
        assert!(validate_fast_rel_path("../secret").is_err());
        assert!(validate_fast_rel_path("a/../b").is_err());
        assert!(validate_fast_rel_path("a/./b").is_err());
        assert!(validate_fast_rel_path("a\0b").is_err());
    }

    #[test]
    fn parse_query_params_enforce_strict_integers_and_clamp_limit() {
        assert_eq!(parse_limit_param(None).unwrap(), 30);
        assert_eq!(parse_limit_param(Some("0")).unwrap(), 1);
        assert_eq!(parse_limit_param(Some("999")).unwrap(), 200);
        assert!(parse_limit_param(Some("")).is_err());
        assert!(parse_limit_param(Some("-1")).is_err());
        assert!(parse_limit_param(Some("abc")).is_err());

        assert_eq!(parse_before_step_param(None).unwrap(), None);
        assert_eq!(parse_before_step_param(Some("42")).unwrap(), Some(42));
        assert!(parse_before_step_param(Some("")).is_err());
        assert!(parse_before_step_param(Some("nope")).is_err());
    }

    #[test]
    fn is_loopback_ip_handles_ipv4_ipv6_and_ipv4_mapped_ipv6() {
        use std::net::{Ipv4Addr, Ipv6Addr};

        assert!(is_loopback_ip(IpAddr::V4(Ipv4Addr::LOCALHOST)));
        assert!(is_loopback_ip(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 42))));
        assert!(is_loopback_ip(IpAddr::V6(Ipv6Addr::LOCALHOST)));
        assert!(is_loopback_ip(IpAddr::V6(
            Ipv4Addr::LOCALHOST.to_ipv6_mapped()
        )));

        assert!(!is_loopback_ip(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10))));
        assert!(!is_loopback_ip(IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1))));
        assert!(!is_loopback_ip(IpAddr::V6(
            Ipv4Addr::new(192, 168, 1, 10).to_ipv6_mapped()
        )));
        assert!(!is_loopback_ip(IpAddr::V6(
            "fe80::1".parse::<Ipv6Addr>().unwrap()
        )));
    }

    #[test]
    fn build_hook_permission_summary_extracts_command_or_question_with_fallbacks() {
        assert_eq!(
            build_hook_permission_summary(
                "run_command",
                &json!({ "CommandLine": "  git status  " })
            ),
            "git status"
        );
        assert_eq!(
            build_hook_permission_summary("run_command", &json!({})),
            "run_command"
        );
        assert_eq!(
            build_hook_permission_summary(
                "ask_question",
                &json!({ "questions": [{ "question": "Proceed?" }] })
            ),
            "Proceed?"
        );
        assert_eq!(
            build_hook_permission_summary("ask_question", &json!({})),
            "ask_question"
        );
        assert_eq!(
            build_hook_permission_summary(
                "user_question",
                &json!({ "questions": [{ "question": "Confirm choice?" }] })
            ),
            "Confirm choice?"
        );

        assert_eq!(
            extract_project_name_from_path("  /Users/dev/agent-desk/ "),
            Some("agent-desk".to_string())
        );
        assert_eq!(extract_project_name_from_path("   "), None);
        assert_eq!(extract_project_name_from_path("/"), None);
    }
}
