use std::collections::{HashMap, HashSet};
use std::fmt;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, RwLock, mpsc};
use std::thread::{self, JoinHandle};

use agent_desk_core::AppInfo;
use agent_desk_core::acp::{AcpEvent, AgentRuntime, PendingPermissionInfo, ResolvedSubagentParent};
use agent_desk_core::attachments::{
    ATTACHMENT_ORPHAN_MAX_AGE_MS, cleanup_orphan_draft_attachments,
};
use agent_desk_core::auto_approve::{AutoApproveConfig, AutoApproveManager};
use agent_desk_core::automation::{AutomationEngine, AutomationEngineConfig};
use agent_desk_core::coding_agent_quota::{
    CodingAgentQuota, current_time_ms, probe_coding_agent_quotas,
};
use agent_desk_core::coding_agents::{
    AgentDiscoveryStatus, CodingAgentSettings, INTEGRATED_CODING_AGENTS,
};
use agent_desk_core::editors::{
    EditorEnv, EditorFileKind, EditorManager, HostEditorEnv, LaunchCommand,
};
use agent_desk_core::extensions::{
    ExtensionsManager, ExtensionsStore, McpHttpTransport, UnavailableMcpHttpTransport,
};
use agent_desk_core::feature::FeatureManager;
use agent_desk_core::gitforge::{
    DEFAULT_POLL_INTERVAL as GITFORGE_POLL_INTERVAL, GitForgeError, GitForgeHttpTransport,
    GitForgeManager, GitForgeStore, PRReviewDraft, UnavailableGitForgeTransport,
    detect_local_git_remotes,
};
use agent_desk_core::keepawake::KeepAwakeManager;
use agent_desk_core::metadata::ensure_default_labels_seeded;
use agent_desk_core::model_catalog::{
    AgentModelCatalog, load_cached_model_catalog, save_cached_model_catalog,
};
use agent_desk_core::models::{CoreError, EditorsSnapshot, Project, ProjectCloneJob};
use agent_desk_core::network::{
    AccessEndpoint, AccessUrlKind, detect_default_machine_name, discover_access_endpoints,
    merge_tunnel_endpoint,
};
use agent_desk_core::notifications::{
    NewNotificationInput, NotificationListFilter, NotificationPreferences,
    NotificationPreferencesPatch, NotificationRecord,
};
use agent_desk_core::projectfs::{
    CloneManagerConfig, CloneStartRequest, GitCloneRunner, ProjectCloneManager, ProjectFsError,
    ProjectFsService,
};
use agent_desk_core::projects::{resolve_default_workspace_dir, upsert_project};
use agent_desk_core::questions::AskQuestionAnswer;
use agent_desk_core::settings_store::{RemoteServerSettings, SettingsStore};
use agent_desk_core::tunnel::{NgrokTunnelManager, TunnelBackend, TunnelState};
use agent_desk_core::workflow::{
    WorkflowEngine, WorkflowEngineConfig, WorkflowNotifier, WorkflowSessionRunner,
};
use agent_desk_core::workspace::{
    WorkspacePaths, resolve_subagent_parent_with_name, subagent_transcript_path,
};
use agent_desk_core::workspace_files::WorkspaceFileCache;
use tokio::sync::{broadcast, mpsc as tokio_mpsc, watch};

use crate::extensions_bridge::{ReqwestMcpHttpTransport, ServerExtensionsNotifier};
use crate::gitforge_bridge::{ReqwestGitForgeTransport, ServerGitForgeNotifier};
use crate::hook_bridge::{HookBridge, HookDecision};
use crate::live::{ServerLiveState, WsServerMessage};
use crate::ls_poller::{
    LsPermissionHooks, LsPermissionManager, LsPollStats, MIN_LS_POLL_INTERVAL_MS,
    is_external_permission_id,
};
use crate::notifications::{
    ServerNotificationHub, build_permission_notification_input, build_session_notification_input,
};
use crate::pr_review_runner::{
    PRAgentReviewRequest, PrAgentReviewRunner, PrAgentReviewRunnerConfig,
};
use crate::push::{DEFAULT_VAPID_SUBJECT, PushPayload, PushService};
use crate::quota_refresher::{QuotaRefreshCoordinator, spawn_quota_refresh_loop};
use crate::routes::{
    AppServerState, ServerUiEvent, StopSubagentOutcome, build_router,
    cancel_subagent_ls_if_eligible, emit_metadata_resync_parts, emit_ui_event_to,
    finalize_subagent_stop_and_resync, load_merged_snapshot_blocking, now_epoch_ms,
    read_unpoisoned, record_stop_and_deny_subagent_hooks, resolve_hook_permission_in_live,
    stop_session_coordinated_blocking, sweep_pending_permissions_for_auto_approve,
    verify_subagent_ownership_blocking, wait_for_shutdown, write_unpoisoned,
};
use crate::workflow_bridge::{AcpBridgeSync, ServerWorkflowNotifier, ServerWorkflowRunner};
use crate::{AppliedServerSettings, LiveServerSettings, ServerConfig, ServerRuntimeStatus};

const WS_BROADCAST_CAPACITY: usize = 256;

/// Idle duration after which coding agent subprocesses are automatically reaped to free RAM.
pub const IDLE_AGENT_REAP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15 * 60);
/// Interval between automatic idle coding agent subprocess reap checks.
pub const IDLE_AGENT_REAP_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

async fn reap_idle_agents_once(acp: Arc<AgentRuntime>, max_idle: std::time::Duration) -> usize {
    tokio::task::spawn_blocking(move || acp.reap_idle_processes(max_idle))
        .await
        .unwrap_or(0)
}

struct NoopTunnelBackend;

impl TunnelBackend for NoopTunnelBackend {
    fn start(
        &self,
        _port: u16,
        _on_state: Arc<dyn Fn(TunnelState) + Send + Sync>,
    ) -> Result<(), String> {
        Ok(())
    }

    fn stop(&self) {}
}

struct NoopEditorEnv;

impl EditorEnv for NoopEditorEnv {
    fn os_name(&self) -> &str {
        std::env::consts::OS
    }

    fn home_dir(&self) -> Option<std::path::PathBuf> {
        None
    }

    fn look_path(&self, _name: &str) -> Option<std::path::PathBuf> {
        None
    }

    fn stat_kind(&self, _path: &std::path::Path) -> EditorFileKind {
        EditorFileKind::Missing
    }

    fn launch(&self, _cmd: &LaunchCommand) -> Result<(), String> {
        Ok(())
    }
}

/// Handle to a running embedded HTTP/WebSocket server background thread.
pub struct EmbeddedServerHandle {
    status: Mutex<ServerRuntimeStatus>,
    local_url: String,
    local_addr: SocketAddr,
    shutdown_tx: watch::Sender<bool>,
    ws_tx: broadcast::Sender<WsServerMessage>,
    live_settings: Arc<RwLock<LiveServerSettings>>,
    workflow_allowed_roots: Arc<RwLock<Option<Vec<std::path::PathBuf>>>>,
    access_urls: Arc<RwLock<Vec<AccessEndpoint>>>,
    tunnel: Arc<NgrokTunnelManager>,
    ui_event_tx: Arc<Mutex<Vec<mpsc::Sender<ServerUiEvent>>>>,
    acp: Arc<AgentRuntime>,
    auto_approve: Arc<AutoApproveManager>,
    hook_bridge: Arc<HookBridge>,
    ls_permissions: Arc<LsPermissionManager>,
    live: Arc<RwLock<ServerLiveState>>,
    queued_sessions: Arc<RwLock<HashSet<String>>>,
    paths: WorkspacePaths,
    settings_store: Option<Arc<SettingsStore>>,
    workflow_engine: Arc<WorkflowEngine>,
    automation_engine: Arc<AutomationEngine>,
    feature_manager: Option<Arc<FeatureManager>>,
    bridge_sync: Arc<AcpBridgeSync>,
    protected_attachment_ids: Arc<RwLock<HashSet<String>>>,
    composer_protected_attachment_ids: Arc<RwLock<HashSet<String>>>,
    project_fs: Arc<ProjectFsService>,
    project_cloner: Arc<ProjectCloneManager>,
    editors: Arc<EditorManager>,
    git_forge: Option<Arc<GitForgeManager>>,
    pr_review_runner: Option<Arc<PrAgentReviewRunner>>,
    extensions: Option<Arc<ExtensionsManager>>,
    quota_refresher: Arc<QuotaRefreshCoordinator>,
    notifications: Arc<ServerNotificationHub>,
    http_thread: Mutex<Option<JoinHandle<()>>>,
}

impl fmt::Debug for EmbeddedServerHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EmbeddedServerHandle")
            .field("status", &self.status())
            .field("local_addr", &self.local_addr)
            .finish_non_exhaustive()
    }
}

impl EmbeddedServerHandle {
    /// Returns the runtime startup status reported for this server instance.
    pub fn status(&self) -> ServerRuntimeStatus {
        match self.status.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// Returns a snapshot of the active live server settings.
    pub fn live_settings(&self) -> LiveServerSettings {
        read_unpoisoned(&self.live_settings).clone()
    }

    /// Returns the current ngrok tunnel lifecycle state.
    pub fn tunnel_state(&self) -> TunnelState {
        self.tunnel.state()
    }

    /// Starts the ngrok HTTPS tunnel targeting this server's bound port.
    pub fn start_tunnel(&self) -> TunnelState {
        self.tunnel.start(self.local_addr.port())
    }

    /// Stops any active ngrok HTTPS tunnel cleanly.
    pub fn stop_tunnel(&self) -> TunnelState {
        self.tunnel.stop()
    }

    /// Validates, persists, and applies remote server settings live without restarting
    /// the HTTP listener, workflows, automations, or active agent sessions.
    pub fn apply_live_settings(
        &self,
        next: &RemoteServerSettings,
        home_dir: &std::path::Path,
    ) -> Result<AppliedServerSettings, String> {
        let normalized = next.validate_and_normalize(home_dir)?;
        let allowed_roots: Option<Vec<std::path::PathBuf>> = if normalized.allowed_roots.is_empty()
        {
            None
        } else {
            let mut paths = Vec::with_capacity(normalized.allowed_roots.len());
            for raw in &normalized.allowed_roots {
                let path = std::path::PathBuf::from(raw);
                if !path.is_dir() {
                    return Err(format!(
                        "Workspace path does not exist or is not a directory: {raw}"
                    ));
                }
                paths.push(path);
            }
            Some(paths)
        };

        if let Some(store) = self.settings_store.as_deref() {
            store
                .set_remote_server_settings(&normalized)
                .map_err(|err| format!("Failed to save server config: {err}"))?;
        }

        let node_name = if normalized.node_name.is_empty() {
            read_unpoisoned(&self.live_settings).node_name.clone()
        } else {
            normalized.node_name.clone()
        };
        let node_id = agent_desk_core::network::slugify_node_id(&node_name);
        let updated = LiveServerSettings {
            access_token: normalized.access_token.clone(),
            allowed_roots: allowed_roots.clone(),
            node_name,
            node_id: node_id.clone(),
            configured_port: normalized.port,
            auto_start_tunnel: normalized.auto_start_tunnel,
        };
        let auth_enabled = updated
            .access_token
            .as_deref()
            .is_some_and(|t| !t.trim().is_empty());

        *write_unpoisoned(&self.live_settings) = updated.clone();
        *write_unpoisoned(&self.workflow_allowed_roots) = allowed_roots;
        self.workflow_engine.set_node_id(node_id.clone());
        self.automation_engine.set_node_id(node_id);

        let new_status = ServerRuntimeStatus::Running {
            local_url: self.local_url.clone(),
            bind_addr: self.local_addr.to_string(),
            auth_enabled,
        };
        {
            let mut guard = match self.status.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            *guard = new_status.clone();
        }
        emit_ui_event_to(
            &self.ui_event_tx,
            ServerUiEvent::ServerStatusUpdated(new_status),
        );
        let _ = self.ws_tx.send(WsServerMessage::Resync);

        Ok(AppliedServerSettings {
            port_restart_required: normalized.port != self.local_addr.port(),
            settings: updated,
        })
    }

    /// Returns the bound local socket address (including resolved port when bound to `:0`).
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Returns the currently discovered phone/local access URLs for this server.
    pub fn access_urls(&self) -> Vec<AccessEndpoint> {
        read_unpoisoned(&self.access_urls).clone()
    }

    /// Returns the `$HOME`-jailed project filesystem service.
    pub fn project_fs(&self) -> Arc<ProjectFsService> {
        Arc::clone(&self.project_fs)
    }

    /// Returns the asynchronous project Git clone manager.
    pub fn project_cloner(&self) -> Arc<ProjectCloneManager> {
        Arc::clone(&self.project_cloner)
    }

    /// Returns the cached local editor manager.
    pub fn editors_manager(&self) -> Arc<EditorManager> {
        Arc::clone(&self.editors)
    }

    /// Returns active and recently finished Git clone jobs.
    pub fn project_clone_jobs(&self) -> Vec<ProjectCloneJob> {
        self.project_cloner.list_jobs()
    }

    /// Returns the host-local [`EditorsSnapshot`] with persisted default editor resolved.
    pub fn editors_snapshot(&self) -> EditorsSnapshot {
        let saved = self
            .settings_store
            .as_deref()
            .and_then(|s| s.get_default_editor().ok().flatten());
        self.editors.snapshot(saved.as_deref())
    }

    /// Resolves the effective default workspace directory for creating/cloning projects.
    pub fn default_workspace_dir(&self) -> String {
        let allowed_roots = read_unpoisoned(&self.live_settings).allowed_roots.clone();
        resolve_default_workspace_dir(
            self.settings_store.as_deref(),
            allowed_roots.as_deref(),
            self.project_fs.home_dir(),
        )
        .to_string_lossy()
        .into_owned()
    }

    /// Returns the shared [`GitForgeManager`] when `state.db` is available.
    pub fn git_forge(&self) -> Option<Arc<GitForgeManager>> {
        self.git_forge.clone()
    }

    /// Returns the shared [`PrAgentReviewRunner`] when `state.db` is available.
    pub fn pr_review_runner(&self) -> Option<Arc<PrAgentReviewRunner>> {
        self.pr_review_runner.clone()
    }

    /// Starts a read-only AI agent review for PR/MR `(repo_id, number)`.
    pub fn start_pr_agent_review(
        &self,
        repo_id: &str,
        number: i64,
        req: PRAgentReviewRequest,
    ) -> Result<PRReviewDraft, GitForgeError> {
        let runner = self.pr_review_runner.as_ref().ok_or_else(|| {
            GitForgeError::NotSupported("PR agent review is unavailable".to_string())
        })?;
        runner.start_agent_review(repo_id, number, req)
    }

    /// Cancels an active AI agent review for PR/MR `(repo_id, number)`.
    pub fn cancel_pr_agent_review(
        &self,
        repo_id: &str,
        number: i64,
    ) -> Result<PRReviewDraft, GitForgeError> {
        let runner = self.pr_review_runner.as_ref().ok_or_else(|| {
            GitForgeError::NotSupported("PR agent review is unavailable".to_string())
        })?;
        runner.cancel_agent_review(repo_id, number)
    }

    /// Returns the shared [`ExtensionsManager`] when `state.db` is available.
    pub fn extensions(&self) -> Option<Arc<ExtensionsManager>> {
        self.extensions.clone()
    }

    /// Returns the shared [`ServerNotificationHub`] owned by this embedded server instance.
    pub fn notifications(&self) -> Arc<ServerNotificationHub> {
        Arc::clone(&self.notifications)
    }

    /// Lists persisted notifications ordered newest-first matching `filter`.
    pub fn list_notifications(
        &self,
        filter: &NotificationListFilter,
    ) -> Result<Vec<NotificationRecord>, CoreError> {
        self.notifications.list(filter)
    }

    /// Fetches a single persisted notification by ID, if present.
    pub fn get_notification(&self, id: &str) -> Result<Option<NotificationRecord>, CoreError> {
        self.notifications.get(id)
    }

    /// Returns the number of unread notifications currently retained in `state.db`.
    pub fn unread_notification_count(&self) -> Result<usize, CoreError> {
        self.notifications.unread_count()
    }

    /// Marks one notification as read and broadcasts `NotificationsChanged` if modified.
    pub fn mark_notification_read(&self, id: &str) -> Result<bool, CoreError> {
        self.notifications.mark_read(id, now_epoch_ms())
    }

    /// Marks all unread notifications as read and broadcasts `NotificationsChanged` if modified.
    pub fn mark_all_notifications_read(&self) -> Result<usize, CoreError> {
        self.notifications.mark_all_read(now_epoch_ms())
    }

    /// Deletes one notification by ID and broadcasts `NotificationsChanged` if removed.
    pub fn delete_notification(&self, id: &str) -> Result<bool, CoreError> {
        self.notifications.delete(id)
    }

    /// Deletes all stored notifications and broadcasts `NotificationsChanged` if any were removed.
    pub fn clear_notifications(&self) -> Result<usize, CoreError> {
        self.notifications.clear()
    }

    /// Returns cached Tier-1 [`NotificationPreferences`].
    pub fn notification_preferences(&self) -> NotificationPreferences {
        self.notifications.preferences()
    }

    /// Updates and persists Tier-1 [`NotificationPreferences`], broadcasting updates live.
    pub fn update_notification_preferences(
        &self,
        patch: &NotificationPreferencesPatch,
    ) -> Result<NotificationPreferences, CoreError> {
        self.notifications.update_preferences(patch)
    }

    /// Publishes a notification through the unified Tier-1 server hub pipeline.
    pub fn publish_notification(&self, input: NewNotificationInput) -> Option<NotificationRecord> {
        self.notifications.publish(input, now_epoch_ms())
    }

    /// Publishes an `app_update` notification deduplicated under `app-update:<version>`.
    pub fn publish_app_update_notification(
        &self,
        version: &str,
        notes: Option<&str>,
    ) -> Option<NotificationRecord> {
        self.notifications
            .publish_app_update_notification(version, notes, now_epoch_ms())
    }

    /// Starts an asynchronous Git clone job honoring the server's live `allowed_roots`
    /// and resolving saved PAT credentials when `git_account_id` is supplied without an inline token.
    pub fn start_project_clone(
        &self,
        mut req: CloneStartRequest,
    ) -> Result<ProjectCloneJob, ProjectFsError> {
        if req.allowed_roots.is_none() {
            req.allowed_roots = read_unpoisoned(&self.live_settings).allowed_roots.clone();
        }
        let has_inline_token = req
            .token
            .as_deref()
            .map(str::trim)
            .is_some_and(|s| !s.is_empty());
        if !has_inline_token
            && let Some(acc_id) = req
                .git_account_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            if let Some(mgr) = self.git_forge.as_ref() {
                match mgr.get_account_record(acc_id) {
                    Ok(Some(rec)) => {
                        if !rec.token.trim().is_empty() {
                            req.token = Some(rec.token);
                        }
                    }
                    Ok(None) => {
                        return Err(ProjectFsError::NotFound(format!(
                            "Git account '{acc_id}' not found"
                        )));
                    }
                    Err(err) => {
                        return Err(ProjectFsError::GitFailed(err.to_string()));
                    }
                }
            } else {
                return Err(ProjectFsError::GitFailed(
                    "Git integration unavailable".to_string(),
                ));
            }
        }
        self.project_cloner.start_clone(req)
    }

