use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard, mpsc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agent_desk_core::AppInfo;
use agent_desk_core::acp::manager::{SessionCreatedCallback, StartSessionOptions};
use agent_desk_core::acp::{
    AcpEvent, AgentModelInfo, AgentRuntime, CLINE_IMAGE_UNSUPPORTED_CODE, PendingPermissionInfo,
    build_acp_prompt_text,
};
use agent_desk_core::agent_store::{delete_agent_session, record_agent_session_created};
use agent_desk_core::antigravity::resolve_subagent_lineage;
use agent_desk_core::antigravity_ls::cancel_cascade_direct;
use agent_desk_core::attachments::{
    ATTACHMENT_KIND_UPLOAD, EMPTY_ATTACHMENT_PROMPT_FALLBACK, MAX_IMAGE_ATTACHMENT_BYTES,
    MessageAttachmentBinding, ResolvedPromptAttachment, bind_attachments_to_session,
    collect_upload_attachment_ids, delete_draft_attachment, detect_raster_image_mime,
    get_attachment_record_with_hub_fallback, is_supported_raster_image_mime,
    read_verified_upload_attachment, record_message_attachment_binding,
    remove_message_attachment_binding, save_uploaded_attachment,
};
use agent_desk_core::auto_approve::{
    AutoApproveConfig, AutoApproveManager, AutoApproveScope, AutoApproveVerdict,
    evaluate_auto_approve,
};
use agent_desk_core::automation::{
    AutomationEngine, AutomationError, AutomationJob, AutomationJobInput, AutomationJobPatch,
    AutomationRun, MAX_AUTOMATION_RUNS_IN_STATE,
};
use agent_desk_core::branch::{build_branch_handoff_prompt, filter_messages_up_to_step};
use agent_desk_core::coding_agent_quota::{
    CodingAgentQuota, current_time_ms, probe_coding_agent_quotas,
};
use agent_desk_core::coding_agents::{
    AgentDiscoveryStatus, CodingAgentSettings, INTEGRATED_CODING_AGENTS,
};
use agent_desk_core::editors::{EditorError, EditorManager};
use agent_desk_core::extensions::{ExtensionsManager, ExtensionsSummary};
use agent_desk_core::feature::{FeatureManager, FeatureView};
use agent_desk_core::gitdiff::{
    collect_session_diff_scope, compute_workspace_diff_summary, compute_workspace_file_diff,
    compute_workspace_file_line_changes,
};
use agent_desk_core::gitforge::{GitAccountPublic, GitForgeManager, WatchedRepo};
use agent_desk_core::handoff::{
    HandoffDispatchRequest, delete_multi_agent_session_data, dispatch_session_prompt,
    is_supported_handoff_agent,
};
use agent_desk_core::hooks::{
    HookEventPayload, fallback_hook_response, should_intercept_pre_tool_use,
};
use agent_desk_core::hub_reader::read_hub_data;
use agent_desk_core::keepawake::KeepAwakeManager;
use agent_desk_core::metadata::{
    MetadataError, create_group, create_label, delete_group, delete_label, delete_session,
    link_new_session_group_raw, link_new_session_parent_raw, list_effective_labels,
    normalize_session_hierarchy_and_groups, rename_group, resolve_root_session_id,
    save_session_branch_and_parent, session_belongs_to_project, set_group_sessions,
    set_session_group, set_session_labels, set_session_lifecycle, set_session_parent,
    set_session_pin, set_session_project, set_session_title, set_session_worktree, update_label,
};
use agent_desk_core::model_catalog::{AgentModelCatalog, save_cached_model_catalog};
use agent_desk_core::models::{
    AgentType, ChatMessage, CoreError, DirListing, EditorsSnapshot, PROJECT_SOURCE_LOCAL_IMPORT,
    PROJECT_SOURCE_LOCAL_NEW, Project, ProjectCloneJob, PromptAttachment, Session,
    SessionBranchOrigin, SessionGroup, SessionLabel, SessionStatus, SessionWorktreeInfo,
    SubagentInfo, WorkspaceSnapshot,
};
use agent_desk_core::network::AccessEndpoint;
use agent_desk_core::notifications::{NotificationPreferences, NotificationRecord};
use agent_desk_core::projectfs::{
    CloneStartRequest, ProjectCloneManager, ProjectFsError, ProjectFsService, redact_secret,
};
use agent_desk_core::projects::{
    clean_idle_projects, hide_project, merge_effective_projects, resolve_default_workspace_dir,
    unhide_project, unregister_project, upsert_project,
};
use agent_desk_core::questions::{
    AskQuestionAnswer, AskQuestionItem, format_ask_question_hook_reason, is_ask_tool,
    parse_ask_question_items,
};
use agent_desk_core::reply_suggestions::{
    ReplySuggestionResult, get_reply_suggestions_for_messages,
};
use agent_desk_core::session_files::{
    MAX_SESSION_FILE_SAVE_BODY_BYTES, SaveSessionFileRequest, SessionFileContext, SessionFileError,
    SessionFileKind, list_session_files, read_session_file, save_session_file,
};
use agent_desk_core::settings_store::SettingsStore;
use agent_desk_core::skills::{SkillInfo, discover_installed_skills, skills_for_workspace};
use agent_desk_core::tunnel::TunnelState;
use agent_desk_core::workflow::{
    CancelRunInput, CheckpointDecisionInput, MAX_FINISHED_WORKFLOW_RUNS_IN_STATE, ResumeRunInput,
    StartRunInput, TemplateInput, WorkflowEngine, WorkflowError, WorkflowRun, WorkflowRunStatus,
    WorkflowStepSpec, WorkflowTemplate,
};
use agent_desk_core::workspace::{
    StateOverrides, WorkspacePaths, WorkspaceSnapshotWithMeta, apply_live_subagent_overlay,
    apply_state_overrides_to_session, effective_hidden_projects_list,
    is_deleted_in_state_overrides, load_session_messages_with_store,
    load_subagent_messages_for_parent, load_workspace_snapshot_with_meta,
    load_workspace_snapshot_with_store, read_state_overrides, resolve_subagent_parent_with_name,
    subagent_transcript_path,
};
use agent_desk_core::workspace_files::{
    DEFAULT_WORKSPACE_FILES_LIMIT, WorkspaceFileCache, WorkspaceFilesResponse,
    list_workspace_files, read_workspace_image_file, resolve_prompt_attachments,
};
use axum::body::{Body, Bytes};
use axum::extract::DefaultBodyLimit;
use axum::extract::rejection::{BytesRejection, ExtensionRejection, JsonRejection, QueryRejection};
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, Path as AxumPath, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post, put};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc as tokio_mpsc, watch};

use crate::auth::{
    build_auth_cookie_header, build_clear_auth_cookie_header, constant_time_eq, is_authorized,
};
use crate::hook_bridge::{HookBridge, HookDecision};
use crate::live::{ServerLiveState, ServerStreamingTurn, WsServerMessage};
use crate::ls_poller::{LsDecideError, LsPermissionManager, is_external_permission_id};
use crate::notifications::ServerNotificationHub;
use crate::push::{PushPayload, PushService, PushSubscription};
use crate::static_ui;
use crate::{LiveServerSettings, ServerConfig, ServerRuntimeStatus};

const DEFAULT_MESSAGES_LIMIT: usize = 30;
const MIN_MESSAGES_LIMIT: usize = 1;
const MAX_MESSAGES_LIMIT: usize = 200;
pub(crate) const MAX_WORKFLOW_BODY_BYTES: usize = 1024 * 1024;
/// Multipart upload body ceiling: 10 MiB image limit plus multipart overhead.
const MAX_ATTACHMENT_UPLOAD_BODY_BYTES: usize = MAX_IMAGE_ATTACHMENT_BYTES + 256 * 1024;
const WS_PING_INTERVAL: Duration = Duration::from_secs(30);

/// Out-of-band server events delivered to the desktop GPUI shell over `std::sync::mpsc`.
#[derive(Debug, Clone, PartialEq)]
pub enum ServerUiEvent {
    KeepAwakeChanged(bool),
    AccessUrlsUpdated(Vec<AccessEndpoint>),
    TunnelStateChanged(TunnelState),
    ServerStatusUpdated(ServerRuntimeStatus),
    AutoApproveChanged(AutoApproveConfig),
    HookPermissionRequested(PendingPermissionInfo),
    HookPermissionResolved {
        perm_id: String,
        session_id: String,
    },
    ModelsCatalogUpdated {
        catalog: AgentModelCatalog,
        statuses: Vec<AgentDiscoveryStatus>,
    },
    CodingAgentSettingsUpdated(CodingAgentSettings),
    CodingAgentQuotasUpdated(std::collections::BTreeMap<String, CodingAgentQuota>),
    ProjectCloneJobsUpdated(Vec<ProjectCloneJob>),
    EditorsUpdated(EditorsSnapshot),
    GitForgeUpdated,
    ExtensionsUpdated {
        skills_changed: bool,
    },
    WorkspaceMetadataChanged,
    AgentTurnNotify {
        session_id: String,
        error: Option<String>,
        summary: Option<String>,
    },
    NotificationCreated {
        notification: NotificationRecord,
        unread_count: usize,
    },
    NotificationsChanged {
        unread_count: usize,
    },
    NotificationPreferencesUpdated {
        preferences: NotificationPreferences,
    },
}

/// Shared state passed to every Axum HTTP and WebSocket route handler.
pub struct AppServerState {
    pub config: ServerConfig,
    pub live_settings: Arc<RwLock<LiveServerSettings>>,
    pub paths: WorkspacePaths,
    pub acp: Arc<AgentRuntime>,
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
    pub queued_sessions: Arc<RwLock<HashSet<String>>>,
    pub workflow_engine: Option<Arc<WorkflowEngine>>,
    pub automation_engine: Option<Arc<AutomationEngine>>,
    pub feature_manager: Option<Arc<FeatureManager>>,
    /// Process-local TTL cache of workspace file candidates for `@`-mention pickers.
    pub workspace_file_cache: Arc<WorkspaceFileCache>,
    /// Upload attachment IDs currently claimed by in-flight session creations so
    /// the orphan sweeper does not delete them mid-dispatch.
    pub protected_attachment_ids: Arc<RwLock<HashSet<String>>>,
    pub ls_permissions: Arc<LsPermissionManager>,
    pub project_fs: Arc<ProjectFsService>,
    pub project_cloner: Arc<ProjectCloneManager>,
    pub editors: Arc<EditorManager>,
    pub git_forge: Option<Arc<GitForgeManager>>,
    pub extensions: Option<Arc<ExtensionsManager>>,
    pub notifications: Arc<ServerNotificationHub>,
}

impl AppServerState {
    /// Pushes a [`ServerUiEvent`] to all live desktop UI subscribers, pruning closed channels.
    pub fn emit_ui_event(&self, event: ServerUiEvent) {
        emit_ui_event_to(&self.ui_event_tx, event);
    }

    /// Returns the active trimmed PIN/access token, if auth is currently enabled.
    pub fn live_access_token(&self) -> Option<String> {
        read_unpoisoned(&self.live_settings)
            .access_token
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(ToString::to_string)
    }

    /// Returns `true` when PIN authentication is currently active.
    pub fn has_live_auth_token(&self) -> bool {
        self.live_access_token().is_some()
    }

    /// Returns the active allowed workspace root restriction, if configured.
    pub fn live_allowed_roots(&self) -> Option<Vec<PathBuf>> {
        read_unpoisoned(&self.live_settings).allowed_roots.clone()
    }

    /// Returns the active machine display name (`nodeName`).
    pub fn live_node_name(&self) -> String {
        read_unpoisoned(&self.live_settings).node_name.clone()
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
    let workflow_routes = Router::new()
        .route(
            "/api/automations",
            get(list_automations_handler).post(create_automation_handler),
        )
        .route("/api/automations/runs", get(list_automation_runs_handler))
        .route(
            "/api/automations/{id}",
            get(get_automation_handler)
                .patch(update_automation_handler)
                .delete(delete_automation_handler),
        )
        .route(
            "/api/automations/{id}/run",
            post(run_automation_now_handler),
        )
        .route(
            "/api/workflows/templates",
            get(list_workflow_templates_handler).post(create_workflow_template_handler),
        )
        .route(
            "/api/workflows/templates/{id}",
            get(get_workflow_template_handler)
                .patch(update_workflow_template_handler)
                .delete(delete_workflow_template_handler),
        )
        .route(
            "/api/workflows/runs",
            get(list_workflow_runs_handler).post(start_workflow_run_handler),
        )
        .route(
            "/api/workflows/runs/{id}",
            get(get_workflow_run_handler)
                .patch(update_workflow_run_project_handler)
                .delete(delete_workflow_run_handler),
        )
        .route(
            "/api/workflows/runs/{id}/steps",
            patch(update_workflow_run_steps_handler),
        )
        .route(
            "/api/workflows/runs/{id}/pause",
            post(pause_workflow_run_handler),
        )
        .route(
            "/api/workflows/runs/{id}/resume",
            post(resume_workflow_run_handler),
        )
        .route(
            "/api/workflows/runs/{id}/checkpoint",
            post(decide_workflow_checkpoint_handler),
        )
        .route(
            "/api/workflows/runs/{id}/cancel",
            post(cancel_workflow_run_handler),
        )
        .route(
            "/api/workflows/runs/{id}/auto-approve",
            post(set_workflow_run_auto_approve_handler),
        )
        .layer(DefaultBodyLimit::max(MAX_WORKFLOW_BODY_BYTES));

    let protected = Router::new()
        .route("/api/state", get(get_state))
        .route("/api/labels", get(get_labels).post(create_label_handler))
        .route(
            "/api/labels/{id}",
            put(update_label_handler).delete(delete_label_handler),
        )
        .route("/api/groups", get(get_groups).post(create_group_handler))
        .route(
            "/api/groups/{id}",
            put(rename_group_handler).delete(delete_group_handler),
        )
        .route("/api/groups/{id}/sessions", put(set_group_sessions_handler))
        .route("/api/skills", get(get_skills))
        .route("/api/models/refresh", post(refresh_models_handler))
        .route(
            "/api/settings/coding-agents",
            get(get_coding_agent_settings_handler).post(update_coding_agent_settings_handler),
        )
        .route(
            "/api/settings/coding-agents/quota/refresh",
            post(refresh_coding_agent_quotas_handler),
        )
        .route("/api/settings/keep-awake", post(set_keep_awake))
        .route("/api/settings/remote-intercept", post(set_remote_intercept))
        .route("/api/settings/auto-approve", post(set_auto_approve))
        .route(
            "/api/settings/workspace-dir",
            patch(set_default_workspace_dir_handler),
        )
        .route(
            "/api/settings/default-editor",
            put(set_default_editor_handler),
        )
        .route("/api/fs/dirs", get(list_fs_dirs_handler))
        .route(
            "/api/projects/import-local",
            post(import_local_project_handler),
        )
        .route(
            "/api/projects/create-local",
            post(create_local_project_handler),
        )
        .route("/api/projects/clone", post(clone_project_handler))
        .route("/api/projects/delete", post(hide_project_handler))
        .route("/api/projects/unhide", post(unhide_project_handler))
        .route("/api/projects/clean", post(clean_idle_projects_handler))
        .route("/api/projects/{id}", delete(unregister_project_handler))
        .route("/api/editors/refresh", post(refresh_editors_handler))
        .route("/api/editors/open", post(open_in_editor_handler))
        .route("/api/editors/open-folder", post(open_folder_handler))
        .route("/api/push/vapid-public-key", get(get_push_vapid_public_key))
        .route("/api/push/subscribe", post(subscribe_push))
        .route("/api/push/unsubscribe", post(unsubscribe_push))
        .route("/api/push/test", post(test_push))
        .route("/api/push/presence", post(report_push_presence))
        .route("/api/sessions", post(create_session))
        .route("/api/sessions/{id}", delete(delete_session_handler))
        .route("/api/sessions/{id}/title", put(set_session_title_handler))
        .route("/api/sessions/{id}/pin", put(set_session_pin_handler))
        .route(
            "/api/sessions/{id}/lifecycle",
            put(set_session_lifecycle_handler),
        )
        .route("/api/sessions/{id}/labels", put(set_session_labels_handler))
        .route(
            "/api/sessions/{id}/project",
            put(set_session_project_handler),
        )
        .route("/api/sessions/{id}/group", put(set_session_group_handler))
        .route("/api/sessions/{id}/parent", put(set_session_parent_handler))
        .route(
            "/api/sessions/{id}/messages",
            get(get_session_messages).post(send_session_prompt),
        )
        .route("/api/sessions/{id}/prompt", post(send_session_prompt))
        .route("/api/sessions/{id}/stop", post(stop_session))
        .route(
            "/api/sessions/{id}/subagents/{subagent_id}/messages",
            get(get_subagent_messages),
        )
        .route(
            "/api/sessions/{id}/subagents/{subagent_id}/stop",
            post(stop_subagent_handler),
        )
        .route("/api/sessions/{id}/diff", get(get_session_diff))
        .route("/api/sessions/{id}/diff/file", get(get_session_diff_file))
        .route(
            "/api/sessions/{id}/markdown",
            get(list_session_markdown_files_handler),
        )
        .route(
            "/api/sessions/{id}/markdown/file",
            get(get_session_markdown_file_handler)
                .put(save_session_markdown_file_handler)
                .layer(DefaultBodyLimit::max(MAX_SESSION_FILE_SAVE_BODY_BYTES)),
        )
        .route(
            "/api/sessions/{id}/markdown/file/git-changes",
            get(get_session_markdown_file_git_changes_handler),
        )
        .route("/api/permissions/{id}/decide", post(decide_permission))
        .route(
            "/api/attachments",
            post(upload_attachment).layer(DefaultBodyLimit::max(MAX_ATTACHMENT_UPLOAD_BODY_BYTES)),
        )
        .route("/api/attachments/{id}", delete(delete_attachment))
        .route("/api/attachments/{id}/content", get(get_attachment_content))
        .route("/api/workspace-files", get(list_workspace_files_handler))
        .route(
            "/api/workspace-files/content",
            get(get_workspace_file_content_handler),
        )
        .merge(workflow_routes)
        .merge(crate::feature_routes::build_feature_router())
        .merge(crate::gitforge_routes::build_gitforge_router())
        .merge(crate::gitops_routes::build_gitops_router())
        .merge(crate::extensions_routes::build_extensions_router())
        .merge(crate::notification_routes::build_notification_router())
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
pub(crate) struct ApiError {
    pub(crate) status: StatusCode,
    pub(crate) code: Option<&'static str>,
    pub(crate) message: String,
}

impl ApiError {
    pub(crate) fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            code: None,
            message: message.into(),
        }
    }

    pub(crate) fn with_code(
        status: StatusCode,
        code: &'static str,
        message: impl Into<String>,
    ) -> Self {
        Self {
            status,
            code: Some(code),
            message: message.into(),
        }
    }

    pub(crate) fn unauthorized() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "unauthorized")
    }

    pub(crate) fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    pub(crate) fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, message)
    }

    pub(crate) fn conflict(message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, message)
    }

    pub(crate) fn service_unavailable(message: impl Into<String>) -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, message)
    }

    pub(crate) fn internal(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, message)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = match self.code {
            Some(code) => json!({ "error": self.message, "code": code }),
            None => json!({ "error": self.message }),
        };
        (self.status, Json(body)).into_response()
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
    let expected = state.live_access_token();
    if !is_authorized(expected.as_deref(), &headers, query_token.as_deref()) {
        return ApiError::unauthorized().into_response();
    }
    next.run(request).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HealthResponse {
    ok: bool,
    app: AppInfo,
    node_name: String,
    auth_required: bool,
}