    /// Re-probes installed editors, notifies desktop subscribers, and broadcasts WS resync.
    pub fn refresh_editors(&self) -> EditorsSnapshot {
        self.editors.refresh();
        let snap = self.editors_snapshot();
        emit_ui_event_to(
            &self.ui_event_tx,
            ServerUiEvent::EditorsUpdated(snap.clone()),
        );
        let _ = self.ws_tx.send(WsServerMessage::Resync);
        snap
    }

    /// Persists the default local editor ID (empty clears), notifies UI, and broadcasts resync.
    pub fn set_default_editor(&self, editor_id: &str) -> Result<EditorsSnapshot, String> {
        let clean = editor_id.trim();
        if !clean.is_empty() && self.editors.find(clean).is_none() {
            return Err(format!("Editor '{clean}' is not installed or supported"));
        }
        if let Some(store) = self.settings_store.as_deref() {
            store
                .set_default_editor(clean)
                .map_err(|err| format!("Failed to save default editor: {err}"))?;
        }
        let snap = self.editors_snapshot();
        emit_ui_event_to(
            &self.ui_event_tx,
            ServerUiEvent::EditorsUpdated(snap.clone()),
        );
        let _ = self.ws_tx.send(WsServerMessage::Resync);
        Ok(snap)
    }

    /// Subscribes to out-of-band server UI events over a standard `mpsc::Receiver`.
    ///
    /// If the server has already shut down, returns an immediately disconnected receiver.
    pub fn subscribe_ui_events(&self) -> mpsc::Receiver<ServerUiEvent> {
        let (tx, rx) = mpsc::channel();
        let mut guard = match self.ui_event_tx.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if !*self.shutdown_tx.borrow() {
            guard.push(tx);
        }
        rx
    }

    /// Broadcasts a desktop-initiated Keep-Awake change to all connected WebSocket clients.
    pub fn broadcast_keep_awake(&self, enabled: bool) {
        let _ = self.ws_tx.send(WsServerMessage::KeepAwakeChanged {
            keep_awake: enabled,
        });
    }

    /// Returns the shared [`AutoApproveManager`] coordinator used by this server instance.
    pub fn auto_approve(&self) -> &Arc<AutoApproveManager> {
        &self.auto_approve
    }

    /// Returns the shared [`WorkflowEngine`] owned by this embedded server instance.
    pub fn workflow_engine(&self) -> Arc<WorkflowEngine> {
        Arc::clone(&self.workflow_engine)
    }

    /// Returns the shared [`AutomationEngine`] owned by this embedded server instance.
    pub fn automation_engine(&self) -> Arc<AutomationEngine> {
        Arc::clone(&self.automation_engine)
    }

    /// Returns the shared [`FeatureManager`] when `state.db` is available.
    pub fn feature_manager(&self) -> Option<Arc<FeatureManager>> {
        self.feature_manager.clone()
    }

    /// Resolves a pending hook permission from the desktop UI with optional reason and answers.
    pub fn decide_hook_permission(
        &self,
        perm_id: &str,
        allow: bool,
        reason: Option<String>,
        answers: Option<Vec<AskQuestionAnswer>>,
    ) -> Result<(), String> {
        let mut live = write_unpoisoned(&self.live);
        let Some(info) = self.hook_bridge.decide_with_answers(
            perm_id,
            HookDecision {
                allow,
                reason,
                answers,
            },
        ) else {
            return Err(format!(
                "hook permission '{perm_id}' not found or already resolved"
            ));
        };
        resolve_hook_permission_in_live(
            &mut live,
            &self.ws_tx,
            &self.ui_event_tx,
            perm_id,
            info.session_id,
        );
        Ok(())
    }

    /// Resolves a pending Antigravity LS permission card via targeted RPC.
    pub fn decide_ls_permission(
        &self,
        perm_id: &str,
        allow: bool,
        reason: Option<String>,
        answers: Option<Vec<AskQuestionAnswer>>,
    ) -> Result<(), String> {
        match self.ls_permissions.decide_permission_blocking(
            perm_id,
            allow,
            reason,
            answers,
            &self.paths,
            self.settings_store.as_deref(),
            &self.live,
            &self.ws_tx,
            &self.ui_event_tx,
        ) {
            Ok(true) => Ok(()),
            Ok(false) => Err(format!("'{perm_id}' is not an LS permission")),
            Err(err) => Err(err.to_string()),
        }
    }

    /// Replaces the Language Server inspection/resolution hooks (intended for tests).
    pub fn set_ls_permission_hooks(&self, hooks: LsPermissionHooks) {
        self.ls_permissions.set_hooks(hooks);
    }

    /// Runs one synchronous Antigravity LS permission polling pass (intended for tests).
    pub fn poll_ls_permissions_once(&self) -> LsPollStats {
        self.ls_permissions.poll_once(
            &self.paths,
            self.settings_store.as_deref(),
            &self.live,
            &self.hook_bridge,
            &self.auto_approve,
            &self.ws_tx,
            &self.ui_event_tx,
            Some(self.notifications.as_ref()),
            now_epoch_ms(),
        )
    }

    /// Broadcasts a desktop-initiated Auto-Approve config update to all connected WebSocket clients.
    pub fn broadcast_auto_approve(&self, cfg: AutoApproveConfig) {
        let _ = self
            .ws_tx
            .send(WsServerMessage::AutoApproveChanged { auto_approve: cfg });
    }

    /// Broadcasts a [`WsServerMessage::Resync`] notification to all connected WebSocket clients.
    pub fn broadcast_resync(&self) {
        let _ = self.ws_tx.send(WsServerMessage::Resync);
    }

    /// Replaces the live per-agent model catalog, persists it to `state.db`, and
    /// broadcasts `ModelsCatalogUpdated` to connected WebSocket clients.
    pub fn update_models_catalog(&self, catalog: AgentModelCatalog) {
        let statuses = self.acp.discovery_statuses();
        self.update_models_catalog_with_statuses(catalog, statuses);
    }

    /// Replaces the live per-agent model catalog and discovery statuses, persists
    /// the catalog to `state.db`, and broadcasts `ModelsCatalogUpdated`.
    pub fn update_models_catalog_with_statuses(
        &self,
        catalog: AgentModelCatalog,
        statuses: Vec<AgentDiscoveryStatus>,
    ) {
        self.acp.seed_models_catalog(catalog.clone());
        if let Some(store) = self.settings_store.as_deref()
            && let Err(err) = save_cached_model_catalog(store, &catalog)
        {
            eprintln!("[agent-desk-server] warning: failed to save cached model catalog: {err}");
        }
        let (available_models, default_model_id) = {
            let mut live = write_unpoisoned(&self.live);
            live.apply_models_catalog_with_statuses(catalog.clone(), statuses.clone());
            (live.available_models.clone(), live.default_model_id.clone())
        };
        let _ = self.ws_tx.send(WsServerMessage::ModelsCatalogUpdated {
            models_catalog: catalog,
            agent_discovery_statuses: statuses,
            available_models,
            default_model_id,
        });
    }

    /// Replaces live coding agent settings, persists them to `state.db`, and
    /// broadcasts `CodingAgentSettingsUpdated` to connected WebSocket clients.
    pub fn update_coding_agent_settings(&self, settings: CodingAgentSettings) {
        if let Some(store) = self.settings_store.as_deref()
            && let Err(err) = store.set_coding_agent_settings(&settings)
        {
            eprintln!("[agent-desk-server] warning: failed to save coding agent settings: {err}");
        }
        let mut normalized = settings;
        normalized.normalize();
        let default_model_id = {
            let mut live = write_unpoisoned(&self.live);
            live.apply_coding_agent_settings(normalized.clone());
            live.default_model_id.clone()
        };
        let _ = self
            .ws_tx
            .send(WsServerMessage::CodingAgentSettingsUpdated {
                coding_agent_settings: normalized,
                default_model_id,
            });
    }

    /// Merges updated coding agent quota snapshots into live state and
    /// broadcasts `CodingAgentQuotasUpdated` to connected WebSocket clients.
    pub fn update_coding_agent_quotas(
        &self,
        quotas: std::collections::BTreeMap<String, CodingAgentQuota>,
    ) {
        let all_quotas = {
            let mut live = write_unpoisoned(&self.live);
            for (key, quota) in quotas {
                live.coding_agent_quotas.insert(key, quota);
            }
            live.coding_agent_quotas.clone()
        };
        let _ = self.ws_tx.send(WsServerMessage::CodingAgentQuotasUpdated {
            coding_agent_quotas: all_quotas,
        });
    }

    /// Removes a deleted session from the live in-memory overlay (`synthetic_sessions` and `session_errors`).
    pub fn prune_deleted_session(&self, session_id: &str) {
        let sid = session_id.trim();
        if sid.is_empty() {
            return;
        }
        let mut live = write_unpoisoned(&self.live);
        live.synthetic_sessions.remove(sid);
        live.session_errors.remove(sid);
        live.last_completed_outputs.remove(sid);
        live.last_completed_outputs_raw.remove(sid);
    }

    /// Replaces the tracked set of session IDs that currently have desktop-queued prompts.
    pub fn set_queued_sessions(&self, session_ids: HashSet<String>) {
        let normalized: HashSet<String> = session_ids
            .into_iter()
            .map(|sid| sid.trim().to_string())
            .filter(|sid| !sid.is_empty())
            .collect();
        let mut guard = write_unpoisoned(&self.queued_sessions);
        *guard = normalized;
    }

    /// Returns the shared set of upload attachment IDs protected from the
    /// orphan sweeper while session creation is in flight.
    pub fn protected_attachment_ids(&self) -> Arc<RwLock<HashSet<String>>> {
        Arc::clone(&self.protected_attachment_ids)
    }

    /// Replaces the set of upload attachment IDs referenced by desktop composer
    /// drafts and in-memory queued prompts so the orphan sweeper never deletes
    /// them. Kept separate from `protected_attachment_ids` (in-flight session
    /// creates) so neither side clobbers the other.
    pub fn set_protected_attachment_ids(&self, ids: HashSet<String>) {
        let normalized: HashSet<String> = ids
            .into_iter()
            .map(|id| id.trim().to_string())
            .filter(|id| !id.is_empty())
            .collect();
        let mut guard = write_unpoisoned(&self.composer_protected_attachment_ids);
        *guard = normalized;
    }

    /// Evaluates queued ACP and hook permissions against `cfg` and immediately approves eligible ones.
    pub fn sweep_auto_approve_pending(
        &self,
        cfg: &AutoApproveConfig,
        session_projects: &HashMap<String, String>,
    ) -> usize {
        let base = sweep_pending_permissions_for_auto_approve(
            &self.acp,
            &self.hook_bridge,
            &self.live,
            &self.ws_tx,
            &self.ui_event_tx,
            cfg,
            session_projects,
        );
        let ls = self.ls_permissions.sweep_auto_approve_pending(
            cfg,
            session_projects,
            &self.paths,
            self.settings_store.as_deref(),
            &self.live,
            &self.ws_tx,
            &self.ui_event_tx,
        );
        base.saturating_add(ls)
    }

    /// Returns active optimistic subagent stop guards (within `SUBAGENT_STOP_GUARD_MS`),
    /// pruning expired entries from live server state.
    pub fn active_stopped_subagents(&self) -> HashMap<String, i64> {
        let mut live = write_unpoisoned(&self.live);
        live.active_stopped_subagents(now_epoch_ms())
    }

    /// Coordinated stop for one runtime subagent belonging to `parent_session_id`:
    /// denies hook permissions, cancels ACP session/permissions, calls Antigravity LS best-effort,
    /// records the 8s stop guard, and emits `Resync` / `WorkspaceMetadataChanged`.
    pub fn stop_subagent(
        &self,
        parent_session_id: &str,
        subagent_id: &str,
    ) -> Result<StopSubagentOutcome, String> {
        let parent_id = parent_session_id.trim();
        let sub_id = subagent_id.trim();
        if parent_id.is_empty() {
            return Err("session not found".to_string());
        }
        if subagent_transcript_path(&self.paths, sub_id).is_none() || sub_id.contains('\0') {
            return Err("subagent not found".to_string());
        }

        let (meta, _) = load_merged_snapshot_blocking(
            &self.paths,
            self.settings_store.as_deref(),
            &self.live,
            now_epoch_ms(),
        )
        .map_err(|err| err.to_string())?;
        let parent_session = meta
            .snapshot
            .sessions
            .into_iter()
            .find(|s| s.id == parent_id)
            .ok_or_else(|| "session not found".to_string())?;

        let owned = verify_subagent_ownership_blocking(&self.paths, &parent_session, sub_id)
            .map_err(|err| err.to_string())?;
        if !owned {
            return Err("subagent not found".to_string());
        }

        self.ls_permissions.clear_session_ls_permissions(
            &self.live,
            &self.ws_tx,
            &self.ui_event_tx,
            sub_id,
        );
        record_stop_and_deny_subagent_hooks(
            &self.live,
            &self.hook_bridge,
            &self.ws_tx,
            &self.ui_event_tx,
            sub_id,
            now_epoch_ms(),
        );
        let _ = self.acp.cancel_session(sub_id);

        let (ls_cancelled, warning) =
            cancel_subagent_ls_if_eligible(&parent_session.agent_type, sub_id);

        let sub_owned = sub_id.to_string();
        finalize_subagent_stop_and_resync(
            &self.live,
            &self.ws_tx,
            &self.ui_event_tx,
            std::slice::from_ref(&sub_owned),
            true,
        );

        Ok(StopSubagentOutcome {
            ok: true,
            subagent_id: sub_owned,
            ls_cancelled,
            warning,
        })
    }

    /// Coordinated stop for a parent session: cancels ACP turns/permissions, denies hook permissions
    /// matching `belongs_to_session`, stops active Antigravity subagents without LS-cancelling
    /// the parent session itself, and notifies the workflow engine.
    pub fn stop_session(&self, session_id: &str) -> Result<(), String> {
        let sid = session_id.trim();
        self.ls_permissions.clear_session_ls_permissions(
            &self.live,
            &self.ws_tx,
            &self.ui_event_tx,
            sid,
        );
        stop_session_coordinated_blocking(
            &self.acp,
            &self.hook_bridge,
            &self.live,
            &self.ws_tx,
            &self.ui_event_tx,
            &self.paths,
            self.settings_store.as_deref(),
            session_id,
        )
        .map_err(|err| err.to_string())?;
        self.workflow_engine
            .handle_session_stopped(sid, now_epoch_ms());
        self.automation_engine.handle_session_turn_finished(sid);
        Ok(())
    }

    /// Idempotently signals graceful shutdown to Axum, workflow workers, and all active WebSocket
    /// connections, closes UI event subscribers, and joins the HTTP runtime thread without blocking
    /// on the ACP bridge thread.
    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
        {
            let mut guard = match self.ui_event_tx.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard.clear();
        }
        self.project_cloner.close();
        self.tunnel.stop();
        self.bridge_sync.mark_closed();
        self.quota_refresher.shutdown();
        self.automation_engine.close();
        self.workflow_engine.shutdown();
        let thread_handle = match self.http_thread.lock() {
            Ok(mut guard) => guard.take(),
            Err(poisoned) => poisoned.into_inner().take(),
        };
        if let Some(handle) = thread_handle {
            let _ = handle.join();
        }
    }
}

impl Drop for EmbeddedServerHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Starts the embedded Axum HTTP/WebSocket server using production validation (`port` must be `1..=65535`).
pub fn start_embedded_server(
    config: ServerConfig,
    paths: WorkspacePaths,
    acp: Arc<AgentRuntime>,
    app_info: AppInfo,
    keep_awake: Arc<KeepAwakeManager>,
    settings_store: Option<Arc<SettingsStore>>,
    auto_approve: Arc<AutoApproveManager>,
) -> Result<EmbeddedServerHandle, String> {
    start_inner(
        config,
        paths,
        acp,
        app_info,
        keep_awake,
        settings_store,
        auto_approve,
        false,
        true,
        None,
        None,
        None,
        None,
        None,
    )
}

/// Starts the embedded Axum HTTP/WebSocket server allowing ephemeral port `0` (intended for loopback tests).
///
/// Injects a no-op tunnel backend so tests never spawn a real `ngrok` subprocess.
pub fn start_embedded_server_on_ephemeral_port(
    config: ServerConfig,
    paths: WorkspacePaths,
    acp: Arc<AgentRuntime>,
    app_info: AppInfo,
    keep_awake: Arc<KeepAwakeManager>,
    settings_store: Option<Arc<SettingsStore>>,
    auto_approve: Arc<AutoApproveManager>,
) -> Result<EmbeddedServerHandle, String> {
    start_inner(
        config,
        paths,
        acp,
        app_info,
        keep_awake,
        settings_store,
        auto_approve,
        true,
        false,
        Some(Arc::new(NoopTunnelBackend)),
        Some(Arc::new(NoopEditorEnv)),
        None,
        Some(Arc::new(UnavailableGitForgeTransport)),
        Some(Arc::new(UnavailableMcpHttpTransport)),
    )
}

/// Starts the embedded server on an ephemeral port with a caller-supplied [`TunnelBackend`] (for tests).
#[allow(clippy::too_many_arguments)]
pub fn start_embedded_server_on_ephemeral_port_with_tunnel(
    config: ServerConfig,
    paths: WorkspacePaths,
    acp: Arc<AgentRuntime>,
    app_info: AppInfo,
    keep_awake: Arc<KeepAwakeManager>,
    settings_store: Option<Arc<SettingsStore>>,
    auto_approve: Arc<AutoApproveManager>,
    tunnel_backend: Arc<dyn TunnelBackend>,
) -> Result<EmbeddedServerHandle, String> {
    start_inner(
        config,
        paths,
        acp,
        app_info,
        keep_awake,
        settings_store,
        auto_approve,
        true,
        false,
        Some(tunnel_backend),
        Some(Arc::new(NoopEditorEnv)),
        None,
        Some(Arc::new(UnavailableGitForgeTransport)),
        Some(Arc::new(UnavailableMcpHttpTransport)),
    )
}

/// Starts the embedded server on an ephemeral port with injected mock editor env and git clone runner.
#[allow(clippy::too_many_arguments)]
pub fn start_embedded_server_on_ephemeral_port_for_stage5_test(
    config: ServerConfig,
    paths: WorkspacePaths,
    acp: Arc<AgentRuntime>,
    app_info: AppInfo,
    keep_awake: Arc<KeepAwakeManager>,
    settings_store: Option<Arc<SettingsStore>>,
    auto_approve: Arc<AutoApproveManager>,
    editor_env: Arc<dyn EditorEnv>,
    clone_runner: Arc<dyn GitCloneRunner>,
) -> Result<EmbeddedServerHandle, String> {
    start_inner(
        config,
        paths,
        acp,
        app_info,
        keep_awake,
        settings_store,
        auto_approve,
        true,
        false,
        Some(Arc::new(NoopTunnelBackend)),
        Some(editor_env),
        Some(clone_runner),
        Some(Arc::new(UnavailableGitForgeTransport)),
        Some(Arc::new(UnavailableMcpHttpTransport)),
    )
}

/// Starts the embedded server on an ephemeral port with an injected mock [`GitForgeHttpTransport`]
/// and optional [`GitCloneRunner`] (intended for Stage 5B integration tests).
#[allow(clippy::too_many_arguments)]
pub fn start_embedded_server_on_ephemeral_port_for_gitforge_test(
    config: ServerConfig,
    paths: WorkspacePaths,
    acp: Arc<AgentRuntime>,
    app_info: AppInfo,
    keep_awake: Arc<KeepAwakeManager>,
    settings_store: Option<Arc<SettingsStore>>,
    auto_approve: Arc<AutoApproveManager>,
    gitforge_transport: Arc<dyn GitForgeHttpTransport>,
    clone_runner: Option<Arc<dyn GitCloneRunner>>,
) -> Result<EmbeddedServerHandle, String> {
    start_inner(
        config,
        paths,
        acp,
        app_info,
        keep_awake,
        settings_store,
        auto_approve,
        true,
        false,
        Some(Arc::new(NoopTunnelBackend)),
        Some(Arc::new(NoopEditorEnv)),
        clone_runner,
        Some(gitforge_transport),
        Some(Arc::new(UnavailableMcpHttpTransport)),
    )
}

/// Starts the embedded server on an ephemeral port with an injected mock [`McpHttpTransport`]
/// (intended for Stage 5C integration tests).
#[allow(clippy::too_many_arguments)]
pub fn start_embedded_server_on_ephemeral_port_for_extensions_test(
    config: ServerConfig,
    paths: WorkspacePaths,
    acp: Arc<AgentRuntime>,
    app_info: AppInfo,
    keep_awake: Arc<KeepAwakeManager>,
    settings_store: Option<Arc<SettingsStore>>,
    auto_approve: Arc<AutoApproveManager>,
    mcp_http_transport: Arc<dyn McpHttpTransport>,
) -> Result<EmbeddedServerHandle, String> {
    start_inner(
        config,
        paths,
        acp,
        app_info,
        keep_awake,
        settings_store,
        auto_approve,
        true,
        false,
        Some(Arc::new(NoopTunnelBackend)),
        Some(Arc::new(NoopEditorEnv)),
        None,
        Some(Arc::new(UnavailableGitForgeTransport)),
        Some(mcp_http_transport),
    )
}