async fn get_health(State(state): State<Arc<AppServerState>>) -> Json<HealthResponse> {
    Json(HealthResponse {
        ok: true,
        app: state.app_info.clone(),
        node_name: state.live_node_name(),
        auth_required: state.has_live_auth_token(),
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

    if let Some(expected) = state.live_access_token() {
        let provided = body.token.as_deref().unwrap_or("");
        if !constant_time_eq(provided.as_bytes(), expected.as_bytes()) {
            return Err(ApiError::unauthorized());
        }
        let cookie_str = build_auth_cookie_header(&expected);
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
        let settings_store = state.settings_store.clone();
        let live = Arc::clone(&state.live);
        let now_ms = now_epoch_ms();
        let session_projects = tokio::task::spawn_blocking(move || {
            collect_session_projects_for_auto_approve(
                &paths,
                settings_store.as_deref(),
                &live,
                now_ms,
            )
        })
        .await
        .unwrap_or_default();

        let effective_cfg = state.auto_approve.effective_config();
        let _ = sweep_pending_permissions_for_auto_approve(
            &state.acp,
            &state.hook_bridge,
            &state.live,
            &state.ws_tx,
            &state.ui_event_tx,
            &effective_cfg,
            &session_projects,
        );
        let ls_permissions = Arc::clone(&state.ls_permissions);
        let paths_for_ls = state.paths.clone();
        let settings_store_for_ls = state.settings_store.clone();
        let live_for_ls = Arc::clone(&state.live);
        let ws_tx_for_ls = state.ws_tx.clone();
        let ui_tx_for_ls = Arc::clone(&state.ui_event_tx);
        let _ = tokio::task::spawn_blocking(move || {
            ls_permissions.sweep_auto_approve_pending(
                &effective_cfg,
                &session_projects,
                &paths_for_ls,
                settings_store_for_ls.as_deref(),
                &live_for_ls,
                &ws_tx_for_ls,
                &ui_tx_for_ls,
            )
        })
        .await;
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
    resolve_hook_permission_in_live_inner(live, ws_tx, ui_event_tx, perm_id, session_id, true);
}

pub(crate) fn resolve_hook_permission_in_live_inner(
    live: &mut ServerLiveState,
    ws_tx: &broadcast::Sender<WsServerMessage>,
    ui_event_tx: &Mutex<Vec<mpsc::Sender<ServerUiEvent>>>,
    perm_id: &str,
    session_id: String,
    emit_subagent_resync: bool,
) {
    let removed = live.pending_permissions.remove(perm_id);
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
    if emit_subagent_resync
        && removed
            .as_ref()
            .is_some_and(|info| info.parent_session_id.is_some())
    {
        emit_metadata_resync_parts(ws_tx, ui_event_tx);
    }
}

pub(crate) fn sweep_pending_permissions_for_auto_approve(
    acp: &AgentRuntime,
    hook_bridge: &HookBridge,
    live: &RwLock<ServerLiveState>,
    ws_tx: &broadcast::Sender<WsServerMessage>,
    ui_event_tx: &Mutex<Vec<mpsc::Sender<ServerUiEvent>>>,
    cfg: &AutoApproveConfig,
    session_projects: &HashMap<String, String>,
) -> usize {
    let pre_subagent_acp_perm_ids: HashSet<String> = {
        let live_guard = read_unpoisoned(live);
        live_guard
            .pending_permissions
            .iter()
            .filter(|(id, perm)| !is_external_permission_id(id) && perm.parent_session_id.is_some())
            .map(|(id, _)| id.clone())
            .collect()
    };
    let acp_rx = (!pre_subagent_acp_perm_ids.is_empty()).then(|| acp.subscribe());
    let acp_count = acp.sweep_auto_approve_pending(cfg, session_projects);

    let mut resolved_acp_ids = Vec::new();
    if let Some(rx) = acp_rx {
        while let Ok(event) = rx.try_recv() {
            if let AcpEvent::PermissionResolved { perm_id, .. } = event {
                resolved_acp_ids.push(perm_id);
            }
        }
    }

    let mut swept_subagent = false;
    let hook_count = {
        let mut live_guard = write_unpoisoned(live);
        for perm_id in resolved_acp_ids {
            let removed = live_guard.pending_permissions.remove(&perm_id);
            if pre_subagent_acp_perm_ids.contains(&perm_id)
                || removed
                    .as_ref()
                    .is_some_and(|info| info.parent_session_id.is_some())
            {
                swept_subagent = true;
            }
        }
        let resolved_hooks = hook_bridge.sweep_auto_approve_pending(cfg, session_projects);
        let count = resolved_hooks.len();
        for info in resolved_hooks {
            if info.parent_session_id.is_some() {
                swept_subagent = true;
            }
            resolve_hook_permission_in_live_inner(
                &mut live_guard,
                ws_tx,
                ui_event_tx,
                &info.id,
                info.session_id,
                false,
            );
        }
        count
    };
    if swept_subagent {
        emit_metadata_resync_parts(ws_tx, ui_event_tx);
    }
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
    node_name: String,
    sessions: Vec<Session>,
    projects: Vec<Project>,
    labels: Vec<SessionLabel>,
    groups: Vec<SessionGroup>,
    pending_permissions: Vec<PendingPermissionInfo>,
    streaming_turns: Vec<ServerStreamingTurn>,
    available_models: Vec<AgentModelInfo>,
    default_model_id: Option<String>,
    models_catalog: AgentModelCatalog,
    coding_agent_settings: CodingAgentSettings,
    agent_discovery_statuses: Vec<AgentDiscoveryStatus>,
    coding_agent_quotas: std::collections::BTreeMap<String, CodingAgentQuota>,
    session_errors: HashMap<String, String>,
    warnings: Vec<String>,
    keep_awake: bool,
    remote_intercept: bool,
    auto_approve: AutoApproveConfig,
    push_supported: bool,
    access_urls: Vec<AccessEndpoint>,
    workflow_templates: Vec<WorkflowTemplate>,
    workflow_runs: Vec<WorkflowRun>,
    automation_jobs: Vec<AutomationJob>,
    automation_runs: Vec<AutomationRun>,
    features: Vec<FeatureView>,
    default_workspace_dir: String,
    project_clone_jobs: Vec<ProjectCloneJob>,
    editors: EditorsSnapshot,
    hidden_projects: Vec<String>,
    open_pr_count: usize,
    git_accounts: Vec<GitAccountPublic>,
    watched_repos: Vec<WatchedRepo>,
    extensions: ExtensionsSummary,
    unread_notifications_count: usize,
    notification_preferences: NotificationPreferences,
}

async fn get_state(
    State(state): State<Arc<AppServerState>>,
    connect_info: Result<ConnectInfo<SocketAddr>, ExtensionRejection>,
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

    let now_ms = now_epoch_ms();
    let (meta, overrides, project_aliases) = load_workspace_snapshot_with_aliases_blocking(
        state.paths.clone(),
        state.settings_store.clone(),
        now_ms,
    )
    .await?;

    let snapshot = meta.snapshot;
    let disk_ids: HashSet<String> = snapshot
        .sessions
        .iter()
        .map(|sess| sess.id.clone())
        .collect();
    let valid_label_ids: HashSet<String> = snapshot
        .labels
        .iter()
        .map(|label| label.id.clone())
        .collect();

    let (
        sessions,
        pending_permissions,
        streaming_turns,
        available_models,
        default_model_id,
        models_catalog,
        coding_agent_settings,
        agent_discovery_statuses,
        coding_agent_quotas,
        session_errors,
    ) = {
        let mut live = write_unpoisoned(&state.live);
        live.prune_known_sessions(&disk_ids);
        let _ = live.active_stopped_subagents(now_ms);
        let sessions = merge_live_sessions_with_overrides_aligned(
            &live,
            snapshot.sessions,
            &meta.base_statuses,
            &meta.waiting_subagents_hints,
            &overrides,
            &valid_label_ids,
            &snapshot.groups,
            &snapshot.projects,
            &project_aliases,
            now_ms,
        );
        let pending_permissions = live.sorted_pending_permissions();
        let streaming_turns = live.sorted_streaming_turns();
        let available_models = live.available_models.clone();
        let default_model_id = live.default_model_id.clone();
        let models_catalog = live.models_catalog.clone();
        let coding_agent_settings = live.coding_agent_settings.clone();
        let agent_discovery_statuses = live.agent_discovery_statuses.clone();
        let coding_agent_quotas = live.coding_agent_quotas.clone();
        let session_errors = live.session_errors.clone();
        (
            sessions,
            pending_permissions,
            streaming_turns,
            available_models,
            default_model_id,
            models_catalog,
            coding_agent_settings,
            agent_discovery_statuses,
            coding_agent_quotas,
            session_errors,
        )
    };

    let keep_awake = state.keep_awake.is_enabled();
    let remote_intercept = state.hook_bridge.is_remote_intercept();
    let auto_approve = state.auto_approve.snapshot();
    let push_supported = state.push.is_some();
    let access_urls = read_unpoisoned(&state.access_urls).clone();

    let (workflow_templates, workflow_runs) =
        if let (Some(engine), Some(_store)) = (&state.workflow_engine, &state.settings_store) {
            let engine = Arc::clone(engine);
            tokio::task::spawn_blocking(move || {
                let templates = engine.list_templates()?;
                let runs = engine.list_runs_for_state(MAX_FINISHED_WORKFLOW_RUNS_IN_STATE)?;
                Ok::<_, WorkflowError>((templates, runs))
            })
            .await
            .map_err(|err| ApiError::internal(format!("workflow state task failed: {err}")))?
            .map_err(map_workflow_error)?
        } else {
            (Vec::new(), Vec::new())
        };

    let (automation_jobs, automation_runs) =
        if let (Some(engine), Some(_store)) = (&state.automation_engine, &state.settings_store) {
            let engine = Arc::clone(engine);
            tokio::task::spawn_blocking(move || {
                let jobs = engine.list_jobs()?;
                let runs = engine.list_runs(None, Some(MAX_AUTOMATION_RUNS_IN_STATE))?;
                Ok::<_, AutomationError>((jobs, runs))
            })
            .await
            .map_err(|err| ApiError::internal(format!("automation state task failed: {err}")))?
            .map_err(map_automation_error)?
        } else {
            (Vec::new(), Vec::new())
        };

    let features = if let (Some(fm), Some(_store)) = (&state.feature_manager, &state.settings_store)
    {
        let fm = Arc::clone(fm);
        tokio::task::spawn_blocking(move || fm.list_views(None))
            .await
            .map_err(|err| ApiError::internal(format!("features state task failed: {err}")))?
            .map_err(crate::feature_routes::map_feature_error)?
    } else {
        Vec::new()
    };

    let allowed_roots = state.live_allowed_roots();
    let home_dir = state.project_fs.home_dir().to_path_buf();
    let settings_store_for_proj = state.settings_store.clone();
    let paths_for_hidden = state.paths.clone();
    let (default_workspace_dir, hidden_projects, saved_default_editor) =
        tokio::task::spawn_blocking(move || {
            let def_dir = resolve_default_workspace_dir(
                settings_store_for_proj.as_deref(),
                allowed_roots.as_deref(),
                &home_dir,
            )
            .to_string_lossy()
            .into_owned();
            let hidden = effective_hidden_projects_list(
                &paths_for_hidden,
                settings_store_for_proj.as_deref(),
            )
            .unwrap_or_default();
            let def_editor = settings_store_for_proj
                .as_deref()
                .and_then(|s| s.get_default_editor().ok().flatten());
            (def_dir, hidden, def_editor)
        })
        .await
        .map_err(|err| ApiError::internal(format!("project state task failed: {err}")))?;

    let project_clone_jobs = state.project_cloner.list_jobs();
    let is_local = is_local_client_request(connect_info.as_ref().ok(), &headers);
    let editors = if is_local {
        state.editors.snapshot(saved_default_editor.as_deref())
    } else {
        EditorsSnapshot {
            local_supported: false,
            default_editor: String::new(),
            editors: Vec::new(),
        }
    };

    let (open_pr_count, git_accounts, watched_repos) = if let Some(mgr) = state.git_forge.clone() {
        let snap = tokio::task::spawn_blocking(move || mgr.state_snapshot())
            .await
            .map_err(|err| ApiError::internal(format!("gitforge state task failed: {err}")))?;
        (snap.open_pr_count, snap.git_accounts, snap.watched_repos)
    } else {
        (0, Vec::new(), Vec::new())
    };

    let extensions = if let Some(mgr) = state.extensions.clone() {
        tokio::task::spawn_blocking(move || mgr.summary())
            .await
            .map_err(|err| ApiError::internal(format!("extensions state task failed: {err}")))?
    } else {
        ExtensionsSummary::default()
    };

    let notification_preferences = state.notifications.preferences();
    let notifications = Arc::clone(&state.notifications);
    let unread_notifications_count = tokio::task::spawn_blocking(move || {
        notifications.unread_count().unwrap_or_else(|err| {
            eprintln!("[agent-desk-server] warning: failed to count unread notifications: {err}");
            0
        })
    })
    .await
    .map_err(|err| ApiError::internal(format!("notifications state task failed: {err}")))?;

    Ok(Json(StateResponse {
        app: state.app_info.clone(),
        node_name: state.live_node_name(),
        sessions,
        projects: snapshot.projects,
        labels: snapshot.labels,
        groups: snapshot.groups,
        pending_permissions,
        streaming_turns,
        available_models,
        default_model_id,
        models_catalog,
        coding_agent_settings,
        agent_discovery_statuses,
        coding_agent_quotas,
        session_errors,
        warnings: snapshot.warnings,
        keep_awake,
        remote_intercept,
        auto_approve,
        push_supported,
        access_urls,
        workflow_templates,
        workflow_runs,
        automation_jobs,
        automation_runs,
        features,
        default_workspace_dir,
        project_clone_jobs,
        editors,
        hidden_projects,
        open_pr_count,
        git_accounts,
        watched_repos,
        extensions,
        unread_notifications_count,
        notification_preferences,
    }))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RefreshModelsRequest {
    #[serde(default)]
    agent_type: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RefreshModelsResponse {
    #[serde(flatten)]
    catalog: AgentModelCatalog,
    statuses: Vec<AgentDiscoveryStatus>,
}

async fn resolve_probe_workspace(state: &AppServerState) -> Option<String> {
    let from_project = load_workspace_snapshot_with_aliases_blocking(
        state.paths.clone(),
        state.settings_store.clone(),
        now_epoch_ms(),
    )
    .await
    .ok()
    .and_then(|(meta, _, _)| {
        meta.snapshot
            .projects
            .into_iter()
            .map(|p| p.path.trim().to_string())
            .find(|p| !p.is_empty())
    });
    if from_project.is_some() {
        return from_project;
    }
    if let Some(store) = state.settings_store.as_deref()
        && let Some(dir) = store.get_default_workspace_dir().ok().flatten()
        && !dir.trim().is_empty()
    {
        return Some(dir);
    }
    state
        .config
        .home_dir
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|s| !s.trim().is_empty())
}

async fn refresh_models_handler(
    State(state): State<Arc<AppServerState>>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<RefreshModelsResponse>, ApiError> {
    let req: RefreshModelsRequest = match body {
        Ok(bytes) if !bytes.iter().all(u8::is_ascii_whitespace) => {
            serde_json::from_slice(&bytes).map_err(|err| ApiError::bad_request(err.to_string()))?
        }
        Ok(_) => RefreshModelsRequest::default(),
        Err(err) => return Err(ApiError::bad_request(err.body_text())),
    };
    let target_agent = match req
        .agent_type
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None => None,
        Some(raw) => {
            let parsed = AgentType::from_non_empty_str(raw)
                .ok_or_else(|| ApiError::bad_request(format!("unsupported agentType: {raw}")))?;
            if !INTEGRATED_CODING_AGENTS.contains(&parsed) {
                return Err(ApiError::with_code(
                    StatusCode::BAD_REQUEST,
                    "unsupported_agent",
                    format!("Agent '{raw}' is not supported"),
                ));
            }
            Some(parsed)
        }
    };

    let probe_workspace = resolve_probe_workspace(&state).await;
    let enabled_agents: HashSet<AgentType> = {
        let live = read_unpoisoned(&state.live);
        INTEGRATED_CODING_AGENTS
            .iter()
            .filter(|agent| live.coding_agent_settings.is_enabled(agent))
            .cloned()
            .collect()
    };

    let acp = Arc::clone(&state.acp);
    let result = tokio::task::spawn_blocking(move || {
        acp.refresh_models_with_options(
            probe_workspace.as_deref(),
            target_agent.as_ref(),
            Some(&enabled_agents),
        )
    })
    .await
    .map_err(|err| ApiError::internal(format!("refresh models task failed: {err}")))?;

    if let Some(store) = state.settings_store.clone() {
        let to_save = result.catalog.clone();
        if let Ok(Err(err)) =
            tokio::task::spawn_blocking(move || save_cached_model_catalog(&store, &to_save)).await
        {
            eprintln!("[agent-desk-server] warning: failed to save cached model catalog: {err}");
        }
    }

    let (available_models, default_model_id) = {
        let mut live = write_unpoisoned(&state.live);
        live.apply_models_catalog_with_statuses(result.catalog.clone(), result.statuses.clone());
        (live.available_models.clone(), live.default_model_id.clone())
    };
    let _ = state.ws_tx.send(WsServerMessage::ModelsCatalogUpdated {
        models_catalog: result.catalog.clone(),
        agent_discovery_statuses: result.statuses.clone(),
        available_models,
        default_model_id,
    });
    state.emit_ui_event(ServerUiEvent::ModelsCatalogUpdated {
        catalog: result.catalog.clone(),
        statuses: result.statuses.clone(),
    });
    Ok(Json(RefreshModelsResponse {
        catalog: result.catalog,
        statuses: result.statuses,
    }))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CodingAgentsSettingsResponse {
    settings: CodingAgentSettings,
    statuses: Vec<AgentDiscoveryStatus>,
    active_session_counts: HashMap<String, usize>,
    quotas: std::collections::BTreeMap<String, CodingAgentQuota>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RefreshCodingAgentQuotasRequest {
    #[serde(default)]
    agent_type: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RefreshCodingAgentQuotasResponse {
    quotas: std::collections::BTreeMap<String, CodingAgentQuota>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodingAgentEnabledPatch {
    agent_type: String,
    enabled: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodingAgentDefaultModelPatch {
    agent_type: String,
    #[serde(default)]
    model_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateCodingAgentsSettingsRequest {
    #[serde(default)]
    default_agent: Option<String>,
    #[serde(default)]
    agent_enabled: Option<CodingAgentEnabledPatch>,
    #[serde(default)]
    default_model: Option<CodingAgentDefaultModelPatch>,
}

async fn compute_active_session_counts_by_agent(state: &AppServerState) -> HashMap<String, usize> {
    let mut counts: HashMap<String, usize> = INTEGRATED_CODING_AGENTS
        .iter()
        .map(|a| (a.as_str().to_string(), 0))
        .collect();
    let now_ms = now_epoch_ms();
    if let Ok((meta, overrides, project_aliases)) = load_workspace_snapshot_with_aliases_blocking(
        state.paths.clone(),
        state.settings_store.clone(),
        now_ms,
    )
    .await
    {
        let valid_label_ids: HashSet<String> =
            meta.snapshot.labels.iter().map(|l| l.id.clone()).collect();
        let sessions = {
            let live = read_unpoisoned(&state.live);
            merge_live_sessions_with_overrides_aligned(
                &live,
                meta.snapshot.sessions,
                &meta.base_statuses,
                &meta.waiting_subagents_hints,
                &overrides,
                &valid_label_ids,
                &meta.snapshot.groups,
                &meta.snapshot.projects,
                &project_aliases,
                now_ms,
            )
        };
        for sess in sessions {
            if matches!(
                sess.status,
                SessionStatus::Running | SessionStatus::WaitingPermission
            ) && INTEGRATED_CODING_AGENTS.contains(&sess.agent_type)
            {
                *counts
                    .entry(sess.agent_type.as_str().to_string())
                    .or_insert(0) += 1;
            }
        }
    }

    if let Some(engine) = state.workflow_engine.clone()
        && let Ok(Ok(runs)) =
            tokio::task::spawn_blocking(move || engine.list_runs(None, None, None)).await
    {
        let active_wf = runs.iter().filter(|r| r.status.is_active()).count();
        if active_wf > 0 {
            *counts
                .entry(AgentType::Antigravity.as_str().to_string())
                .or_insert(0) += active_wf;
        }
    }

    if let Some(engine) = state.automation_engine.clone()
        && let Ok(Ok(runs)) =
            tokio::task::spawn_blocking(move || engine.list_runs(None, None)).await
    {
        let active_auto = runs
            .iter()
            .filter(|r| r.status == agent_desk_core::automation::AutomationRunStatus::Dispatching)
            .count();
        if active_auto > 0 {
            *counts
                .entry(AgentType::Antigravity.as_str().to_string())
                .or_insert(0) += active_auto;
        }
    }

    counts
}

async fn get_coding_agent_settings_handler(
    State(state): State<Arc<AppServerState>>,
) -> Result<Json<CodingAgentsSettingsResponse>, ApiError> {
    let active_session_counts = compute_active_session_counts_by_agent(&state).await;
    let (settings, statuses, quotas) = {
        let live = read_unpoisoned(&state.live);
        (
            live.coding_agent_settings.clone(),
            live.agent_discovery_statuses.clone(),
            live.coding_agent_quotas.clone(),
        )
    };
    Ok(Json(CodingAgentsSettingsResponse {
        settings,
        statuses,
        active_session_counts,
        quotas,
    }))
}

async fn refresh_coding_agent_quotas_handler(
    State(state): State<Arc<AppServerState>>,
    payload: Option<Json<RefreshCodingAgentQuotasRequest>>,
) -> Result<Json<RefreshCodingAgentQuotasResponse>, ApiError> {
    let only_agent = match payload.and_then(|Json(body)| body.agent_type) {
        Some(raw) if !raw.trim().is_empty() => {
            let parsed = AgentType::from_non_empty_str(raw.trim()).ok_or_else(|| {
                ApiError::with_code(
                    StatusCode::BAD_REQUEST,
                    "unsupported_agent",
                    format!("Agent '{}' is not supported", raw.trim()),
                )
            })?;
            Some(parsed)
        }
        _ => None,
    };

    let home_dir = state.config.home_dir.clone();
    let probed = tokio::task::spawn_blocking(move || {
        let path_env = std::env::var_os("PATH");
        probe_coding_agent_quotas(
            home_dir.as_deref(),
            path_env.as_deref(),
            only_agent.as_ref(),
            current_time_ms(),
        )
    })
    .await
    .map_err(|err| ApiError::internal(format!("refresh coding agent quotas failed: {err}")))?;

    let all_quotas = {
        let mut live = write_unpoisoned(&state.live);
        for (key, quota) in probed {
            live.coding_agent_quotas.insert(key, quota);
        }
        live.coding_agent_quotas.clone()
    };

    let _ = state.ws_tx.send(WsServerMessage::CodingAgentQuotasUpdated {
        coding_agent_quotas: all_quotas.clone(),
    });
    state.emit_ui_event(ServerUiEvent::CodingAgentQuotasUpdated(all_quotas.clone()));

    Ok(Json(RefreshCodingAgentQuotasResponse {
        quotas: all_quotas,
    }))
}

async fn update_coding_agent_settings_handler(
    State(state): State<Arc<AppServerState>>,
    payload: Result<Json<UpdateCodingAgentsSettingsRequest>, JsonRejection>,
) -> Result<Json<CodingAgentsSettingsResponse>, ApiError> {
    let Json(body) = payload.map_err(|err| ApiError::bad_request(err.body_text()))?;
    let active_session_counts = compute_active_session_counts_by_agent(&state).await;

    let mut next = read_unpoisoned(&state.live).coding_agent_settings.clone();

    if let Some(raw_default) = body.default_agent.as_deref() {
        let parsed = AgentType::from_non_empty_str(raw_default).ok_or_else(|| {
            ApiError::with_code(
                StatusCode::BAD_REQUEST,
                "unsupported_agent",
                format!("Agent '{raw_default}' is not supported"),
            )
        })?;
        next.set_default_agent(parsed).map_err(|err| {
            let status = match err {
                agent_desk_core::coding_agents::CodingAgentSettingError::InvalidAgent(_) => {
                    StatusCode::BAD_REQUEST
                }
                _ => StatusCode::CONFLICT,
            };
            ApiError::with_code(status, err.code(), err.to_string())
        })?;
    }

    if let Some(toggle) = body.agent_enabled {
        let parsed = AgentType::from_non_empty_str(&toggle.agent_type).ok_or_else(|| {
            ApiError::with_code(
                StatusCode::BAD_REQUEST,
                "unsupported_agent",
                format!("Agent '{}' is not supported", toggle.agent_type),
            )
        })?;
        let active = active_session_counts
            .get(parsed.as_str())
            .copied()
            .unwrap_or(0);
        next.set_agent_enabled(parsed, toggle.enabled, active)
            .map_err(|err| {
                let status = match err {
                    agent_desk_core::coding_agents::CodingAgentSettingError::InvalidAgent(_) => {
                        StatusCode::BAD_REQUEST
                    }
                    _ => StatusCode::CONFLICT,
                };
                ApiError::with_code(status, err.code(), err.to_string())
            })?;
    }

    if let Some(model_patch) = body.default_model {
        let parsed = AgentType::from_non_empty_str(&model_patch.agent_type).ok_or_else(|| {
            ApiError::with_code(
                StatusCode::BAD_REQUEST,
                "unsupported_agent",
                format!("Agent '{}' is not supported", model_patch.agent_type),
            )
        })?;
        next.set_default_model(&parsed, model_patch.model_id.as_deref())
            .map_err(|err| {
                ApiError::with_code(StatusCode::BAD_REQUEST, err.code(), err.to_string())
            })?;
    }

    next.normalize();
    if let Some(store) = state.settings_store.clone() {
        let to_save = next.clone();
        tokio::task::spawn_blocking(move || store.set_coding_agent_settings(&to_save))
            .await
            .map_err(|err| ApiError::internal(format!("save coding agent settings failed: {err}")))?
            .map_err(|err| ApiError::internal(err.to_string()))?;
    }

    let (statuses, default_model_id, quotas) = {
        let mut live = write_unpoisoned(&state.live);
        live.apply_coding_agent_settings(next.clone());
        (
            live.agent_discovery_statuses.clone(),
            live.default_model_id.clone(),
            live.coding_agent_quotas.clone(),
        )
    };
    let _ = state
        .ws_tx
        .send(WsServerMessage::CodingAgentSettingsUpdated {
            coding_agent_settings: next.clone(),
            default_model_id,
        });
    state.emit_ui_event(ServerUiEvent::CodingAgentSettingsUpdated(next.clone()));

    Ok(Json(CodingAgentsSettingsResponse {
        settings: next,
        statuses,
        active_session_counts,
        quotas,
    }))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct LabelsResponse {
    labels: Vec<SessionLabel>,
}

async fn get_labels(
    State(state): State<Arc<AppServerState>>,
) -> Result<Json<LabelsResponse>, ApiError> {
    let store = require_settings_store(&state)?;
    let paths = state.paths.clone();
    let labels = tokio::task::spawn_blocking(move || list_effective_labels(&store, &paths))
        .await
        .map_err(|err| ApiError::internal(format!("list labels task failed: {err}")))?
        .map_err(|err| ApiError::internal(err.to_string()))?;

    Ok(Json(LabelsResponse { labels }))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateLabelRequest {
    #[serde(default)]
    name: String,
    #[serde(default)]
    color: Option<String>,
}

async fn create_label_handler(
    State(state): State<Arc<AppServerState>>,
    payload: Result<Json<CreateLabelRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<SessionLabel>), ApiError> {
    let (store, body) = parse_json_with_store(&state, payload)?;
    let paths = state.paths.clone();
    let now_ms = now_epoch_ms();

    let created = tokio::task::spawn_blocking(move || {
        create_label(&store, &paths, &body.name, body.color.as_deref(), now_ms)
    })
    .await
    .map_err(|err| ApiError::internal(format!("create label task failed: {err}")))?
    .map_err(map_metadata_error)?;

    emit_metadata_resync(&state);
    Ok((StatusCode::CREATED, Json(created)))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateLabelRequest {
    #[serde(default)]
    name: String,
    #[serde(default)]
    color: String,
}

async fn update_label_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(label_id): AxumPath<String>,
    payload: Result<Json<UpdateLabelRequest>, JsonRejection>,
) -> Result<Json<SessionLabel>, ApiError> {
    let (store, body) = parse_json_with_store(&state, payload)?;
    let paths = state.paths.clone();
    let now_ms = now_epoch_ms();

    let updated = tokio::task::spawn_blocking(move || {
        update_label(&store, &paths, &label_id, &body.name, &body.color, now_ms)
    })
    .await
    .map_err(|err| ApiError::internal(format!("update label task failed: {err}")))?
    .map_err(map_metadata_error)?;

    emit_metadata_resync(&state);
    Ok(Json(updated))
}

async fn delete_label_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(label_id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let store = require_settings_store(&state)?;
    let paths = state.paths.clone();
    let now_ms = now_epoch_ms();

    tokio::task::spawn_blocking(move || delete_label(&store, &paths, &label_id, now_ms))
        .await
        .map_err(|err| ApiError::internal(format!("delete label task failed: {err}")))?
        .map_err(map_metadata_error)?;

    emit_metadata_resync(&state);
    Ok(Json(json!({ "ok": true })))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GroupsResponse {
    groups: Vec<SessionGroup>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GroupWrapperResponse {
    group: SessionGroup,
}

async fn get_groups(
    State(state): State<Arc<AppServerState>>,
) -> Result<Json<GroupsResponse>, ApiError> {
    let store = require_settings_store(&state)?;
    let (meta, _overrides, _aliases) = load_workspace_snapshot_with_aliases_blocking(
        state.paths.clone(),
        Some(store),
        now_epoch_ms(),
    )
    .await?;
    Ok(Json(GroupsResponse {
        groups: meta.snapshot.groups,
    }))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateGroupRequest {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    session_ids: Option<Vec<String>>,
}

async fn create_group_handler(
    State(state): State<Arc<AppServerState>>,
    payload: Result<Json<CreateGroupRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<SessionGroup>), ApiError> {
    let (store, body) = parse_json_with_store(&state, payload)?;
    let (snapshot, _overrides) = load_merged_snapshot(&state).await?;
    let project_id = body.project_id.unwrap_or_default();
    let name = body.name.unwrap_or_default();
    let session_ids = body.session_ids.unwrap_or_default();
    let now_ms = now_epoch_ms();

    let created = tokio::task::spawn_blocking(move || {
        create_group(&store, &snapshot, &project_id, &name, &session_ids, now_ms)
    })
    .await
    .map_err(|err| ApiError::internal(format!("create group task failed: {err}")))?
    .map_err(map_metadata_error)?;

    emit_metadata_resync(&state);
    Ok((StatusCode::CREATED, Json(created)))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateGroupRequest {
    #[serde(default)]
    name: Option<String>,
}

async fn rename_group_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(group_id): AxumPath<String>,
    payload: Result<Json<UpdateGroupRequest>, JsonRejection>,
) -> Result<Json<SessionGroup>, ApiError> {
    let (store, body) = parse_json_with_store(&state, payload)?;
    let (snapshot, _overrides) = load_merged_snapshot(&state).await?;
    let name = body.name.unwrap_or_default();
    let now_ms = now_epoch_ms();

    let updated = tokio::task::spawn_blocking(move || {
        rename_group(&store, &snapshot, &group_id, &name, now_ms)
    })
    .await
    .map_err(|err| ApiError::internal(format!("rename group task failed: {err}")))?
    .map_err(map_metadata_error)?;

    emit_metadata_resync(&state);
    Ok(Json(updated))
}

async fn delete_group_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(group_id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let store = require_settings_store(&state)?;
    let (snapshot, _overrides) = load_merged_snapshot(&state).await?;
    let now_ms = now_epoch_ms();

    tokio::task::spawn_blocking(move || delete_group(&store, &snapshot, &group_id, now_ms))
        .await
        .map_err(|err| ApiError::internal(format!("delete group task failed: {err}")))?
        .map_err(map_metadata_error)?;

    emit_metadata_resync(&state);
    Ok(Json(json!({ "ok": true })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetGroupSessionsRequest {
    #[serde(default)]
    session_ids: Option<Vec<String>>,
}

async fn set_group_sessions_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(group_id): AxumPath<String>,
    payload: Result<Json<SetGroupSessionsRequest>, JsonRejection>,
) -> Result<Json<GroupWrapperResponse>, ApiError> {
    let (store, body) = parse_json_with_store(&state, payload)?;
    let (snapshot, _overrides) = load_merged_snapshot(&state).await?;
    let session_ids = body.session_ids.unwrap_or_default();
    let now_ms = now_epoch_ms();

    let updated = tokio::task::spawn_blocking(move || {
        set_group_sessions(&store, &snapshot, &group_id, &session_ids, now_ms)
    })
    .await
    .map_err(|err| ApiError::internal(format!("set group sessions task failed: {err}")))?
    .map_err(map_metadata_error)?;

    emit_metadata_resync(&state);
    Ok(Json(GroupWrapperResponse { group: updated }))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetSessionGroupRequest {
    #[serde(default)]
    group_id: Option<String>,
}

async fn set_session_group_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
    payload: Result<Json<SetSessionGroupRequest>, JsonRejection>,
) -> Result<Json<Session>, ApiError> {
    let (store, body) = parse_json_with_store(&state, payload)?;
    let (snapshot, _overrides) = load_merged_snapshot(&state).await?;
    let now_ms = now_epoch_ms();

    let root_id = tokio::task::spawn_blocking(move || {
        set_session_group(
            &store,
            &snapshot,
            &session_id,
            body.group_id.as_deref(),
            now_ms,
        )
    })
    .await
    .map_err(|err| ApiError::internal(format!("set session group task failed: {err}")))?
    .map_err(map_metadata_error)?;

    finish_session_metadata_mutation(&state, &root_id).await
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetSessionParentRequest {
    #[serde(default)]
    parent_session_id: Option<String>,
}

async fn set_session_parent_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
    payload: Result<Json<SetSessionParentRequest>, JsonRejection>,
) -> Result<Json<Session>, ApiError> {
    let (store, body) = parse_json_with_store(&state, payload)?;
    let (snapshot, _overrides) = load_merged_snapshot(&state).await?;
    let now_ms = now_epoch_ms();
    let target_sid = session_id.trim().to_string();

    tokio::task::spawn_blocking(move || {
        set_session_parent(
            &store,
            &snapshot,
            &session_id,
            body.parent_session_id.as_deref(),
            now_ms,
        )
    })
    .await
    .map_err(|err| ApiError::internal(format!("set session parent task failed: {err}")))?
    .map_err(map_metadata_error)?;

    finish_session_metadata_mutation(&state, &target_sid).await
}

fn parse_json_with_store<T>(
    state: &AppServerState,
    payload: Result<Json<T>, JsonRejection>,
) -> Result<(Arc<SettingsStore>, T), ApiError> {
    let store = require_settings_store(state)?;
    let Json(body) = payload.map_err(|err| ApiError::bad_request(err.body_text()))?;
    Ok((store, body))
}

async fn finish_session_metadata_mutation(
    state: &Arc<AppServerState>,
    session_id: &str,
) -> Result<Json<Session>, ApiError> {
    let (_snapshot, updated) = resolve_session_with_snapshot(state, session_id, true).await?;
    emit_metadata_resync(state);
    Ok(Json(updated))
}

async fn mutate_session_metadata<F>(
    state: &Arc<AppServerState>,
    store: Arc<SettingsStore>,
    session_id: &str,
    task_label: &'static str,
    mutate: F,
) -> Result<Json<Session>, ApiError>
where
    F: FnOnce(&SettingsStore, &WorkspacePaths, &Session) -> Result<(), MetadataError>
        + Send
        + 'static,
{
    let (_snapshot, session) = resolve_session_with_snapshot(state, session_id, true).await?;
    let sid = session.id.clone();
    let paths = state.paths.clone();

    tokio::task::spawn_blocking(move || mutate(&store, &paths, &session))
        .await
        .map_err(|err| ApiError::internal(format!("{task_label} task failed: {err}")))?
        .map_err(map_metadata_error)?;

    finish_session_metadata_mutation(state, &sid).await
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetSessionTitleRequest {
    #[serde(default)]
    title: Option<String>,
}

async fn set_session_title_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
    payload: Result<Json<SetSessionTitleRequest>, JsonRejection>,
) -> Result<Json<Session>, ApiError> {
    let (store, body) = parse_json_with_store(&state, payload)?;
    let title = body.title.unwrap_or_default();
    mutate_session_metadata(
        &state,
        store,
        &session_id,
        "set session title",
        move |store, _paths, session| set_session_title(store, &session.id, &title),
    )
    .await
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetSessionPinRequest {
    pinned: bool,
}

async fn set_session_pin_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
    payload: Result<Json<SetSessionPinRequest>, JsonRejection>,
) -> Result<Json<Session>, ApiError> {
    let (store, body) = parse_json_with_store(&state, payload)?;
    let now_ms = now_epoch_ms();
    mutate_session_metadata(
        &state,
        store,
        &session_id,
        "set session pin",
        move |store, _paths, session| {
            set_session_pin(
                store,
                &session.id,
                body.pinned,
                session.pinned_at_ms,
                now_ms,
            )
            .map(|_| ())
        },
    )
    .await
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetSessionLifecycleRequest {
    #[serde(default)]
    state: Option<String>,
}

async fn set_session_lifecycle_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
    payload: Result<Json<SetSessionLifecycleRequest>, JsonRejection>,
) -> Result<Json<Session>, ApiError> {
    let (store, body) = parse_json_with_store(&state, payload)?;
    let raw_state = body.state.unwrap_or_default();
    mutate_session_metadata(
        &state,
        store,
        &session_id,
        "set session lifecycle",
        move |store, _paths, session| {
            set_session_lifecycle(store, &session.id, &raw_state).map(|_| ())
        },
    )
    .await
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetSessionLabelsRequest {
    #[serde(default)]
    label_ids: Option<Vec<String>>,
}

async fn set_session_labels_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
    payload: Result<Json<SetSessionLabelsRequest>, JsonRejection>,
) -> Result<Json<Session>, ApiError> {
    let (store, body) = parse_json_with_store(&state, payload)?;
    let label_ids = body.label_ids.unwrap_or_default();
    mutate_session_metadata(
        &state,
        store,
        &session_id,
        "set session labels",
        move |store, paths, session| {
            set_session_labels(store, paths, &session.id, &label_ids).map(|_| ())
        },
    )
    .await
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetSessionProjectRequest {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    workspace_path: Option<String>,
}

async fn set_session_project_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
    payload: Result<Json<SetSessionProjectRequest>, JsonRejection>,
) -> Result<Json<Session>, ApiError> {
    let (store, body) = parse_json_with_store(&state, payload)?;
    let (snapshot, session) = resolve_session_with_snapshot(&state, &session_id, true).await?;
    ensure_session_not_in_workflow(&state, &session.id).await?;
    let is_active = is_session_active(&state, &session);
    let has_queue = read_unpoisoned(&state.queued_sessions).contains(&session.id);

    let sid = session.id;
    let sid_for_write = sid.clone();
    let acp = Arc::clone(&state.acp);
    tokio::task::spawn_blocking(move || -> Result<(), ApiError> {
        set_session_project(
            &store,
            &snapshot,
            &sid_for_write,
            body.project_id.as_deref(),
            body.workspace_path.as_deref(),
            is_active,
            has_queue,
        )
        .map_err(map_metadata_error)?;
        let _ = acp.invalidate_idle_session(&sid_for_write);
        Ok(())
    })
    .await
    .map_err(|err| ApiError::internal(format!("set session project task failed: {err}")))??;

    finish_session_metadata_mutation(&state, &sid).await
}

async fn delete_session_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let store = require_settings_store(&state)?;
    let (_snapshot, session) = resolve_session_with_snapshot(&state, &session_id, true).await?;
    ensure_session_not_in_workflow(&state, &session.id).await?;
    ensure_session_not_in_automation(&state, &session.id).await?;
    let is_active = is_session_active(&state, &session);
    let sid = session.id;
    let sid_for_write = sid.clone();
    let acp = Arc::clone(&state.acp);
    let auto_approve = Arc::clone(&state.auto_approve);
    let now_ms = now_epoch_ms();

    let auto_approve_update =
        tokio::task::spawn_blocking(move || -> Result<Option<AutoApproveConfig>, ApiError> {
            delete_session(&store, &sid_for_write, is_active, now_ms)
                .map_err(map_metadata_error)?;
            let _ = delete_agent_session(&store, &sid_for_write);
            let peer_ids =
                delete_multi_agent_session_data(&store, &sid_for_write, now_ms).unwrap_or_default();
            acp.unregister_primary_peers(&sid_for_write);
            for peer_id in peer_ids {
                let _ = acp.invalidate_idle_session(&peer_id);
            }
            let next_cfg =
                clear_deleted_session_auto_approve(&auto_approve, &store, &sid_for_write);
            let _ = acp.invalidate_idle_session(&sid_for_write);
            Ok(next_cfg)
        })
        .await
        .map_err(|err| ApiError::internal(format!("delete session task failed: {err}")))??;

    {
        let mut live = write_unpoisoned(&state.live);
        live.synthetic_sessions.remove(&sid);
        live.session_errors.remove(&sid);
        live.last_completed_outputs.remove(&sid);
        live.last_completed_outputs_raw.remove(&sid);
    }

    if let Some(next_cfg) = auto_approve_update {
        let _ = state.ws_tx.send(WsServerMessage::AutoApproveChanged {
            auto_approve: next_cfg.clone(),
        });
        state.emit_ui_event(ServerUiEvent::AutoApproveChanged(next_cfg));
    }
    emit_metadata_resync(&state);

    Ok(Json(json!({
        "ok": true,
        "deletedSessionId": sid
    })))
}

fn clear_deleted_session_auto_approve(
    auto_approve: &AutoApproveManager,
    store: &SettingsStore,
    session_id: &str,
) -> Option<AutoApproveConfig> {
    if !auto_approve.snapshot().sessions.contains_key(session_id) {
        return None;
    }
    match auto_approve.set_scope_persisted(
        AutoApproveScope::Session,
        Some(session_id),
        false,
        Some(store),
    ) {
        Ok(updated) => Some(updated),
        Err(err) => {
            eprintln!(
                "[agent-desk-server] warning: failed to clear auto-approve after deleting session {}: {err}",
                session_id
            );
            None
        }
    }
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
    let allowed_roots = state.live_allowed_roots();
    let ext_mgr = state.extensions.clone();

    let skills = tokio::task::spawn_blocking(move || -> Result<Vec<SkillInfo>, ApiError> {
        if let Some(ws) = requested_ws {
            if let Some(ref roots) = allowed_roots {
                validate_workspace_dir(&ws, Some(roots.as_slice()))?;
            }
            let ws_paths = vec![PathBuf::from(&ws)];
            let all = discover_installed_skills(home_dir.as_deref(), &ws_paths);
            let mut filtered: Vec<SkillInfo> = skills_for_workspace(&all, &ws)
                .into_iter()
                .cloned()
                .collect();
            if let Some(ref mgr) = ext_mgr {
                mgr.attach_skill_model_bindings(&mut filtered);
            }
            return Ok(filtered);
        }

        let all = discover_installed_skills(home_dir.as_deref(), &[]);
        let mut discovered: Vec<SkillInfo> = skills_for_workspace(&all, "")
            .into_iter()
            .cloned()
            .collect();
        if let Some(ref mgr) = ext_mgr {
            mgr.attach_skill_model_bindings(&mut discovered);
        }
        Ok(discovered)
    })
    .await
    .map_err(|err| ApiError::internal(format!("skills task failed: {err}")))??;

    Ok(Json(SkillsResponse { skills }))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateSessionRequest {
    #[serde(default)]
    workspace_path: Option<String>,
    #[serde(default)]
    prompt: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    agent_type: Option<String>,
    #[serde(default)]
    parent_session_id: Option<String>,
    #[serde(default)]
    group_id: Option<String>,
    #[serde(default)]
    branch_from_session_id: Option<String>,
    #[serde(default)]
    branch_from_step_index: Option<i64>,
    #[serde(default)]
    attachments: Vec<PromptAttachment>,
    #[serde(default)]
    hidden_context: Option<String>,
    #[serde(default)]
    isolate_worktree: bool,
    #[serde(default)]
    worktree_branch: Option<String>,
}

const MAX_HIDDEN_CONTEXT_BYTES: usize = 64 * 1024;

fn validate_hidden_context(raw: Option<&str>) -> Result<Option<String>, ApiError> {
    let Some(text) = raw else {
        return Ok(None);
    };
    if text.contains('\0') {
        return Err(ApiError::bad_request(
            "invalid hiddenContext: contains NUL byte",
        ));
    }
    if text.len() > MAX_HIDDEN_CONTEXT_BYTES {
        return Err(ApiError::bad_request(
            "invalid hiddenContext: exceeds 64 KiB limit",
        ));
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(trimmed.to_string()))
    }
}

struct PreparedSessionLaunch {
    workspace_path: String,
    display_prompt: String,
    options: StartSessionOptions,
}

async fn create_session(
    State(state): State<Arc<AppServerState>>,
    payload: Result<Json<CreateSessionRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(mut body) = payload.map_err(|err| ApiError::bad_request(err.body_text()))?;
    if body.prompt.trim().is_empty() && body.attachments.is_empty() {
        return Err(ApiError::bad_request("prompt must not be empty"));
    }

    let clean_branch_from = body
        .branch_from_session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let has_parent = body
        .parent_session_id
        .as_deref()
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());

    let coding_settings = read_unpoisoned(&state.live).coding_agent_settings.clone();
    let agent = match body
        .agent_type
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        None if clean_branch_from.is_some() || has_parent => AgentType::Antigravity,
        None => coding_settings.effective_default_agent(),
        Some(raw) if raw.eq_ignore_ascii_case("antigravity") => AgentType::Antigravity,
        Some(raw) if raw.eq_ignore_ascii_case("cline") => AgentType::Cline,
        Some(raw) if raw.eq_ignore_ascii_case("cursor") => AgentType::Cursor,
        Some(raw) if raw.eq_ignore_ascii_case("devin") => AgentType::Devin,
        Some(raw) if raw.eq_ignore_ascii_case("opencode") => AgentType::OpenCode,
        Some(raw) if raw.eq_ignore_ascii_case("codex") => AgentType::Codex,
        Some(raw) => {
            return Err(ApiError::with_code(
                StatusCode::BAD_REQUEST,
                "unsupported_agent",
                format!(
                    "Agent '{raw}' is not supported; only Antigravity, Cline, Grok Build, Devin, OpenCode and Codex are supported"
                ),
            ));
        }
    };

    if !coding_settings.is_enabled(&agent) {
        return Err(ApiError::with_code(
            StatusCode::CONFLICT,
            "agent_disabled",
            "Coding agent is disabled in Settings",
        ));
    }

    if agent != AgentType::Antigravity && (clean_branch_from.is_some() || has_parent) {
        return Err(ApiError::with_code(
            StatusCode::BAD_REQUEST,
            "unsupported_agent",
            format!(
                "{} does not support branching or sub-sessions yet",
                agent.display_name()
            ),
        ));
    }
    if agent == AgentType::Cline && body.attachments.iter().any(|a| a.is_image) {
        return Err(ApiError::with_code(
            StatusCode::BAD_REQUEST,
            CLINE_IMAGE_UNSUPPORTED_CODE,
            "Cline chỉ hỗ trợ tệp văn bản, không hỗ trợ ảnh.",
        ));
    }

    let normalized_hidden_context = validate_hidden_context(body.hidden_context.as_deref())?;
    let normalized_model = body
        .model
        .take()
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty())
        .or_else(|| {
            coding_settings
                .default_model_for(&agent)
                .map(str::to_string)
        });

    let isolate_worktree = body.isolate_worktree;
    let requested_worktree_branch = body.worktree_branch.clone();
    if isolate_worktree && (clean_branch_from.is_some() || has_parent) {
        return Err(ApiError::with_code(
            StatusCode::BAD_REQUEST,
            "invalid_worktree_request",
            "Worktree isolation is not supported for branched or sub-sessions",
        ));
    }
    if isolate_worktree {
        let _ = require_settings_store(&state)?;
    }

    let mut launch = if let Some(branch_from_id) = clean_branch_from {
        prepare_branched_session_launch(&state, branch_from_id, body, normalized_model).await?
    } else {
        prepare_standard_session_launch(&state, body, normalized_model).await?
    };

    let original_workspace_path = launch.workspace_path.clone();

    if let Some(hc) = normalized_hidden_context {
        let base_prompt = launch
            .options
            .dispatched_prompt
            .clone()
            .unwrap_or_else(|| launch.display_prompt.clone());
        launch.options.dispatched_prompt = Some(agent_desk_core::branch::prepend_hidden_context(
            &hc,
            &base_prompt,
        ));
    }

    if agent == AgentType::Cline
        && launch
            .options
            .attachments
            .iter()
            .any(|item| item.attachment.is_image)
    {
        return Err(ApiError::with_code(
            StatusCode::BAD_REQUEST,
            CLINE_IMAGE_UNSUPPORTED_CODE,
            "Cline chỉ hỗ trợ tệp văn bản, không hỗ trợ ảnh.",
        ));
    }

    let prepared_worktree: Option<(
        PathBuf,
        agent_desk_core::worktree::WorktreeHandle,
        SessionWorktreeInfo,
    )> = if isolate_worktree {
        let repo_root = PathBuf::from(&original_workspace_path);
        let session_key = agent_desk_core::worktree::generate_session_worktree_key();
        let repo_root_for_prep = repo_root.clone();
        let branch_for_prep = requested_worktree_branch.clone();
        let (handle, base_branch) = tokio::task::spawn_blocking(move || {
            agent_desk_core::worktree::prepare_session_worktree(
                &repo_root_for_prep,
                &session_key,
                branch_for_prep.as_deref(),
            )
        })
        .await
        .map_err(|err| {
            ApiError::with_code(
                StatusCode::INTERNAL_SERVER_ERROR,
                "git_worktree_unavailable",
                format!("worktree preparation task failed: {err}"),
            )
        })?
        .map_err(|err| {
            ApiError::with_code(
                StatusCode::BAD_REQUEST,
                "git_worktree_unavailable",
                err.to_string(),
            )
        })?;
        let info = SessionWorktreeInfo {
            repo_root: repo_root.to_string_lossy().into_owned(),
            worktree_path: handle.path.to_string_lossy().into_owned(),
            worktree_branch: handle.branch.clone(),
            base_branch,
        };
        launch.workspace_path = info.worktree_path.clone();
        Some((repo_root, handle, info))
    } else {
        None
    };

    if matches!(
        agent,
        AgentType::Cline
            | AgentType::Cursor
            | AgentType::Devin
            | AgentType::OpenCode
            | AgentType::Codex
    ) && let Some(store) = state.settings_store.clone()
    {
        let record_agent = agent.clone();
        let inner_on_created = launch.options.on_created.take();
        let ws_for_cb = launch.workspace_path.clone();
        let prompt_for_cb = launch.display_prompt.clone();
        let project_for_cb = Path::new(&original_workspace_path)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("workspace")
            .to_string();
        launch.options.on_created = Some(Box::new(move |new_sid: &str| {
            if let Err(err) = record_agent_session_created(
                &store,
                &record_agent,
                new_sid,
                &ws_for_cb,
                &project_for_cb,
                &prompt_for_cb,
                now_epoch_ms(),
            ) {
                eprintln!(
                    "[agent-desk-server] warning: failed to save {} session {new_sid}: {err}",
                    record_agent.display_name()
                );
            }
            if let Some(cb) = inner_on_created {
                cb(new_sid);
            }
        }));
    }

    // Protect freshly resolved uploads from the orphan sweeper until the
    // session-create callback binds them (or creation fails).
    let protected_ids = protect_attachment_ids(&state, &launch.options.attachments);
    if !protected_ids.is_empty() {
        let unprotect_state = Arc::clone(&state);
        let unprotect_ids = protected_ids.clone();
        let inner_on_created = launch.options.on_created.take();
        launch.options.on_created = Some(Box::new(move |new_sid: &str| {
            if let Some(cb) = inner_on_created {
                cb(new_sid);
            }
            unprotect_attachment_ids(&unprotect_state, &unprotect_ids);
        }));
        let fail_state = Arc::clone(&state);
        let fail_ids = protected_ids.clone();
        launch.options.on_create_failed = Some(Box::new(move |_err| {
            unprotect_attachment_ids(&fail_state, &fail_ids);
        }));
    }

    if let Some((repo_root_wt, handle_wt, info_wt)) = prepared_worktree.clone() {
        let store_for_wt = state.settings_store.clone();
        let inner_on_created = launch.options.on_created.take();
        launch.options.on_created = Some(Box::new(move |new_sid: &str| {
            if let Some(store) = store_for_wt.as_deref()
                && let Err(err) = set_session_worktree(store, new_sid, &info_wt)
            {
                eprintln!(
                    "[agent-desk-server] warning: failed to save session worktree for {new_sid}: {err}"
                );
            }
            if let Some(cb) = inner_on_created {
                cb(new_sid);
            }
        }));
        let inner_on_failed = launch.options.on_create_failed.take();
        launch.options.on_create_failed = Some(Box::new(move |err_msg: String| {
            let _ = agent_desk_core::worktree::remove_worktree_and_branch(
                &repo_root_wt,
                &handle_wt,
                true,
            );
            if let Some(cb) = inner_on_failed {
                cb(err_msg);
            }
        }));
    }

    if let Err(err) = state.acp.start_session_for_agent(
        agent,
        launch.workspace_path,
        launch.display_prompt,
        launch.options,
    ) {
        if let Some((repo_root_wt, handle_wt, _)) = prepared_worktree {
            let _ = agent_desk_core::worktree::remove_worktree_and_branch(
                &repo_root_wt,
                &handle_wt,
                true,
            );
        }
        unprotect_attachment_ids(&state, &protected_ids);
        return Err(map_acp_error(err));
    }

    Ok((StatusCode::ACCEPTED, Json(json!({ "accepted": true }))).into_response())
}

async fn prepare_branched_session_launch(
    state: &Arc<AppServerState>,
    branch_from_id: String,
    body: CreateSessionRequest,
    normalized_model: Option<String>,
) -> Result<PreparedSessionLaunch, ApiError> {
    let Some(branch_step_index) = body.branch_from_step_index else {
        return Err(ApiError::with_code(
            StatusCode::BAD_REQUEST,
            "invalid_branch",
            "branchFromStepIndex is required when branchFromSessionId is provided",
        ));
    };
    let store = require_settings_store(state)?;
    let (snapshot, _overrides) = load_merged_snapshot(state).await?;

    let source_sess = snapshot
        .sessions
        .iter()
        .find(|s| s.id == branch_from_id)
        .cloned()
        .ok_or_else(|| {
            ApiError::with_code(
                StatusCode::NOT_FOUND,
                "session_not_found",
                format!("Source session '{branch_from_id}' not found"),
            )
        })?;
    let effective_parent_id = resolve_root_session_id(&snapshot.sessions, &source_sess.id)
        .ok_or_else(|| {
            ApiError::with_code(
                StatusCode::NOT_FOUND,
                "session_not_found",
                format!("Source session '{branch_from_id}' not found"),
            )
        })?;

    let allowed_roots = state.live_allowed_roots();
    let paths = state.paths.clone();
    let store_for_load = Arc::clone(&store);
    let req_ws = body.workspace_path.unwrap_or_default();
    let source_for_load = source_sess.clone();

    let (canonical_ws, snapshot_msgs) = tokio::task::spawn_blocking(move || {
        let canonical_source_ws =
            validate_workspace_dir(&source_for_load.workspace_path, allowed_roots.as_deref())
                .map_err(|err| ApiError::with_code(err.status, "invalid_project", err.message))?;
        let trimmed_req_ws = req_ws.trim();
        if !trimmed_req_ws.is_empty() {
            if trimmed_req_ws.contains('\0') {
                return Err(ApiError::with_code(
                    StatusCode::BAD_REQUEST,
                    "invalid_project",
                    "workspacePath must not contain NUL bytes",
                ));
            }
            let Ok(canonical_req_ws) = std::fs::canonicalize(Path::new(trimmed_req_ws)) else {
                return Err(ApiError::with_code(
                    StatusCode::BAD_REQUEST,
                    "invalid_project",
                    "workspacePath does not match source session workspace",
                ));
            };
            if canonical_req_ws != canonical_source_ws {
                return Err(ApiError::with_code(
                    StatusCode::BAD_REQUEST,
                    "invalid_project",
                    "workspacePath must match source session workspace",
                ));
            }
        }

        let source_msgs =
            load_session_messages_with_store(&paths, &source_for_load, Some(&store_for_load))
                .map_err(|err| ApiError::internal(err.to_string()))?;
        let snapshot_msgs = filter_messages_up_to_step(&source_msgs, branch_step_index);
        if snapshot_msgs.is_empty() {
            return Err(ApiError::with_code(
                StatusCode::BAD_REQUEST,
                "empty_branch_snapshot",
                "No source messages found up to branchFromStepIndex",
            ));
        }
        Ok((canonical_source_ws, snapshot_msgs))
    })
    .await
    .map_err(|err| ApiError::internal(format!("branch preparation task failed: {err}")))??;

    let canonical_ws_str = canonical_ws.to_string_lossy().into_owned();
    let resolved_attachments =
        resolve_session_prompt_attachments(state, &canonical_ws_str, &body.attachments, None)
            .await?;

    let handoff_input = if body.prompt.trim().is_empty() {
        EMPTY_ATTACHMENT_PROMPT_FALLBACK
    } else {
        body.prompt.as_str()
    };
    let (dispatched_prompt, _used_handoff) =
        build_branch_handoff_prompt(AgentType::Antigravity, &snapshot_msgs, handoff_input);
    // The ACP text the agent actually receives (handoff + workspace refs +
    // fallback prompt) — recorded for transcript rehydration matching.
    let acp_dispatched_text = build_acp_prompt_text(&dispatched_prompt, &resolved_attachments);
    let origin = SessionBranchOrigin {
        source_session_id: source_sess.id,
        source_session_title: source_sess.title,
        source_step_index: branch_step_index,
        snapshot_count: snapshot_msgs.len(),
        created_at_ms: now_epoch_ms(),
    };
    let store_for_cb = Arc::clone(&store);
    let state_for_cb = Arc::clone(state);
    let on_created: SessionCreatedCallback = Box::new(move |new_sid: &str| {
        if let Err(err) = save_session_branch_and_parent(
            &store_for_cb,
            new_sid,
            &effective_parent_id,
            origin,
            &snapshot_msgs,
            now_epoch_ms(),
        ) {
            eprintln!(
                "[agent-desk-server] warning: failed to save branch metadata for session {new_sid}: {err}"
            );
        }
        emit_metadata_resync(&state_for_cb);
    });
    let on_created = with_attachment_session_binding(
        Some(on_created),
        Some(Arc::clone(&store)),
        resolved_attachments.clone(),
        body.prompt.clone(),
        acp_dispatched_text,
        Arc::clone(state),
    );

    Ok(PreparedSessionLaunch {
        workspace_path: canonical_ws.to_string_lossy().into_owned(),
        display_prompt: body.prompt,
        options: StartSessionOptions {
            model: normalized_model,
            dispatched_prompt: Some(dispatched_prompt),
            attachments: resolved_attachments,
            on_created,
            ..Default::default()
        },
    })
}

async fn prepare_standard_session_launch(
    state: &Arc<AppServerState>,
    body: CreateSessionRequest,
    normalized_model: Option<String>,
) -> Result<PreparedSessionLaunch, ApiError> {
    let clean_parent_id = body
        .parent_session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let clean_group_id = body
        .group_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let has_attachments = !body.attachments.is_empty();
    let store_opt = if clean_parent_id.is_some() || clean_group_id.is_some() || has_attachments {
        Some(require_settings_store(state)?)
    } else {
        None
    };

    let raw_ws = body.workspace_path.unwrap_or_default();
    let allowed_roots = state.live_allowed_roots();
    let canonical_ws = tokio::task::spawn_blocking(move || {
        validate_workspace_dir(&raw_ws, allowed_roots.as_deref())
    })
    .await
    .map_err(|err| ApiError::internal(format!("workspace validation task failed: {err}")))??;

    let canonical_ws_str = canonical_ws.to_string_lossy().into_owned();
    let resolved_attachments =
        resolve_session_prompt_attachments(state, &canonical_ws_str, &body.attachments, None)
            .await?;
    // ACP text actually dispatched (display prompt + workspace refs + fallback).
    let acp_dispatched_text = build_acp_prompt_text(&body.prompt, &resolved_attachments);

    let on_created: Option<SessionCreatedCallback> = if let Some(raw_parent) = clean_parent_id {
        let store = store_opt
            .clone()
            .ok_or_else(|| ApiError::service_unavailable("metadata store is unavailable"))?;
        let (snapshot, _overrides) = load_merged_snapshot(state).await?;
        let effective_parent_id = resolve_root_session_id(&snapshot.sessions, &raw_parent)
            .ok_or_else(|| {
                ApiError::with_code(
                    StatusCode::NOT_FOUND,
                    "session_not_found",
                    format!("Parent session '{raw_parent}' not found"),
                )
            })?;

        let state_for_cb = Arc::clone(state);
        Some(Box::new(move |new_sid: &str| {
            if let Err(err) =
                link_new_session_parent_raw(&store, new_sid, &effective_parent_id, now_epoch_ms())
            {
                eprintln!(
                    "[agent-desk-server] warning: failed to link parent for new session {new_sid}: {err}"
                );
            }
            emit_metadata_resync(&state_for_cb);
        }))
    } else if let Some(raw_group) = clean_group_id {
        let store = store_opt
            .clone()
            .ok_or_else(|| ApiError::service_unavailable("metadata store is unavailable"))?;
        let (snapshot, _overrides) = load_merged_snapshot(state).await?;
        let grp = snapshot
            .groups
            .iter()
            .find(|g| g.id == raw_group)
            .ok_or_else(|| {
                ApiError::with_code(
                    StatusCode::NOT_FOUND,
                    "group_not_found",
                    format!("Group '{raw_group}' not found"),
                )
            })?;
        let proj = snapshot
            .projects
            .iter()
            .find(|p| p.id.trim() == grp.project_id.trim())
            .cloned()
            .ok_or_else(|| {
                ApiError::with_code(
                    StatusCode::NOT_FOUND,
                    "project_not_found",
                    format!("Project '{}' not found", grp.project_id),
                )
            })?;
        let canonical_ws_for_check = canonical_ws.clone();
        let proj_for_check = proj.clone();
        let matches_project = tokio::task::spawn_blocking(move || {
            canonical_workspace_matches_project(&canonical_ws_for_check, &proj_for_check)
        })
        .await
        .map_err(|err| ApiError::internal(format!("project match task failed: {err}")))?;
        if !matches_project {
            return Err(ApiError::with_code(
                StatusCode::BAD_REQUEST,
                "session_project_mismatch",
                format!(
                    "Session workspace does not belong to project '{}'",
                    grp.project_id
                ),
            ));
        }

        let group_id = grp.id.clone();
        let state_for_cb = Arc::clone(state);
        Some(Box::new(move |new_sid: &str| {
            if let Err(err) = link_new_session_group_raw(&store, new_sid, &group_id, now_epoch_ms())
            {
                eprintln!(
                    "[agent-desk-server] warning: failed to link group for new session {new_sid}: {err}"
                );
            }
            emit_metadata_resync(&state_for_cb);
        }))
    } else {
        None
    };
    let on_created = with_attachment_session_binding(
        on_created,
        store_opt.clone(),
        resolved_attachments.clone(),
        body.prompt.clone(),
        acp_dispatched_text,
        Arc::clone(state),
    );

    Ok(PreparedSessionLaunch {
        workspace_path: canonical_ws.to_string_lossy().into_owned(),
        display_prompt: body.prompt,
        options: StartSessionOptions {
            model: normalized_model,
            dispatched_prompt: None,
            attachments: resolved_attachments,
            on_created,
            ..Default::default()
        },
    })
}

pub(crate) fn canonical_workspace_matches_project(canonical_ws: &Path, proj: &Project) -> bool {
    let raw_proj_path = proj.path.trim();
    if !raw_proj_path.is_empty()
        && !raw_proj_path.contains('\0')
        && let Ok(canon_proj) = std::fs::canonicalize(Path::new(raw_proj_path))
    {
        return canon_proj == canonical_ws;
    }

    let ws_str = canonical_ws.to_string_lossy().into_owned();
    let probe = Session {
        project_name: extract_project_name_from_path(&ws_str).unwrap_or_default(),
        workspace_path: ws_str,
        ..Session::default()
    };
    session_belongs_to_project(&probe, proj)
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
    #[serde(skip_serializing_if = "Option::is_none")]
    reply_suggestions: Option<ReplySuggestionResult>,
}

fn build_messages_response(
    session: Session,
    messages: Vec<ChatMessage>,
    has_more: bool,
    next_before_step: Option<i64>,
    reply_suggestions: Option<ReplySuggestionResult>,
) -> MessagesResponse {
    MessagesResponse {
        session,
        messages,
        has_more,
        next_before_step,
        reply_suggestions,
    }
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
    let store = state.settings_store.clone();
    let session_for_load = session.clone();
    let loaded = tokio::task::spawn_blocking(move || {
        load_session_messages_with_store(&paths, &session_for_load, store.as_deref())
    })
    .await
    .map_err(|err| ApiError::internal(format!("messages task failed: {err}")))?
    .map_err(|err| ApiError::internal(err.to_string()))?;

    let reply_suggestions = if before_step.is_none() {
        get_reply_suggestions_for_messages(&loaded)
    } else {
        None
    };
    let (messages, has_more, next_before_step) = paginate_messages_tail(loaded, limit, before_step);

    Ok(Json(build_messages_response(
        session,
        messages,
        has_more,
        next_before_step,
        reply_suggestions,
    )))
}

// ---------------------------------------------------------------------------
// Prompt attachments & workspace files (Stage 2E-1)
// ---------------------------------------------------------------------------

const TEXT_PLAIN_CONTENT_TYPE: &str = "text/plain; charset=utf-8";

async fn upload_attachment(
    State(state): State<Arc<AppServerState>>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    let store = require_settings_store(&state)?;
    let bytes = body.map_err(|err| {
        if err.status() == StatusCode::PAYLOAD_TOO_LARGE {
            ApiError::with_code(
                StatusCode::PAYLOAD_TOO_LARGE,
                "attachment_too_large",
                "attachment exceeds the upload size limit",
            )
        } else {
            ApiError::bad_request(err.body_text())
        }
    })?;
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let (filename, data) = crate::attachments::parse_multipart_file(&content_type, &bytes)?;
    let now_ms = now_epoch_ms();
    let rec = tokio::task::spawn_blocking(move || {
        save_uploaded_attachment(&store, &filename, &data, now_ms)
    })
    .await
    .map_err(|err| ApiError::internal(format!("attachment upload task failed: {err}")))?
    .map_err(crate::attachments::map_attachment_error)?;
    Ok((StatusCode::CREATED, Json(rec.attachment)).into_response())
}

async fn delete_attachment(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let store = require_settings_store(&state)?;
    tokio::task::spawn_blocking(move || delete_draft_attachment(&store, &id))
        .await
        .map_err(|err| ApiError::internal(format!("delete attachment task failed: {err}")))?
        .map_err(crate::attachments::map_attachment_error)?;
    Ok(Json(json!({ "ok": true })))
}

async fn get_attachment_content(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Response, ApiError> {
    let store_opt = state.settings_store.clone();
    let hub_db = state.paths.hub_db.clone();
    let id_for_lookup = id.trim().to_string();
    let lookup = tokio::task::spawn_blocking(move || {
        get_attachment_record_with_hub_fallback(store_opt.as_deref(), &hub_db, &id_for_lookup)
    })
    .await
    .map_err(|err| ApiError::internal(format!("attachment lookup task failed: {err}")))?
    .map_err(crate::attachments::map_attachment_error)?;
    let Some((rec, attachments_dir)) = lookup else {
        return Err(ApiError::with_code(
            StatusCode::NOT_FOUND,
            "attachment_not_found",
            format!("attachment '{id}' not found"),
        ));
    };

    let rec_for_read = rec.clone();
    let dir_for_read = attachments_dir.clone();
    let data = tokio::task::spawn_blocking(move || {
        read_verified_upload_attachment(&dir_for_read, &rec_for_read)
    })
    .await
    .map_err(|err| ApiError::internal(format!("attachment read task failed: {err}")))?
    .map_err(crate::attachments::map_attachment_error)?;

    // Only verified raster images are served inline; everything else (including
    // SVG and disguised uploads) is downgraded to a plain-text attachment.
    let (content_type, disposition) =
        if rec.attachment.is_image && is_supported_raster_image_mime(&rec.attachment.mime_type) {
            match detect_raster_image_mime(&data) {
                Some(mime) => (mime.to_string(), "inline"),
                None => (TEXT_PLAIN_CONTENT_TYPE.to_string(), "attachment"),
            }
        } else {
            (TEXT_PLAIN_CONTENT_TYPE.to_string(), "attachment")
        };
    let content_disposition =
        crate::attachments::format_content_disposition(disposition, &rec.attachment.name);

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&content_type)
            .unwrap_or_else(|_| HeaderValue::from_static(TEXT_PLAIN_CONTENT_TYPE)),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&content_disposition)
            .map_err(|_| ApiError::internal("invalid content-disposition header"))?,
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=86400"),
    );
    Ok((StatusCode::OK, headers, Body::from(data)).into_response())
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceFilesQuery {
    workspace_path: Option<String>,
    session_id: Option<String>,
    q: Option<String>,
    limit: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceFileContentQuery {
    workspace_path: Option<String>,
    session_id: Option<String>,
    rel_path: Option<String>,
}

async fn resolve_workspace_files_root(
    state: &Arc<AppServerState>,
    workspace_path: Option<&str>,
    session_id: Option<&str>,
) -> Result<String, ApiError> {
    if let Some(raw) = workspace_path.map(str::trim).filter(|s| !s.is_empty()) {
        if raw.contains('\0') {
            return Err(ApiError::bad_request(
                "workspacePath must not contain NUL bytes",
            ));
        }
        return Ok(raw.to_string());
    }
    if let Some(sid) = session_id.map(str::trim).filter(|s| !s.is_empty()) {
        let session = resolve_session(state, sid).await?;
        let ws = session.workspace_path.trim().to_string();
        if ws.is_empty() {
            return Err(ApiError::bad_request("session has no workspace path"));
        }
        return Ok(ws);
    }
    Err(ApiError::bad_request(
        "workspacePath or sessionId is required",
    ))
}

async fn list_workspace_files_handler(
    State(state): State<Arc<AppServerState>>,
    query: Result<Query<WorkspaceFilesQuery>, QueryRejection>,
) -> Result<Json<WorkspaceFilesResponse>, ApiError> {
    let Query(params) = query.map_err(|err| ApiError::bad_request(err.body_text()))?;
    let workspace = resolve_workspace_files_root(
        &state,
        params.workspace_path.as_deref(),
        params.session_id.as_deref(),
    )
    .await?;
    let q = params.q.unwrap_or_default();
    let limit = match params
        .limit
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => raw
            .parse::<usize>()
            .map_err(|_| ApiError::bad_request("invalid limit query parameter"))?,
        None => DEFAULT_WORKSPACE_FILES_LIMIT,
    };
    let cache = Arc::clone(&state.workspace_file_cache);
    let allowed_roots = state.live_allowed_roots();
    let home_dir = state.config.home_dir.clone();
    let response = tokio::task::spawn_blocking(move || {
        list_workspace_files(
            &cache,
            &workspace,
            &q,
            limit,
            allowed_roots.as_deref(),
            home_dir.as_deref(),
        )
    })
    .await
    .map_err(|err| ApiError::internal(format!("workspace files task failed: {err}")))?
    .map_err(crate::attachments::map_attachment_error)?;
    Ok(Json(response))
}

async fn get_workspace_file_content_handler(
    State(state): State<Arc<AppServerState>>,
    query: Result<Query<WorkspaceFileContentQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let Query(params) = query.map_err(|err| ApiError::bad_request(err.body_text()))?;
    let workspace = resolve_workspace_files_root(
        &state,
        params.workspace_path.as_deref(),
        params.session_id.as_deref(),
    )
    .await?;
    let rel_path = params
        .rel_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad_request("relPath is required"))?
        .to_string();
    let allowed_roots = state.live_allowed_roots();
    let home_dir = state.config.home_dir.clone();
    let (data, mime_type, name) = tokio::task::spawn_blocking(move || {
        read_workspace_image_file(
            &workspace,
            &rel_path,
            allowed_roots.as_deref(),
            home_dir.as_deref(),
        )
    })
    .await
    .map_err(|err| ApiError::internal(format!("workspace file task failed: {err}")))?
    .map_err(crate::attachments::map_attachment_error)?;

    let content_disposition = crate::attachments::format_content_disposition("inline", &name);
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&mime_type)
            .unwrap_or_else(|_| HeaderValue::from_static(TEXT_PLAIN_CONTENT_TYPE)),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&content_disposition)
            .map_err(|_| ApiError::internal("invalid content-disposition header"))?,
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
    Ok((StatusCode::OK, headers, Body::from(data)).into_response())
}

/// Wraps `base` (if any) in a [`SessionCreatedCallback`] that additionally binds
/// resolved upload attachments to the new session and records a
/// [`MessageAttachmentBinding`] for transcript rehydration.
fn with_attachment_session_binding(
    base: Option<SessionCreatedCallback>,
    store: Option<Arc<SettingsStore>>,
    resolved: Vec<ResolvedPromptAttachment>,
    clean_content: String,
    dispatched_content: String,
    state: Arc<AppServerState>,
) -> Option<SessionCreatedCallback> {
    if resolved.is_empty() {
        return base;
    }
    let Some(store) = store else {
        return base;
    };
    let upload_ids: Vec<String> = resolved
        .iter()
        .filter(|item| item.attachment.kind == ATTACHMENT_KIND_UPLOAD)
        .map(|item| item.attachment.id.clone())
        .collect();
    let binding_attachments: Vec<PromptAttachment> = resolved
        .iter()
        .map(|item| item.attachment.clone())
        .collect();
    Some(Box::new(move |new_sid: &str| {
        if let Some(base_cb) = base {
            base_cb(new_sid);
        }
        if !upload_ids.is_empty()
            && let Err(err) = bind_attachments_to_session(&store, new_sid, &upload_ids)
        {
            eprintln!(
                "[agent-desk-server] warning: failed to bind attachments for session {new_sid}: {err}"
            );
        }
        let binding = MessageAttachmentBinding {
            session_id: new_sid.to_string(),
            clean_content: clean_content.clone(),
            dispatched_content: dispatched_content.clone(),
            baseline_user_count: 0,
            attachments: binding_attachments.clone(),
            created_at_ms: now_epoch_ms(),
            ..Default::default()
        };
        if let Err(err) = record_message_attachment_binding(&store, binding) {
            eprintln!(
                "[agent-desk-server] warning: failed to record attachment binding for session {new_sid}: {err}"
            );
        }
        emit_metadata_resync(&state);
    }))
}

/// Registers upload attachment IDs as protected against the orphan sweeper for
/// the duration of an in-flight session creation.
fn protect_attachment_ids(
    state: &AppServerState,
    resolved: &[ResolvedPromptAttachment],
) -> Vec<String> {
    let ids: Vec<String> = resolved
        .iter()
        .filter(|item| item.attachment.kind == ATTACHMENT_KIND_UPLOAD)
        .map(|item| item.attachment.id.clone())
        .collect();
    if ids.is_empty() {
        return ids;
    }
    match state.protected_attachment_ids.write() {
        Ok(mut guard) => {
            for id in &ids {
                guard.insert(id.clone());
            }
        }
        Err(poisoned) => {
            let mut guard = poisoned.into_inner();
            for id in &ids {
                guard.insert(id.clone());
            }
        }
    }
    ids
}

/// Registers upload attachment IDs referenced by workflow step specs as
/// protected against the orphan sweeper for the duration of a blocking
/// workflow engine call (run start / step update).
fn protect_workflow_upload_ids(state: &AppServerState, steps: &[WorkflowStepSpec]) -> Vec<String> {
    let ids = collect_upload_attachment_ids(steps);
    if ids.is_empty() {
        return ids;
    }
    match state.protected_attachment_ids.write() {
        Ok(mut guard) => {
            for id in &ids {
                guard.insert(id.clone());
            }
        }
        Err(poisoned) => {
            let mut guard = poisoned.into_inner();
            for id in &ids {
                guard.insert(id.clone());
            }
        }
    }
    ids
}

fn unprotect_attachment_ids(state: &AppServerState, ids: &[String]) {
    if ids.is_empty() {
        return;
    }
    match state.protected_attachment_ids.write() {
        Ok(mut guard) => {
            for id in ids {
                guard.remove(id);
            }
        }
        Err(poisoned) => {
            let mut guard = poisoned.into_inner();
            for id in ids {
                guard.remove(id);
            }
        }
    }
}

/// Resolves client-supplied prompt attachments against `state.db` (plus
/// read-only `hub.db` fallback) and the session workspace. Upload lookups and
/// workspace file checks run on the blocking pool.
async fn resolve_session_prompt_attachments(
    state: &Arc<AppServerState>,
    workspace_path: &str,
    attachments: &[PromptAttachment],
    target_session_id: Option<&str>,
) -> Result<Vec<ResolvedPromptAttachment>, ApiError> {
    if attachments.is_empty() {
        return Ok(Vec::new());
    }
    let store = state.settings_store.clone();
    let hub_db = state.paths.hub_db.clone();
    let workspace = workspace_path.to_string();
    let attachments = attachments.to_vec();
    let allowed_roots = state.live_allowed_roots();
    let home_dir = state.config.home_dir.clone();
    let target = target_session_id.map(str::to_string);
    tokio::task::spawn_blocking(move || {
        resolve_prompt_attachments(
            store.as_deref(),
            Some(&hub_db),
            Some(&workspace),
            &attachments,
            allowed_roots.as_deref(),
            home_dir.as_deref(),
            target.as_deref(),
            None,
        )
    })
    .await
    .map_err(|err| ApiError::internal(format!("attachment resolution task failed: {err}")))?
    .map_err(crate::attachments::map_attachment_error)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SendPromptRequest {
    #[serde(default)]
    prompt: String,
    #[serde(default)]
    agent_type: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    attachments: Vec<PromptAttachment>,
    #[serde(default)]
    hidden_context: Option<String>,
}

async fn send_session_prompt(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
    payload: Result<Json<SendPromptRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(body) = payload.map_err(|err| ApiError::bad_request(err.body_text()))?;
    if body.prompt.trim().is_empty() && body.attachments.is_empty() {
        return Err(ApiError::bad_request("prompt must not be empty"));
    }
    let normalized_hidden_context = validate_hidden_context(body.hidden_context.as_deref())?;

    let session = resolve_session(&state, &session_id).await?;
    ensure_session_not_locked_by_workflow(&state, &session.id).await?;

    let target_agent = if let Some(raw) = body
        .agent_type
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let parsed = AgentType::from_non_empty_str(raw)
            .ok_or_else(|| ApiError::bad_request(format!("unsupported agentType: {raw}")))?;
        if !is_supported_handoff_agent(&parsed) {
            return Err(ApiError::bad_request(format!(
                "unsupported agentType: {raw}"
            )));
        }
        parsed
    } else {
        session.agent_type.clone()
    };

    if !is_supported_handoff_agent(&target_agent) || session.workspace_path.trim().is_empty() {
        return Err(ApiError::bad_request(
            "only Antigravity, Cline, Grok Build, Devin, OpenCode or Codex sessions with a workspace path support prompts",
        ));
    }
    if !state.acp.has_agent(&target_agent) {
        return Err(ApiError::bad_request(format!(
            "agent `{}` is not enabled",
            target_agent.as_str()
        )));
    }
    if target_agent == AgentType::Cline && body.attachments.iter().any(|a| a.is_image) {
        return Err(ApiError::with_code(
            StatusCode::BAD_REQUEST,
            CLINE_IMAGE_UNSUPPORTED_CODE,
            "Cline chỉ hỗ trợ tệp văn bản, không hỗ trợ ảnh.",
        ));
    }

    let coding_settings = read_unpoisoned(&state.live).coding_agent_settings.clone();
    if !coding_settings.is_enabled(&target_agent) {
        return Err(ApiError::with_code(
            StatusCode::CONFLICT,
            "agent_disabled",
            "Coding agent is disabled in Settings",
        ));
    }
    let settings_default_model = coding_settings
        .default_model_for(&target_agent)
        .map(str::to_string);

    let normalized_model = body
        .model
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty());

    let ws_path = session.workspace_path.clone();
    let sid_for_bind = session.id.clone();
    let resolved_attachments =
        resolve_session_prompt_attachments(&state, &ws_path, &body.attachments, Some(&session.id))
            .await?;
    if target_agent == AgentType::Cline
        && resolved_attachments
            .iter()
            .any(|item| item.attachment.is_image)
    {
        return Err(ApiError::with_code(
            StatusCode::BAD_REQUEST,
            CLINE_IMAGE_UNSUPPORTED_CODE,
            "Cline chỉ hỗ trợ tệp văn bản, không hỗ trợ ảnh.",
        ));
    }

    let dispatched_content = if resolved_attachments.is_empty() {
        String::new()
    } else {
        build_acp_prompt_text(&body.prompt, &resolved_attachments)
    };

    // Record the message->attachment binding BEFORE dispatch so transcript
    // rehydration works even for fast turns; rolled back if dispatch fails.
    let binding_id = if resolved_attachments.is_empty() {
        String::new()
    } else {
        let Some(store) = state.settings_store.clone() else {
            return Err(ApiError::service_unavailable(
                "metadata store is unavailable",
            ));
        };
        // Baseline: count existing non-branch user messages so rehydration
        // skips prompts that predate this binding.
        let baseline = {
            let paths = state.paths.clone();
            let session_for_count = session.clone();
            let store_for_count = store.clone();
            tokio::task::spawn_blocking(move || {
                load_session_messages_with_store(
                    &paths,
                    &session_for_count,
                    Some(store_for_count.as_ref()),
                )
            })
            .await
            .map_err(|err| ApiError::internal(format!("messages task failed: {err}")))?
            .map_err(|err| ApiError::internal(err.to_string()))?
            .iter()
            .filter(|m| m.role == "user" && !m.is_branch_context)
            .count()
        };
        let binding = MessageAttachmentBinding {
            session_id: sid_for_bind.clone(),
            clean_content: body.prompt.clone(),
            dispatched_content: dispatched_content.clone(),
            baseline_user_count: baseline,
            attachments: resolved_attachments
                .iter()
                .map(|item| item.attachment.clone())
                .collect(),
            created_at_ms: now_epoch_ms(),
            ..Default::default()
        };
        let store_for_record = Arc::clone(&store);
        match tokio::task::spawn_blocking(move || {
            record_message_attachment_binding(&store_for_record, binding)
        })
        .await
        {
            Ok(Ok(id)) => id,
            Ok(Err(err)) => return Err(crate::attachments::map_attachment_error(err)),
            Err(err) => {
                return Err(ApiError::internal(format!(
                    "attachment binding task failed: {err}"
                )));
            }
        }
    };

    let ws_rx_opt = state
        .workflow_engine
        .as_ref()
        .map(|_| state.ws_tx.subscribe());

    let rollback_store = if binding_id.is_empty() {
        None
    } else {
        state.settings_store.clone()
    };
    let rollback_sid = session.id.clone();
    let rollback_bid = binding_id.clone();
    let on_peer_create_failed = rollback_store.map(|store_cb| {
        Box::new(move |_err: String| {
            let _ = remove_message_attachment_binding(&store_cb, &rollback_sid, &rollback_bid);
        }) as Box<dyn FnOnce(String) + Send>
    });

    let acp_bg = Arc::clone(&state.acp);
    let paths_bg = state.paths.clone();
    let store_bg = state.settings_store.clone();
    let session_bg = session.clone();
    let target_agent_bg = target_agent.clone();
    let prompt_bg = if let Some(ref hc) = normalized_hidden_context {
        agent_desk_core::branch::prepend_hidden_context(hc, &body.prompt)
    } else {
        body.prompt.clone()
    };
    let attachments_bg = resolved_attachments.clone();
    let now_ms = now_epoch_ms();
    let send_result = tokio::task::spawn_blocking(move || {
        dispatch_session_prompt(
            &acp_bg,
            &paths_bg,
            store_bg.as_ref(),
            HandoffDispatchRequest {
                session: session_bg,
                target_agent: target_agent_bg,
                prompt: prompt_bg,
                model: normalized_model,
                settings_default_model,
                attachments: attachments_bg,
                now_ms,
                on_peer_create_failed,
            },
        )
    })
    .await
    .map_err(|err| ApiError::internal(format!("handoff dispatch task failed: {err}")))?;

    let outcome = match send_result {
        Ok(outcome) => outcome,
        Err(err) => {
            // Roll back the binding; uploads remain Draft for retry/orphan sweep.
            if !binding_id.is_empty()
                && let Some(store) = state.settings_store.clone()
            {
                let sid = session.id.clone();
                let bid = binding_id.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    remove_message_attachment_binding(&store, &sid, &bid)
                })
                .await;
            }
            return Err(map_handoff_error(err));
        }
    };

    if outcome.is_multi_agent {
        emit_metadata_resync(&state);
    }

    // Best-effort: mark upload attachments Bound to this session.
    let upload_ids: Vec<String> = resolved_attachments
        .iter()
        .filter(|item| item.attachment.kind == ATTACHMENT_KIND_UPLOAD)
        .map(|item| item.attachment.id.clone())
        .collect();
    if !upload_ids.is_empty()
        && let Some(store) = state.settings_store.clone()
    {
        let sid = session.id.clone();
        let _ = tokio::task::spawn_blocking(move || {
            bind_attachments_to_session(&store, &sid, &upload_ids)
        })
        .await;
    }

    if let Some(mut ws_rx) = ws_rx_opt {
        let sid = session.id;
        let deadline = tokio::time::Instant::now() + Duration::from_millis(50);
        loop {
            {
                let live = read_unpoisoned(&state.live);
                if live.streaming_turns.contains_key(&sid) {
                    break;
                }
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                break;
            }
            match tokio::time::timeout(deadline.saturating_duration_since(now), ws_rx.recv()).await
            {
                Ok(Ok(WsServerMessage::AcpEvent {
                    event:
                        AcpEvent::TurnStarted { session_id, .. }
                        | AcpEvent::TurnCompleted { session_id, .. },
                })) if session_id == sid => break,
                Ok(Ok(_)) | Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {
                    continue;
                }
                _ => break,
            }
        }
    }

    Ok((StatusCode::ACCEPTED, Json(json!({ "accepted": true }))).into_response())
}

/// Result of stopping a runtime subagent across hook permissions, ACP, and Antigravity LS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StopSubagentOutcome {
    pub ok: bool,
    pub subagent_id: String,
    pub ls_cancelled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SubagentMessagesResponse {
    parent_session: Session,
    subagent: SubagentInfo,
    messages: Vec<ChatMessage>,
    has_more: bool,
    next_before_step: Option<i64>,
}

async fn get_subagent_messages(
    State(state): State<Arc<AppServerState>>,
    AxumPath((session_id, subagent_id)): AxumPath<(String, String)>,
    query: Result<Query<MessagesQueryRaw>, QueryRejection>,
) -> Result<Json<SubagentMessagesResponse>, ApiError> {
    let Query(raw_query) = query.map_err(|err| ApiError::bad_request(err.body_text()))?;
    let limit = parse_limit_param(raw_query.limit.as_deref())?;
    let before_step = parse_before_step_param(raw_query.before_step.as_deref())?;

    let (parent_session, base_status, has_waiting_hint) =
        resolve_session_with_meta(&state, &session_id).await?;
    let sub_id = subagent_id.trim().to_string();
    if subagent_transcript_path(&state.paths, &sub_id).is_none() || sub_id.contains('\0') {
        return Err(ApiError::with_code(
            StatusCode::NOT_FOUND,
            "subagent_not_found",
            "subagent not found",
        ));
    }

    let paths = state.paths.clone();
    let parent_for_load = parent_session.clone();
    let sub_for_load = sub_id.clone();
    let now_ms = now_epoch_ms();
    let Some((sub_info, raw_messages)) = tokio::task::spawn_blocking(move || {
        load_subagent_messages_for_parent(&paths, &parent_for_load, &sub_for_load, now_ms)
    })
    .await
    .map_err(|err| ApiError::internal(format!("subagent messages task failed: {err}")))?
    .map_err(|err| ApiError::internal(err.to_string()))?
    else {
        return Err(ApiError::with_code(
            StatusCode::NOT_FOUND,
            "subagent_not_found",
            "subagent not found",
        ));
    };

    let sync_now_ms = now_epoch_ms();
    let synced_sub = {
        let live = read_unpoisoned(&state.live);
        let pending_refs: Vec<&PendingPermissionInfo> = live.pending_permissions.values().collect();
        // Apply live overlay on a single-item holder so fallback-lineage subagents outside the
        // top-10 idle cap still reflect pending permissions and active stop guards without
        // re-applying the overlay onto `parent_session`.
        let mut sub_holder = Session {
            id: parent_session.id.clone(),
            subagents: vec![sub_info.clone()],
            ..Session::default()
        };
        apply_live_subagent_overlay(
            &mut sub_holder,
            base_status,
            has_waiting_hint,
            &pending_refs,
            &live.stopped_subagents,
            sync_now_ms,
        );
        sub_holder
            .subagents
            .into_iter()
            .find(|s| s.id == sub_info.id)
            .unwrap_or(sub_info)
    };

    let (messages, has_more, next_before_step) =
        paginate_messages_tail(raw_messages, limit, before_step);

    Ok(Json(SubagentMessagesResponse {
        parent_session,
        subagent: synced_sub,
        messages,
        has_more,
        next_before_step,
    }))
}

async fn stop_subagent_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath((session_id, subagent_id)): AxumPath<(String, String)>,
) -> Result<Json<StopSubagentOutcome>, ApiError> {
    let (_snapshot, parent_session) =
        resolve_session_with_snapshot(&state, &session_id, true).await?;
    let sub_id = subagent_id.trim().to_string();
    if subagent_transcript_path(&state.paths, &sub_id).is_none() || sub_id.contains('\0') {
        return Err(ApiError::with_code(
            StatusCode::NOT_FOUND,
            "subagent_not_found",
            "subagent not found",
        ));
    }

    let paths = state.paths.clone();
    let parent_for_check = parent_session.clone();
    let sub_for_check = sub_id.clone();
    let owned = tokio::task::spawn_blocking(move || {
        verify_subagent_ownership_blocking(&paths, &parent_for_check, &sub_for_check)
    })
    .await
    .map_err(|err| ApiError::internal(format!("subagent ownership check failed: {err}")))?
    .map_err(|err| ApiError::internal(err.to_string()))?;
    if !owned {
        return Err(ApiError::with_code(
            StatusCode::NOT_FOUND,
            "subagent_not_found",
            "subagent not found",
        ));
    }

    state.ls_permissions.clear_session_ls_permissions(
        &state.live,
        &state.ws_tx,
        &state.ui_event_tx,
        &sub_id,
    );
    record_stop_and_deny_subagent_hooks(
        &state.live,
        &state.hook_bridge,
        &state.ws_tx,
        &state.ui_event_tx,
        &sub_id,
        now_epoch_ms(),
    );
    let _ = state.acp.cancel_session(&sub_id);

    let agent_type = parent_session.agent_type;
    let sub_for_ls = sub_id.clone();
    let (ls_cancelled, warning) = tokio::task::spawn_blocking(move || {
        cancel_subagent_ls_if_eligible(&agent_type, &sub_for_ls)
    })
    .await
    .map_err(|err| ApiError::internal(format!("subagent LS cancel task failed: {err}")))?;

    finalize_subagent_stop_and_resync(
        &state.live,
        &state.ws_tx,
        &state.ui_event_tx,
        std::slice::from_ref(&sub_id),
        true,
    );

    Ok(Json(StopSubagentOutcome {
        ok: true,
        subagent_id: sub_id,
        ls_cancelled,
        warning,
    }))
}

async fn stop_session(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    stop_session_coordinated(&state, &session_id).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn stop_session_coordinated(
    state: &Arc<AppServerState>,
    session_id: &str,
) -> Result<(), ApiError> {
    let sid = session_id.trim().to_string();
    let acp = Arc::clone(&state.acp);
    let hook_bridge = Arc::clone(&state.hook_bridge);
    let live = Arc::clone(&state.live);
    let ws_tx = state.ws_tx.clone();
    let ui_event_tx = Arc::clone(&state.ui_event_tx);
    let paths = state.paths.clone();
    let settings_store = state.settings_store.clone();
    let sid_for_stop = sid.clone();

    let ls_permissions = Arc::clone(&state.ls_permissions);
    let sid_for_ls_clear = sid.clone();
    let live_for_ls_clear = Arc::clone(&state.live);
    let ws_tx_for_ls_clear = state.ws_tx.clone();
    let ui_tx_for_ls_clear = Arc::clone(&state.ui_event_tx);
    tokio::task::spawn_blocking(move || {
        ls_permissions.clear_session_ls_permissions(
            &live_for_ls_clear,
            &ws_tx_for_ls_clear,
            &ui_tx_for_ls_clear,
            &sid_for_ls_clear,
        );
        stop_session_coordinated_blocking(
            &acp,
            &hook_bridge,
            &live,
            &ws_tx,
            &ui_event_tx,
            &paths,
            settings_store.as_deref(),
            &sid_for_stop,
        )
    })
    .await
    .map_err(|err| ApiError::internal(format!("stop session task failed: {err}")))?
    .map_err(map_acp_error)?;

    if let Some(engine) = state.workflow_engine.clone() {
        let now_ms = now_epoch_ms();
        let _ = tokio::task::spawn_blocking(move || {
            engine.handle_session_stopped(&sid, now_ms);
        })
        .await;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn stop_session_coordinated_blocking(
    acp: &AgentRuntime,
    hook_bridge: &HookBridge,
    live: &RwLock<ServerLiveState>,
    ws_tx: &broadcast::Sender<WsServerMessage>,
    ui_event_tx: &Mutex<Vec<mpsc::Sender<ServerUiEvent>>>,
    paths: &WorkspacePaths,
    settings_store: Option<&SettingsStore>,
    session_id: &str,
) -> Result<(), CoreError> {
    let sid = session_id.trim();
    let pre_acp_child_sub_ids = snapshot_live_child_subagent_ids(live, sid);

    acp.cancel_session(session_id)?;

    let (had_denied_hooks, mut denied_child_sub_ids) =
        deny_session_hooks_and_collect_children(live, hook_bridge, ws_tx, ui_event_tx, sid);
    denied_child_sub_ids.extend(pre_acp_child_sub_ids);

    let parent_opt = load_merged_snapshot_blocking(paths, settings_store, live, now_epoch_ms())
        .ok()
        .and_then(|(meta, _)| meta.snapshot.sessions.into_iter().find(|s| s.id == sid));
    let (is_antigravity_parent, active_sub_ids) =
        collect_active_subagents_for_parent_stop(sid, parent_opt.as_ref(), denied_child_sub_ids);

    if !active_sub_ids.is_empty() {
        record_subagents_stopped_batch(live, &active_sub_ids, now_epoch_ms());
        for sub_id in &active_sub_ids {
            let _ = acp.cancel_session(sub_id);
        }
        if is_antigravity_parent {
            cancel_subagents_ls_best_effort(&active_sub_ids);
        }
    }

    finalize_subagent_stop_and_resync(
        live,
        ws_tx,
        ui_event_tx,
        &active_sub_ids,
        !active_sub_ids.is_empty() || had_denied_hooks,
    );
    Ok(())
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
    let allowed_roots = state.live_allowed_roots();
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
    let allowed_roots = state.live_allowed_roots();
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

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionMarkdownListQuery {
    kind: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionMarkdownFileQuery {
    path: Option<String>,
    if_none_match: Option<String>,
}

fn map_session_file_error_response(err: SessionFileError) -> Response {
    match err {
        SessionFileError::Conflict { current } => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": "file modified on disk",
                "code": "conflict",
                "current": current,
            })),
        )
            .into_response(),
        SessionFileError::NotFound(msg) => ApiError::not_found(msg).into_response(),
        SessionFileError::Forbidden(msg) => {
            ApiError::new(StatusCode::FORBIDDEN, msg).into_response()
        }
        SessionFileError::TooLarge(msg) => {
            ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, msg).into_response()
        }
        SessionFileError::InvalidPath(msg)
        | SessionFileError::UnsupportedExt(msg)
        | SessionFileError::Binary(msg) => ApiError::bad_request(msg).into_response(),
        SessionFileError::Io(msg) => ApiError::internal(msg).into_response(),
    }
}

async fn list_session_markdown_files_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
    query: Result<Query<SessionMarkdownListQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let Query(params) = query.map_err(|err| ApiError::bad_request(err.body_text()))?;
    let kind_filter = match params
        .kind
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "" | "all" => None,
        "markdown" => Some(SessionFileKind::Markdown),
        "code" => Some(SessionFileKind::Code),
        _ => return Err(ApiError::bad_request("invalid kind filter")),
    };

    let session = resolve_session(&state, &session_id).await?;
    let paths = state.paths.clone();
    let store = state.settings_store.clone();
    let allowed_roots = state.live_allowed_roots();
    let home_dir = state.config.home_dir.clone();

    let result = tokio::task::spawn_blocking(move || {
        let messages = load_session_messages_with_store(&paths, &session, store.as_deref())
            .unwrap_or_default();
        let ctx = SessionFileContext {
            paths: &paths,
            session: &session,
            messages: &messages,
            allowed_workspace_roots: allowed_roots.as_deref(),
            home_dir: home_dir.as_deref(),
        };
        list_session_files(&ctx, kind_filter)
    })
    .await
    .map_err(|err| ApiError::internal(format!("session files list task failed: {err}")))?;

    match result {
        Ok(resp) => Ok(Json(resp).into_response()),
        Err(err) => Ok(map_session_file_error_response(err)),
    }
}

async fn get_session_markdown_file_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
    query: Result<Query<SessionMarkdownFileQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let Query(params) = query.map_err(|err| ApiError::bad_request(err.body_text()))?;
    let raw_path = params
        .path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad_request("path required"))?
        .to_string();
    let if_none_match = params.if_none_match;

    let session = resolve_session(&state, &session_id).await?;
    let paths = state.paths.clone();
    let allowed_roots = state.live_allowed_roots();
    let home_dir = state.config.home_dir.clone();

    let result = tokio::task::spawn_blocking(move || {
        let ctx = SessionFileContext {
            paths: &paths,
            session: &session,
            messages: &[],
            allowed_workspace_roots: allowed_roots.as_deref(),
            home_dir: home_dir.as_deref(),
        };
        read_session_file(&ctx, &raw_path, if_none_match.as_deref())
    })
    .await
    .map_err(|err| ApiError::internal(format!("session file read task failed: {err}")))?;

    match result {
        Ok(Some(doc)) => Ok(Json(doc).into_response()),
        Ok(None) => Ok(StatusCode::NOT_MODIFIED.into_response()),
        Err(err) => Ok(map_session_file_error_response(err)),
    }
}

async fn get_session_markdown_file_git_changes_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
    query: Result<Query<DiffFileQuery>, QueryRejection>,
) -> Result<Response, ApiError> {
    let Query(params) = query.map_err(|err| ApiError::bad_request(err.body_text()))?;
    let raw_path = params
        .path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad_request("path required"))?;
    let clean_path = validate_fast_rel_path(raw_path)?;

    let session = resolve_session(&state, &session_id).await?;
    if session.workspace_path.trim().is_empty() {
        return Err(ApiError::bad_request(
            "session does not have a workspace path",
        ));
    }

    let allowed_roots = state.live_allowed_roots();
    let changes = tokio::task::spawn_blocking(move || {
        let ws = Path::new(&session.workspace_path);
        compute_workspace_file_line_changes(ws, allowed_roots.as_deref(), &clean_path)
    })
    .await
    .map_err(|err| ApiError::internal(format!("file git changes task failed: {err}")))?
    .map_err(map_git_error)?;

    Ok(Json(changes).into_response())
}