#[allow(clippy::too_many_arguments)]
fn start_inner(
    config: ServerConfig,
    paths: WorkspacePaths,
    acp: Arc<AgentRuntime>,
    app_info: AppInfo,
    keep_awake: Arc<KeepAwakeManager>,
    settings_store: Option<Arc<SettingsStore>>,
    auto_approve: Arc<AutoApproveManager>,
    allow_ephemeral_port: bool,
    discover_network: bool,
    tunnel_backend: Option<Arc<dyn TunnelBackend>>,
    editor_env: Option<Arc<dyn EditorEnv>>,
    clone_runner: Option<Arc<dyn GitCloneRunner>>,
    gitforge_transport: Option<Arc<dyn GitForgeHttpTransport>>,
    mcp_http_transport: Option<Arc<dyn McpHttpTransport>>,
) -> Result<EmbeddedServerHandle, String> {
    config.validate_for_bind(allow_ephemeral_port)?;

    let bind_addr_str = config.bind_addr();
    let std_listener = std::net::TcpListener::bind(&bind_addr_str)
        .map_err(|err| format!("failed to bind {bind_addr_str}: {err}"))?;
    std_listener
        .set_nonblocking(true)
        .map_err(|err| format!("failed to configure nonblocking listener: {err}"))?;
    let actual_addr = std_listener
        .local_addr()
        .map_err(|err| format!("failed to resolve bound address: {err}"))?;

    let local_url = config.local_url_for_port(actual_addr.port());
    let status = ServerRuntimeStatus::Running {
        local_url: local_url.clone(),
        bind_addr: actual_addr.to_string(),
        auth_enabled: config.has_auth_token(),
    };

    let resolver_paths = paths.clone();
    acp.set_subagent_resolver(Arc::new(move |conversation_id: &str| {
        resolve_subagent_parent_with_name(&resolver_paths, conversation_id)
            .ok()
            .flatten()
            .map(
                |(parent_session_id, subagent_name)| ResolvedSubagentParent {
                    parent_session_id,
                    subagent_name,
                },
            )
    }));

    let acp_rx = acp.subscribe();
    let (ws_tx, _) = broadcast::channel::<WsServerMessage>(WS_BROADCAST_CAPACITY);
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let live = Arc::new(RwLock::new(ServerLiveState::default()));
    let initial_coding_agent_settings = settings_store
        .as_deref()
        .and_then(|store| store.get_coding_agent_settings().ok())
        .unwrap_or_default();
    if let Some(store) = settings_store.as_ref() {
        acp.attach_settings_store(Arc::clone(store));
        let _ = agent_desk_core::message_order::normalize_loaded_multi_agent_sessions(
            store,
            now_epoch_ms(),
        );
        let cached_catalog = load_cached_model_catalog(store);
        acp.seed_models_catalog(cached_catalog.clone());
        let initial_statuses = acp.discovery_statuses();
        let mut live_guard = write_unpoisoned(&live);
        live_guard.apply_coding_agent_settings(initial_coding_agent_settings.clone());
        live_guard.apply_models_catalog_with_statuses(cached_catalog, initial_statuses);
    } else {
        let initial_statuses = acp.discovery_statuses();
        let mut live_guard = write_unpoisoned(&live);
        live_guard.apply_coding_agent_settings(initial_coding_agent_settings.clone());
        live_guard.agent_discovery_statuses = initial_statuses;
    }
    let fallback_machine_name = if discover_network
        && config
            .node_name
            .as_deref()
            .map(str::trim)
            .is_none_or(str::is_empty)
    {
        Some(detect_default_machine_name())
    } else {
        None
    };
    let initial_live_settings =
        LiveServerSettings::from_config(&config, fallback_machine_name.as_deref());
    let initial_auto_start_tunnel = initial_live_settings.auto_start_tunnel;
    let initial_node_id = initial_live_settings.node_id.clone();
    let initial_allowed_roots = initial_live_settings.allowed_roots.clone();
    let live_settings = Arc::new(RwLock::new(initial_live_settings));
    let workflow_allowed_roots = Arc::new(RwLock::new(initial_allowed_roots));

    let initial_endpoints = vec![AccessEndpoint {
        kind: AccessUrlKind::Local,
        label: "Local".to_string(),
        url: local_url.clone(),
    }];
    let base_access_urls = Arc::new(RwLock::new(initial_endpoints.clone()));
    let access_urls = Arc::new(RwLock::new(initial_endpoints));
    let ui_event_tx: Arc<Mutex<Vec<mpsc::Sender<ServerUiEvent>>>> =
        Arc::new(Mutex::new(Vec::new()));
    let tunnel = Arc::new(match tunnel_backend {
        Some(backend) => NgrokTunnelManager::with_backend(backend),
        None => NgrokTunnelManager::new_default(config.home_dir.clone()),
    });
    {
        let sub_base = Arc::clone(&base_access_urls);
        let sub_access = Arc::clone(&access_urls);
        let sub_ui_tx = Arc::clone(&ui_event_tx);
        let sub_ws_tx = ws_tx.clone();
        let sub_shutdown_rx = shutdown_rx.clone();
        tunnel.subscribe(Arc::new(move |next_state| {
            if *sub_shutdown_rx.borrow() {
                return;
            }
            let tunnel_url = match &next_state {
                TunnelState::Running { public_url } => Some(public_url.as_str()),
                _ => None,
            };
            let merged = merge_tunnel_endpoint(&read_unpoisoned(&sub_base), tunnel_url);
            let urls_changed = {
                let mut guard = write_unpoisoned(&sub_access);
                if *guard != merged {
                    *guard = merged.clone();
                    true
                } else {
                    false
                }
            };
            emit_ui_event_to(&sub_ui_tx, ServerUiEvent::TunnelStateChanged(next_state));
            if urls_changed {
                emit_ui_event_to(&sub_ui_tx, ServerUiEvent::AccessUrlsUpdated(merged.clone()));
                let _ = sub_ws_tx.send(WsServerMessage::AccessUrlsUpdated {
                    access_urls: merged,
                });
            }
        }));
    }

    let allow_loopback_push = allow_ephemeral_port;
    let vapid_subject = std::env::var("AGENT_DESK_VAPID_SUBJECT")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_VAPID_SUBJECT.to_string());
    let push = settings_store
        .as_ref()
        .and_then(|store| {
            PushService::new(Arc::clone(store), vapid_subject, allow_loopback_push).ok()
        })
        .map(Arc::new);
    let initial_remote_intercept = settings_store
        .as_ref()
        .and_then(|store| store.get_remote_intercept().ok())
        .unwrap_or(false);
    if let Some(store) = settings_store.as_ref() {
        let _ = ensure_default_labels_seeded(store, &paths, now_epoch_ms());
    }
    let hook_bridge = Arc::new(HookBridge::new(initial_remote_intercept));
    let queued_sessions = Arc::new(RwLock::new(HashSet::new()));
    let workspace_file_cache = Arc::new(WorkspaceFileCache::new());
    let protected_attachment_ids = Arc::new(RwLock::new(HashSet::new()));
    let composer_protected_attachment_ids = Arc::new(RwLock::new(HashSet::new()));

    let (push_sender, push_rx_opt) = if push.is_some() {
        let (tx, rx) = tokio_mpsc::unbounded_channel::<PushPayload>();
        (Some(tx), Some(rx))
    } else {
        (None, None)
    };
    let notifications = Arc::new(ServerNotificationHub::new(
        settings_store.clone(),
        ws_tx.clone(),
        Arc::clone(&ui_event_tx),
        push_sender,
    ));

    let handle_acp = Arc::clone(&acp);
    let handle_auto_approve = Arc::clone(&auto_approve);
    let handle_hook_bridge = Arc::clone(&hook_bridge);
    let ls_permissions = Arc::new(LsPermissionManager::new());
    let handle_ls_permissions = Arc::clone(&ls_permissions);
    let handle_live = Arc::clone(&live);
    let handle_paths = paths.clone();
    let handle_settings_store = settings_store.clone();
    let bridge_sync = Arc::new(AcpBridgeSync::new());

    let session_runner = Arc::new(ServerWorkflowRunner {
        paths: paths.clone(),
        allowed_roots: Arc::clone(&workflow_allowed_roots),
        home_dir: config.home_dir.clone(),
        settings_store: settings_store.clone(),
        acp: Arc::clone(&acp),
        auto_approve: Arc::clone(&auto_approve),
        hook_bridge: Arc::clone(&hook_bridge),
        live: Arc::clone(&live),
        queued_sessions: Arc::clone(&queued_sessions),
        ws_tx: ws_tx.clone(),
        ui_event_tx: Arc::clone(&ui_event_tx),
        shutdown_rx: shutdown_rx.clone(),
        bridge_sync: Arc::clone(&bridge_sync),
    });
    let engine_notifier = Arc::new(ServerWorkflowNotifier {
        paths: paths.clone(),
        settings_store: settings_store.clone(),
        acp: Arc::clone(&acp),
        auto_approve: Arc::clone(&auto_approve),
        hook_bridge: Arc::clone(&hook_bridge),
        live: Arc::clone(&live),
        ws_tx: ws_tx.clone(),
        ui_event_tx: Arc::clone(&ui_event_tx),
        notifications: Arc::clone(&notifications),
    });
    let wf_session_runner: Arc<dyn WorkflowSessionRunner> = session_runner.clone();
    let wf_notifier: Arc<dyn WorkflowNotifier> = engine_notifier.clone();
    let workflow_engine = Arc::new(WorkflowEngine::new(WorkflowEngineConfig {
        paths: paths.clone(),
        settings_store: settings_store.clone(),
        runner: Some(wf_session_runner),
        notifier: Some(wf_notifier),
        node_id: initial_node_id.clone(),
    }));
    // `FeatureManager::new` registers itself as `workflow_engine`'s `WorkflowTaskHook`.
    let feature_manager: Option<Arc<FeatureManager>> = settings_store.as_ref().map(|store| {
        let on_change_ws_tx = ws_tx.clone();
        let on_change_ui_tx = Arc::clone(&ui_event_tx);
        let on_change: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            emit_metadata_resync_parts(&on_change_ws_tx, &on_change_ui_tx);
        });
        let fm = FeatureManager::new(
            Arc::clone(store),
            Arc::clone(&workflow_engine),
            Some(on_change),
        );
        fm.set_brainstorm_launcher(session_runner.clone());
        fm
    });
    let handle_feature_manager = feature_manager.clone();
    let mut automation_cfg = AutomationEngineConfig::new(paths.clone());
    automation_cfg.node_id = initial_node_id;
    automation_cfg.settings_store = settings_store.clone();
    automation_cfg.runner = Some(session_runner);
    automation_cfg.workflow = Some(workflow_engine.clone());
    automation_cfg.notifier = Some(engine_notifier);
    let automation_engine = Arc::new(AutomationEngine::new(automation_cfg));
    let engine_for_provider = Arc::clone(&workflow_engine);
    let automation_for_provider = Arc::clone(&automation_engine);
    auto_approve.set_dynamic_session_provider(Arc::new(move || {
        let mut sessions = engine_for_provider.auto_approve_session_snapshot();
        sessions.extend(automation_for_provider.transient_auto_approve_sessions());
        sessions
    }));
    workflow_engine.reconcile_on_startup();
    if let Some(ref fm) = feature_manager {
        fm.reconcile_on_startup(now_epoch_ms());
    }
    automation_engine.reconcile_on_startup();
    automation_engine.start();

    let enable_ls_poll = config.enable_ls_permission_poller;
    let ls_poll_interval =
        std::time::Duration::from_millis(config.ls_poll_interval_ms.max(MIN_LS_POLL_INTERVAL_MS));

    let effective_home = config
        .home_dir
        .clone()
        .or_else(|| std::env::var_os("HOME").map(std::path::PathBuf::from))
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let project_fs = Arc::new(ProjectFsService::new(effective_home));
    let editors = Arc::new(EditorManager::new(
        editor_env.unwrap_or_else(|| Arc::new(HostEditorEnv)),
    ));
    let clone_complete_store = settings_store.clone();
    let clone_complete_paths = paths.clone();
    let clone_complete_live_settings = Arc::clone(&live_settings);
    let clone_complete_ws_tx = ws_tx.clone();
    let clone_complete_ui_tx = Arc::clone(&ui_event_tx);
    let clone_change_ws_tx = ws_tx.clone();
    let clone_change_ui_tx = Arc::clone(&ui_event_tx);
    let clone_change_shutdown = shutdown_rx.clone();
    let project_cloner = Arc::new(ProjectCloneManager::new(CloneManagerConfig {
        fs: Arc::clone(&project_fs),
        runner: clone_runner,
        timeout: None,
        on_complete: Some(Arc::new(move |job| {
            let store = clone_complete_store
                .as_deref()
                .ok_or_else(|| "metadata store unavailable".to_string())?;
            let node_id = read_unpoisoned(&clone_complete_live_settings)
                .node_id
                .clone();
            let folder_name = std::path::Path::new(&job.target_path)
                .file_name()
                .and_then(|n| n.to_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("project")
                .to_string();
            let proj = upsert_project(
                store,
                &clone_complete_paths,
                Project {
                    name: folder_name,
                    path: job.target_path.clone(),
                    node_id,
                    source: job.provider.clone(),
                    git_account_id: job.git_account_id.clone(),
                    remote_full_name: job.remote_full_name.clone(),
                    ..Project::default()
                },
                now_epoch_ms(),
            )
            .map_err(|err| err.to_string())?;
            emit_metadata_resync_parts(&clone_complete_ws_tx, &clone_complete_ui_tx);
            Ok(proj)
        })),
        on_change: Some(Arc::new(move |jobs| {
            if *clone_change_shutdown.borrow() {
                return;
            }
            let _ = clone_change_ws_tx.send(WsServerMessage::ProjectCloneJobsUpdated {
                project_clone_jobs: jobs.clone(),
            });
            emit_ui_event_to(
                &clone_change_ui_tx,
                ServerUiEvent::ProjectCloneJobsUpdated(jobs),
            );
        })),
    }));

    let git_forge: Option<Arc<GitForgeManager>> = settings_store.as_ref().map(|store| {
        let gf_store = GitForgeStore::new(paths.hub_db.clone(), Arc::clone(store));
        let transport: Arc<dyn GitForgeHttpTransport> = match gitforge_transport {
            Some(custom) => custom,
            None => match ReqwestGitForgeTransport::new() {
                Ok(rt) => Arc::new(rt),
                Err(err) => {
                    eprintln!("[agent-desk-server] warning: {err}");
                    Arc::new(UnavailableGitForgeTransport)
                }
            },
        };
        let notifier = Arc::new(ServerGitForgeNotifier {
            ws_tx: ws_tx.clone(),
            ui_event_tx: Arc::clone(&ui_event_tx),
            notifications: Arc::clone(&notifications),
        });
        let local_paths = paths.clone();
        let local_store = Some(Arc::clone(store));
        let local_live = Arc::clone(&live);
        let local_remotes = Arc::new(move || {
            let Ok((meta, _)) = load_merged_snapshot_blocking(
                &local_paths,
                local_store.as_deref(),
                &local_live,
                now_epoch_ms(),
            ) else {
                return Vec::new();
            };
            let pairs: Vec<(String, String)> = meta
                .snapshot
                .projects
                .into_iter()
                .map(|p| (p.name, p.path))
                .collect();
            detect_local_git_remotes(&pairs)
        });
        Arc::new(GitForgeManager::new(
            gf_store,
            transport,
            notifier,
            Some(local_remotes),
        ))
    });
    let handle_git_forge = git_forge.clone();
    let poll_git_forge = git_forge.clone();
    let pr_review_runner: Option<Arc<PrAgentReviewRunner>> = git_forge.as_ref().map(|gf| {
        Arc::new(PrAgentReviewRunner::new(PrAgentReviewRunnerConfig {
            git_forge: Arc::clone(gf),
            acp: Arc::clone(&acp),
            live: Arc::clone(&live),
            paths: paths.clone(),
            settings_store: settings_store.clone(),
            hook_bridge: Arc::clone(&hook_bridge),
            ws_tx: ws_tx.clone(),
            ui_event_tx: Arc::clone(&ui_event_tx),
            shutdown_rx: shutdown_rx.clone(),
        }))
    });
    let handle_pr_review_runner = pr_review_runner.clone();
    let sweep_pr_review_runner = pr_review_runner.clone();

    let extensions: Option<Arc<ExtensionsManager>> = settings_store.as_ref().map(|store| {
        let ext_store = ExtensionsStore::new(paths.hub_db.clone(), Arc::clone(store));
        let ext_home = config
            .home_dir
            .clone()
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        let http_transport: Arc<dyn McpHttpTransport> = match mcp_http_transport {
            Some(custom) => custom,
            None => match ReqwestMcpHttpTransport::new() {
                Ok(rt) => Arc::new(rt),
                Err(err) => {
                    eprintln!("[agent-desk-server] warning: {err}");
                    Arc::new(UnavailableMcpHttpTransport)
                }
            },
        };
        let notifier = Arc::new(ServerExtensionsNotifier {
            ws_tx: ws_tx.clone(),
            ui_event_tx: Arc::clone(&ui_event_tx),
        });
        let p_paths = paths.clone();
        let p_store = Some(Arc::clone(store));
        let p_live = Arc::clone(&live);
        let projects_provider = Arc::new(move || {
            load_merged_snapshot_blocking(&p_paths, p_store.as_deref(), &p_live, now_epoch_ms())
                .map(|(meta, _)| meta.snapshot.projects)
                .unwrap_or_default()
        });
        let roots_live = Arc::clone(&live_settings);
        let roots_provider = Arc::new(move || {
            read_unpoisoned(&roots_live)
                .allowed_roots
                .clone()
                .unwrap_or_default()
        });
        Arc::new(ExtensionsManager::new(
            ext_store,
            ext_home,
            projects_provider,
            roots_provider,
            Some(http_transport),
            Some(notifier),
        ))
    });
    let handle_extensions = extensions.clone();

    let quota_refresher = Arc::new(QuotaRefreshCoordinator::with_defaults());
    let state = Arc::new(AppServerState {
        config,
        live_settings: Arc::clone(&live_settings),
        paths: paths.clone(),
        acp,
        app_info,
        live: Arc::clone(&live),
        ws_tx: ws_tx.clone(),
        shutdown_rx: shutdown_rx.clone(),
        keep_awake,
        settings_store,
        access_urls: Arc::clone(&access_urls),
        ui_event_tx: Arc::clone(&ui_event_tx),
        push: push.clone(),
        hook_bridge: Arc::clone(&hook_bridge),
        auto_approve: Arc::clone(&auto_approve),
        queued_sessions: Arc::clone(&queued_sessions),
        workflow_engine: Some(Arc::clone(&workflow_engine)),
        automation_engine: Some(Arc::clone(&automation_engine)),
        feature_manager,
        workspace_file_cache,
        protected_attachment_ids: Arc::clone(&protected_attachment_ids),
        ls_permissions: Arc::clone(&ls_permissions),
        project_fs: Arc::clone(&project_fs),
        project_cloner: Arc::clone(&project_cloner),
        editors: Arc::clone(&editors),
        git_forge,
        pr_review_runner,
        extensions,
        notifications: Arc::clone(&notifications),
    });

    if discover_network {
        let startup_refresh_state = Arc::clone(&state);
        let _ = thread::Builder::new()
            .name("agent-desk-startup-model-refresh".to_string())
            .spawn(move || {
                if *startup_refresh_state.shutdown_rx.borrow() {
                    return;
                }
                let enabled: HashSet<_> = {
                    let live = read_unpoisoned(&startup_refresh_state.live);
                    INTEGRATED_CODING_AGENTS
                        .iter()
                        .filter(|agent| live.coding_agent_settings.is_enabled(agent))
                        .cloned()
                        .collect()
                };
                let probe_workspace = startup_refresh_state
                    .settings_store
                    .as_deref()
                    .and_then(|s| s.get_default_workspace_dir().ok().flatten())
                    .or_else(|| {
                        startup_refresh_state
                            .config
                            .home_dir
                            .as_ref()
                            .map(|p| p.to_string_lossy().into_owned())
                    });
                let result = startup_refresh_state.acp.refresh_models_with_options(
                    probe_workspace.as_deref(),
                    None,
                    Some(&enabled),
                );
                if *startup_refresh_state.shutdown_rx.borrow() {
                    return;
                }
                if let Some(store) = startup_refresh_state.settings_store.as_deref()
                    && let Err(err) = save_cached_model_catalog(store, &result.catalog)
                {
                    eprintln!(
                        "[agent-desk-server] warning: failed to save startup model catalog: {err}"
                    );
                }
                let (available_models, default_model_id) = {
                    let mut live = write_unpoisoned(&startup_refresh_state.live);
                    live.apply_models_catalog_with_statuses(
                        result.catalog.clone(),
                        result.statuses.clone(),
                    );
                    (live.available_models.clone(), live.default_model_id.clone())
                };
                let _ = startup_refresh_state
                    .ws_tx
                    .send(WsServerMessage::ModelsCatalogUpdated {
                        models_catalog: result.catalog.clone(),
                        agent_discovery_statuses: result.statuses.clone(),
                        available_models,
                        default_model_id,
                    });
                startup_refresh_state.emit_ui_event(ServerUiEvent::ModelsCatalogUpdated {
                    catalog: result.catalog,
                    statuses: result.statuses,
                });
            });

        if let Some(ref fm) = state.feature_manager
            && let Some(ref store) = state.settings_store
        {
            let avail_state = Arc::downgrade(&state);
            let avail_store = Arc::clone(store);
            fm.set_agent_availability_provider(Arc::new(move || {
                let settings = avail_store.get_coding_agent_settings().unwrap_or_default();
                let quotas = avail_state
                    .upgrade()
                    .map(|s| read_unpoisoned(&s.live).coding_agent_quotas.clone())
                    .unwrap_or_default();
                agent_desk_core::coding_agents::INTEGRATED_CODING_AGENTS
                    .iter()
                    .filter(|agent| settings.is_enabled(agent))
                    .map(|agent| {
                        let remaining = quotas.get(agent.as_str()).and_then(
                            agent_desk_core::coding_agent_quota::quota_min_remaining_fraction,
                        );
                        agent_desk_core::feature::AgentAvailability::from_quota(
                            agent.clone(),
                            remaining,
                        )
                    })
                    .collect()
            }));
        }

        let quota_loop_state = Arc::clone(&state);
        if let Err(err) = spawn_quota_refresh_loop(Arc::clone(&quota_refresher), move || {
            if *quota_loop_state.shutdown_rx.borrow() {
                return;
            }
            let path_env = std::env::var_os("PATH");
            let probed = probe_coding_agent_quotas(
                quota_loop_state.config.home_dir.as_deref(),
                path_env.as_deref(),
                None,
                current_time_ms(),
            );
            if *quota_loop_state.shutdown_rx.borrow() || probed.is_empty() {
                return;
            }
            let all_quotas = {
                let mut live = write_unpoisoned(&quota_loop_state.live);
                for (key, quota) in probed {
                    live.coding_agent_quotas.insert(key, quota);
                }
                live.coding_agent_quotas.clone()
            };
            let _ = quota_loop_state
                .ws_tx
                .send(WsServerMessage::CodingAgentQuotasUpdated {
                    coding_agent_quotas: all_quotas.clone(),
                });
            quota_loop_state.emit_ui_event(ServerUiEvent::CodingAgentQuotasUpdated(all_quotas));
        }) {
            eprintln!("[agent-desk-server] warning: {err}");
        }
    }

    let bridge_live = Arc::clone(&live);
    let bridge_ws_tx = ws_tx.clone();
    let bridge_ui_event_tx = Arc::clone(&ui_event_tx);
    let bridge_shutdown_rx = shutdown_rx.clone();
    let bridge_notifications = Arc::clone(&notifications);
    let bridge_queued_sessions = Arc::clone(&queued_sessions);
    let bridge_workflow_engine = Arc::clone(&workflow_engine);
    let bridge_automation_engine = Arc::clone(&automation_engine);
    let bridge_sync_thread = Arc::clone(&bridge_sync);
    let bridge_settings_store = handle_settings_store.clone();
    let bridge_quota_refresher = Arc::clone(&quota_refresher);
    thread::Builder::new()
        .name("agent-desk-acp-bridge".to_string())
        .spawn(move || {
            while let Ok(event) = acp_rx.recv() {
                if *bridge_shutdown_rx.borrow() {
                    break;
                }
                let is_turn_completed = matches!(event, AcpEvent::TurnCompleted { .. });
                let now_ms = now_epoch_ms();
                handle_acp_bridge_event(
                    &bridge_live,
                    &bridge_ws_tx,
                    &bridge_ui_event_tx,
                    Some(&bridge_notifications),
                    Some(&bridge_queued_sessions),
                    Some(&bridge_workflow_engine),
                    Some(&bridge_automation_engine),
                    Some(&bridge_sync_thread),
                    bridge_settings_store.as_deref(),
                    event,
                    now_ms,
                );
                if is_turn_completed {
                    bridge_quota_refresher.request_refresh();
                }
            }
            bridge_sync_thread.mark_closed();
        })
        .map_err(|err| format!("failed to spawn agent-desk-acp-bridge thread: {err}"))?;

    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);
    let mut serve_shutdown_rx = shutdown_rx.clone();
    let mut push_shutdown_rx = shutdown_rx.clone();
    let mut sweep_shutdown_rx = shutdown_rx.clone();
    let mut ls_poll_shutdown_rx = shutdown_rx.clone();
    let mut gitforge_poll_shutdown_rx = shutdown_rx.clone();
    let mut reap_shutdown_rx = shutdown_rx.clone();
    let reap_acp = Arc::clone(&handle_acp);
    let ls_poll_paths = paths.clone();
    let ls_poll_store = handle_settings_store.clone();
    let ls_poll_live = Arc::clone(&live);
    let ls_poll_hooks = Arc::clone(&hook_bridge);
    let ls_poll_auto_approve = Arc::clone(&auto_approve);
    let ls_poll_ws_tx = ws_tx.clone();
    let ls_poll_ui_tx = Arc::clone(&ui_event_tx);
    let ls_poll_notifications = Arc::clone(&notifications);
    let ls_poll_mgr = Arc::clone(&ls_permissions);
    let sweep_store = handle_settings_store.clone();
    let sweep_protected_ids = Arc::clone(&protected_attachment_ids);
    let sweep_composer_protected_ids = Arc::clone(&composer_protected_attachment_ids);
    let http_thread = match thread::Builder::new()
        .name("agent-desk-http".to_string())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(err) => {
                    let _ = ready_tx.send(Err(format!("failed to build tokio runtime: {err}")));
                    return;
                }
            };

            runtime.block_on(async move {
                let tokio_listener = match tokio::net::TcpListener::from_std(std_listener) {
                    Ok(listener) => listener,
                    Err(err) => {
                        let _ = ready_tx.send(Err(format!(
                            "failed to convert listener into tokio listener: {err}"
                        )));
                        return;
                    }
                };

                let push_worker =
                    if let (Some(push_service), Some(mut push_rx)) = (push, push_rx_opt) {
                        Some(tokio::spawn(async move {
                            loop {
                                let next_payload = tokio::select! {
                                    biased;
                                    _ = wait_for_shutdown(&mut push_shutdown_rx) => break,
                                    maybe_payload = push_rx.recv() => maybe_payload,
                                };
                                let Some(payload) = next_payload else {
                                    break;
                                };
                                tokio::select! {
                                    biased;
                                    _ = wait_for_shutdown(&mut push_shutdown_rx) => break,
                                    _ = push_service.send_all(payload, false) => {}
                                }
                            }
                        }))
                    } else {
                        None
                    };

                // Orphan draft-attachment sweeper: one startup pass (matching
                // the Go reference, which sweeps at server start) followed by
                // a periodic pass every 6h.
                if let Some(sweep_store) = sweep_store {
                    // Startup sweep: best-effort, bounded by the SQLite busy
                    // timeout; runs before the router starts serving.
                    sweep_orphan_draft_attachments(
                        Arc::clone(&sweep_store),
                        Arc::clone(&sweep_protected_ids),
                        Arc::clone(&sweep_composer_protected_ids),
                        "startup",
                    )
                    .await;
                    let periodic_store = sweep_store;
                    let periodic_protected = Arc::clone(&sweep_protected_ids);
                    let periodic_composer_protected = Arc::clone(&sweep_composer_protected_ids);
                    tokio::spawn(async move {
                        const SWEEP_INTERVAL: std::time::Duration =
                            std::time::Duration::from_secs(6 * 60 * 60);
                        loop {
                            tokio::select! {
                                _ = tokio::time::sleep(SWEEP_INTERVAL) => {}
                                _ = wait_for_shutdown(&mut sweep_shutdown_rx) => break,
                            }
                            sweep_orphan_draft_attachments(
                                Arc::clone(&periodic_store),
                                Arc::clone(&periodic_protected),
                                Arc::clone(&periodic_composer_protected),
                                "periodic",
                            )
                            .await;
                        }
                    });
                }

                // Periodic idle coding-agent subprocess reaper.
                tokio::spawn(async move {
                    loop {
                        tokio::select! {
                            _ = tokio::time::sleep(IDLE_AGENT_REAP_INTERVAL) => {}
                            _ = wait_for_shutdown(&mut reap_shutdown_rx) => break,
                        }
                        let _ = reap_idle_agents_once(
                            Arc::clone(&reap_acp),
                            IDLE_AGENT_REAP_TIMEOUT,
                        )
                        .await;
                    }
                });

                let ls_poll_worker = if enable_ls_poll {
                    Some(tokio::spawn(async move {
                        loop {
                            let mgr = Arc::clone(&ls_poll_mgr);
                            let paths_bg = ls_poll_paths.clone();
                            let store_bg = ls_poll_store.clone();
                            let live_bg = Arc::clone(&ls_poll_live);
                            let hooks_bg = Arc::clone(&ls_poll_hooks);
                            let aa_bg = Arc::clone(&ls_poll_auto_approve);
                            let ws_bg = ls_poll_ws_tx.clone();
                            let ui_bg = Arc::clone(&ls_poll_ui_tx);
                            let notif_bg = Arc::clone(&ls_poll_notifications);
                            let _ = tokio::task::spawn_blocking(move || {
                                mgr.poll_once(
                                    &paths_bg,
                                    store_bg.as_deref(),
                                    &live_bg,
                                    &hooks_bg,
                                    &aa_bg,
                                    &ws_bg,
                                    &ui_bg,
                                    Some(notif_bg.as_ref()),
                                    now_epoch_ms(),
                                );
                            })
                            .await;
                            tokio::select! {
                                _ = tokio::time::sleep(ls_poll_interval) => {}
                                _ = wait_for_shutdown(&mut ls_poll_shutdown_rx) => break,
                            }
                        }
                    }))
                } else {
                    None
                };

                let gitforge_poll_worker = if discover_network && let Some(gf_mgr) = poll_git_forge
                {
                    Some(tokio::spawn(async move {
                        loop {
                            let mgr = Arc::clone(&gf_mgr);
                            let _ = tokio::task::spawn_blocking(move || {
                                if !mgr.list_watched_repos().is_empty() {
                                    mgr.poll_all(false);
                                }
                            })
                            .await;
                            tokio::select! {
                                _ = tokio::time::sleep(GITFORGE_POLL_INTERVAL) => {}
                                _ = wait_for_shutdown(&mut gitforge_poll_shutdown_rx) => break,
                            }
                        }
                    }))
                } else {
                    None
                };

                let router = build_router(state);
                let _ = ready_tx.send(Ok(()));

                let _ = axum::serve(
                    tokio_listener,
                    router.into_make_service_with_connect_info::<SocketAddr>(),
                )
                .with_graceful_shutdown(async move {
                    wait_for_shutdown(&mut serve_shutdown_rx).await;
                })
                .await;

                if let Some(worker) = gitforge_poll_worker {
                    worker.abort();
                }
                if let Some(worker) = ls_poll_worker {
                    worker.abort();
                }
                if let Some(worker) = push_worker {
                    worker.abort();
                }
            });
        }) {
        Ok(handle) => handle,
        Err(err) => {
            let _ = shutdown_tx.send(true);
            project_cloner.close();
            bridge_sync.mark_closed();
            automation_engine.close();
            workflow_engine.shutdown();
            return Err(format!("failed to spawn agent-desk-http thread: {err}"));
        }
    };

    match ready_rx.recv() {
        Ok(Ok(())) => {
            if let Some(runner) = sweep_pr_review_runner {
                let sweep_shutdown = shutdown_rx.clone();
                let _ = thread::Builder::new()
                    .name("agent-desk-pr-review-sweep".to_string())
                    .spawn(move || {
                        if *sweep_shutdown.borrow() {
                            return;
                        }
                        let report = runner.run_startup_sweep();
                        if report.swept_worktrees > 0 || report.marked_failed_drafts > 0 {
                            eprintln!(
                                "[agent-desk-server] PR review startup sweep removed {} worktree(s) and marked {} interrupted draft(s) failed",
                                report.swept_worktrees, report.marked_failed_drafts
                            );
                        }
                    });
            }

            if discover_network {
                let discover_port = actual_addr.port();
                let discover_base = Arc::clone(&base_access_urls);
                let discover_urls = Arc::clone(&access_urls);
                let discover_tunnel = Arc::clone(&tunnel);
                let discover_ui_tx = Arc::clone(&ui_event_tx);
                let discover_ws_tx = ws_tx.clone();
                let discover_shutdown_rx = shutdown_rx;
                let _ = thread::Builder::new()
                    .name("agent-desk-net-discover".to_string())
                    .spawn(move || {
                        if *discover_shutdown_rx.borrow() {
                            return;
                        }
                        let base = discover_access_endpoints(discover_port);
                        if *discover_shutdown_rx.borrow() {
                            return;
                        }
                        *write_unpoisoned(&discover_base) = base.clone();
                        let tunnel_state = discover_tunnel.state();
                        let tunnel_url = match &tunnel_state {
                            TunnelState::Running { public_url } => Some(public_url.as_str()),
                            _ => None,
                        };
                        let merged = merge_tunnel_endpoint(&base, tunnel_url);
                        *write_unpoisoned(&discover_urls) = merged.clone();
                        emit_ui_event_to(
                            &discover_ui_tx,
                            ServerUiEvent::AccessUrlsUpdated(merged.clone()),
                        );
                        let _ = discover_ws_tx.send(WsServerMessage::AccessUrlsUpdated {
                            access_urls: merged,
                        });
                    });

                if initial_auto_start_tunnel {
                    let autostart_tunnel = Arc::clone(&tunnel);
                    let autostart_port = actual_addr.port();
                    let _ = thread::Builder::new()
                        .name("agent-desk-tunnel-autostart".to_string())
                        .spawn(move || {
                            let _ = autostart_tunnel.start(autostart_port);
                        });
                }
            }

            Ok(EmbeddedServerHandle {
                status: Mutex::new(status),
                local_url,
                local_addr: actual_addr,
                shutdown_tx,
                ws_tx,
                live_settings,
                workflow_allowed_roots,
                access_urls,
                tunnel,
                ui_event_tx,
                acp: handle_acp,
                auto_approve: handle_auto_approve,
                hook_bridge: handle_hook_bridge,
                ls_permissions: handle_ls_permissions,
                live: handle_live,
                queued_sessions,
                paths: handle_paths,
                settings_store: handle_settings_store,
                workflow_engine,
                automation_engine,
                feature_manager: handle_feature_manager,
                bridge_sync,
                protected_attachment_ids,
                composer_protected_attachment_ids,
                project_fs,
                project_cloner,
                editors,
                git_forge: handle_git_forge,
                pr_review_runner: handle_pr_review_runner,
                extensions: handle_extensions,
                quota_refresher,
                notifications,
                http_thread: Mutex::new(Some(http_thread)),
            })
        }
        Ok(Err(err)) => {
            let _ = shutdown_tx.send(true);
            project_cloner.close();
            bridge_sync.mark_closed();
            quota_refresher.shutdown();
            automation_engine.close();
            workflow_engine.shutdown();
            let _ = http_thread.join();
            Err(err)
        }
        Err(_) => {
            let _ = shutdown_tx.send(true);
            quota_refresher.shutdown();
            project_cloner.close();
            bridge_sync.mark_closed();
            automation_engine.close();
            workflow_engine.shutdown();
            let _ = http_thread.join();
            Err("embedded HTTP server thread exited before becoming ready".to_string())
        }
    }
}

/// Runs one orphan draft-attachment sweep pass on the blocking pool.
/// Best-effort: errors are logged and never propagate to the caller.
async fn sweep_orphan_draft_attachments(
    store: Arc<SettingsStore>,
    protected_ids: Arc<RwLock<HashSet<String>>>,
    composer_protected_ids: Arc<RwLock<HashSet<String>>>,
    phase: &'static str,
) {
    // Union of in-flight session-create protections and desktop composer/queue
    // draft protections; both sets are read fresh at sweep time.
    let mut protected = read_unpoisoned(&protected_ids).clone();
    protected.extend(read_unpoisoned(&composer_protected_ids).iter().cloned());
    let sweep_result = tokio::task::spawn_blocking(move || {
        cleanup_orphan_draft_attachments(
            &store,
            ATTACHMENT_ORPHAN_MAX_AGE_MS,
            now_epoch_ms(),
            &protected,
        )
    })
    .await;
    match sweep_result {
        Ok(Ok(removed)) if removed > 0 => {
            eprintln!("[agent-desk-server] {phase} orphan sweep removed {removed} attachment(s)");
        }
        Ok(Err(err)) => {
            eprintln!("[agent-desk-server] warning: {phase} orphan attachment sweep failed: {err}");
        }
        Err(err) => {
            eprintln!(
                "[agent-desk-server] warning: {phase} orphan attachment sweep task failed: {err}"
            );
        }
        _ => {}
    }
}

fn is_subagent_permission(perm: &PendingPermissionInfo) -> bool {
    perm.parent_session_id
        .as_deref()
        .map(str::trim)
        .is_some_and(|pid| !pid.is_empty())
}