async fn save_session_markdown_file_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(session_id): AxumPath<String>,
    payload: Result<Json<SaveSessionFileRequest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(req) = payload.map_err(|err| match err {
        JsonRejection::BytesRejection(BytesRejection::FailedToBufferBody(_)) => {
            ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "payload too large")
        }
        other => ApiError::bad_request(other.body_text()),
    })?;

    let session = resolve_session(&state, &session_id).await?;
    let paths = state.paths.clone();
    let allowed_roots = state.live_allowed_roots();
    let home_dir = state.config.home_dir.clone();

    let result = tokio::task::spawn_blocking(move || {
        let ctx = SessionFileContext {
            paths: &paths,
            session: &session,
            messages: &[],
            allowed_workspace_roots: allowed_roots.as_deref(),
            home_dir: home_dir.as_deref(),
        };
        save_session_file(&ctx, &req)
    })
    .await
    .map_err(|err| ApiError::internal(format!("session file save task failed: {err}")))?;

    match result {
        Ok(saved) => Ok(Json(saved).into_response()),
        Err(err) => Ok(map_session_file_error_response(err)),
    }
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
                reason: body.reason.clone(),
                answers: body.answers.clone(),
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

    if agent_desk_core::antigravity_ls::is_ls_permission_id(&perm_id) {
        let ls_permissions = Arc::clone(&state.ls_permissions);
        let paths = state.paths.clone();
        let settings_store = state.settings_store.clone();
        let live = Arc::clone(&state.live);
        let ws_tx = state.ws_tx.clone();
        let ui_event_tx = Arc::clone(&state.ui_event_tx);
        let perm_id_bg = perm_id.clone();
        let allow = body.allow;
        let reason = body.reason;
        let answers = body.answers;
        let ls_res = tokio::task::spawn_blocking(move || {
            ls_permissions.decide_permission_blocking(
                &perm_id_bg,
                allow,
                reason,
                answers,
                &paths,
                settings_store.as_deref(),
                &live,
                &ws_tx,
                &ui_event_tx,
            )
        })
        .await
        .map_err(|err| ApiError::internal(format!("LS permission decision task failed: {err}")))?;
        match ls_res {
            Ok(true) => return Ok(Json(json!({ "ok": true }))),
            Ok(false) => {}
            Err(LsDecideError::NotFound(msg)) => return Err(ApiError::not_found(msg)),
            Err(LsDecideError::Conflict(msg)) => return Err(ApiError::conflict(msg)),
            Err(LsDecideError::UpstreamFailed(msg)) => {
                return Err(ApiError::new(StatusCode::BAD_GATEWAY, msg));
            }
        }
    }

    let had_parent_subagent = {
        let live = read_unpoisoned(&state.live);
        live.pending_permissions
            .get(&perm_id)
            .is_some_and(|info| info.parent_session_id.is_some())
    };
    state
        .acp
        .decide_permission(&perm_id, body.allow)
        .map_err(map_acp_error)?;
    if had_parent_subagent {
        emit_metadata_resync(&state);
    }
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
        "Stop" => {
            if !payload.conversation_id.trim().is_empty() {
                emit_metadata_resync(&state);
            }
            raw_json_ok(r#"{"decision":"allow"}"#)
        }
        "PostToolUse" | "PostInvocation" | "SessionStart" => {
            if !payload.conversation_id.trim().is_empty() {
                emit_metadata_resync(&state);
            }
            raw_json_ok("{}")
        }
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

    let raw_sid = payload.conversation_id.trim().to_string();
    if raw_sid.is_empty() {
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

    let paths = state.paths.clone();
    let settings_store = state.settings_store.clone();
    let raw_sid_for_lookup = raw_sid.clone();
    let (subagent_parent, is_deleted, override_project_name) =
        tokio::task::spawn_blocking(move || {
            let resolved = resolve_subagent_parent_with_name(&paths, &raw_sid_for_lookup)
                .ok()
                .flatten();
            let effective_sid = resolved
                .as_ref()
                .map(|(pid, _)| pid.as_str())
                .unwrap_or(&raw_sid_for_lookup);
            let deleted = settings_store.as_deref().is_some_and(|store| {
                is_session_deleted_in_store(store, &raw_sid_for_lookup)
                    || (effective_sid != raw_sid_for_lookup
                        && is_session_deleted_in_store(store, effective_sid))
            });
            let store_proj = if !deleted {
                settings_store
                    .as_deref()
                    .and_then(|store| read_session_project_name_in_store(store, effective_sid))
            } else {
                None
            };
            (resolved, deleted, store_proj)
        })
        .await
        .unwrap_or((None, false, None));

    if is_deleted {
        return raw_json_ok(r#"{"decision":"ask"}"#);
    }

    let (parent_session_id, subagent_name) = match subagent_parent {
        Some((pid, name)) => (Some(pid), Some(name)),
        None => (None, None),
    };
    let effective_sid = parent_session_id.as_deref().unwrap_or(&raw_sid);

    let auto_cfg = state.auto_approve.effective_config();
    let (is_acp_direct, is_acp_parent, synth_project_name) = {
        let live = read_unpoisoned(&state.live);
        let is_acp_direct = live.streaming_turns.contains_key(&raw_sid);
        let is_acp_parent = parent_session_id
            .as_deref()
            .is_some_and(|pid| live.streaming_turns.contains_key(pid));
        let synth_proj = if override_project_name.is_none() && path_project_name.is_none() {
            live.synthetic_sessions
                .get(effective_sid)
                .map(|s| s.project_name.trim().to_string())
                .filter(|name| !name.is_empty())
        } else {
            None
        };
        (is_acp_direct, is_acp_parent, synth_proj)
    };
    let mut project_name = override_project_name
        .or(path_project_name)
        .or(synth_project_name);
    if project_name.is_none() && !auto_cfg.projects.is_empty() {
        let paths = state.paths.clone();
        let settings_store = state.settings_store.clone();
        let target_sid = effective_sid.to_string();
        let now_ms = now_epoch_ms();
        project_name = tokio::task::spawn_blocking(move || {
            load_workspace_snapshot_with_store(&paths, settings_store.as_deref(), now_ms)
                .ok()
                .and_then(|snapshot| {
                    snapshot
                        .sessions
                        .into_iter()
                        .find(|s| s.id == target_sid)
                        .map(|s| s.project_name.trim().to_string())
                        .filter(|p| !p.is_empty())
                })
        })
        .await
        .ok()
        .flatten();
    }

    if is_acp_direct && !is_ask {
        return raw_json_ok(r#"{"decision":"ask"}"#);
    }

    match evaluate_auto_approve(
        &auto_cfg,
        effective_sid,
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
            if !is_acp_direct && !is_acp_parent && !state.hook_bridge.is_remote_intercept() {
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
            raw_sid,
            parent_session_id,
            subagent_name,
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

pub(crate) fn extract_project_name_from_path(raw: &str) -> Option<String> {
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
    if let Some(parent_id) = info
        .parent_session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let sub_label = info
            .subagent_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Subagent");
        return PushPayload {
            title: format!("⚡ Cần duyệt lệnh · {sub_label}"),
            body: info.summary.clone(),
            tag: format!("perm-{}", info.id),
            url: format!("/#/session/{parent_id}/subagent/{}", info.session_id),
            kind: "warn".to_string(),
            session_id: parent_id.to_string(),
        };
    }

    PushPayload {
        title: "⚡ Cần duyệt lệnh".to_string(),
        body: info.summary.clone(),
        tag: format!("perm-{}", info.id),
        url: format!("/#/session/{}", info.session_id),
        kind: "warn".to_string(),
        session_id: info.session_id.clone(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionPushKind {
    Done,
    Error,
}

/// Builds a rich Web Push payload for session completion or error events, matching Go parity.
pub(crate) fn build_session_push_payload(
    kind: SessionPushKind,
    session_id: &str,
    project_name: &str,
    session_title: &str,
    detail: Option<&str>,
) -> PushPayload {
    let sid = session_id.trim();
    let proj = project_name.trim();
    let title_text = session_title.trim();
    let detail_text = detail.map(str::trim).unwrap_or("");

    let body = match (title_text.is_empty(), detail_text.is_empty()) {
        (false, false) if !detail_text.eq_ignore_ascii_case(title_text) => {
            format!("{title_text} — {detail_text}")
        }
        (false, _) => title_text.to_string(),
        (true, false) => detail_text.to_string(),
        (true, true) => match kind {
            SessionPushKind::Done => "Phiên làm việc đã trả lời xong.".to_string(),
            SessionPushKind::Error => "Phiên làm việc gặp lỗi.".to_string(),
        },
    };

    match kind {
        SessionPushKind::Done => PushPayload {
            title: if proj.is_empty() {
                "✅ Agent đã hoàn tất".to_string()
            } else {
                format!("✅ Hoàn tất • 📁 {proj}")
            },
            body,
            tag: format!("done-{sid}"),
            url: format!("/#/session/{sid}"),
            kind: "done".to_string(),
            session_id: sid.to_string(),
        },
        SessionPushKind::Error => PushPayload {
            title: if proj.is_empty() {
                "❌ Agent gặp lỗi".to_string()
            } else {
                format!("❌ Lỗi • 📁 {proj}")
            },
            body,
            tag: format!("err-{sid}"),
            url: format!("/#/session/{sid}"),
            kind: "error".to_string(),
            session_id: sid.to_string(),
        },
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
    let (mut hello, mut ws_rx) = {
        let live = read_unpoisoned(&state.live);
        let ws_rx = state.ws_tx.subscribe();
        let keep_awake = state.keep_awake.is_enabled();
        let remote_intercept = state.hook_bridge.is_remote_intercept();
        let auto_approve = state.auto_approve.snapshot();
        let notification_preferences = state.notifications.preferences();
        let hello = live.hello_message(
            &state.app_info,
            keep_awake,
            remote_intercept,
            auto_approve,
            0,
            notification_preferences,
        );
        (hello, ws_rx)
    };
    let notifications = Arc::clone(&state.notifications);
    let unread_notifications_count = tokio::task::spawn_blocking(move || {
        notifications.unread_count().unwrap_or_else(|err| {
            eprintln!("[agent-desk-server] warning: failed to count unread notifications: {err}");
            0
        })
    })
    .await
    .unwrap_or(0);
    if let WsServerMessage::Hello {
        unread_notifications_count: count,
        ..
    } = &mut hello
    {
        *count = unread_notifications_count;
    }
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

pub(crate) fn require_settings_store(
    state: &AppServerState,
) -> Result<Arc<SettingsStore>, ApiError> {
    state
        .settings_store
        .as_ref()
        .cloned()
        .ok_or_else(|| ApiError::service_unavailable("metadata store is unavailable"))
}

fn emit_metadata_resync(state: &AppServerState) {
    emit_metadata_resync_parts(&state.ws_tx, &state.ui_event_tx);
}

pub(crate) fn emit_metadata_resync_parts(
    ws_tx: &broadcast::Sender<WsServerMessage>,
    ui_event_tx: &Mutex<Vec<mpsc::Sender<ServerUiEvent>>>,
) {
    let _ = ws_tx.send(WsServerMessage::Resync);
    emit_ui_event_to(ui_event_tx, ServerUiEvent::WorkspaceMetadataChanged);
}

fn is_session_deleted_in_store(store: &SettingsStore, session_id: &str) -> bool {
    let sid = session_id.trim();
    if sid.is_empty() {
        return false;
    }
    store
        .get_kv("deleted_session", sid)
        .ok()
        .flatten()
        .is_some_and(|raw| serde_json::from_str::<Value>(raw.trim()).is_ok())
}

fn read_session_project_name_in_store(store: &SettingsStore, session_id: &str) -> Option<String> {
    let sid = session_id.trim();
    if sid.is_empty() {
        return None;
    }
    let raw = store.get_kv("session_project", sid).ok().flatten()?;
    let val = serde_json::from_str::<Value>(raw.trim()).ok()?;
    val.get("projectName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

pub(crate) fn verify_subagent_ownership_blocking(
    paths: &WorkspacePaths,
    parent_session: &Session,
    sub_id: &str,
) -> Result<bool, CoreError> {
    if subagent_transcript_path(paths, sub_id).is_none() || sub_id.contains('\0') {
        return Ok(false);
    }
    if parent_session.subagents.iter().any(|sub| sub.id == sub_id) {
        return Ok(true);
    }
    let Some(lineage) = resolve_subagent_lineage(&paths.antigravity_summaries_db, sub_id)? else {
        return Ok(false);
    };
    Ok(lineage.root_parent_id == parent_session.id)
}

pub(crate) fn snapshot_live_child_subagent_ids(
    live: &RwLock<ServerLiveState>,
    parent_sid: &str,
) -> Vec<String> {
    let sid = parent_sid.trim();
    if sid.is_empty() {
        return Vec::new();
    }
    let live_guard = read_unpoisoned(live);
    let mut child_ids = Vec::new();
    let mut seen = HashSet::new();
    for perm in live_guard.pending_permissions.values() {
        if perm.parent_session_id.as_deref().map(str::trim) == Some(sid)
            && perm.session_id != sid
            && seen.insert(perm.session_id.clone())
        {
            child_ids.push(perm.session_id.clone());
        }
    }
    child_ids
}

pub(crate) fn record_stop_and_deny_subagent_hooks(
    live: &RwLock<ServerLiveState>,
    hook_bridge: &HookBridge,
    ws_tx: &broadcast::Sender<WsServerMessage>,
    ui_event_tx: &Mutex<Vec<mpsc::Sender<ServerUiEvent>>>,
    sub_id: &str,
    now_ms: i64,
) {
    let mut live_guard = write_unpoisoned(live);
    live_guard.record_subagent_stopped(sub_id, now_ms);
    let denied = hook_bridge.deny_all_for_session(sub_id, "Stopped by user");
    for info in denied {
        resolve_hook_permission_in_live_inner(
            &mut live_guard,
            ws_tx,
            ui_event_tx,
            &info.id,
            info.session_id,
            false,
        );
    }
    // Synchronously clear any remaining (e.g. ACP) live permissions for this subagent so
    // immediate /api/state or DELETE checks never race ahead of `agent-desk-acp-bridge`.
    live_guard
        .pending_permissions
        .retain(|_, perm| !perm.belongs_to_session(sub_id));
}

pub(crate) fn cancel_subagent_ls_if_eligible(
    agent_type: &AgentType,
    sub_id: &str,
) -> (bool, Option<String>) {
    if *agent_type == AgentType::Antigravity && !sub_id.starts_with("agy-") {
        match cancel_cascade_direct(sub_id) {
            Ok(_) => (true, None),
            Err(err) => (false, Some(err.to_string())),
        }
    } else {
        (false, None)
    }
}

pub(crate) fn deny_session_hooks_and_collect_children(
    live: &RwLock<ServerLiveState>,
    hook_bridge: &HookBridge,
    ws_tx: &broadcast::Sender<WsServerMessage>,
    ui_event_tx: &Mutex<Vec<mpsc::Sender<ServerUiEvent>>>,
    parent_sid: &str,
) -> (bool, Vec<String>) {
    let mut live_guard = write_unpoisoned(live);
    let denied = hook_bridge.deny_all_for_session(parent_sid, "Stopped by user");
    let mut had_cleared = !denied.is_empty();
    let mut child_sub_ids = Vec::new();
    for info in denied {
        if info.parent_session_id.as_deref().map(str::trim) == Some(parent_sid)
            && info.session_id != parent_sid
        {
            child_sub_ids.push(info.session_id.clone());
        }
        resolve_hook_permission_in_live_inner(
            &mut live_guard,
            ws_tx,
            ui_event_tx,
            &info.id,
            info.session_id,
            false,
        );
    }
    live_guard.pending_permissions.retain(|_, perm| {
        if perm.belongs_to_session(parent_sid) {
            had_cleared = true;
            if perm.parent_session_id.as_deref().map(str::trim) == Some(parent_sid)
                && perm.session_id != parent_sid
            {
                child_sub_ids.push(perm.session_id.clone());
            }
            false
        } else {
            true
        }
    });
    (had_cleared, child_sub_ids)
}

pub(crate) fn collect_active_subagents_for_parent_stop(
    parent_sid: &str,
    parent_opt: Option<&Session>,
    denied_child_sub_ids: Vec<String>,
) -> (bool, Vec<String>) {
    let is_antigravity = parent_opt.is_some_and(|p| p.agent_type == AgentType::Antigravity);
    let mut active_sub_ids = Vec::new();
    let mut seen = HashSet::new();

    if let Some(parent) = parent_opt {
        for sub in &parent.subagents {
            let is_active = matches!(
                sub.status,
                SessionStatus::Running | SessionStatus::WaitingPermission
            ) || sub.has_pending_permission;
            if is_active && sub.id != parent_sid && seen.insert(sub.id.clone()) {
                active_sub_ids.push(sub.id.clone());
            }
        }
    }

    for sub_id in denied_child_sub_ids {
        if sub_id != parent_sid && seen.insert(sub_id.clone()) {
            active_sub_ids.push(sub_id);
        }
    }

    (is_antigravity, active_sub_ids)
}

pub(crate) fn record_subagents_stopped_batch(
    live: &RwLock<ServerLiveState>,
    sub_ids: &[String],
    now_ms: i64,
) {
    if sub_ids.is_empty() {
        return;
    }
    let mut live_guard = write_unpoisoned(live);
    for sub_id in sub_ids {
        live_guard.record_subagent_stopped(sub_id, now_ms);
    }
}

pub(crate) fn cancel_subagents_ls_best_effort(sub_ids: &[String]) {
    for sub_id in sub_ids {
        if !sub_id.starts_with("agy-") {
            let _ = cancel_cascade_direct(sub_id);
        }
    }
}

pub(crate) fn finalize_subagent_stop_and_resync(
    live: &RwLock<ServerLiveState>,
    ws_tx: &broadcast::Sender<WsServerMessage>,
    ui_event_tx: &Mutex<Vec<mpsc::Sender<ServerUiEvent>>>,
    sub_ids: &[String],
    should_resync: bool,
) {
    record_subagents_stopped_batch(live, sub_ids, now_epoch_ms());
    if should_resync {
        emit_metadata_resync_parts(ws_tx, ui_event_tx);
    }
}

fn is_session_active(state: &AppServerState, session: &Session) -> bool {
    if session.is_status_or_subagent_active() {
        return true;
    }
    let live_active = {
        let live = read_unpoisoned(&state.live);
        live.streaming_turns.contains_key(&session.id)
            || live
                .pending_permissions
                .values()
                .any(|perm| perm.belongs_to_session(&session.id))
    };
    live_active || state.hook_bridge.has_pending_for_session(&session.id)
}

fn load_snapshot_and_overrides_blocking(
    paths: &WorkspacePaths,
    settings_store: Option<&SettingsStore>,
    now_ms: i64,
) -> Result<(WorkspaceSnapshotWithMeta, StateOverrides), CoreError> {
    let meta = load_workspace_snapshot_with_meta(paths, settings_store, now_ms)?;
    let overrides = if let Some(store) = settings_store {
        let (overrides, _warnings) = read_state_overrides(store)?;
        overrides
    } else {
        StateOverrides::default()
    };
    Ok((meta, overrides))
}

type CanonicalProjectAliases = HashMap<String, (String, String)>;

fn build_canonical_project_aliases(projects: &[Project]) -> CanonicalProjectAliases {
    let mut aliases = HashMap::new();
    for proj in projects {
        let raw_path = proj.path.trim();
        if raw_path.is_empty() || raw_path.contains('\0') {
            continue;
        }
        let Ok(canon) = std::fs::canonicalize(Path::new(raw_path)) else {
            continue;
        };
        let canon_str = canon.to_string_lossy().into_owned();
        if canon_str != raw_path {
            let proj_name = if proj.name.trim().is_empty() {
                extract_project_name_from_path(raw_path).unwrap_or_default()
            } else {
                proj.name.trim().to_string()
            };
            aliases
                .entry(canon_str)
                .or_insert_with(|| (raw_path.to_string(), proj_name));
        }
    }
    aliases
}

async fn load_workspace_snapshot_with_aliases_blocking(
    paths: WorkspacePaths,
    settings_store: Option<Arc<SettingsStore>>,
    now_ms: i64,
) -> Result<
    (
        WorkspaceSnapshotWithMeta,
        StateOverrides,
        CanonicalProjectAliases,
    ),
    ApiError,
> {
    tokio::task::spawn_blocking(move || {
        let (meta, overrides) =
            load_snapshot_and_overrides_blocking(&paths, settings_store.as_deref(), now_ms)?;
        let aliases = build_canonical_project_aliases(&meta.snapshot.projects);
        Ok::<_, CoreError>((meta, overrides, aliases))
    })
    .await
    .map_err(|err| ApiError::internal(format!("snapshot task failed: {err}")))?
    .map_err(|err| ApiError::internal(err.to_string()))
}

#[cfg(test)]
fn merge_live_sessions_with_overrides(
    live: &ServerLiveState,
    disk_sessions: Vec<Session>,
    overrides: &StateOverrides,
    valid_label_ids: &HashSet<String>,
    groups: &[SessionGroup],
    projects: &[Project],
) -> Vec<Session> {
    let base_statuses: HashMap<String, SessionStatus> = disk_sessions
        .iter()
        .map(|session| (session.id.clone(), session.status))
        .collect();
    merge_live_sessions_with_overrides_aligned(
        live,
        disk_sessions,
        &base_statuses,
        &HashSet::new(),
        overrides,
        valid_label_ids,
        groups,
        projects,
        &HashMap::new(),
        now_epoch_ms(),
    )
}

#[allow(clippy::too_many_arguments)]
fn merge_live_sessions_with_overrides_aligned(
    live: &ServerLiveState,
    disk_sessions: Vec<Session>,
    base_statuses: &HashMap<String, SessionStatus>,
    waiting_subagents_hints: &HashSet<String>,
    overrides: &StateOverrides,
    valid_label_ids: &HashSet<String>,
    groups: &[SessionGroup],
    projects: &[Project],
    project_aliases: &CanonicalProjectAliases,
    now_ms: i64,
) -> Vec<Session> {
    let disk_ids: HashSet<String> = disk_sessions
        .iter()
        .map(|session| session.id.clone())
        .collect();

    let mut merged = disk_sessions;
    for (id, synth) in &live.synthetic_sessions {
        if disk_ids.contains(id) || is_deleted_in_state_overrides(overrides, id) {
            continue;
        }
        let mut overlaid = synth.clone();
        if !overrides.session_projects.contains_key(id)
            && let Some((proj_path, proj_name)) =
                project_aliases.get(overlaid.workspace_path.trim())
        {
            overlaid.workspace_path = proj_path.clone();
            if !proj_name.is_empty() {
                overlaid.project_name = proj_name.clone();
            }
        }
        let base_title = overlaid.title.clone();
        apply_state_overrides_to_session(&mut overlaid, &base_title, overrides, valid_label_ids);
        merged.push(overlaid);
    }

    for sess in &mut merged {
        if sess.parent_session_id.trim().is_empty()
            && let Some(Some(pid)) = overrides.session_parents.get(&sess.id)
        {
            let trimmed_pid = pid.trim();
            if !trimmed_pid.is_empty() {
                sess.parent_session_id = trimmed_pid.to_string();
            }
        }
    }

    normalize_session_hierarchy_and_groups(&mut merged, groups, projects);

    let pending_refs: Vec<&PendingPermissionInfo> = live.pending_permissions.values().collect();
    for session in &mut merged {
        let base_status = base_statuses
            .get(&session.id)
            .copied()
            .unwrap_or(SessionStatus::Idle);
        let has_waiting_hint = waiting_subagents_hints.contains(&session.id);
        apply_live_subagent_overlay(
            session,
            base_status,
            has_waiting_hint,
            &pending_refs,
            &live.stopped_subagents,
            now_ms,
        );
        session.status = live.effective_status(session);
    }

    merged.sort_by(|a, b| {
        b.updated_at_ms
            .cmp(&a.updated_at_ms)
            .then_with(|| a.id.cmp(&b.id))
    });
    merged
}

pub(crate) fn load_merged_snapshot_blocking(
    paths: &WorkspacePaths,
    settings_store: Option<&SettingsStore>,
    live_lock: &RwLock<ServerLiveState>,
    now_ms: i64,
) -> Result<(WorkspaceSnapshotWithMeta, StateOverrides), CoreError> {
    let (mut meta, overrides) =
        load_snapshot_and_overrides_blocking(paths, settings_store, now_ms)?;
    let aliases = build_canonical_project_aliases(&meta.snapshot.projects);
    let valid_label_ids: HashSet<String> = meta
        .snapshot
        .labels
        .iter()
        .map(|label| label.id.clone())
        .collect();
    let disk_sessions = std::mem::take(&mut meta.snapshot.sessions);
    meta.snapshot.sessions = {
        let live = read_unpoisoned(live_lock);
        merge_live_sessions_with_overrides_aligned(
            &live,
            disk_sessions,
            &meta.base_statuses,
            &meta.waiting_subagents_hints,
            &overrides,
            &valid_label_ids,
            &meta.snapshot.groups,
            &meta.snapshot.projects,
            &aliases,
            now_ms,
        )
    };
    Ok((meta, overrides))
}

async fn load_merged_snapshot_with_meta(
    state: &Arc<AppServerState>,
) -> Result<(WorkspaceSnapshotWithMeta, StateOverrides), ApiError> {
    let now_ms = now_epoch_ms();
    let (mut meta, overrides, project_aliases) = load_workspace_snapshot_with_aliases_blocking(
        state.paths.clone(),
        state.settings_store.clone(),
        now_ms,
    )
    .await?;

    let valid_label_ids: HashSet<String> = meta
        .snapshot
        .labels
        .iter()
        .map(|label| label.id.clone())
        .collect();
    let disk_sessions = std::mem::take(&mut meta.snapshot.sessions);
    meta.snapshot.sessions = {
        let live = read_unpoisoned(&state.live);
        merge_live_sessions_with_overrides_aligned(
            &live,
            disk_sessions,
            &meta.base_statuses,
            &meta.waiting_subagents_hints,
            &overrides,
            &valid_label_ids,
            &meta.snapshot.groups,
            &meta.snapshot.projects,
            &project_aliases,
            now_ms,
        )
    };

    Ok((meta, overrides))
}

async fn load_merged_snapshot(
    state: &Arc<AppServerState>,
) -> Result<(WorkspaceSnapshot, StateOverrides), ApiError> {
    let (meta, overrides) = load_merged_snapshot_with_meta(state).await?;
    Ok((meta.snapshot, overrides))
}

async fn resolve_session_with_meta(
    state: &Arc<AppServerState>,
    session_id: &str,
) -> Result<(Session, SessionStatus, bool), ApiError> {
    let trimmed = session_id.trim();
    if trimmed.is_empty() {
        return Err(ApiError::with_code(
            StatusCode::NOT_FOUND,
            "session_not_found",
            "session not found",
        ));
    }

    let (meta, _overrides) = load_merged_snapshot_with_meta(state).await?;
    let session = meta
        .snapshot
        .sessions
        .iter()
        .find(|session| session.id == trimmed)
        .cloned()
        .ok_or_else(|| {
            ApiError::with_code(
                StatusCode::NOT_FOUND,
                "session_not_found",
                "session not found",
            )
        })?;
    let base_status = meta
        .base_statuses
        .get(&session.id)
        .copied()
        .unwrap_or(SessionStatus::Idle);
    let has_waiting_hint = meta.waiting_subagents_hints.contains(&session.id);
    Ok((session, base_status, has_waiting_hint))
}

async fn resolve_session_with_snapshot(
    state: &Arc<AppServerState>,
    session_id: &str,
    include_not_found_code: bool,
) -> Result<(WorkspaceSnapshot, Session), ApiError> {
    let not_found = || {
        if include_not_found_code {
            ApiError::with_code(
                StatusCode::NOT_FOUND,
                "session_not_found",
                "session not found",
            )
        } else {
            ApiError::not_found("session not found")
        }
    };

    let trimmed = session_id.trim();
    if trimmed.is_empty() {
        return Err(not_found());
    }

    let (snapshot, _overrides) = load_merged_snapshot(state).await?;

    let session = snapshot
        .sessions
        .iter()
        .find(|session| session.id == trimmed)
        .cloned()
        .ok_or_else(not_found)?;

    Ok((snapshot, session))
}

pub(crate) async fn resolve_session(
    state: &Arc<AppServerState>,
    session_id: &str,
) -> Result<Session, ApiError> {
    let (_snapshot, session) = resolve_session_with_snapshot(state, session_id, false).await?;
    Ok(session)
}

fn map_metadata_error(err: MetadataError) -> ApiError {
    match err {
        MetadataError::InvalidInput { code, message } => {
            ApiError::with_code(StatusCode::BAD_REQUEST, code, message)
        }
        MetadataError::NotFound { code, message } => {
            ApiError::with_code(StatusCode::NOT_FOUND, code, message)
        }
        MetadataError::Conflict { code, message } => {
            ApiError::with_code(StatusCode::CONFLICT, code, message)
        }
        MetadataError::Core(err) => ApiError::internal(err.to_string()),
    }
}

pub(crate) fn validate_workspace_dir(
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

pub(crate) fn collect_session_projects_for_auto_approve(
    paths: &WorkspacePaths,
    settings_store: Option<&SettingsStore>,
    live_lock: &RwLock<ServerLiveState>,
    now_ms: i64,
) -> HashMap<String, String> {
    let (mut session_projects, overrides) =
        match load_snapshot_and_overrides_blocking(paths, settings_store, now_ms) {
            Ok((meta, overrides)) => {
                let map = meta
                    .snapshot
                    .sessions
                    .into_iter()
                    .filter_map(|sess| {
                        let project = sess.project_name.trim().to_string();
                        (!project.is_empty()).then_some((sess.id, project))
                    })
                    .collect::<HashMap<String, String>>();
                (map, overrides)
            }
            Err(_) => (HashMap::new(), StateOverrides::default()),
        };

    let live = read_unpoisoned(live_lock);
    for (sid, synth) in &live.synthetic_sessions {
        if is_deleted_in_state_overrides(&overrides, sid) {
            continue;
        }
        let project = overrides
            .session_projects
            .get(sid)
            .map(|ovr| ovr.project_name.trim())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| synth.project_name.trim());
        if !project.is_empty() {
            session_projects
                .entry(sid.clone())
                .or_insert_with(|| project.to_string());
        }
    }
    session_projects
}

pub(crate) fn require_workflow_engine(
    state: &AppServerState,
) -> Result<Arc<WorkflowEngine>, ApiError> {
    let _ = require_settings_store(state)?;
    state
        .workflow_engine
        .as_ref()
        .cloned()
        .ok_or_else(|| ApiError::service_unavailable("workflow engine is unavailable"))
}

pub(crate) fn map_workflow_error(err: WorkflowError) -> ApiError {
    match err {
        WorkflowError::NotFound { code, message } => {
            ApiError::with_code(StatusCode::NOT_FOUND, code, message)
        }
        WorkflowError::InvalidInput { code, message } => {
            ApiError::with_code(StatusCode::BAD_REQUEST, code, message)
        }
        WorkflowError::Forbidden { code, message } => {
            ApiError::with_code(StatusCode::FORBIDDEN, code, message)
        }
        WorkflowError::TooLarge { code, message } => {
            ApiError::with_code(StatusCode::PAYLOAD_TOO_LARGE, code, message)
        }
        WorkflowError::Conflict { code, message }
        | WorkflowError::InvalidTransition { code, message } => {
            ApiError::with_code(StatusCode::CONFLICT, code, message)
        }
        WorkflowError::RunnerUnavailable(message) => ApiError::service_unavailable(message),
        WorkflowError::Storage(core_err) => ApiError::internal(core_err.to_string()),
    }
}

fn check_workflow_bytes(body: Result<Bytes, BytesRejection>) -> Result<Bytes, ApiError> {
    let bytes = body.map_err(|err| {
        if err.status() == StatusCode::PAYLOAD_TOO_LARGE {
            ApiError::with_code(
                StatusCode::PAYLOAD_TOO_LARGE,
                "payload_too_large",
                "request body exceeds 1 MiB limit",
            )
        } else {
            ApiError::bad_request(err.body_text())
        }
    })?;
    if bytes.len() > MAX_WORKFLOW_BODY_BYTES {
        return Err(ApiError::with_code(
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload_too_large",
            "request body exceeds 1 MiB limit",
        ));
    }
    Ok(bytes)
}

pub(crate) fn parse_workflow_json<T: serde::de::DeserializeOwned>(
    body: Result<Bytes, BytesRejection>,
) -> Result<T, ApiError> {
    let bytes = check_workflow_bytes(body)?;
    serde_json::from_slice(&bytes)
        .map_err(|err| ApiError::bad_request(format!("invalid JSON body: {err}")))
}

pub(crate) fn parse_optional_workflow_json<T: Default + serde::de::DeserializeOwned>(
    body: Result<Bytes, BytesRejection>,
) -> Result<T, ApiError> {
    let bytes = check_workflow_bytes(body)?;
    if bytes.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(T::default());
    }
    serde_json::from_slice(&bytes)
        .map_err(|err| ApiError::bad_request(format!("invalid JSON body: {err}")))
}

async fn ensure_session_not_locked_by_workflow(
    state: &AppServerState,
    session_id: &str,
) -> Result<(), ApiError> {
    let Some(engine) = state.workflow_engine.clone() else {
        return Ok(());
    };
    let sid = session_id.to_string();
    let locked =
        tokio::task::spawn_blocking(move || engine.is_session_locked_by_running_step(&sid))
            .await
            .map_err(|err| ApiError::internal(format!("workflow lock check failed: {err}")))?;
    if locked {
        return Err(ApiError::with_code(
            StatusCode::CONFLICT,
            "session_locked_by_workflow",
            "Workflow đang chạy bước trên phiên này — hãy Tạm dừng workflow trước khi gửi tin nhắn tay",
        ));
    }
    Ok(())
}

async fn ensure_session_not_in_workflow(
    state: &AppServerState,
    session_id: &str,
) -> Result<(), ApiError> {
    let Some(engine) = state.workflow_engine.clone() else {
        return Ok(());
    };
    let sid = session_id.to_string();
    let in_workflow = tokio::task::spawn_blocking(move || engine.has_active_run_for_session(&sid))
        .await
        .map_err(|err| ApiError::internal(format!("workflow active check failed: {err}")))?;
    if in_workflow {
        return Err(ApiError::with_code(
            StatusCode::CONFLICT,
            "session_in_workflow",
            "Cannot mutate a session attached to an active workflow",
        ));
    }
    Ok(())
}

fn require_automation_engine(state: &AppServerState) -> Result<Arc<AutomationEngine>, ApiError> {
    let _ = require_settings_store(state)?;
    state
        .automation_engine
        .as_ref()
        .cloned()
        .ok_or_else(|| ApiError::service_unavailable("automation engine is unavailable"))
}

fn map_automation_error(err: AutomationError) -> ApiError {
    match err {
        AutomationError::NotFound { code, message } => {
            ApiError::with_code(StatusCode::NOT_FOUND, code, message)
        }
        AutomationError::InvalidInput { code, message } => {
            ApiError::with_code(StatusCode::BAD_REQUEST, code, message)
        }
        AutomationError::Conflict { code, message } => {
            ApiError::with_code(StatusCode::CONFLICT, code, message)
        }
        AutomationError::RunnerUnavailable(message) => ApiError::service_unavailable(message),
        AutomationError::Storage(core_err) => ApiError::internal(core_err.to_string()),
    }
}

async fn ensure_session_not_in_automation(
    state: &AppServerState,
    session_id: &str,
) -> Result<(), ApiError> {
    let Some(engine) = state.automation_engine.clone() else {
        return Ok(());
    };
    let sid = session_id.to_string();
    let (active, job_names) =
        tokio::task::spawn_blocking(move || engine.has_active_automation_for_session(&sid))
            .await
            .map_err(|err| ApiError::internal(format!("automation active check failed: {err}")))?;
    if active {
        return Err(ApiError::with_code(
            StatusCode::CONFLICT,
            "session_in_automation",
            format!(
                "Cannot delete a session referenced by active automation job(s): {}",
                job_names.join(", ")
            ),
        ));
    }
    Ok(())
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListAutomationsQuery {
    enabled: Option<String>,
    project: Option<String>,
}

async fn list_automations_handler(
    State(state): State<Arc<AppServerState>>,
    query: Result<Query<ListAutomationsQuery>, QueryRejection>,
) -> Result<Json<Value>, ApiError> {
    let Query(raw) = query.map_err(|err| ApiError::bad_request(err.body_text()))?;
    let enabled_filter = match raw
        .enabled
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some("true") => Some(true),
        Some("false") => Some(false),
        Some(_) => {
            return Err(ApiError::bad_request("enabled must be 'true' or 'false'"));
        }
        None => None,
    };
    let project_filter = raw
        .project
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);

    let engine = require_automation_engine(&state)?;
    let jobs = tokio::task::spawn_blocking(move || engine.list_jobs())
        .await
        .map_err(|err| ApiError::internal(format!("list automations task failed: {err}")))?
        .map_err(map_automation_error)?;
    let filtered: Vec<AutomationJob> = jobs
        .into_iter()
        .filter(|job| enabled_filter.is_none_or(|enabled| job.enabled == enabled))
        .filter(|job| {
            project_filter
                .as_ref()
                .is_none_or(|project| job.action.project_name.trim().eq_ignore_ascii_case(project))
        })
        .collect();
    Ok(Json(json!({ "jobs": filtered })))
}

async fn create_automation_handler(
    State(state): State<Arc<AppServerState>>,
    body: Result<Bytes, BytesRejection>,
) -> Result<(StatusCode, Json<AutomationJob>), ApiError> {
    let engine = require_automation_engine(&state)?;
    let input: AutomationJobInput = parse_workflow_json(body)?;
    let job = tokio::task::spawn_blocking(move || engine.create_job(input))
        .await
        .map_err(|err| ApiError::internal(format!("create automation task failed: {err}")))?
        .map_err(map_automation_error)?;
    Ok((StatusCode::CREATED, Json(job)))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListAutomationRunsQuery {
    job_id: Option<String>,
    limit: Option<String>,
}

const MAX_AUTOMATION_RUNS_LIMIT: usize = 200;
const DEFAULT_AUTOMATION_RUNS_LIMIT: usize = 100;

fn parse_automation_runs_limit(raw: Option<&str>) -> Result<usize, ApiError> {
    let Some(value) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(DEFAULT_AUTOMATION_RUNS_LIMIT);
    };
    let limit = value
        .parse::<usize>()
        .map_err(|_| ApiError::bad_request("limit must be an integer between 1 and 200"))?;
    if !(1..=MAX_AUTOMATION_RUNS_LIMIT).contains(&limit) {
        return Err(ApiError::bad_request(
            "limit must be an integer between 1 and 200",
        ));
    }
    Ok(limit)
}

async fn list_automation_runs_handler(
    State(state): State<Arc<AppServerState>>,
    query: Result<Query<ListAutomationRunsQuery>, QueryRejection>,
) -> Result<Json<Value>, ApiError> {
    let Query(raw) = query.map_err(|err| ApiError::bad_request(err.body_text()))?;
    let limit = parse_automation_runs_limit(raw.limit.as_deref())?;
    let job_id = raw
        .job_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);

    let engine = require_automation_engine(&state)?;
    let runs =
        tokio::task::spawn_blocking(move || engine.list_runs(job_id.as_deref(), Some(limit)))
            .await
            .map_err(|err| ApiError::internal(format!("list automation runs task failed: {err}")))?
            .map_err(map_automation_error)?;
    Ok(Json(json!({ "runs": runs })))
}

async fn get_automation_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let engine = require_automation_engine(&state)?;
    let job_id = id.trim().to_string();
    let (job, runs) = tokio::task::spawn_blocking(move || -> Result<_, ApiError> {
        let job = engine
            .get_job(&job_id)
            .map_err(map_automation_error)?
            .ok_or_else(|| {
                ApiError::with_code(
                    StatusCode::NOT_FOUND,
                    "automation_not_found",
                    format!("automation job {job_id} not found"),
                )
            })?;
        let runs = engine
            .list_runs(Some(job_id.trim()), Some(MAX_AUTOMATION_RUNS_IN_STATE))
            .map_err(map_automation_error)?;
        Ok::<_, ApiError>((job, runs))
    })
    .await
    .map_err(|err| ApiError::internal(format!("get automation task failed: {err}")))??;
    Ok(Json(json!({ "job": job, "runs": runs })))
}

async fn update_automation_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<AutomationJob>, ApiError> {
    let engine = require_automation_engine(&state)?;
    let patch: AutomationJobPatch = parse_workflow_json(body)?;
    let job_id = id.trim().to_string();
    let job = tokio::task::spawn_blocking(move || engine.update_job(&job_id, patch))
        .await
        .map_err(|err| ApiError::internal(format!("update automation task failed: {err}")))?
        .map_err(map_automation_error)?;
    Ok(Json(job))
}

async fn delete_automation_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let engine = require_automation_engine(&state)?;
    let job_id = id.trim().to_string();
    let job_id_for_delete = job_id.clone();
    let deleted = tokio::task::spawn_blocking(move || engine.delete_job(&job_id_for_delete))
        .await
        .map_err(|err| ApiError::internal(format!("delete automation task failed: {err}")))?
        .map_err(map_automation_error)?;
    if !deleted {
        return Err(ApiError::with_code(
            StatusCode::NOT_FOUND,
            "automation_not_found",
            format!("automation job {job_id} not found"),
        ));
    }
    Ok(Json(json!({ "ok": true })))
}

async fn run_automation_now_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<(StatusCode, Json<AutomationRun>), ApiError> {
    if !read_unpoisoned(&state.live)
        .coding_agent_settings
        .is_enabled(&AgentType::Antigravity)
    {
        return Err(ApiError::with_code(
            StatusCode::CONFLICT,
            "agent_disabled",
            "Coding agent is disabled in Settings (Antigravity)",
        ));
    }
    let engine = require_automation_engine(&state)?;
    let job_id = id.trim().to_string();
    let run = tokio::task::spawn_blocking(move || engine.run_now(&job_id))
        .await
        .map_err(|err| ApiError::internal(format!("run automation task failed: {err}")))?
        .map_err(map_automation_error)?;
    Ok((StatusCode::ACCEPTED, Json(run)))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WorkflowTemplatesResponse {
    templates: Vec<WorkflowTemplate>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WorkflowRunsResponse {
    runs: Vec<WorkflowRun>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListWorkflowRunsQuery {
    status: Option<String>,
    project: Option<String>,
    session_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateRunStepsRequest {
    #[serde(default)]
    steps: Vec<WorkflowStepSpec>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetRunAutoApproveRequest {
    enabled: bool,
}

async fn list_workflow_templates_handler(
    State(state): State<Arc<AppServerState>>,
) -> Result<Json<WorkflowTemplatesResponse>, ApiError> {
    let engine = require_workflow_engine(&state)?;
    let templates = tokio::task::spawn_blocking(move || engine.list_templates())
        .await
        .map_err(|err| ApiError::internal(format!("list templates task failed: {err}")))?
        .map_err(map_workflow_error)?;
    Ok(Json(WorkflowTemplatesResponse { templates }))
}

async fn create_workflow_template_handler(
    State(state): State<Arc<AppServerState>>,
    body: Result<Bytes, BytesRejection>,
) -> Result<(StatusCode, Json<WorkflowTemplate>), ApiError> {
    let engine = require_workflow_engine(&state)?;
    let input: TemplateInput = parse_workflow_json(body)?;
    let now_ms = now_epoch_ms();
    let created = tokio::task::spawn_blocking(move || engine.create_template(input, now_ms))
        .await
        .map_err(|err| ApiError::internal(format!("create template task failed: {err}")))?
        .map_err(map_workflow_error)?;
    Ok((StatusCode::CREATED, Json(created)))
}

async fn get_workflow_template_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<WorkflowTemplate>, ApiError> {
    let engine = require_workflow_engine(&state)?;
    let tpl = tokio::task::spawn_blocking(move || engine.get_template(&id))
        .await
        .map_err(|err| ApiError::internal(format!("get template task failed: {err}")))?
        .map_err(map_workflow_error)?;
    Ok(Json(tpl))
}

async fn update_workflow_template_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<WorkflowTemplate>, ApiError> {
    let engine = require_workflow_engine(&state)?;
    let input: TemplateInput = parse_workflow_json(body)?;
    let now_ms = now_epoch_ms();
    let updated = tokio::task::spawn_blocking(move || engine.update_template(&id, input, now_ms))
        .await
        .map_err(|err| ApiError::internal(format!("update template task failed: {err}")))?
        .map_err(map_workflow_error)?;
    Ok(Json(updated))
}

async fn delete_workflow_template_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let engine = require_workflow_engine(&state)?;
    let now_ms = now_epoch_ms();
    tokio::task::spawn_blocking(move || engine.delete_template(&id, now_ms))
        .await
        .map_err(|err| ApiError::internal(format!("delete template task failed: {err}")))?
        .map_err(map_workflow_error)?;
    Ok(Json(json!({ "ok": true })))
}

async fn list_workflow_runs_handler(
    State(state): State<Arc<AppServerState>>,
    query: Result<Query<ListWorkflowRunsQuery>, QueryRejection>,
) -> Result<Json<WorkflowRunsResponse>, ApiError> {
    let engine = require_workflow_engine(&state)?;
    let Query(params) = query.map_err(|err| ApiError::bad_request(err.body_text()))?;
    let runs = tokio::task::spawn_blocking(move || {
        engine.list_runs(
            params.status.as_deref(),
            params.project.as_deref(),
            params.session_id.as_deref(),
        )
    })
    .await
    .map_err(|err| ApiError::internal(format!("list runs task failed: {err}")))?
    .map_err(map_workflow_error)?;
    Ok(Json(WorkflowRunsResponse { runs }))
}

async fn start_workflow_run_handler(
    State(state): State<Arc<AppServerState>>,
    body: Result<Bytes, BytesRejection>,
) -> Result<(StatusCode, Json<WorkflowRun>), ApiError> {
    if !read_unpoisoned(&state.live)
        .coding_agent_settings
        .is_enabled(&AgentType::Antigravity)
    {
        return Err(ApiError::with_code(
            StatusCode::CONFLICT,
            "agent_disabled",
            "Coding agent is disabled in Settings (Antigravity)",
        ));
    }
    let engine = require_workflow_engine(&state)?;
    let input: StartRunInput = parse_workflow_json(body)?;
    let now_ms = now_epoch_ms();
    let protected_ids = protect_workflow_upload_ids(&state, &input.steps);
    let result = tokio::task::spawn_blocking(move || engine.start_run(input, now_ms)).await;
    unprotect_attachment_ids(&state, &protected_ids);
    let run = result
        .map_err(|err| ApiError::internal(format!("start run task failed: {err}")))?
        .map_err(map_workflow_error)?;
    Ok((StatusCode::CREATED, Json(run)))
}

async fn get_workflow_run_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<WorkflowRun>, ApiError> {
    let engine = require_workflow_engine(&state)?;
    let run = tokio::task::spawn_blocking(move || engine.get_run(&id))
        .await
        .map_err(|err| ApiError::internal(format!("get run task failed: {err}")))?
        .map_err(map_workflow_error)?;
    Ok(Json(run))
}

async fn update_workflow_run_project_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<WorkflowRun>, ApiError> {
    let engine = require_workflow_engine(&state)?;
    let input: agent_desk_core::workflow::UpdateRunProjectInput = parse_workflow_json(body)?;
    let now_ms = now_epoch_ms();
    let run = tokio::task::spawn_blocking(move || engine.update_run_project(&id, input, now_ms))
        .await
        .map_err(|err| ApiError::internal(format!("update run project task failed: {err}")))?
        .map_err(map_workflow_error)?;
    Ok(Json(run))
}

async fn delete_workflow_run_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let engine = require_workflow_engine(&state)?;
    let now_ms = now_epoch_ms();
    tokio::task::spawn_blocking(move || engine.delete_run(&id, now_ms))
        .await
        .map_err(|err| ApiError::internal(format!("delete run task failed: {err}")))?
        .map_err(map_workflow_error)?;
    Ok(Json(json!({ "ok": true })))
}

async fn update_workflow_run_steps_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<WorkflowRun>, ApiError> {
    let engine = require_workflow_engine(&state)?;
    let req: UpdateRunStepsRequest = parse_workflow_json(body)?;
    let now_ms = now_epoch_ms();
    let protected_ids = protect_workflow_upload_ids(&state, &req.steps);
    let result =
        tokio::task::spawn_blocking(move || engine.update_run_steps(&id, req.steps, now_ms)).await;
    unprotect_attachment_ids(&state, &protected_ids);
    let run = result
        .map_err(|err| ApiError::internal(format!("update run steps task failed: {err}")))?
        .map_err(map_workflow_error)?;
    Ok(Json(run))
}

async fn pause_workflow_run_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<WorkflowRun>, ApiError> {
    let engine = require_workflow_engine(&state)?;
    let _: Value = parse_optional_workflow_json(body)?;
    let now_ms = now_epoch_ms();
    let run = tokio::task::spawn_blocking(move || engine.pause_run(&id, now_ms))
        .await
        .map_err(|err| ApiError::internal(format!("pause run task failed: {err}")))?
        .map_err(map_workflow_error)?;
    Ok(Json(run))
}

async fn resume_workflow_run_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<WorkflowRun>, ApiError> {
    let engine = require_workflow_engine(&state)?;
    let input: ResumeRunInput = parse_optional_workflow_json(body)?;
    let now_ms = now_epoch_ms();
    let run = tokio::task::spawn_blocking(move || engine.resume_run(&id, input, now_ms))
        .await
        .map_err(|err| ApiError::internal(format!("resume run task failed: {err}")))?
        .map_err(map_workflow_error)?;
    Ok(Json(run))
}

async fn decide_workflow_checkpoint_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<WorkflowRun>, ApiError> {
    let engine = require_workflow_engine(&state)?;
    let fm = state.feature_manager.clone();
    let input: CheckpointDecisionInput = parse_workflow_json(body)?;
    let now_ms = now_epoch_ms();
    let run = tokio::task::spawn_blocking(move || {
        if let Some(fm) = fm {
            fm.decide_checkpoint(&id, input, now_ms)
        } else {
            engine.decide_checkpoint(&id, input, now_ms)
        }
    })
    .await
    .map_err(|err| ApiError::internal(format!("decide checkpoint task failed: {err}")))?
    .map_err(map_workflow_error)?;
    Ok(Json(run))
}

async fn cancel_workflow_run_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<WorkflowRun>, ApiError> {
    let engine = require_workflow_engine(&state)?;
    let input: CancelRunInput = parse_optional_workflow_json(body)?;
    let now_ms = now_epoch_ms();
    let run = tokio::task::spawn_blocking(move || engine.cancel_run(&id, input, now_ms))
        .await
        .map_err(|err| ApiError::internal(format!("cancel run task failed: {err}")))?
        .map_err(map_workflow_error)?;
    Ok(Json(run))
}

async fn set_workflow_run_auto_approve_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(id): AxumPath<String>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Json<WorkflowRun>, ApiError> {
    let engine = require_workflow_engine(&state)?;
    let req: SetRunAutoApproveRequest = parse_workflow_json(body)?;
    let now_ms = now_epoch_ms();
    let run =
        tokio::task::spawn_blocking(move || engine.set_run_auto_approve(&id, req.enabled, now_ms))
            .await
            .map_err(|err| ApiError::internal(format!("set run auto-approve task failed: {err}")))?
            .map_err(map_workflow_error)?;
    Ok(Json(run))
}

fn map_handoff_error(err: CoreError) -> ApiError {
    if let CoreError::Acp(ref msg) = err {
        if msg.contains(CLINE_IMAGE_UNSUPPORTED_CODE) {
            return ApiError::with_code(
                StatusCode::BAD_REQUEST,
                CLINE_IMAGE_UNSUPPORTED_CODE,
                "Cline chỉ hỗ trợ tệp văn bản, không hỗ trợ ảnh.",
            );
        }
        let lower = msg.to_ascii_lowercase();
        if lower.contains("metadata store is unavailable") {
            return ApiError::service_unavailable(msg.clone());
        }
        if lower.contains("is not enabled") || lower.contains("is not supported") {
            return ApiError::bad_request(msg.clone());
        }
        if lower.contains("peer startup already in progress") {
            return ApiError::conflict(msg.clone());
        }
    }
    map_acp_error(err)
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

const TAILSCALE_PROXY_HEADERS: &[&str] = &[
    "tailscale-user-login",
    "tailscale-user-name",
    "tailscale-user-profile-pic",
];

const ERR_LOCAL_EDITOR_ONLY: &str =
    "Opening in a local editor is only supported on the host machine";

/// Enforces strict host-local client detection (rejects non-loopback peers, Tailscale Serve
/// identity headers, and reverse proxies forwarding non-loopback client addresses).
pub(crate) fn is_local_client_request(
    connect_info: Option<&ConnectInfo<SocketAddr>>,
    headers: &HeaderMap,
) -> bool {
    let Some(ConnectInfo(addr)) = connect_info else {
        return false;
    };
    if !is_loopback_ip(addr.ip()) {
        return false;
    }

    for &name in TAILSCALE_PROXY_HEADERS {
        for val in headers.get_all(name) {
            if val.to_str().is_ok_and(|s| !s.trim().is_empty()) {
                return false;
            }
        }
    }

    for val in headers.get_all("x-forwarded-for") {
        let Ok(raw) = val.to_str() else {
            return false;
        };
        if raw.trim().is_empty() {
            continue;
        }
        for part in raw.split(',') {
            if !is_loopback_ip_str(part) {
                return false;
            }
        }
    }

    for val in headers.get_all("x-real-ip") {
        let Ok(raw) = val.to_str() else {
            return false;
        };
        if raw.trim().is_empty() {
            continue;
        }
        if !is_loopback_ip_str(raw) {
            return false;
        }
    }

    for val in headers.get_all("forwarded") {
        let Ok(raw) = val.to_str() else {
            return false;
        };
        if raw.trim().is_empty() {
            continue;
        }
        if !is_loopback_forwarded_header(raw) {
            return false;
        }
    }

    true
}

fn is_loopback_ip_str(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    trimmed.parse::<IpAddr>().is_ok_and(is_loopback_ip)
}

fn is_loopback_forwarded_header(header_val: &str) -> bool {
    let Some(elements) = split_header_tokens(header_val, ',') else {
        return false;
    };
    if elements.is_empty() {
        return false;
    }
    for elem in elements {
        let Some(pairs) = split_header_tokens(&elem, ';') else {
            return false;
        };
        let mut found_for = false;
        for pair in pairs {
            let trimmed = pair.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Some((key, val)) = trimmed.split_once('=') else {
                return false;
            };
            if !key.trim().eq_ignore_ascii_case("for") {
                continue;
            }
            if found_for {
                return false;
            }
            found_for = true;
            if !is_loopback_forwarded_for_value(val) {
                return false;
            }
        }
        if !found_for {
            return false;
        }
    }
    true
}

fn split_header_tokens(input: &str, sep: char) -> Option<Vec<String>> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut escaped = false;

    for ch in input.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            continue;
        }
        if in_quotes {
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quotes = false;
            }
            cur.push(ch);
            continue;
        }
        if ch == '"' {
            in_quotes = true;
            cur.push(ch);
            continue;
        }
        if ch == sep {
            out.push(std::mem::take(&mut cur));
            continue;
        }
        cur.push(ch);
    }
    if in_quotes || escaped {
        return None;
    }
    out.push(cur);
    Some(out)
}

fn is_loopback_forwarded_for_value(raw: &str) -> bool {
    let mut val = raw.trim();
    if let Some(unquoted) = val.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        val = unquoted;
    }
    if val.is_empty() || val.contains(['"', '\\']) {
        return false;
    }
    if is_loopback_ip_str(val) {
        return true;
    }
    if let Some(inner) = val.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        return is_loopback_ip_str(inner);
    }
    val.parse::<SocketAddr>()
        .is_ok_and(|sa| sa.port() >= 1 && is_loopback_ip(sa.ip()))
}

fn map_project_fs_error(err: ProjectFsError, secret: Option<&str>) -> ApiError {
    let raw_msg = err.to_string();
    let message = match secret {
        Some(s) if !s.is_empty() => redact_secret(&raw_msg, s),
        _ => raw_msg,
    };
    let code = err.code();
    let status = match err {
        ProjectFsError::AlreadyExists | ProjectFsError::CloneInProgress => StatusCode::CONFLICT,
        ProjectFsError::NotFound(_) => StatusCode::NOT_FOUND,
        ProjectFsError::OutsideHome
        | ProjectFsError::SensitivePath
        | ProjectFsError::NotDirectory
        | ProjectFsError::InvalidProjectName(_)
        | ProjectFsError::InvalidRemoteUrl(_) => StatusCode::BAD_REQUEST,
        ProjectFsError::ClonerClosed => StatusCode::SERVICE_UNAVAILABLE,
        ProjectFsError::GitFailed(_) | ProjectFsError::Io(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    ApiError::with_code(status, code, message)
}

fn ensure_within_live_allowed_roots(
    resolved_path: &Path,
    allowed_roots: Option<&[PathBuf]>,
) -> Result<(), ApiError> {
    if let Some(roots) = allowed_roots
        && !is_within_any_allowed_root(resolved_path, roots)
    {
        return Err(ApiError::with_code(
            StatusCode::BAD_REQUEST,
            "outside_home",
            "path is outside configured allowed roots",
        ));
    }
    Ok(())
}

fn normalize_proj_key_server(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed == "/" {
        "/".to_string()
    } else {
        trimmed.trim_end_matches('/').to_lowercase()
    }
}

fn collect_active_sessions_and_busy_projects(
    state: &AppServerState,
) -> (HashSet<String>, HashSet<String>) {
    let mut active_sessions = HashSet::new();
    let mut busy_projects = HashSet::new();

    {
        let live = read_unpoisoned(&state.live);
        for sid in live.streaming_turns.keys() {
            active_sessions.insert(sid.clone());
        }
        for perm in live.pending_permissions.values() {
            let eff = perm.effective_session_id().trim();
            if !eff.is_empty() {
                active_sessions.insert(eff.to_string());
            }
        }
    }
    {
        let queued = read_unpoisoned(&state.queued_sessions);
        for sid in queued.iter() {
            let trimmed = sid.trim();
            if !trimmed.is_empty() {
                active_sessions.insert(trimmed.to_string());
            }
        }
    }

    if let Some(engine) = &state.workflow_engine
        && let Ok(runs) = engine.list_runs(None, None, None)
    {
        for run in runs {
            if matches!(
                run.status,
                WorkflowRunStatus::Running
                    | WorkflowRunStatus::WaitingCheckpoint
                    | WorkflowRunStatus::Paused
            ) {
                let pname = run.project_name.trim().to_lowercase();
                if !pname.is_empty() {
                    busy_projects.insert(pname);
                }
                let ws_key = normalize_proj_key_server(&run.workspace_path);
                if !ws_key.is_empty() {
                    busy_projects.insert(ws_key);
                }
                if let Some(base) = extract_project_name_from_path(&run.workspace_path) {
                    busy_projects.insert(base.to_lowercase());
                }
            }
        }
    }

    (active_sessions, busy_projects)
}

fn prune_deleted_sessions_from_live(state: &AppServerState, deleted_ids: &[String]) {
    if deleted_ids.is_empty() {
        return;
    }
    let mut live = write_unpoisoned(&state.live);
    for sid in deleted_ids {
        live.synthetic_sessions.remove(sid);
        live.streaming_turns.remove(sid);
        live.session_errors.remove(sid);
        live.last_completed_outputs.remove(sid);
        live.last_completed_outputs_raw.remove(sid);
        live.pending_permissions
            .retain(|_, perm| !perm.belongs_to_session(sid));
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListFsDirsQuery {
    path: Option<String>,
}

async fn list_fs_dirs_handler(
    State(state): State<Arc<AppServerState>>,
    query: Result<Query<ListFsDirsQuery>, QueryRejection>,
) -> Result<Json<DirListing>, ApiError> {
    let Query(params) = query.map_err(|err| ApiError::bad_request(err.body_text()))?;
    let project_fs = Arc::clone(&state.project_fs);
    let paths = state.paths.clone();
    let store = state.settings_store.clone();
    let allowed_roots = state.live_allowed_roots();
    let now_ms = now_epoch_ms();

    let listing = tokio::task::spawn_blocking(move || -> Result<DirListing, ApiError> {
        let registered_paths: HashSet<String> =
            load_workspace_snapshot_with_store(&paths, store.as_deref(), now_ms)
                .map(|snap| {
                    snap.projects
                        .into_iter()
                        .map(|p| p.path.trim().to_string())
                        .filter(|p| !p.is_empty())
                        .collect()
                })
                .unwrap_or_default();

        let requested = params
            .path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let target = if let Some(p) = requested {
            p.to_string()
        } else {
            let def_dir = resolve_default_workspace_dir(
                store.as_deref(),
                allowed_roots.as_deref(),
                project_fs.home_dir(),
            );
            let def_str = def_dir.to_string_lossy().into_owned();
            if project_fs.validate_workspace_dir(&def_str).is_ok() && def_dir.is_dir() {
                def_str
            } else {
                project_fs.home_dir().to_string_lossy().into_owned()
            }
        };

        project_fs
            .list_dirs(&target, &registered_paths)
            .map_err(|err| map_project_fs_error(err, None))
    })
    .await
    .map_err(|err| ApiError::internal(format!("list dirs task failed: {err}")))??;

    Ok(Json(listing))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImportLocalProjectRequest {
    path: String,
}

async fn import_local_project_handler(
    State(state): State<Arc<AppServerState>>,
    payload: Result<Json<ImportLocalProjectRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (store, body) = parse_json_with_store(&state, payload)?;
    let raw_path = body.path.trim().to_string();
    if raw_path.is_empty() {
        return Err(ApiError::bad_request("path is required"));
    }

    let project_fs = Arc::clone(&state.project_fs);
    let paths = state.paths.clone();
    let allowed_roots = state.live_allowed_roots();
    let node_id = read_unpoisoned(&state.live_settings).node_id.clone();
    let now_ms = now_epoch_ms();

    let project = tokio::task::spawn_blocking(move || -> Result<Project, ApiError> {
        let resolved = project_fs
            .validate_import_dir(&raw_path)
            .map_err(|err| map_project_fs_error(err, None))?;
        ensure_within_live_allowed_roots(&resolved, allowed_roots.as_deref())?;
        let name = extract_project_name_from_path(&resolved.to_string_lossy())
            .unwrap_or_else(|| "project".to_string());
        upsert_project(
            &store,
            &paths,
            Project {
                name,
                path: resolved.to_string_lossy().into_owned(),
                node_id,
                source: PROJECT_SOURCE_LOCAL_IMPORT.to_string(),
                ..Project::default()
            },
            now_ms,
        )
        .map_err(map_metadata_error)
    })
    .await
    .map_err(|err| ApiError::internal(format!("import project task failed: {err}")))??;

    emit_metadata_resync(&state);
    Ok((StatusCode::CREATED, Json(json!({ "project": project }))))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateLocalProjectRequest {
    name: String,
    #[serde(default)]
    parent_dir: String,
    #[serde(default)]
    init_git: Option<bool>,
}

async fn create_local_project_handler(
    State(state): State<Arc<AppServerState>>,
    payload: Result<Json<CreateLocalProjectRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (store, body) = parse_json_with_store(&state, payload)?;
    let init_git = body.init_git.unwrap_or(true);
    let project_fs = Arc::clone(&state.project_fs);
    let paths = state.paths.clone();
    let allowed_roots = state.live_allowed_roots();
    let node_id = read_unpoisoned(&state.live_settings).node_id.clone();
    let now_ms = now_epoch_ms();

    let project = tokio::task::spawn_blocking(move || -> Result<Project, ApiError> {
        let parent_dir = {
            let trimmed = body.parent_dir.trim();
            if trimmed.is_empty() {
                resolve_default_workspace_dir(
                    Some(&store),
                    allowed_roots.as_deref(),
                    project_fs.home_dir(),
                )
                .to_string_lossy()
                .into_owned()
            } else {
                trimmed.to_string()
            }
        };

        let resolved_parent = project_fs
            .resolve_safe_dir(&parent_dir, true)
            .map_err(|err| map_project_fs_error(err, None))?;
        ensure_within_live_allowed_roots(&resolved_parent, allowed_roots.as_deref())?;

        let created_path = project_fs
            .create_local_project(&resolved_parent.to_string_lossy(), &body.name, init_git)
            .map_err(|err| map_project_fs_error(err, None))?;
        let name = extract_project_name_from_path(&created_path.to_string_lossy())
            .unwrap_or_else(|| body.name.trim().to_string());
        upsert_project(
            &store,
            &paths,
            Project {
                name,
                path: created_path.to_string_lossy().into_owned(),
                node_id,
                source: PROJECT_SOURCE_LOCAL_NEW.to_string(),
                ..Project::default()
            },
            now_ms,
        )
        .map_err(map_metadata_error)
    })
    .await
    .map_err(|err| ApiError::internal(format!("create project task failed: {err}")))??;

    emit_metadata_resync(&state);
    Ok((StatusCode::CREATED, Json(json!({ "project": project }))))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CloneProjectRequest {
    url: String,
    #[serde(default)]
    parent_dir: String,
    #[serde(default)]
    folder_name: Option<String>,
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    git_account_id: Option<String>,
}

async fn clone_project_handler(
    State(state): State<Arc<AppServerState>>,
    payload: Result<Json<CloneProjectRequest>, JsonRejection>,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let Json(body) = payload.map_err(|err| ApiError::bad_request(err.body_text()))?;
    let allowed_roots = state.live_allowed_roots();
    let parent_dir = {
        let trimmed = body.parent_dir.trim();
        if trimmed.is_empty() {
            resolve_default_workspace_dir(
                state.settings_store.as_deref(),
                allowed_roots.as_deref(),
                state.project_fs.home_dir(),
            )
            .to_string_lossy()
            .into_owned()
        } else {
            trimmed.to_string()
        }
    };
    let clean_account_id = body
        .git_account_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let mut effective_token = body
        .token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    if effective_token.is_none()
        && let Some(ref account_id) = clean_account_id
    {
        let mgr = state
            .git_forge
            .clone()
            .ok_or_else(|| ApiError::service_unavailable("git integration unavailable"))?;
        let lookup_id = account_id.clone();
        let rec = tokio::task::spawn_blocking(move || mgr.get_account_record(&lookup_id))
            .await
            .map_err(|err| ApiError::internal(format!("git account lookup failed: {err}")))?
            .map_err(|err| ApiError::internal(err.to_string()))?;
        let Some(account) = rec else {
            return Err(ApiError::not_found(format!(
                "git account '{account_id}' not found"
            )));
        };
        if !account.token.trim().is_empty() {
            effective_token = Some(account.token);
        }
    }

    let secret = effective_token.clone();
    let job = state
        .project_cloner
        .start_clone(CloneStartRequest {
            url: body.url,
            parent_dir,
            folder_name: body.folder_name,
            token: effective_token,
            git_account_id: clean_account_id,
            allowed_roots,
        })
        .map_err(|err| map_project_fs_error(err, secret.as_deref()))?;

    Ok((StatusCode::ACCEPTED, Json(json!({ "job": job }))))
}

async fn unregister_project_handler(
    State(state): State<Arc<AppServerState>>,
    AxumPath(project_id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let store = require_settings_store(&state)?;
    let paths = state.paths.clone();
    let now_ms = now_epoch_ms();
    let deleted = tokio::task::spawn_blocking(move || {
        unregister_project(&store, &paths, &project_id, now_ms)
    })
    .await
    .map_err(|err| ApiError::internal(format!("unregister project task failed: {err}")))?
    .map_err(map_metadata_error)?;

    if !deleted {
        return Err(ApiError::not_found("project not found"));
    }
    emit_metadata_resync(&state);
    Ok(Json(json!({ "ok": true })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HideProjectRequest {
    #[serde(default)]
    project_name: String,
    #[serde(default)]
    workspace_path: String,
}

async fn hide_project_handler(
    State(state): State<Arc<AppServerState>>,
    payload: Result<Json<HideProjectRequest>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let (store, body) = parse_json_with_store(&state, payload)?;
    let (active_sessions, busy_projects) = collect_active_sessions_and_busy_projects(&state);
    let paths = state.paths.clone();
    let now_ms = now_epoch_ms();

    let result = tokio::task::spawn_blocking(move || {
        hide_project(
            &store,
            &paths,
            &body.project_name,
            &body.workspace_path,
            &active_sessions,
            &busy_projects,
            now_ms,
        )
    })
    .await
    .map_err(|err| ApiError::internal(format!("hide project task failed: {err}")))?
    .map_err(map_metadata_error)?;

    prune_deleted_sessions_from_live(&state, &result.deleted_session_ids);
    emit_metadata_resync(&state);
    Ok(Json(json!({ "ok": true })))
}

async fn unhide_project_handler(
    State(state): State<Arc<AppServerState>>,
    payload: Result<Json<HideProjectRequest>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let (store, body) = parse_json_with_store(&state, payload)?;
    let paths = state.paths.clone();

    tokio::task::spawn_blocking(move || -> Result<(), ApiError> {
        let mut name = body.project_name.trim().to_string();
        let mut ws = body.workspace_path.trim().to_string();
        if name.is_empty() && ws.is_empty() {
            return Err(ApiError::bad_request(
                "projectName or workspacePath is required",
            ));
        }

        // If only one of name/path was passed (e.g. restoring a single hidden key),
        // resolve the matching registered project so both keys are cleanly unhidden.
        if (name.is_empty() || ws.is_empty())
            && let (Ok(hub_data), Ok((overrides, _))) =
                (read_hub_data(&paths.hub_db), read_state_overrides(&store))
        {
            let effective = merge_effective_projects(hub_data.projects, &overrides);
            let needle_name = name.to_lowercase();
            let needle_ws = normalize_proj_key_server(&ws);
            for proj in effective.values() {
                let p_name = proj.name.trim().to_lowercase();
                let p_ws = normalize_proj_key_server(&proj.path);
                let matched = (!needle_name.is_empty()
                    && (p_name == needle_name || p_ws == needle_name))
                    || (!needle_ws.is_empty() && (p_ws == needle_ws || p_name == needle_ws));
                if matched {
                    if name.is_empty() {
                        name = proj.name.clone();
                    }
                    if ws.is_empty() {
                        ws = proj.path.clone();
                    }
                    break;
                }
            }
        }

        unhide_project(&store, &name, &ws).map_err(map_metadata_error)
    })
    .await
    .map_err(|err| ApiError::internal(format!("unhide project task failed: {err}")))??;

    emit_metadata_resync(&state);
    Ok(Json(json!({ "ok": true })))
}

async fn clean_idle_projects_handler(
    State(state): State<Arc<AppServerState>>,
) -> Result<Json<Value>, ApiError> {
    let store = require_settings_store(&state)?;
    let (active_sessions, busy_projects) = collect_active_sessions_and_busy_projects(&state);
    let paths = state.paths.clone();
    let now_ms = now_epoch_ms();

    let result = tokio::task::spawn_blocking(move || {
        clean_idle_projects(&store, &paths, &active_sessions, &busy_projects, now_ms)
    })
    .await
    .map_err(|err| ApiError::internal(format!("clean idle projects task failed: {err}")))?
    .map_err(map_metadata_error)?;

    prune_deleted_sessions_from_live(&state, &result.deleted_session_ids);
    emit_metadata_resync(&state);
    Ok(Json(json!({
        "ok": true,
        "cleaned": result.cleaned_count,
        "hiddenProjects": result.hidden_projects,
    })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetWorkspaceDirRequest {
    path: String,
}

async fn set_default_workspace_dir_handler(
    State(state): State<Arc<AppServerState>>,
    payload: Result<Json<SetWorkspaceDirRequest>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    let (store, body) = parse_json_with_store(&state, payload)?;
    let raw_path = body.path.trim().to_string();
    if raw_path.is_empty() {
        return Err(ApiError::bad_request("path is required"));
    }

    let project_fs = Arc::clone(&state.project_fs);
    let allowed_roots = state.live_allowed_roots();
    let resolved = tokio::task::spawn_blocking(move || -> Result<String, ApiError> {
        let dir = project_fs
            .validate_workspace_dir(&raw_path)
            .map_err(|err| map_project_fs_error(err, None))?;
        ensure_within_live_allowed_roots(&dir, allowed_roots.as_deref())?;
        let dir_str = dir.to_string_lossy().into_owned();
        store
            .set_default_workspace_dir(&dir_str)
            .map_err(|err| ApiError::internal(err.to_string()))?;
        Ok(dir_str)
    })
    .await
    .map_err(|err| ApiError::internal(format!("set workspace dir task failed: {err}")))??;

    emit_metadata_resync(&state);
    Ok(Json(json!({ "defaultWorkspaceDir": resolved })))
}

fn require_local_client(
    connect_info: &Result<ConnectInfo<SocketAddr>, ExtensionRejection>,
    headers: &HeaderMap,
) -> Result<(), ApiError> {
    if !is_local_client_request(connect_info.as_ref().ok(), headers) {
        return Err(ApiError::new(StatusCode::FORBIDDEN, ERR_LOCAL_EDITOR_ONLY));
    }
    Ok(())
}

fn build_local_editors_snapshot(state: &AppServerState) -> EditorsSnapshot {
    let saved_default = state
        .settings_store
        .as_deref()
        .and_then(|s| s.get_default_editor().ok().flatten());
    state.editors.snapshot(saved_default.as_deref())
}

async fn refresh_editors_handler(
    State(state): State<Arc<AppServerState>>,
    connect_info: Result<ConnectInfo<SocketAddr>, ExtensionRejection>,
    headers: HeaderMap,
) -> Result<Json<EditorsSnapshot>, ApiError> {
    require_local_client(&connect_info, &headers)?;
    let editors_mgr = Arc::clone(&state.editors);
    tokio::task::spawn_blocking(move || {
        editors_mgr.refresh();
    })
    .await
    .map_err(|err| ApiError::internal(format!("refresh editors task failed: {err}")))?;

    let snap = build_local_editors_snapshot(&state);
    state.emit_ui_event(ServerUiEvent::EditorsUpdated(snap.clone()));
    let _ = state.ws_tx.send(WsServerMessage::Resync);
    Ok(Json(snap))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetDefaultEditorRequest {
    #[serde(default)]
    editor_id: String,
}

async fn set_default_editor_handler(
    State(state): State<Arc<AppServerState>>,
    connect_info: Result<ConnectInfo<SocketAddr>, ExtensionRejection>,
    headers: HeaderMap,
    payload: Result<Json<SetDefaultEditorRequest>, JsonRejection>,
) -> Result<Json<EditorsSnapshot>, ApiError> {
    require_local_client(&connect_info, &headers)?;
    let (store, body) = parse_json_with_store(&state, payload)?;
    let editor_id = body.editor_id.trim().to_string();
    if !editor_id.is_empty() && state.editors.find(&editor_id).is_none() {
        return Err(ApiError::bad_request(format!(
            "editor '{editor_id}' is not installed or supported"
        )));
    }
    tokio::task::spawn_blocking(move || store.set_default_editor(&editor_id))
        .await
        .map_err(|err| ApiError::internal(format!("set default editor task failed: {err}")))?
        .map_err(|err| ApiError::internal(err.to_string()))?;

    let snap = build_local_editors_snapshot(&state);
    state.emit_ui_event(ServerUiEvent::EditorsUpdated(snap.clone()));
    let _ = state.ws_tx.send(WsServerMessage::Resync);
    Ok(Json(snap))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpenEditorRequest {
    #[serde(default)]
    target_type: String,
    #[serde(default)]
    session_id: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    workspace_path: String,
    #[serde(default)]
    line: Option<usize>,
    #[serde(default)]
    editor_id: String,
}

fn resolve_editor_target_workspace(
    state: &AppServerState,
    session_id: &str,
    workspace_path: &str,
) -> Result<PathBuf, ApiError> {
    let raw_ws = if !session_id.trim().is_empty() {
        let sid = session_id.trim();
        let snap = load_workspace_snapshot_with_store(
            &state.paths,
            state.settings_store.as_deref(),
            now_epoch_ms(),
        )
        .map_err(|err| ApiError::internal(err.to_string()))?;
        let sess = snap
            .sessions
            .into_iter()
            .find(|s| s.id == sid)
            .ok_or_else(|| ApiError::not_found(format!("session '{sid}' not found")))?;
        sess.workspace_path
    } else {
        workspace_path.trim().to_string()
    };

    if raw_ws.trim().is_empty() {
        return Err(ApiError::bad_request(
            "sessionId or workspacePath is required",
        ));
    }

    let resolved = state
        .project_fs
        .validate_import_dir(&raw_ws)
        .map_err(|err| map_project_fs_error(err, None))?;
    ensure_within_live_allowed_roots(&resolved, state.live_allowed_roots().as_deref())?;
    Ok(resolved)
}

async fn open_in_editor_handler(
    State(state): State<Arc<AppServerState>>,
    connect_info: Result<ConnectInfo<SocketAddr>, ExtensionRejection>,
    headers: HeaderMap,
    payload: Result<Json<OpenEditorRequest>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    require_local_client(&connect_info, &headers)?;
    let Json(body) = payload.map_err(|err| ApiError::bad_request(err.body_text()))?;

    let target_type = body.target_type.trim().to_string();
    if target_type != "file" && target_type != "project" {
        return Err(ApiError::bad_request(
            "targetType must be \"file\" or \"project\"",
        ));
    }
    if target_type == "file" && (body.session_id.trim().is_empty() || body.path.trim().is_empty()) {
        return Err(ApiError::bad_request(
            "sessionId and path are required for file target",
        ));
    }
    if target_type == "project"
        && body.session_id.trim().is_empty()
        && body.workspace_path.trim().is_empty()
    {
        return Err(ApiError::bad_request(
            "sessionId or workspacePath is required for project target",
        ));
    }

    let requested_editor = body.editor_id.trim().to_string();
    let editor_id = if !requested_editor.is_empty() {
        if state.editors.find(&requested_editor).is_none() {
            return Err(ApiError::bad_request(format!(
                "editor '{requested_editor}' is not installed or supported"
            )));
        }
        requested_editor
    } else {
        let saved_default = state
            .settings_store
            .as_deref()
            .and_then(|s| s.get_default_editor().ok().flatten());
        let resolved = state
            .editors
            .resolve_default_editor(saved_default.as_deref());
        if resolved.is_empty() {
            return Err(ApiError::bad_request("no supported local editor installed"));
        }
        resolved
    };

    let state_bg = Arc::clone(&state);
    let (info, opened_path) = tokio::task::spawn_blocking(move || {
        let (target_path, is_dir, line) = if target_type == "file" {
            let rel = validate_fast_rel_path(&body.path)?;
            let ws_dir = resolve_editor_target_workspace(&state_bg, &body.session_id, "")?;
            let candidate = ws_dir.join(&rel);
            let canonical = std::fs::canonicalize(&candidate).map_err(|err| {
                if err.kind() == std::io::ErrorKind::NotFound {
                    ApiError::not_found("file not found")
                } else {
                    ApiError::bad_request(err.to_string())
                }
            })?;
            if !canonical.starts_with(&ws_dir) {
                return Err(ApiError::with_code(
                    StatusCode::BAD_REQUEST,
                    "outside_home",
                    "target file is outside session workspace",
                ));
            }
            if state_bg.project_fs.is_sensitive_path(&canonical) {
                return Err(ApiError::with_code(
                    StatusCode::BAD_REQUEST,
                    "sensitive_path",
                    "path is a protected sensitive file",
                ));
            }
            if !canonical.is_file() {
                return Err(ApiError::bad_request("target path is not a regular file"));
            }
            (canonical, false, body.line)
        } else {
            let ws_dir =
                resolve_editor_target_workspace(&state_bg, &body.session_id, &body.workspace_path)?;
            (ws_dir, true, None)
        };

        let opened = state_bg
            .editors
            .open(&editor_id, &target_path, is_dir, line)
            .map_err(|err| match err {
                EditorError::NotFound(_) => ApiError::bad_request(err.to_string()),
                EditorError::LaunchFailed(_) => ApiError::internal(err.to_string()),
            })?;
        Ok::<_, ApiError>((opened, target_path.to_string_lossy().into_owned()))
    })
    .await
    .map_err(|err| ApiError::internal(format!("open editor task failed: {err}")))??;

    Ok(Json(json!({
        "ok": true,
        "editorId": info.id,
        "editorName": info.name,
        "openedPath": opened_path,
    })))
}

async fn open_folder_handler(
    State(state): State<Arc<AppServerState>>,
    connect_info: Result<ConnectInfo<SocketAddr>, ExtensionRejection>,
    headers: HeaderMap,
    payload: Result<Json<OpenEditorRequest>, JsonRejection>,
) -> Result<Json<Value>, ApiError> {
    require_local_client(&connect_info, &headers)?;
    let Json(body) = payload.map_err(|err| ApiError::bad_request(err.body_text()))?;
    if body.session_id.trim().is_empty() && body.workspace_path.trim().is_empty() {
        return Err(ApiError::bad_request(
            "sessionId or workspacePath is required",
        ));
    }

    let state_bg = Arc::clone(&state);
    let opened_path = tokio::task::spawn_blocking(move || {
        let dir =
            resolve_editor_target_workspace(&state_bg, &body.session_id, &body.workspace_path)?;
        state_bg
            .editors
            .open_folder(&dir)
            .map_err(|err| ApiError::internal(err.to_string()))?;
        Ok::<_, ApiError>(dir.to_string_lossy().into_owned())
    })
    .await
    .map_err(|err| ApiError::internal(format!("open folder task failed: {err}")))??;

    Ok(Json(json!({
        "ok": true,
        "openedPath": opened_path,
    })))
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

    #[tokio::test]
    async fn api_error_and_metadata_error_mapping_preserve_legacy_and_coded_shapes() {
        let legacy_resp = ApiError::bad_request("plain error").into_response();
        assert_eq!(legacy_resp.status(), StatusCode::BAD_REQUEST);
        let legacy_bytes = axum::body::to_bytes(legacy_resp.into_body(), 4096)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&legacy_bytes).unwrap(),
            json!({ "error": "plain error" })
        );

        let coded = map_metadata_error(MetadataError::Conflict {
            code: "session_has_queue",
            message: "queued".to_string(),
        });
        assert_eq!(coded.status, StatusCode::CONFLICT);
        let coded_resp = coded.into_response();
        let coded_bytes = axum::body::to_bytes(coded_resp.into_body(), 4096)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&coded_bytes).unwrap(),
            json!({ "error": "queued", "code": "session_has_queue" })
        );

        assert_eq!(
            map_metadata_error(MetadataError::InvalidInput {
                code: "invalid_label",
                message: "bad".to_string(),
            })
            .status,
            StatusCode::BAD_REQUEST
        );
        for code in [
            "invalid_group",
            "session_project_mismatch",
            "invalid_session_parent",
        ] {
            let err = map_metadata_error(MetadataError::InvalidInput {
                code,
                message: "bad".to_string(),
            });
            assert_eq!(err.status, StatusCode::BAD_REQUEST);
            assert_eq!(err.code, Some(code));
        }
        for code in [
            "label_not_found",
            "group_not_found",
            "project_not_found",
            "session_not_found",
        ] {
            let err = map_metadata_error(MetadataError::NotFound {
                code,
                message: "missing".to_string(),
            });
            assert_eq!(err.status, StatusCode::NOT_FOUND);
            assert_eq!(err.code, Some(code));
        }
        let dup_group = map_metadata_error(MetadataError::Conflict {
            code: "duplicate_group",
            message: "dup".to_string(),
        });
        assert_eq!(dup_group.status, StatusCode::CONFLICT);
        assert_eq!(dup_group.code, Some("duplicate_group"));
        assert_eq!(
            map_metadata_error(MetadataError::Core(CoreError::Parse("corrupt".to_string()))).status,
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }

    #[test]
    fn merge_live_sessions_with_overrides_filters_deleted_and_overlays_synthetic_sessions() {
        use agent_desk_core::metadata::SessionProjectOverride;
        use agent_desk_core::models::SessionLifecycleState;
        use agent_desk_core::workspace::TitleOverride;

        let mut live = ServerLiveState::default();
        live.synthetic_sessions.insert(
            "s-synth".to_string(),
            Session {
                id: "s-synth".to_string(),
                title: "Base Synth Title".to_string(),
                workspace_path: "/ws/old".to_string(),
                project_name: "Old".to_string(),
                group_id: "grp-1".to_string(),
                updated_at_ms: 200,
                ..Session::default()
            },
        );
        live.synthetic_sessions.insert(
            "s-synth-child".to_string(),
            Session {
                id: "s-synth-child".to_string(),
                title: "Child Synth".to_string(),
                workspace_path: "/ws/new".to_string(),
                project_name: "New".to_string(),
                updated_at_ms: 250,
                ..Session::default()
            },
        );
        live.synthetic_sessions.insert(
            "s-deleted".to_string(),
            Session {
                id: "s-deleted".to_string(),
                title: "Deleted Synth".to_string(),
                updated_at_ms: 300,
                ..Session::default()
            },
        );

        let mut overrides = StateOverrides::default();
        overrides.deleted_sessions.insert("s-deleted".to_string());
        overrides
            .session_titles
            .insert("s-synth".to_string(), TitleOverride::Cleared);
        overrides
            .session_pins
            .insert("s-synth".to_string(), Some(999));
        overrides
            .session_lifecycles
            .insert("s-synth".to_string(), Some(SessionLifecycleState::OnHold));
        overrides.session_labels.insert(
            "s-synth".to_string(),
            vec!["lbl_keep".to_string(), "lbl_gone".to_string()],
        );
        overrides.session_projects.insert(
            "s-synth".to_string(),
            SessionProjectOverride {
                workspace_path: "/ws/new".to_string(),
                project_name: "New".to_string(),
            },
        );
        overrides
            .session_groups
            .insert("s-synth".to_string(), Some("grp-new".to_string()));
        // Child sessions must lose any group_id during hierarchy normalization and inherit 1-level root parent.
        overrides
            .session_parents
            .insert("s-synth-child".to_string(), Some("s-synth".to_string()));
        overrides
            .session_groups
            .insert("s-synth-child".to_string(), Some("grp-new".to_string()));
        overrides.session_branch_origins.insert(
            "s-synth-child".to_string(),
            SessionBranchOrigin {
                source_session_id: "s-synth".to_string(),
                source_session_title: "Base Synth Title".to_string(),
                source_step_index: 3,
                snapshot_count: 2,
                created_at_ms: 1234,
            },
        );

        let projects = vec![Project {
            id: "p-new".to_string(),
            name: "New".to_string(),
            path: "/ws/new".to_string(),
            ..Project::default()
        }];
        let groups = vec![SessionGroup {
            id: "grp-new".to_string(),
            project_id: "p-new".to_string(),
            name: "Sprint".to_string(),
        }];

        let valid_labels: HashSet<String> = ["lbl_keep".to_string()].into_iter().collect();
        let merged = merge_live_sessions_with_overrides(
            &live,
            vec![Session {
                id: "s-disk".to_string(),
                title: "Disk".to_string(),
                updated_at_ms: 100,
                ..Session::default()
            }],
            &overrides,
            &valid_labels,
            &groups,
            &projects,
        );

        let ids: Vec<&str> = merged.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["s-synth-child", "s-synth", "s-disk"]);
        let synth_child = &merged[0];
        assert_eq!(synth_child.parent_session_id, "s-synth");
        assert!(synth_child.group_id.is_empty());
        assert_eq!(
            synth_child
                .branch_origin
                .as_ref()
                .map(|o| o.source_step_index),
            Some(3)
        );

        let synth = &merged[1];
        assert_eq!(synth.title, "Base Synth Title");
        assert_eq!(synth.pinned_at_ms, Some(999));
        assert_eq!(synth.lifecycle_state, Some(SessionLifecycleState::OnHold));
        assert_eq!(synth.label_ids, vec!["lbl_keep"]);
        assert_eq!(synth.workspace_path, "/ws/new");
        assert_eq!(synth.project_name, "New");
        assert_eq!(synth.group_id, "grp-new");
    }

    #[test]
    fn merge_live_sessions_with_overrides_restores_disk_parent_pointing_to_synthetic_session() {
        let mut live = ServerLiveState::default();
        live.synthetic_sessions.insert(
            "s-synth-root".to_string(),
            Session {
                id: "s-synth-root".to_string(),
                title: "Synth Root".to_string(),
                workspace_path: "/ws/a".to_string(),
                project_name: "ProjA".to_string(),
                updated_at_ms: 300,
                ..Session::default()
            },
        );

        let mut overrides = StateOverrides::default();
        overrides
            .session_parents
            .insert("s-disk".to_string(), Some("s-synth-root".to_string()));
        overrides
            .session_parents
            .insert("s-disk-detached".to_string(), None);

        // Simulate `load_workspace_snapshot_with_store` having cleared `s-disk.parent_session_id`
        // before `s-synth-root` was merged in.
        let disk_sessions = vec![
            Session {
                id: "s-disk".to_string(),
                title: "Disk Child".to_string(),
                workspace_path: "/ws/a".to_string(),
                project_name: "ProjA".to_string(),
                group_id: "grp-a".to_string(),
                parent_session_id: String::new(),
                updated_at_ms: 200,
                ..Session::default()
            },
            Session {
                id: "s-disk-detached".to_string(),
                title: "Disk Detached".to_string(),
                workspace_path: "/ws/a".to_string(),
                project_name: "ProjA".to_string(),
                parent_session_id: String::new(),
                updated_at_ms: 150,
                ..Session::default()
            },
        ];
        let projects = vec![Project {
            id: "p-a".to_string(),
            name: "ProjA".to_string(),
            path: "/ws/a".to_string(),
            ..Project::default()
        }];
        let groups = vec![SessionGroup {
            id: "grp-a".to_string(),
            project_id: "p-a".to_string(),
            name: "Sprint".to_string(),
        }];

        let merged = merge_live_sessions_with_overrides(
            &live,
            disk_sessions,
            &overrides,
            &HashSet::new(),
            &groups,
            &projects,
        );

        let disk_child = merged.iter().find(|s| s.id == "s-disk").unwrap();
        assert_eq!(disk_child.parent_session_id, "s-synth-root");
        assert!(disk_child.group_id.is_empty());

        let disk_detached = merged.iter().find(|s| s.id == "s-disk-detached").unwrap();
        assert!(disk_detached.parent_session_id.is_empty());
    }

    #[test]
    fn clear_deleted_session_auto_approve_handles_absent_present_and_error_best_effort() {
        use std::sync::atomic::{AtomicU64, Ordering};

        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let temp_dir = std::env::temp_dir().join(format!(
            "agent-desk-routes-test-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        let store = SettingsStore::open(temp_dir.join("state.db")).expect("open test state.db");

        let mut initial = AutoApproveConfig::default();
        initial.sessions.insert("s-ok".to_string(), true);
        initial.sessions.insert("   ".to_string(), true);
        let mgr = AutoApproveManager::new(initial);

        // Absent session returns None without mutating config.
        assert_eq!(
            clear_deleted_session_auto_approve(&mgr, &store, "s-missing"),
            None
        );

        // Present valid session clears and persists None for that session.
        let cleared = clear_deleted_session_auto_approve(&mgr, &store, "s-ok")
            .expect("valid session auto-approve entry is cleared");
        assert!(!cleared.sessions.contains_key("s-ok"));

        // Best-effort cleanup swallows errors (e.g., invalid key / persistence failure) and returns None.
        assert_eq!(
            clear_deleted_session_auto_approve(&mgr, &store, "   "),
            None
        );

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn build_permission_push_payload_deep_links_subagent_and_preserves_direct_session() {
        let direct = PendingPermissionInfo {
            id: "hook-perm-1".to_string(),
            session_id: "root-1".to_string(),
            tool_name: "run_command".to_string(),
            summary: "ls".to_string(),
            args_json: "{}".to_string(),
            created_at_ms: 100,
            questions: Vec::new(),
            parent_session_id: None,
            subagent_name: None,
        };
        let direct_push = build_permission_push_payload(&direct);
        assert_eq!(direct_push.title, "⚡ Cần duyệt lệnh");
        assert_eq!(direct_push.url, "/#/session/root-1");
        assert_eq!(direct_push.session_id, "root-1");

        let sub = PendingPermissionInfo {
            id: "hook-perm-2".to_string(),
            session_id: "sub-1".to_string(),
            tool_name: "run_command".to_string(),
            summary: "cargo test".to_string(),
            args_json: "{}".to_string(),
            created_at_ms: 200,
            questions: Vec::new(),
            parent_session_id: Some("root-1".to_string()),
            subagent_name: Some("Code Auditor".to_string()),
        };
        let sub_push = build_permission_push_payload(&sub);
        assert_eq!(sub_push.title, "⚡ Cần duyệt lệnh · Code Auditor");
        assert_eq!(sub_push.url, "/#/session/root-1/subagent/sub-1");
        assert_eq!(sub_push.session_id, "root-1");
    }

    #[test]
    fn build_session_push_payload_formats_rich_done_and_error_copy() {
        let done = build_session_push_payload(
            SessionPushKind::Done,
            "s-42",
            "agent-desk",
            "Fix PWA push",
            Some("Added toast banner and transition poller."),
        );
        assert_eq!(done.title, "✅ Hoàn tất • 📁 agent-desk");
        assert_eq!(
            done.body,
            "Fix PWA push — Added toast banner and transition poller."
        );
        assert_eq!(done.tag, "done-s-42");
        assert_eq!(done.url, "/#/session/s-42");
        assert_eq!(done.kind, "done");
        assert_eq!(done.session_id, "s-42");

        let done_fallback =
            build_session_push_payload(SessionPushKind::Done, "s-empty", "", "", None);
        assert_eq!(done_fallback.title, "✅ Agent đã hoàn tất");
        assert_eq!(done_fallback.body, "Phiên làm việc đã trả lời xong.");

        let err = build_session_push_payload(
            SessionPushKind::Error,
            "s-err",
            "agent-desk",
            "Run deploy",
            Some("command exited with 1"),
        );
        assert_eq!(err.title, "❌ Lỗi • 📁 agent-desk");
        assert_eq!(err.body, "Run deploy — command exited with 1");
        assert_eq!(err.tag, "err-s-err");
        assert_eq!(err.url, "/#/session/s-err");
        assert_eq!(err.kind, "error");
        assert_eq!(err.session_id, "s-err");
    }

    #[test]
    fn messages_response_includes_reply_suggestions_only_on_tail_fetch() {
        let messages = vec![ChatMessage {
            id: "a1".to_string(),
            session_id: "s-1".to_string(),
            step_index: 1,
            role: "assistant".to_string(),
            content: "Should I commit these changes?".to_string(),
            ..ChatMessage::default()
        }];

        let tail_resp = build_messages_response(
            Session::default(),
            messages.clone(),
            false,
            None,
            get_reply_suggestions_for_messages(&messages),
        );
        let tail_json = serde_json::to_value(&tail_resp).expect("serialize tail response");
        assert_eq!(tail_json["replySuggestions"]["category"], "yes_no");
        assert_eq!(
            tail_json["replySuggestions"]["suggestions"][0]["label"],
            "Yes"
        );

        let page_resp =
            build_messages_response(Session::default(), messages, false, Some(10), None);
        let page_json = serde_json::to_value(&page_resp).expect("serialize paginated response");
        assert!(page_json.get("replySuggestions").is_none());
    }
}