fn acp_event_clears_subagent_permission(live: &ServerLiveState, event: &AcpEvent) -> bool {
    match event {
        AcpEvent::PermissionResolved { perm_id, .. } => live
            .pending_permissions
            .get(perm_id)
            .is_some_and(is_subagent_permission),
        AcpEvent::TurnCompleted { session_id, .. } => {
            live.pending_permissions.iter().any(|(id, perm)| {
                !is_external_permission_id(id)
                    && perm.belongs_to_session(session_id)
                    && is_subagent_permission(perm)
            })
        }
        _ => false,
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_acp_bridge_event(
    live: &RwLock<ServerLiveState>,
    ws_tx: &broadcast::Sender<WsServerMessage>,
    ui_event_tx: &Mutex<Vec<mpsc::Sender<ServerUiEvent>>>,
    notifications: Option<&ServerNotificationHub>,
    queued_sessions: Option<&RwLock<HashSet<String>>>,
    workflow_engine: Option<&WorkflowEngine>,
    automation_engine: Option<&AutomationEngine>,
    bridge_sync: Option<&AcpBridgeSync>,
    settings_store: Option<&SettingsStore>,
    event: AcpEvent,
    now_ms: i64,
) {
    let created_sid = match &event {
        AcpEvent::SessionCreated { session_id, .. } => Some(session_id.clone()),
        _ => None,
    };
    let started_sid = match &event {
        AcpEvent::TurnStarted { session_id, .. } => Some(session_id.clone()),
        _ => None,
    };
    let completed_info = match &event {
        AcpEvent::TurnCompleted {
            session_id,
            cancelled,
            error,
        } => Some((session_id.clone(), *cancelled, error.clone())),
        _ => None,
    };

    let has_new_models = matches!(
        &event,
        AcpEvent::ModelsDiscovered { models, .. } if !models.is_empty()
    );
    let (subagent_perm_cleared, catalog_to_save, completed_summary, maybe_notification) = {
        let mut guard = write_unpoisoned(live);
        let completed_summary = match completed_info.as_ref() {
            Some((sid, false, None)) => guard.streaming_turns.get(sid).and_then(|turn| {
                let trimmed = turn.assistant_text.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_string())
            }),
            _ => None,
        };
        let cleared = acp_event_clears_subagent_permission(&guard, &event);
        guard.apply_acp_event(&event, now_ms);
        if let Some((ref sid, _, _)) = completed_info {
            guard.record_recent_acp_completion(sid, now_ms);
        }
        let maybe_notification =
            notification_input_for_acp_event(&event, &guard, completed_summary.as_deref(), now_ms);
        let _ = ws_tx.send(WsServerMessage::AcpEvent { event });
        let catalog = has_new_models.then(|| guard.models_catalog.clone());
        (cleared, catalog, completed_summary, maybe_notification)
    };
    if let (Some(store), Some(catalog)) = (settings_store, catalog_to_save)
        && let Err(err) = save_cached_model_catalog(store, &catalog)
    {
        eprintln!("[agent-desk-server] warning: failed to save cached model catalog: {err}");
    }

    if let Some(store) = settings_store {
        if let Some(sid) = created_sid.as_deref().or(started_sid.as_deref()) {
            if let Err(err) =
                agent_desk_core::metadata::set_session_completed_at(store, sid, None, now_ms)
            {
                eprintln!(
                    "[agent-desk-server] warning: failed to clear session_completed_at for {sid}: {err}"
                );
            }
        } else if let Some((sid, false, None)) = completed_info.as_ref()
            && let Err(err) = agent_desk_core::metadata::set_session_completed_at(
                store,
                sid,
                Some(now_ms),
                now_ms,
            )
        {
            eprintln!(
                "[agent-desk-server] warning: failed to persist session_completed_at for {sid}: {err}"
            );
        }
    }

    if let Some(sync) = bridge_sync {
        if let Some(ref sid) = created_sid {
            sync.record_session_created(sid);
        }
        if let Some(ref sid) = started_sid {
            sync.record_turn_started(sid);
        }
    }

    if subagent_perm_cleared {
        emit_metadata_resync_parts(ws_tx, ui_event_tx);
    } else if let Some(store) = settings_store
        && let Some(sid) = started_sid
            .as_deref()
            .or_else(|| completed_info.as_ref().map(|(sid, _, _)| sid.as_str()))
        && agent_desk_core::handoff::load_session_agent_meta(store, sid)
            .ok()
            .flatten()
            .is_some_and(|meta| meta.is_multi_agent())
    {
        emit_metadata_resync_parts(ws_tx, ui_event_tx);
    }

    if let (Some(engine), Some((sid, _, _))) = (automation_engine, completed_info.as_ref()) {
        engine.handle_session_turn_finished(sid);
    }

    let workflow_consumed = if let (Some(engine), Some((sid, cancelled, error))) =
        (workflow_engine, completed_info.as_ref())
    {
        let pending_new_workflow_turn =
            bridge_sync.is_some_and(|sync| sync.clear_pending_workflow_session(sid));
        let handled = if *cancelled {
            engine.handle_session_stopped(sid, now_ms)
        } else if let Some(err) = error {
            engine.handle_session_error(sid, err, now_ms)
        } else {
            engine.handle_session_completed(sid, now_ms)
        };
        handled || pending_new_workflow_turn
    } else {
        false
    };

    let suppressed_by_queue = matches!(
        completed_info.as_ref(),
        Some((sid, false, None))
            if queued_sessions.is_some_and(|qs| read_unpoisoned(qs).contains(sid.trim()))
    );
    if !workflow_consumed
        && !suppressed_by_queue
        && let (Some(hub), Some(input)) = (notifications, maybe_notification)
    {
        hub.publish(input, now_ms);
    }
    if !workflow_consumed && let Some((session_id, false, error)) = completed_info {
        emit_ui_event_to(
            ui_event_tx,
            ServerUiEvent::AgentTurnNotify {
                session_id,
                error,
                summary: completed_summary,
            },
        );
    }
}

fn notification_input_for_acp_event(
    event: &AcpEvent,
    live: &ServerLiveState,
    completed_summary: Option<&str>,
    now_ms: i64,
) -> Option<agent_desk_core::notifications::NewNotificationInput> {
    use agent_desk_core::notifications::NotificationKind;

    match event {
        AcpEvent::PermissionRequested(info) => {
            let root_sid = info
                .parent_session_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(info.session_id.as_str());
            let project_name = live
                .synthetic_sessions
                .get(root_sid)
                .map(|s| s.project_name.as_str());
            Some(build_permission_notification_input(
                info,
                project_name,
                now_ms,
            ))
        }
        AcpEvent::TurnCompleted {
            session_id,
            cancelled: false,
            error,
        } => {
            let synth = live.synthetic_sessions.get(session_id);
            let project_name = synth.map(|s| s.project_name.as_str());
            let session_title = synth.map(|s| s.title.as_str());
            match error {
                Some(err) => Some(build_session_notification_input(
                    NotificationKind::SessionError,
                    session_id,
                    project_name,
                    session_title,
                    Some(err.as_str()),
                    now_ms,
                )),
                None => {
                    let summary = synth
                        .map(|s| s.summary.as_str())
                        .filter(|s| !s.trim().is_empty())
                        .or(completed_summary);
                    Some(build_session_notification_input(
                        NotificationKind::SessionDone,
                        session_id,
                        project_name,
                        session_title,
                        summary,
                        now_ms,
                    ))
                }
            }
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hook_bridge::HOOK_PERM_ID_PREFIX;
    use agent_desk_core::acp::AcpConfig;
    use agent_desk_core::keepawake::SleepInhibitor;
    use agent_desk_core::models::Session;

    struct NoopInhibitor;

    impl SleepInhibitor for NoopInhibitor {
        fn is_supported(&self) -> bool {
            false
        }

        fn acquire(&self) -> Result<(), String> {
            Ok(())
        }

        fn release(&self) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn handle_sync_helpers_update_live_queue_and_broadcast_resync() {
        let temp_dir = std::env::temp_dir().join(format!(
            "agent-desk-runtime-test-{}-{}",
            std::process::id(),
            now_epoch_ms()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();

        let paths = WorkspacePaths::from_home(&temp_dir);
        let (acp, _rx) = AgentRuntime::new(AcpConfig::default_antigravity(Some(&temp_dir)));
        let acp = Arc::new(acp);
        let keep_awake = Arc::new(KeepAwakeManager::with_inhibitor(Arc::new(NoopInhibitor)));
        let auto_approve = Arc::new(AutoApproveManager::new(AutoApproveConfig::default()));
        let cfg = ServerConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
            home_dir: Some(temp_dir.clone()),
            ..Default::default()
        };

        let handle = start_embedded_server_on_ephemeral_port(
            cfg,
            paths,
            Arc::clone(&acp),
            AppInfo::default(),
            keep_awake,
            None,
            auto_approve,
        )
        .expect("server should start");

        let mut ws_rx = handle.ws_tx.subscribe();
        handle.broadcast_resync();
        assert!(matches!(ws_rx.try_recv(), Ok(WsServerMessage::Resync)));

        handle.set_queued_sessions(HashSet::from(["  s-q-1  ".to_string(), String::new()]));
        assert_eq!(
            *read_unpoisoned(&handle.queued_sessions),
            HashSet::from(["s-q-1".to_string()])
        );

        {
            let mut live = write_unpoisoned(&handle.live);
            live.synthetic_sessions.insert(
                "s-del".to_string(),
                Session {
                    id: "s-del".to_string(),
                    ..Session::default()
                },
            );
            live.session_errors
                .insert("s-del".to_string(), "stale error".to_string());
        }
        handle.prune_deleted_session(" s-del ");
        {
            let live = read_unpoisoned(&handle.live);
            assert!(!live.synthetic_sessions.contains_key("s-del"));
            assert!(!live.session_errors.contains_key("s-del"));
        }

        handle.shutdown();
        acp.shutdown();
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn handle_subagent_stop_session_stop_and_active_stopped_subagents_sync_live_state() {
        let temp_dir = std::env::temp_dir().join(format!(
            "agent-desk-runtime-subagent-test-{}-{}",
            std::process::id(),
            now_epoch_ms()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();

        let paths = WorkspacePaths::from_home(&temp_dir);
        let (acp, _rx) = AgentRuntime::new(AcpConfig::default_antigravity(Some(&temp_dir)));
        let acp = Arc::new(acp);
        let keep_awake = Arc::new(KeepAwakeManager::with_inhibitor(Arc::new(NoopInhibitor)));
        let auto_approve = Arc::new(AutoApproveManager::new(AutoApproveConfig::default()));
        let cfg = ServerConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
            home_dir: Some(temp_dir.clone()),
            ..Default::default()
        };

        let handle = start_embedded_server_on_ephemeral_port(
            cfg,
            paths,
            Arc::clone(&acp),
            AppInfo::default(),
            keep_awake,
            None,
            auto_approve,
        )
        .expect("server should start");

        assert!(handle.active_stopped_subagents().is_empty());
        assert!(handle.stop_subagent("missing-parent", "sub-1").is_err());
        assert!(handle.stop_session("any-session").is_ok());

        // Seed synthetic parent + child hook perms so stop_subagent and stop_session succeed via handle.
        let (rx_sub1, rx_sub2) = {
            let mut live = write_unpoisoned(&handle.live);
            live.synthetic_sessions.insert(
                "parent-rt".to_string(),
                Session {
                    id: "parent-rt".to_string(),
                    ..Session::default()
                },
            );
            let (info1, rx1) = handle.hook_bridge.register_permission(
                "agy-sub-rt".to_string(),
                Some("parent-rt".to_string()),
                Some("Worker".to_string()),
                None,
                "run_command".to_string(),
                "ls".to_string(),
                "{}".to_string(),
                Vec::new(),
                now_epoch_ms(),
            );
            live.pending_permissions.insert(info1.id.clone(), info1);

            let (info2, rx2) = handle.hook_bridge.register_permission(
                "agy-sub-rt-2".to_string(),
                Some("parent-rt".to_string()),
                Some("Worker 2".to_string()),
                None,
                "run_command".to_string(),
                "pwd".to_string(),
                "{}".to_string(),
                Vec::new(),
                now_epoch_ms(),
            );
            live.pending_permissions.insert(info2.id.clone(), info2);
            (rx1, rx2)
        };

        let outcome: crate::StopSubagentOutcome = handle
            .stop_subagent("parent-rt", "agy-sub-rt")
            .expect("stop_subagent should succeed for live child permission");
        assert!(outcome.ok);
        assert_eq!(outcome.subagent_id, "agy-sub-rt");
        assert!(!outcome.ls_cancelled);
        assert_eq!(
            rx_sub1.blocking_recv().unwrap().reason.as_deref(),
            Some("Stopped by user")
        );
        assert!(handle.active_stopped_subagents().contains_key("agy-sub-rt"));

        handle
            .stop_session("parent-rt")
            .expect("stop_session should cancel remaining child permissions");
        assert_eq!(
            rx_sub2.blocking_recv().unwrap().reason.as_deref(),
            Some("Stopped by user")
        );
        assert!(
            handle
                .active_stopped_subagents()
                .contains_key("agy-sub-rt-2")
        );

        handle.shutdown();
        acp.shutdown();
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn acp_bridge_emits_resync_after_acp_event_when_subagent_permission_clears() {
        let live = RwLock::new(ServerLiveState::default());
        let (ws_tx, mut ws_rx) = broadcast::channel::<WsServerMessage>(16);
        let (ui_tx, ui_rx) = mpsc::channel::<ServerUiEvent>();
        let ui_event_tx = Mutex::new(vec![ui_tx]);

        // 1. PermissionResolved on normal (non-subagent) permission does NOT emit Resync.
        handle_acp_bridge_event(
            &live,
            &ws_tx,
            &ui_event_tx,
            None,
            None,
            None,
            None,
            None,
            None,
            AcpEvent::PermissionRequested(PendingPermissionInfo {
                id: "acp-direct-1".to_string(),
                session_id: "parent-1".to_string(),
                tool_name: "run_command".to_string(),
                summary: "ls".to_string(),
                args_json: "{}".to_string(),
                created_at_ms: 1_000,
                questions: Vec::new(),
                parent_session_id: None,
                subagent_name: None,
            }),
            1_000,
        );
        assert!(matches!(
            ws_rx.try_recv(),
            Ok(WsServerMessage::AcpEvent {
                event: AcpEvent::PermissionRequested(_)
            })
        ));
        handle_acp_bridge_event(
            &live,
            &ws_tx,
            &ui_event_tx,
            None,
            None,
            None,
            None,
            None,
            None,
            AcpEvent::PermissionResolved {
                perm_id: "acp-direct-1".to_string(),
                session_id: "parent-1".to_string(),
            },
            1_050,
        );
        assert!(matches!(
            ws_rx.try_recv(),
            Ok(WsServerMessage::AcpEvent {
                event: AcpEvent::PermissionResolved { .. }
            })
        ));
        assert!(ws_rx.try_recv().is_err());
        assert!(ui_rx.try_recv().is_err());

        // 2. PermissionResolved on subagent ACP permission emits AcpEvent first, then Resync + WorkspaceMetadataChanged.
        handle_acp_bridge_event(
            &live,
            &ws_tx,
            &ui_event_tx,
            None,
            None,
            None,
            None,
            None,
            None,
            AcpEvent::PermissionRequested(PendingPermissionInfo {
                id: "acp-sub-1".to_string(),
                session_id: "sub-1".to_string(),
                tool_name: "run_command".to_string(),
                summary: "cargo check".to_string(),
                args_json: "{}".to_string(),
                created_at_ms: 1_100,
                questions: Vec::new(),
                parent_session_id: Some("parent-1".to_string()),
                subagent_name: Some("Worker".to_string()),
            }),
            1_100,
        );
        let _ = ws_rx.try_recv();

        handle_acp_bridge_event(
            &live,
            &ws_tx,
            &ui_event_tx,
            None,
            None,
            None,
            None,
            None,
            None,
            AcpEvent::PermissionResolved {
                perm_id: "acp-sub-1".to_string(),
                session_id: "sub-1".to_string(),
            },
            1_150,
        );
        assert!(matches!(
            ws_rx.try_recv(),
            Ok(WsServerMessage::AcpEvent {
                event: AcpEvent::PermissionResolved { ref perm_id, .. }
            }) if perm_id == "acp-sub-1"
        ));
        assert!(matches!(ws_rx.try_recv(), Ok(WsServerMessage::Resync)));
        assert_eq!(
            ui_rx.try_recv(),
            Ok(ServerUiEvent::WorkspaceMetadataChanged)
        );

        // 3. TurnCompleted on parent with only hook-perm-* does NOT emit Resync,
        //    whereas TurnCompleted with an orphaned subagent ACP perm DOES emit AcpEvent then Resync + WorkspaceMetadataChanged.
        handle_acp_bridge_event(
            &live,
            &ws_tx,
            &ui_event_tx,
            None,
            None,
            None,
            None,
            None,
            None,
            AcpEvent::PermissionRequested(PendingPermissionInfo {
                id: format!("{HOOK_PERM_ID_PREFIX}sub-only"),
                session_id: "sub-2".to_string(),
                tool_name: "run_command".to_string(),
                summary: "pwd".to_string(),
                args_json: "{}".to_string(),
                created_at_ms: 1_200,
                questions: Vec::new(),
                parent_session_id: Some("parent-hook-only".to_string()),
                subagent_name: Some("HookSub".to_string()),
            }),
            1_200,
        );
        let _ = ws_rx.try_recv();
        handle_acp_bridge_event(
            &live,
            &ws_tx,
            &ui_event_tx,
            None,
            None,
            None,
            None,
            None,
            None,
            AcpEvent::TurnCompleted {
                session_id: "parent-hook-only".to_string(),
                cancelled: false,
                error: None,
            },
            1_250,
        );
        assert!(matches!(
            ws_rx.try_recv(),
            Ok(WsServerMessage::AcpEvent {
                event: AcpEvent::TurnCompleted { .. }
            })
        ));
        assert!(ws_rx.try_recv().is_err());
        assert_eq!(
            ui_rx.try_recv(),
            Ok(ServerUiEvent::AgentTurnNotify {
                session_id: "parent-hook-only".to_string(),
                error: None,
                summary: None,
            })
        );
        assert!(ui_rx.try_recv().is_err());

        handle_acp_bridge_event(
            &live,
            &ws_tx,
            &ui_event_tx,
            None,
            None,
            None,
            None,
            None,
            None,
            AcpEvent::PermissionRequested(PendingPermissionInfo {
                id: "acp-sub-orphan".to_string(),
                session_id: "sub-orphan".to_string(),
                tool_name: "run_command".to_string(),
                summary: "cargo test".to_string(),
                args_json: "{}".to_string(),
                created_at_ms: 1_300,
                questions: Vec::new(),
                parent_session_id: Some("parent-2".to_string()),
                subagent_name: Some("Orphan".to_string()),
            }),
            1_300,
        );
        let _ = ws_rx.try_recv();
        handle_acp_bridge_event(
            &live,
            &ws_tx,
            &ui_event_tx,
            None,
            None,
            None,
            None,
            None,
            None,
            AcpEvent::TurnCompleted {
                session_id: "parent-2".to_string(),
                cancelled: false,
                error: None,
            },
            1_350,
        );
        assert!(matches!(
            ws_rx.try_recv(),
            Ok(WsServerMessage::AcpEvent {
                event: AcpEvent::TurnCompleted { .. }
            })
        ));
        assert!(matches!(ws_rx.try_recv(), Ok(WsServerMessage::Resync)));
        assert_eq!(
            ui_rx.try_recv(),
            Ok(ServerUiEvent::WorkspaceMetadataChanged)
        );
        assert_eq!(
            ui_rx.try_recv(),
            Ok(ServerUiEvent::AgentTurnNotify {
                session_id: "parent-2".to_string(),
                error: None,
                summary: None,
            })
        );
        assert!(ui_rx.try_recv().is_err());
        assert!(
            read_unpoisoned(&live)
                .pending_permissions
                .contains_key(&format!("{HOOK_PERM_ID_PREFIX}sub-only"))
        );
        assert!(
            !read_unpoisoned(&live)
                .pending_permissions
                .contains_key("acp-sub-orphan")
        );
    }

    #[test]
    fn acp_bridge_routes_turn_completed_to_workflow_engine_without_holding_live_and_suppresses_generic_push()
     {
        use agent_desk_core::models::{AgentType, SessionStatus};
        use agent_desk_core::workflow::{
            StartRunInput, WorkflowEngine, WorkflowEngineConfig, WorkflowError, WorkflowNotifier,
            WorkflowPushAlert, WorkflowRunStatus, WorkflowSendPromptParams, WorkflowSessionMode,
            WorkflowSessionRef, WorkflowSessionRunner, WorkflowStartSessionParams,
            WorkflowStepKind, WorkflowStepSpec, WorkflowStepStatus,
        };
        use std::sync::atomic::{AtomicBool, Ordering};

        struct BridgeTestRunner {
            live: Arc<RwLock<ServerLiveState>>,
            saw_unlocked_live: AtomicBool,
            prompts_sent: Mutex<Vec<String>>,
        }

        impl WorkflowSessionRunner for BridgeTestRunner {
            fn validate_workspace_path(
                &self,
                raw_path: &str,
            ) -> Result<(String, String), WorkflowError> {
                Ok((raw_path.to_string(), "ProjBridge".to_string()))
            }

            fn get_session(&self, session_id: &str) -> Option<WorkflowSessionRef> {
                if self.live.try_read().is_ok() {
                    self.saw_unlocked_live.store(true, Ordering::SeqCst);
                }
                Some(WorkflowSessionRef {
                    id: session_id.to_string(),
                    workspace_path: "/tmp/proj-bridge".to_string(),
                    project_name: "ProjBridge".to_string(),
                    agent_type: AgentType::Antigravity,
                    status: SessionStatus::Running,
                    is_local_busy: true,
                    ..WorkflowSessionRef::default()
                })
            }

            fn is_session_busy(&self, _session_id: &str) -> bool {
                false
            }

            fn extract_session_output(&self, session_id: &str) -> String {
                let guard = self
                    .live
                    .try_read()
                    .expect("live lock must be released before calling workflow_engine");
                self.saw_unlocked_live.store(true, Ordering::SeqCst);
                guard
                    .last_completed_outputs
                    .get(session_id)
                    .cloned()
                    .unwrap_or_default()
            }

            fn start_new_session(
                &self,
                params: WorkflowStartSessionParams,
            ) -> Result<String, WorkflowError> {
                self.prompts_sent.lock().unwrap().push(params.prompt);
                Ok("s-bridge".to_string())
            }

            fn send_prompt(&self, params: WorkflowSendPromptParams) -> Result<(), WorkflowError> {
                self.prompts_sent.lock().unwrap().push(params.prompt);
                Ok(())
            }

            fn stop_session(&self, _session_id: &str) -> bool {
                true
            }
        }

        struct BridgeTestNotifier;
        impl WorkflowNotifier for BridgeTestNotifier {
            fn on_state_changed(&self) {}
            fn on_push(&self, _alert: WorkflowPushAlert) {}
            fn sweep_auto_approve_for_run(&self) {}
        }

        let temp_dir = std::env::temp_dir().join(format!(
            "agent-desk-runtime-wf-bridge-{}-{}",
            std::process::id(),
            now_epoch_ms()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();

        let paths = WorkspacePaths::from_home(&temp_dir);
        let store =
            Arc::new(SettingsStore::open(temp_dir.join(".agent-desk").join("state.db")).unwrap());
        let live = Arc::new(RwLock::new(ServerLiveState::default()));
        let runner = Arc::new(BridgeTestRunner {
            live: Arc::clone(&live),
            saw_unlocked_live: AtomicBool::new(false),
            prompts_sent: Mutex::new(Vec::new()),
        });
        let engine = WorkflowEngine::new(WorkflowEngineConfig {
            paths,
            settings_store: Some(Arc::clone(&store)),
            runner: Some(runner.clone()),
            notifier: Some(Arc::new(BridgeTestNotifier)),
            node_id: "mac-mini-local".to_string(),
        });

        let now_ms = 1_700_000_000_000;
        let run = engine
            .start_run(
                StartRunInput {
                    name: "Bridge Lock Test".to_string(),
                    workspace_path: "/tmp/proj-bridge".to_string(),
                    steps: vec![
                        WorkflowStepSpec {
                            title: "S0".to_string(),
                            kind: WorkflowStepKind::AgentPrompt,
                            session_mode: Some(WorkflowSessionMode::New),
                            prompt: "First".to_string(),
                            ..WorkflowStepSpec::default()
                        },
                        WorkflowStepSpec {
                            title: "S1".to_string(),
                            kind: WorkflowStepKind::AgentPrompt,
                            session_mode: Some(WorkflowSessionMode::Continue),
                            prompt: "Second {{prev_output}}".to_string(),
                            ..WorkflowStepSpec::default()
                        },
                    ],
                    ..StartRunInput::default()
                },
                now_ms,
            )
            .unwrap();
        engine.wait_dispatches_for_test();

        let (ws_tx, _ws_rx) = broadcast::channel::<WsServerMessage>(16);
        let ui_event_tx = Arc::new(Mutex::new(Vec::new()));
        let (push_tx, mut push_rx) = tokio_mpsc::unbounded_channel::<PushPayload>();
        let notifications = ServerNotificationHub::new(
            Some(Arc::clone(&store)),
            ws_tx.clone(),
            Arc::clone(&ui_event_tx),
            Some(push_tx),
        );

        handle_acp_bridge_event(
            &live,
            &ws_tx,
            &ui_event_tx,
            Some(&notifications),
            None,
            Some(&engine),
            None,
            None,
            None,
            AcpEvent::TurnStarted {
                session_id: "s-bridge".to_string(),
                prompt: "First".to_string(),
                attachments: Vec::new(),
            },
            now_ms + 10,
        );
        handle_acp_bridge_event(
            &live,
            &ws_tx,
            &ui_event_tx,
            Some(&notifications),
            None,
            Some(&engine),
            None,
            None,
            None,
            AcpEvent::Update {
                session_id: "s-bridge".to_string(),
                kind: agent_desk_core::acp::AcpUpdateKind::AgentMessageChunk,
                text: "Step 0 live output".to_string(),
                tool: None,
            },
            now_ms + 20,
        );
        handle_acp_bridge_event(
            &live,
            &ws_tx,
            &ui_event_tx,
            Some(&notifications),
            None,
            Some(&engine),
            None,
            None,
            None,
            AcpEvent::TurnCompleted {
                session_id: "s-bridge".to_string(),
                cancelled: false,
                error: None,
            },
            now_ms + 30,
        );
        engine.wait_dispatches_for_test();

        assert!(runner.saw_unlocked_live.load(Ordering::SeqCst));
        let updated = engine.get_run(&run.id).unwrap();
        assert_eq!(updated.steps[0].status, WorkflowStepStatus::Completed);
        assert_eq!(updated.steps[0].output_summary, "Step 0 live output");
        assert_eq!(
            updated.steps[1].rendered_prompt,
            "Second Step 0 live output"
        );
        assert_eq!(updated.status, WorkflowRunStatus::Running);

        // Workflow consumed TurnCompleted -> generic completion push and DB notification MUST be suppressed.
        assert!(push_rx.try_recv().is_err());
        assert_eq!(notifications.unread_count().unwrap(), 0);

        // Non-workflow session TurnCompleted -> generic completion push and DB notification ARE emitted.
        handle_acp_bridge_event(
            &live,
            &ws_tx,
            &ui_event_tx,
            Some(&notifications),
            None,
            Some(&engine),
            None,
            None,
            None,
            AcpEvent::TurnCompleted {
                session_id: "s-unrelated".to_string(),
                cancelled: false,
                error: None,
            },
            now_ms + 40,
        );
        let generic_push = push_rx.try_recv().expect("unrelated turn should emit push");
        assert_eq!(generic_push.tag, "session-done:s-unrelated");
        assert_eq!(notifications.unread_count().unwrap(), 1);
        assert!(
            live.read()
                .unwrap()
                .is_recent_acp_completion("s-unrelated", now_ms + 41)
        );

        // Early TurnCompleted for a pending workflow-created new session suppresses generic push
        // even before `finish_new_session_dispatch` binds the session ID, and cleans up after once.
        let sync = AcpBridgeSync::new();
        sync.mark_pending_workflow_session("s-early-new");
        handle_acp_bridge_event(
            &live,
            &ws_tx,
            &ui_event_tx,
            Some(&notifications),
            None,
            Some(&engine),
            None,
            Some(&sync),
            None,
            AcpEvent::TurnCompleted {
                session_id: "s-early-new".to_string(),
                cancelled: false,
                error: None,
            },
            now_ms + 50,
        );
        assert!(push_rx.try_recv().is_err());
        assert_eq!(notifications.unread_count().unwrap(), 1);

        // Subsequent manual turn on the same session (once no longer pending/active) is NOT suppressed.
        handle_acp_bridge_event(
            &live,
            &ws_tx,
            &ui_event_tx,
            Some(&notifications),
            None,
            Some(&engine),
            None,
            Some(&sync),
            None,
            AcpEvent::TurnCompleted {
                session_id: "s-early-new".to_string(),
                cancelled: false,
                error: None,
            },
            now_ms + 60,
        );
        let manual_push = push_rx
            .try_recv()
            .expect("subsequent manual turn emits push");
        assert_eq!(manual_push.tag, "session-done:s-early-new");
        assert_eq!(notifications.unread_count().unwrap(), 2);

        engine.shutdown();
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn acp_bridge_emits_agent_turn_notify_for_regular_turns_and_suppresses_cancelled_and_workflow_turns()
     {
        use agent_desk_core::models::{AgentType, SessionStatus};
        use agent_desk_core::workflow::{
            StartRunInput, WorkflowEngine, WorkflowEngineConfig, WorkflowError, WorkflowNotifier,
            WorkflowPushAlert, WorkflowSendPromptParams, WorkflowSessionMode, WorkflowSessionRef,
            WorkflowSessionRunner, WorkflowStartSessionParams, WorkflowStepKind, WorkflowStepSpec,
        };

        struct NotifyTestRunner;

        impl WorkflowSessionRunner for NotifyTestRunner {
            fn validate_workspace_path(
                &self,
                raw_path: &str,
            ) -> Result<(String, String), WorkflowError> {
                Ok((raw_path.to_string(), "ProjNotify".to_string()))
            }

            fn get_session(&self, session_id: &str) -> Option<WorkflowSessionRef> {
                Some(WorkflowSessionRef {
                    id: session_id.to_string(),
                    workspace_path: "/tmp/proj-notify".to_string(),
                    project_name: "ProjNotify".to_string(),
                    agent_type: AgentType::Antigravity,
                    status: SessionStatus::Running,
                    is_local_busy: true,
                    ..WorkflowSessionRef::default()
                })
            }

            fn is_session_busy(&self, _session_id: &str) -> bool {
                false
            }

            fn extract_session_output(&self, _session_id: &str) -> String {
                String::new()
            }

            fn start_new_session(
                &self,
                _params: WorkflowStartSessionParams,
            ) -> Result<String, WorkflowError> {
                Ok("s-wf".to_string())
            }

            fn send_prompt(&self, _params: WorkflowSendPromptParams) -> Result<(), WorkflowError> {
                Ok(())
            }

            fn stop_session(&self, _session_id: &str) -> bool {
                true
            }
        }

        struct NotifyTestNotifier;
        impl WorkflowNotifier for NotifyTestNotifier {
            fn on_state_changed(&self) {}
            fn on_push(&self, _alert: WorkflowPushAlert) {}
            fn sweep_auto_approve_for_run(&self) {}
        }

        let temp_dir = std::env::temp_dir().join(format!(
            "agent-desk-runtime-turn-notify-{}-{}",
            std::process::id(),
            now_epoch_ms()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();

        let paths = WorkspacePaths::from_home(&temp_dir);
        let store =
            Arc::new(SettingsStore::open(temp_dir.join(".agent-desk").join("state.db")).unwrap());
        let engine = WorkflowEngine::new(WorkflowEngineConfig {
            paths,
            settings_store: Some(store),
            runner: Some(Arc::new(NotifyTestRunner)),
            notifier: Some(Arc::new(NotifyTestNotifier)),
            node_id: "mac-mini-local".to_string(),
        });

        let now_ms = 1_700_000_000_000;
        engine
            .start_run(
                StartRunInput {
                    name: "Notify Suppression Test".to_string(),
                    workspace_path: "/tmp/proj-notify".to_string(),
                    steps: vec![WorkflowStepSpec {
                        title: "Step 0".to_string(),
                        kind: WorkflowStepKind::AgentPrompt,
                        session_mode: Some(WorkflowSessionMode::New),
                        prompt: "Run workflow".to_string(),
                        ..WorkflowStepSpec::default()
                    }],
                    ..StartRunInput::default()
                },
                now_ms,
            )
            .unwrap();
        engine.wait_dispatches_for_test();

        let live = RwLock::new(ServerLiveState::default());
        let (ws_tx, _ws_rx) = broadcast::channel::<WsServerMessage>(32);
        let (ui_tx, ui_rx) = mpsc::channel::<ServerUiEvent>();
        let ui_event_tx = Mutex::new(vec![ui_tx]);

        for (sid, text) in [
            ("s-normal", "Final answer"),
            ("s-err", "Partial answer"),
            ("s-cancel", "Cancelled partial"),
            ("s-wf", "Workflow step output"),
        ] {
            handle_acp_bridge_event(
                &live,
                &ws_tx,
                &ui_event_tx,
                None,
                None,
                Some(&engine),
                None,
                None,
                None,
                AcpEvent::TurnStarted {
                    session_id: sid.to_string(),
                    prompt: "hello".to_string(),
                    attachments: Vec::new(),
                },
                now_ms + 1,
            );
            handle_acp_bridge_event(
                &live,
                &ws_tx,
                &ui_event_tx,
                None,
                None,
                Some(&engine),
                None,
                None,
                None,
                AcpEvent::Update {
                    session_id: sid.to_string(),
                    kind: agent_desk_core::acp::AcpUpdateKind::AgentMessageChunk,
                    text: text.to_string(),
                    tool: None,
                },
                now_ms + 2,
            );
        }
        assert!(ui_rx.try_recv().is_err());

        // 1. Clean TurnCompleted on "s-normal" -> emits AgentTurnNotify with summary.
        handle_acp_bridge_event(
            &live,
            &ws_tx,
            &ui_event_tx,
            None,
            None,
            Some(&engine),
            None,
            None,
            None,
            AcpEvent::TurnCompleted {
                session_id: "s-normal".to_string(),
                cancelled: false,
                error: None,
            },
            now_ms + 10,
        );
        assert_eq!(
            ui_rx.try_recv().expect("clean turn should emit notify"),
            ServerUiEvent::AgentTurnNotify {
                session_id: "s-normal".to_string(),
                error: None,
                summary: Some("Final answer".to_string()),
            }
        );

        // 2. Error TurnCompleted on "s-err" -> emits AgentTurnNotify with error and summary: None.
        handle_acp_bridge_event(
            &live,
            &ws_tx,
            &ui_event_tx,
            None,
            None,
            Some(&engine),
            None,
            None,
            None,
            AcpEvent::TurnCompleted {
                session_id: "s-err".to_string(),
                cancelled: false,
                error: Some("boom".to_string()),
            },
            now_ms + 20,
        );
        assert_eq!(
            ui_rx.try_recv().expect("error turn should emit notify"),
            ServerUiEvent::AgentTurnNotify {
                session_id: "s-err".to_string(),
                error: Some("boom".to_string()),
                summary: None,
            }
        );

        // 3. Cancelled TurnCompleted on "s-cancel" -> emits NO AgentTurnNotify.
        handle_acp_bridge_event(
            &live,
            &ws_tx,
            &ui_event_tx,
            None,
            None,
            Some(&engine),
            None,
            None,
            None,
            AcpEvent::TurnCompleted {
                session_id: "s-cancel".to_string(),
                cancelled: true,
                error: None,
            },
            now_ms + 30,
        );
        assert!(ui_rx.try_recv().is_err());

        // 4. Workflow-consumed TurnCompleted on "s-wf" -> emits NO AgentTurnNotify.
        handle_acp_bridge_event(
            &live,
            &ws_tx,
            &ui_event_tx,
            None,
            None,
            Some(&engine),
            None,
            None,
            None,
            AcpEvent::TurnCompleted {
                session_id: "s-wf".to_string(),
                cancelled: false,
                error: None,
            },
            now_ms + 40,
        );
        engine.wait_dispatches_for_test();
        assert!(ui_rx.try_recv().is_err());

        engine.shutdown();
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn handle_acp_bridge_event_persists_and_clears_session_completed_at_in_state_db() {
        let temp_dir = std::env::temp_dir().join(format!(
            "agent-desk-server-completed-at-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        std::fs::create_dir_all(&temp_dir).unwrap();
        let store = SettingsStore::open(temp_dir.join("state.db")).unwrap();

        let live = RwLock::new(ServerLiveState::default());
        let (ws_tx, _ws_rx) = broadcast::channel::<WsServerMessage>(8);
        let ui_event_tx: Mutex<Vec<mpsc::Sender<ServerUiEvent>>> = Mutex::new(Vec::new());

        handle_acp_bridge_event(
            &live,
            &ws_tx,
            &ui_event_tx,
            None,
            None,
            None,
            None,
            None,
            Some(&store),
            AcpEvent::TurnCompleted {
                session_id: "s-srv".to_string(),
                cancelled: false,
                error: None,
            },
            10_000,
        );
        let (overrides, _) = agent_desk_core::metadata::read_state_overrides(&store).unwrap();
        assert_eq!(
            overrides.session_completed_at.get("s-srv"),
            Some(&agent_desk_core::metadata::SessionCompletedAtOverride {
                completed_at_ms: Some(10_000),
                updated_at_ms: 10_000,
            })
        );

        handle_acp_bridge_event(
            &live,
            &ws_tx,
            &ui_event_tx,
            None,
            None,
            None,
            None,
            None,
            Some(&store),
            AcpEvent::TurnStarted {
                session_id: "s-srv".to_string(),
                prompt: "next".to_string(),
                attachments: Vec::new(),
            },
            12_000,
        );
        let (overrides, _) = agent_desk_core::metadata::read_state_overrides(&store).unwrap();
        assert_eq!(
            overrides.session_completed_at.get("s-srv"),
            Some(&agent_desk_core::metadata::SessionCompletedAtOverride {
                completed_at_ms: None,
                updated_at_ms: 12_000,
            })
        );

        handle_acp_bridge_event(
            &live,
            &ws_tx,
            &ui_event_tx,
            None,
            None,
            None,
            None,
            None,
            Some(&store),
            AcpEvent::TurnCompleted {
                session_id: "s-srv".to_string(),
                cancelled: true,
                error: None,
            },
            13_000,
        );
        let (overrides, _) = agent_desk_core::metadata::read_state_overrides(&store).unwrap();
        assert_eq!(
            overrides.session_completed_at.get("s-srv"),
            Some(&agent_desk_core::metadata::SessionCompletedAtOverride {
                completed_at_ms: None,
                updated_at_ms: 12_000,
            })
        );

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn handle_notification_methods_sync_store_ws_ui_and_state_endpoint() {
        use agent_desk_core::notifications::{NotificationKind, NotificationTarget};

        let temp_dir = std::env::temp_dir().join(format!(
            "agent-desk-runtime-notif-test-{}-{}",
            std::process::id(),
            now_epoch_ms()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();

        let paths = WorkspacePaths::from_home(&temp_dir);
        let store =
            Arc::new(SettingsStore::open(temp_dir.join(".agent-desk").join("state.db")).unwrap());
        let (acp, _rx) = AgentRuntime::new(AcpConfig::default_antigravity(Some(&temp_dir)));
        let acp = Arc::new(acp);
        let keep_awake = Arc::new(KeepAwakeManager::with_inhibitor(Arc::new(NoopInhibitor)));
        let auto_approve = Arc::new(AutoApproveManager::new(AutoApproveConfig::default()));
        let cfg = ServerConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
            home_dir: Some(temp_dir.clone()),
            ..Default::default()
        };

        let handle = start_embedded_server_on_ephemeral_port(
            cfg,
            paths,
            Arc::clone(&acp),
            AppInfo::default(),
            keep_awake,
            Some(store),
            auto_approve,
        )
        .expect("server should start");

        let mut ws_rx = handle.ws_tx.subscribe();
        let ui_rx = handle.subscribe_ui_events();

        assert_eq!(
            handle.notification_preferences(),
            NotificationPreferences::default()
        );
        assert_eq!(handle.unread_notification_count().unwrap(), 0);

        let update_rec = handle
            .publish_app_update_notification("v1.2.3", Some("Release notes"))
            .expect("app update notification should publish");
        assert_eq!(update_rec.kind, NotificationKind::AppUpdate);
        assert_eq!(update_rec.dedupe_key.as_deref(), Some("app-update:1.2.3"));
        assert!(matches!(
            ws_rx.try_recv(),
            Ok(WsServerMessage::NotificationCreated {
                unread_count: 1,
                ..
            })
        ));
        assert!(matches!(
            ui_rx.try_recv(),
            Ok(ServerUiEvent::NotificationCreated {
                unread_count: 1,
                ..
            })
        ));
        assert!(
            handle
                .publish_app_update_notification("1.2.3", Some("dup"))
                .is_none()
        );

        let session_rec = handle
            .publish_notification(NewNotificationInput {
                kind: NotificationKind::SessionDone,
                severity: None,
                title: "Session done".to_string(),
                subtitle: None,
                body: "Ready".to_string(),
                project_name: Some("agent-desk".to_string()),
                target: Some(NotificationTarget::Session {
                    session_id: "s-rt-1".to_string(),
                    subagent_id: None,
                }),
                dedupe_key: None,
                created_at_ms: None,
            })
            .expect("session notification should publish");
        assert!(matches!(
            ws_rx.try_recv(),
            Ok(WsServerMessage::NotificationCreated {
                unread_count: 2,
                ..
            })
        ));
        assert!(matches!(
            ui_rx.try_recv(),
            Ok(ServerUiEvent::NotificationCreated {
                unread_count: 2,
                ..
            })
        ));

        let updated_prefs = handle
            .update_notification_preferences(&NotificationPreferencesPatch {
                git_new_pr: Some(false),
                ..Default::default()
            })
            .unwrap();
        assert!(!updated_prefs.git_new_pr);
        assert!(matches!(
            ws_rx.try_recv(),
            Ok(WsServerMessage::NotificationPreferencesUpdated { .. })
        ));
        assert!(matches!(
            ui_rx.try_recv(),
            Ok(ServerUiEvent::NotificationPreferencesUpdated { .. })
        ));

        // Verify GET /api/state exposes unreadNotificationsCount and notificationPreferences.
        let url = format!("http://{}/api/state", handle.local_addr());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let state_json: serde_json::Value = rt.block_on(async {
            let client = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(5))
                .build()
                .unwrap();
            let body = client
                .get(&url)
                .send()
                .await
                .expect("GET /api/state should succeed")
                .text()
                .await
                .expect("GET /api/state body should read");
            serde_json::from_str(&body).expect("state JSON should parse")
        });
        assert_eq!(state_json["unreadNotificationsCount"], 2);
        assert_eq!(state_json["notificationPreferences"]["enabled"], true);
        assert_eq!(state_json["notificationPreferences"]["gitNewPr"], false);

        assert_eq!(
            handle
                .list_notifications(&NotificationListFilter::default())
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            handle.get_notification(&update_rec.id).unwrap(),
            Some(update_rec.clone())
        );

        assert!(handle.mark_notification_read(&update_rec.id).unwrap());
        assert_eq!(handle.unread_notification_count().unwrap(), 1);
        assert!(matches!(
            ws_rx.try_recv(),
            Ok(WsServerMessage::NotificationsChanged { unread_count: 1 })
        ));
        assert!(matches!(
            ui_rx.try_recv(),
            Ok(ServerUiEvent::NotificationsChanged { unread_count: 1 })
        ));

        assert_eq!(handle.mark_all_notifications_read().unwrap(), 1);
        assert_eq!(handle.unread_notification_count().unwrap(), 0);
        assert!(matches!(
            ws_rx.try_recv(),
            Ok(WsServerMessage::NotificationsChanged { unread_count: 0 })
        ));
        assert!(matches!(
            ui_rx.try_recv(),
            Ok(ServerUiEvent::NotificationsChanged { unread_count: 0 })
        ));

        assert!(handle.delete_notification(&session_rec.id).unwrap());
        assert!(matches!(
            ws_rx.try_recv(),
            Ok(WsServerMessage::NotificationsChanged { unread_count: 0 })
        ));
        assert!(matches!(
            ui_rx.try_recv(),
            Ok(ServerUiEvent::NotificationsChanged { unread_count: 0 })
        ));

        assert_eq!(handle.clear_notifications().unwrap(), 1);
        assert!(matches!(
            ws_rx.try_recv(),
            Ok(WsServerMessage::NotificationsChanged { unread_count: 0 })
        ));
        assert!(matches!(
            ui_rx.try_recv(),
            Ok(ServerUiEvent::NotificationsChanged { unread_count: 0 })
        ));
        assert!(
            handle
                .list_notifications(&NotificationListFilter::default())
                .unwrap()
                .is_empty()
        );

        handle.shutdown();
        acp.shutdown();
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn acp_bridge_suppresses_queued_session_done_but_allows_errors_and_permissions() {
        let temp_dir = std::env::temp_dir().join(format!(
            "agent-desk-runtime-queued-notif-{}-{}",
            std::process::id(),
            now_epoch_ms()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();
        let store = Arc::new(SettingsStore::open(temp_dir.join("state.db")).unwrap());
        let live = RwLock::new(ServerLiveState::default());
        let queued = RwLock::new(HashSet::from(["s-queued".to_string()]));
        let (ws_tx, mut ws_rx) = broadcast::channel::<WsServerMessage>(32);
        let (ui_tx, ui_rx) = mpsc::channel::<ServerUiEvent>();
        let ui_event_tx = Arc::new(Mutex::new(vec![ui_tx]));
        let (push_tx, mut push_rx) = tokio_mpsc::unbounded_channel::<PushPayload>();
        let notifications = ServerNotificationHub::new(
            Some(Arc::clone(&store)),
            ws_tx.clone(),
            Arc::clone(&ui_event_tx),
            Some(push_tx),
        );

        // 1. Clean TurnCompleted for queued session suppresses DB, NotificationCreated, and Push,
        //    while still recording recent_acp_completions for the LS poller guard.
        handle_acp_bridge_event(
            &live,
            &ws_tx,
            &ui_event_tx,
            Some(&notifications),
            Some(&queued),
            None,
            None,
            None,
            Some(&store),
            AcpEvent::TurnCompleted {
                session_id: "s-queued".to_string(),
                cancelled: false,
                error: None,
            },
            10_000,
        );
        assert_eq!(notifications.unread_count().unwrap(), 0);
        assert!(push_rx.try_recv().is_err());
        assert!(
            live.read()
                .unwrap()
                .is_recent_acp_completion("s-queued", 10_500)
        );
        while let Ok(msg) = ws_rx.try_recv() {
            assert!(!matches!(msg, WsServerMessage::NotificationCreated { .. }));
        }
        while let Ok(ev) = ui_rx.try_recv() {
            assert!(!matches!(ev, ServerUiEvent::NotificationCreated { .. }));
        }

        // 2. Error TurnCompleted on the same queued session IS published.
        handle_acp_bridge_event(
            &live,
            &ws_tx,
            &ui_event_tx,
            Some(&notifications),
            Some(&queued),
            None,
            None,
            None,
            Some(&store),
            AcpEvent::TurnCompleted {
                session_id: "s-queued".to_string(),
                cancelled: false,
                error: Some("disk full".to_string()),
            },
            11_000,
        );
        assert_eq!(notifications.unread_count().unwrap(), 1);
        assert_eq!(push_rx.try_recv().unwrap().tag, "session-err:s-queued");

        // 3. PermissionRequested on the same queued session IS published.
        handle_acp_bridge_event(
            &live,
            &ws_tx,
            &ui_event_tx,
            Some(&notifications),
            Some(&queued),
            None,
            None,
            None,
            Some(&store),
            AcpEvent::PermissionRequested(PendingPermissionInfo {
                id: "acp-q-perm".to_string(),
                session_id: "s-queued".to_string(),
                tool_name: "run_command".to_string(),
                summary: "cargo check".to_string(),
                args_json: "{}".to_string(),
                created_at_ms: 11_500,
                questions: Vec::new(),
                parent_session_id: None,
                subagent_name: None,
            }),
            11_500,
        );
        assert_eq!(notifications.unread_count().unwrap(), 2);
        assert_eq!(push_rx.try_recv().unwrap().tag, "perm:acp-q-perm");

        // 4. After queue clears, clean TurnCompleted IS published.
        queued.write().unwrap().clear();
        handle_acp_bridge_event(
            &live,
            &ws_tx,
            &ui_event_tx,
            Some(&notifications),
            Some(&queued),
            None,
            None,
            None,
            Some(&store),
            AcpEvent::TurnCompleted {
                session_id: "s-queued".to_string(),
                cancelled: false,
                error: None,
            },
            12_000,
        );
        assert_eq!(notifications.unread_count().unwrap(), 3);
        assert_eq!(push_rx.try_recv().unwrap().tag, "session-done:s-queued");

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn acp_and_ls_poller_deduplicate_in_both_orders_and_respect_preferences() {
        let temp_dir = std::env::temp_dir().join(format!(
            "agent-desk-runtime-acp-ls-dedupe-{}-{}",
            std::process::id(),
            now_epoch_ms()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();
        let paths = WorkspacePaths::from_home(&temp_dir);
        let hub_store = SettingsStore::open(paths.hub_db.clone()).unwrap();
        let store = Arc::new(SettingsStore::open(temp_dir.join("state.db")).unwrap());
        let live = RwLock::new(ServerLiveState::default());
        let hooks = HookBridge::new(false);
        let auto_approve = AutoApproveManager::new(AutoApproveConfig::default());
        let (ws_tx, _) = broadcast::channel::<WsServerMessage>(32);
        let ui_event_tx = Arc::new(Mutex::new(Vec::new()));
        let (push_tx, mut push_rx) = tokio_mpsc::unbounded_channel::<PushPayload>();
        let notifications = ServerNotificationHub::new(
            Some(Arc::clone(&store)),
            ws_tx.clone(),
            Arc::clone(&ui_event_tx),
            Some(push_tx),
        );
        let mgr = LsPermissionManager::new();
        mgr.set_hooks(LsPermissionHooks {
            inspect: Arc::new(|_| (None, true)),
            resolve: Arc::new(|_, _, _, _, _| Ok(())),
        });

        let put_session = |sid: &str, status: &str, updated_at: &str| {
            hub_store
                .set_kv(
                    "session",
                    sid,
                    &serde_json::json!({
                        "id": sid,
                        "nodeId": "local",
                        "agentType": "antigravity",
                        "workspacePath": "/tmp/demo",
                        "projectName": "DemoProj",
                        "title": "Task",
                        "status": status,
                        "summary": "Done",
                        "updatedAt": updated_at,
                    })
                    .to_string(),
                )
                .unwrap();
        };

        put_session("s-acp-first", "running", "2026-12-23T10:00:00Z");
        put_session("s-ls-first", "running", "2026-12-23T10:00:00Z");
        mgr.poll_once(
            &paths,
            Some(&store),
            &live,
            &hooks,
            &auto_approve,
            &ws_tx,
            &ui_event_tx,
            Some(&notifications),
            10_000,
        );

        // Order 1: ACP completes first, then LS poller observes Idle.
        handle_acp_bridge_event(
            &live,
            &ws_tx,
            &ui_event_tx,
            Some(&notifications),
            None,
            None,
            None,
            None,
            Some(&store),
            AcpEvent::TurnCompleted {
                session_id: "s-acp-first".to_string(),
                cancelled: false,
                error: None,
            },
            11_000,
        );
        put_session("s-acp-first", "idle", "2026-12-23T10:00:02Z");

        // Order 2: LS poller observes Idle first, then ACP completes shortly after.
        put_session("s-ls-first", "idle", "2026-12-23T10:00:02Z");
        mgr.poll_once(
            &paths,
            Some(&store),
            &live,
            &hooks,
            &auto_approve,
            &ws_tx,
            &ui_event_tx,
            Some(&notifications),
            12_000,
        );
        handle_acp_bridge_event(
            &live,
            &ws_tx,
            &ui_event_tx,
            Some(&notifications),
            None,
            None,
            None,
            None,
            Some(&store),
            AcpEvent::TurnCompleted {
                session_id: "s-ls-first".to_string(),
                cancelled: false,
                error: None,
            },
            12_500,
        );

        // Exact permission dedupe if same permission ID arrives from ACP and LS/Hub.
        let perm_info = PendingPermissionInfo {
            id: "perm-shared-1".to_string(),
            session_id: "s-acp-first".to_string(),
            tool_name: "run_command".to_string(),
            summary: "cargo test".to_string(),
            args_json: "{}".to_string(),
            created_at_ms: 12_600,
            questions: Vec::new(),
            parent_session_id: None,
            subagent_name: None,
        };
        handle_acp_bridge_event(
            &live,
            &ws_tx,
            &ui_event_tx,
            Some(&notifications),
            None,
            None,
            None,
            None,
            Some(&store),
            AcpEvent::PermissionRequested(perm_info.clone()),
            12_600,
        );
        notifications.publish(
            build_permission_notification_input(&perm_info, Some("DemoProj"), 12_700),
            12_700,
        );

        let rows = notifications
            .list(&NotificationListFilter::default())
            .unwrap();
        assert_eq!(rows.len(), 3, "got rows: {rows:?}");
        assert_eq!(
            rows.iter()
                .filter(|r| r.dedupe_key.as_deref() == Some("session-done:s-acp-first"))
                .count(),
            1
        );
        assert_eq!(
            rows.iter()
                .filter(|r| r.dedupe_key.as_deref() == Some("session-done:s-ls-first"))
                .count(),
            1
        );
        assert_eq!(
            rows.iter()
                .filter(|r| r.dedupe_key.as_deref() == Some("perm:perm-shared-1"))
                .count(),
            1
        );
        let mut pushes = Vec::new();
        while let Ok(p) = push_rx.try_recv() {
            pushes.push(p);
        }
        assert_eq!(pushes.len(), 3);

        // Preference gating across ACP session_done, session_error, and session_permission.
        notifications
            .update_preferences(&NotificationPreferencesPatch {
                session_done: Some(false),
                session_error: Some(false),
                session_permission: Some(false),
                ..Default::default()
            })
            .unwrap();
        handle_acp_bridge_event(
            &live,
            &ws_tx,
            &ui_event_tx,
            Some(&notifications),
            None,
            None,
            None,
            None,
            Some(&store),
            AcpEvent::TurnCompleted {
                session_id: "s-muted".to_string(),
                cancelled: false,
                error: None,
            },
            13_000,
        );
        handle_acp_bridge_event(
            &live,
            &ws_tx,
            &ui_event_tx,
            Some(&notifications),
            None,
            None,
            None,
            None,
            Some(&store),
            AcpEvent::TurnCompleted {
                session_id: "s-muted".to_string(),
                cancelled: false,
                error: Some("err".to_string()),
            },
            13_100,
        );
        handle_acp_bridge_event(
            &live,
            &ws_tx,
            &ui_event_tx,
            Some(&notifications),
            None,
            None,
            None,
            None,
            Some(&store),
            AcpEvent::PermissionRequested(PendingPermissionInfo {
                id: "perm-muted".to_string(),
                session_id: "s-muted".to_string(),
                tool_name: "run_command".to_string(),
                summary: "ls".to_string(),
                args_json: "{}".to_string(),
                created_at_ms: 13_200,
                questions: Vec::new(),
                parent_session_id: None,
                subagent_name: None,
            }),
            13_200,
        );
        assert_eq!(notifications.unread_count().unwrap(), 3);
        assert!(push_rx.try_recv().is_err());

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn embedded_server_exposes_pr_agent_review_and_runs_startup_sweep() {
        use std::time::{Duration, Instant};

        use agent_desk_core::gitforge::{
            GitForgeHttpRequest, GitForgeHttpResponse, GitProvider, PRAgentReviewRun,
            PRAgentReviewStatus, PRReviewDraft,
        };
        use agent_desk_core::worktree::{PR_REVIEW_WORKTREE_PREFIX, WORKTREE_DIR_NAME};

        struct MockGhUserTransport;
        impl GitForgeHttpTransport for MockGhUserTransport {
            fn send(
                &self,
                req: GitForgeHttpRequest,
            ) -> Result<GitForgeHttpResponse, GitForgeError> {
                if req.url.ends_with("/user") {
                    return Ok(GitForgeHttpResponse {
                        status: 200,
                        headers: HashMap::new(),
                        body: br#"{"login":"dev","avatar_url":""}"#.to_vec(),
                    });
                }
                Ok(GitForgeHttpResponse {
                    status: 404,
                    headers: HashMap::new(),
                    body: b"not found".to_vec(),
                })
            }
        }

        let temp_dir = std::env::temp_dir().join(format!(
            "agent-desk-runtime-pr-sweep-{}-{}",
            std::process::id(),
            now_epoch_ms()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();

        let repo_dir = temp_dir.join("repo");
        let stale_wt = repo_dir
            .join(WORKTREE_DIR_NAME)
            .join(format!("{PR_REVIEW_WORKTREE_PREFIX}stale"));
        let keep_wt = repo_dir.join(WORKTREE_DIR_NAME).join("ad-session-keep");
        std::fs::create_dir_all(&stale_wt).unwrap();
        std::fs::create_dir_all(&keep_wt).unwrap();

        let paths = WorkspacePaths::from_home(&temp_dir);
        let store =
            Arc::new(SettingsStore::open(temp_dir.join(".agent-desk").join("state.db")).unwrap());
        upsert_project(
            &store,
            &paths,
            Project {
                name: "repo".to_string(),
                path: repo_dir.to_string_lossy().into_owned(),
                ..Project::default()
            },
            now_epoch_ms(),
        )
        .unwrap();

        let seed_gf = GitForgeManager::new(
            GitForgeStore::new(paths.hub_db.clone(), Arc::clone(&store)),
            Arc::new(MockGhUserTransport),
            Arc::new(agent_desk_core::gitforge::NoopGitForgeNotifier),
            None,
        );
        let acc = seed_gf
            .add_account(
                GitProvider::Github,
                "GH",
                "https://api.github.com",
                "ghp_test",
            )
            .unwrap();
        let watched = seed_gf
            .add_watched_repo(&acc.id, "acme/repo", false)
            .unwrap();
        seed_gf
            .save_review_draft(
                &watched.id,
                42,
                PRReviewDraft {
                    agent_run: Some(PRAgentReviewRun {
                        run_id: "stale-run".to_string(),
                        status: PRAgentReviewStatus::Running,
                        session_id: "dead-sess".to_string(),
                        started_at: 100,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
            )
            .unwrap();

        let (acp, _rx) = AgentRuntime::new(AcpConfig::default_antigravity(Some(&temp_dir)));
        let acp = Arc::new(acp);
        let keep_awake = Arc::new(KeepAwakeManager::with_inhibitor(Arc::new(NoopInhibitor)));
        let auto_approve = Arc::new(AutoApproveManager::new(AutoApproveConfig::default()));
        let cfg = ServerConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
            home_dir: Some(temp_dir.clone()),
            ..Default::default()
        };

        let handle = start_embedded_server_on_ephemeral_port_for_gitforge_test(
            cfg,
            paths,
            Arc::clone(&acp),
            AppInfo::default(),
            keep_awake,
            Some(store),
            auto_approve,
            Arc::new(MockGhUserTransport),
            None,
        )
        .expect("server should start");

        assert!(handle.pr_review_runner().is_some());
        let gf = handle.git_forge().expect("git_forge should be present");

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let draft = gf.get_review_draft(&watched.id, 42).unwrap().unwrap();
            let run = draft.agent_run.unwrap();
            if !stale_wt.exists() && run.status == PRAgentReviewStatus::Failed {
                assert_eq!(run.error, "Interrupted by server restart");
                assert!(run.finished_at.is_some());
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for startup sweep (stale_exists={}, status={:?})",
                stale_wt.exists(),
                run.status
            );
            std::thread::sleep(Duration::from_millis(20));
        }

        assert!(keep_wt.exists(), "session worktree must be preserved");
        assert!(matches!(
            handle.cancel_pr_agent_review(&watched.id, 42),
            Err(GitForgeError::NotFound(_))
        ));

        handle.shutdown();
        acp.shutdown();
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn idle_agent_reap_constants_and_helper_reap_idle_runtime() {
        assert_eq!(
            IDLE_AGENT_REAP_TIMEOUT,
            std::time::Duration::from_secs(15 * 60)
        );
        assert_eq!(
            IDLE_AGENT_REAP_INTERVAL,
            std::time::Duration::from_secs(60)
        );
        let (acp, _rx) = AgentRuntime::new(AcpConfig {
            home_dir: None,
            binary_path: Some(std::path::PathBuf::from("fake-agy")),
            app_data_dir: "antigravity".to_string(),
            disable_sandbox: true,
            agent_type: agent_desk_core::models::AgentType::Antigravity,
            starter: Arc::new(agent_desk_core::acp::DefaultAcpStarter),
        });
        let acp = Arc::new(acp);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio rt");
        let reaped = rt.block_on(reap_idle_agents_once(
            Arc::clone(&acp),
            IDLE_AGENT_REAP_TIMEOUT,
        ));
        assert_eq!(reaped, 0);
        acp.shutdown();
    }
}
