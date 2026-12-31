use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, RwLock, mpsc};
use std::time::{Duration, Instant};

use agent_desk_core::acp::AgentRuntime;
use agent_desk_core::acp::manager::{
    SendPromptOptions, SessionCreateFailedCallback, SessionCreatedCallback, StartSessionOptions,
};
use agent_desk_core::agent_runtime::ActiveTurnMeta;
use agent_desk_core::agent_store::{agent_type_from_session_id, record_agent_session_created};
use agent_desk_core::attachments::{
    attach_workflow_uploads_to_session, collect_upload_attachment_ids,
    record_message_attachment_binding, remove_message_attachment_binding,
};
use agent_desk_core::auto_approve::{AutoApproveManager, AutoApproveScope};
use agent_desk_core::feature::FeatureBrainstormLauncher;
use agent_desk_core::handoff::{load_effective_session_agent_meta, resolve_peer_owner};
use agent_desk_core::metadata::{
    link_new_session_group_raw, link_new_session_parent_raw, set_session_title,
    set_session_worktree,
};
use agent_desk_core::models::{AgentType, Session, SessionStatus};
use agent_desk_core::notifications::{
    NewNotificationInput, NotificationKind, NotificationSeverity, NotificationTarget,
};
use agent_desk_core::settings_store::SettingsStore;
use agent_desk_core::workflow::{
    MAX_PLANNING_OUTPUT_CHARS, MAX_PREV_OUTPUT_CHARS, WorkflowError, WorkflowNotifier,
    WorkflowPushAlert, WorkflowPushAlertKind, WorkflowSendPromptParams, WorkflowSessionRef,
    WorkflowSessionRunner, WorkflowStartSessionParams, build_dispatched_prompt,
    extract_latest_assistant_output_with_limit, is_tool_only_message_content,
    map_attachment_error_to_workflow, tail_chars,
};
use agent_desk_core::workspace::{
    WorkspacePaths, load_session_messages_with_store, load_workspace_snapshot_with_store,
};
use agent_desk_core::workspace_files::resolve_prompt_attachments;
use tokio::sync::{broadcast, watch};

use crate::hook_bridge::HookBridge;
use crate::live::{ServerLiveState, WsServerMessage};
use crate::notifications::{ServerNotificationHub, split_prefixed_body, trimmed_non_empty};
use crate::routes::{
    ServerUiEvent, canonical_workspace_matches_project, collect_session_projects_for_auto_approve,
    emit_metadata_resync_parts, emit_ui_event_to, extract_project_name_from_path,
    load_merged_snapshot_blocking, now_epoch_ms, read_unpoisoned,
    stop_session_coordinated_blocking, sweep_pending_permissions_for_auto_approve,
    validate_workspace_dir,
};

const NEW_SESSION_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(35);
const HANDSHAKE_POLL_INTERVAL: Duration = Duration::from_millis(25);
const BRIDGE_SYNC_WAIT_TIMEOUT: Duration = Duration::from_millis(500);

struct WorkflowDispatchTarget {
    primary_id: String,
    target_agent: AgentType,
    backend_id: String,
    is_multi_agent: bool,
    remembered_model: Option<String>,
}

fn resolve_workflow_dispatch_target(
    store: Option<&SettingsStore>,
    hub_db: &std::path::Path,
    sid: &str,
    fallback_agent: &AgentType,
) -> WorkflowDispatchTarget {
    let primary_id = resolve_peer_owner(store, hub_db, sid).unwrap_or_else(|| sid.to_string());
    let existing_meta = load_effective_session_agent_meta(store, hub_db, &primary_id)
        .ok()
        .flatten();
    if let Some(meta) = existing_meta
        && meta.is_multi_agent()
    {
        let session_fallback =
            agent_type_from_session_id(&primary_id).unwrap_or_else(|| fallback_agent.clone());
        let primary_agent = meta.primary_agent(&session_fallback);
        let active_agent = meta.active_agent_or(fallback_agent);
        if let Some(backend_id) =
            meta.backend_session_id_for(&primary_id, &primary_agent, &active_agent)
        {
            let remembered_model = meta.model_for_agent(&active_agent);
            return WorkflowDispatchTarget {
                primary_id,
                target_agent: active_agent,
                backend_id,
                is_multi_agent: true,
                remembered_model,
            };
        }
        let remembered_model = meta.model_for_agent(&primary_agent);
        return WorkflowDispatchTarget {
            backend_id: primary_id.clone(),
            primary_id,
            target_agent: primary_agent,
            is_multi_agent: true,
            remembered_model,
        };
    }

    WorkflowDispatchTarget {
        primary_id,
        target_agent: fallback_agent.clone(),
        backend_id: sid.to_string(),
        is_multi_agent: false,
        remembered_model: None,
    }
}

#[derive(Debug, Default)]
struct BridgeSyncInner {
    closed: bool,
    session_created_counts: HashMap<String, usize>,
    turn_started_counts: HashMap<String, usize>,
    pending_workflow_sessions: HashMap<String, usize>,
}

/// Synchronizes workflow session launches and prompt dispatches with `agent-desk-acp-bridge`
/// so [`ServerLiveState`] reflects `SessionCreated` / `TurnStarted` before `WorkflowEngine`
/// queries `get_session`.
#[derive(Debug, Default)]
pub(crate) struct AcpBridgeSync {
    mu: Mutex<BridgeSyncInner>,
    cv: Condvar,
}

impl AcpBridgeSync {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn record_session_created(&self, session_id: &str) {
        let sid = session_id.trim();
        if sid.is_empty() {
            return;
        }
        let mut guard = self
            .mu
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = guard
            .session_created_counts
            .entry(sid.to_string())
            .or_insert(0);
        *entry = entry.saturating_add(1);
        self.cv.notify_all();
    }

    pub(crate) fn record_turn_started(&self, session_id: &str) {
        let sid = session_id.trim();
        if sid.is_empty() {
            return;
        }
        let mut guard = self
            .mu
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entry = guard
            .turn_started_counts
            .entry(sid.to_string())
            .or_insert(0);
        *entry = entry.saturating_add(1);
        self.cv.notify_all();
    }

    pub(crate) fn mark_pending_workflow_session(&self, session_id: &str) {
        let sid = session_id.trim();
        if sid.is_empty() {
            return;
        }
        let mut guard = self
            .mu
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let count = guard
            .pending_workflow_sessions
            .entry(sid.to_string())
            .or_insert(0);
        *count = count.saturating_add(1);
    }

    pub(crate) fn clear_pending_workflow_session(&self, session_id: &str) -> bool {
        let sid = session_id.trim();
        if sid.is_empty() {
            return false;
        }
        let mut guard = self
            .mu
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match guard.pending_workflow_sessions.get_mut(sid) {
            Some(count) if *count > 1 => {
                *count -= 1;
                true
            }
            Some(_) => {
                guard.pending_workflow_sessions.remove(sid);
                true
            }
            None => false,
        }
    }

    pub(crate) fn mark_closed(&self) {
        let mut guard = self
            .mu
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.closed = true;
        self.cv.notify_all();
    }

    pub(crate) fn session_created_seq(&self, session_id: &str) -> usize {
        let sid = session_id.trim();
        if sid.is_empty() {
            return 0;
        }
        let guard = self
            .mu
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.session_created_counts.get(sid).copied().unwrap_or(0)
    }

    pub(crate) fn turn_started_seq(&self, session_id: &str) -> usize {
        let sid = session_id.trim();
        if sid.is_empty() {
            return 0;
        }
        let guard = self
            .mu
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.turn_started_counts.get(sid).copied().unwrap_or(0)
    }

    fn wait_for_session_created(
        &self,
        session_id: &str,
        prev_seq: usize,
        shutdown_rx: &watch::Receiver<bool>,
        timeout: Duration,
    ) {
        self.wait_until(
            |inner| {
                inner
                    .session_created_counts
                    .get(session_id)
                    .copied()
                    .unwrap_or(0)
                    > prev_seq
            },
            shutdown_rx,
            timeout,
        );
    }

    fn wait_for_turn_started(
        &self,
        session_id: &str,
        prev_seq: usize,
        shutdown_rx: &watch::Receiver<bool>,
        timeout: Duration,
    ) {
        self.wait_until(
            |inner| {
                inner
                    .turn_started_counts
                    .get(session_id)
                    .copied()
                    .unwrap_or(0)
                    > prev_seq
            },
            shutdown_rx,
            timeout,
        );
    }

    fn wait_until(
        &self,
        pred: impl Fn(&BridgeSyncInner) -> bool,
        shutdown_rx: &watch::Receiver<bool>,
        timeout: Duration,
    ) {
        let deadline = Instant::now() + timeout;
        let mut guard = self
            .mu
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while !guard.closed && !*shutdown_rx.borrow() && !pred(&guard) {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let wait_for = deadline
                .saturating_duration_since(now)
                .min(HANDSHAKE_POLL_INTERVAL);
            let (next_guard, _) = self
                .cv
                .wait_timeout(guard, wait_for)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard = next_guard;
        }
    }
}

/// [`WorkflowSessionRunner`] implementation backed by the embedded server's ACP, live overlay,
/// HookBridge, and SQLite/disk stores.
pub(crate) struct ServerWorkflowRunner {
    pub(crate) paths: WorkspacePaths,
    pub(crate) allowed_roots: Arc<RwLock<Option<Vec<PathBuf>>>>,
    pub(crate) home_dir: Option<PathBuf>,
    pub(crate) settings_store: Option<Arc<SettingsStore>>,
    pub(crate) acp: Arc<AgentRuntime>,
    pub(crate) auto_approve: Arc<AutoApproveManager>,
    pub(crate) hook_bridge: Arc<HookBridge>,
    pub(crate) live: Arc<RwLock<ServerLiveState>>,
    pub(crate) queued_sessions: Arc<RwLock<HashSet<String>>>,
    pub(crate) ws_tx: broadcast::Sender<WsServerMessage>,
    pub(crate) ui_event_tx: Arc<Mutex<Vec<mpsc::Sender<ServerUiEvent>>>>,
    pub(crate) shutdown_rx: watch::Receiver<bool>,
    pub(crate) bridge_sync: Arc<AcpBridgeSync>,
}

impl ServerWorkflowRunner {
    fn current_allowed_roots(&self) -> Option<Vec<PathBuf>> {
        read_unpoisoned(&self.allowed_roots).clone()
    }

    fn validate_agent_for_dispatch(
        &self,
        agent_type: &AgentType,
    ) -> Result<Option<String>, WorkflowError> {
        let settings_default_model = {
            let live = read_unpoisoned(&self.live);
            if !live.coding_agent_settings.is_enabled(agent_type) {
                return Err(WorkflowError::InvalidInput {
                    code: "agent_disabled",
                    message: format!(
                        "Coding agent is disabled in Settings ({})",
                        agent_type.display_name()
                    ),
                });
            }
            live.coding_agent_settings
                .default_model_for(agent_type)
                .map(str::to_string)
        };
        if !self.acp.has_agent(agent_type) {
            return Err(WorkflowError::InvalidInput {
                code: "agent_unavailable",
                message: format!(
                    "Coding agent is unavailable ({})",
                    agent_type.display_name()
                ),
            });
        }
        Ok(settings_default_model)
    }

    fn extract_session_output_with_limit(
        &self,
        session_id: &str,
        max_chars: usize,
        use_raw_cache: bool,
    ) -> String {
        let sid = session_id.trim();
        if sid.is_empty() {
            return String::new();
        }

        let (live_output, synth_summary) = {
            let live = read_unpoisoned(&self.live);
            let cached = if use_raw_cache {
                live.last_completed_outputs_raw
                    .get(sid)
                    .or_else(|| live.last_completed_outputs.get(sid))
            } else {
                live.last_completed_outputs.get(sid)
            };
            (
                cached.cloned(),
                live.synthetic_sessions
                    .get(sid)
                    .map(|s| s.summary.clone())
                    .unwrap_or_default(),
            )
        };
        if let Some(ref raw) = live_output {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && !is_tool_only_message_content(trimmed) {
                return tail_chars(trimmed, max_chars);
            }
        }

        let session = load_merged_snapshot_blocking(
            &self.paths,
            self.settings_store.as_deref(),
            &self.live,
            now_epoch_ms(),
        )
        .ok()
        .and_then(|(meta, _)| meta.snapshot.sessions.into_iter().find(|s| s.id == sid))
        .unwrap_or_else(|| Session {
            id: sid.to_string(),
            agent_type: agent_type_from_session_id(sid).unwrap_or(AgentType::Antigravity),
            summary: synth_summary,
            ..Session::default()
        });

        let messages =
            load_session_messages_with_store(&self.paths, &session, self.settings_store.as_deref())
                .unwrap_or_default();

        extract_latest_assistant_output_with_limit(
            live_output.as_deref(),
            &messages,
            &session.summary,
            max_chars,
        )
    }
}

impl WorkflowSessionRunner for ServerWorkflowRunner {
    fn validate_workspace_path(&self, raw_path: &str) -> Result<(String, String), WorkflowError> {
        let allowed_roots = self.current_allowed_roots();
        let canonical =
            validate_workspace_dir(raw_path, allowed_roots.as_deref()).map_err(|err| {
                WorkflowError::InvalidInput {
                    code: "invalid_workspace",
                    message: err.message,
                }
            })?;
        let clean_ws = canonical.to_string_lossy().into_owned();

        let matched_project = load_workspace_snapshot_with_store(
            &self.paths,
            self.settings_store.as_deref(),
            now_epoch_ms(),
        )
        .ok()
        .and_then(|snap| {
            snap.projects
                .into_iter()
                .find(|proj| canonical_workspace_matches_project(&canonical, proj))
                .map(|proj| proj.name.trim().to_string())
                .filter(|name| !name.is_empty())
        });

        let project_name = matched_project
            .or_else(|| extract_project_name_from_path(&clean_ws))
            .unwrap_or_else(|| "Workspace".to_string());

        Ok((clean_ws, project_name))
    }

    fn get_session(&self, session_id: &str) -> Option<WorkflowSessionRef> {
        let sid = session_id.trim();
        if sid.is_empty() {
            return None;
        }

        let (meta, _overrides) = load_merged_snapshot_blocking(
            &self.paths,
            self.settings_store.as_deref(),
            &self.live,
            now_epoch_ms(),
        )
        .ok()?;
        let session = meta
            .snapshot
            .sessions
            .into_iter()
            .find(|sess| sess.id == sid)?;

        let (live_has_turn, live_has_perm) = {
            let live = read_unpoisoned(&self.live);
            (
                live.streaming_turns.contains_key(sid),
                live.pending_permissions
                    .values()
                    .any(|perm| perm.belongs_to_session(sid)),
            )
        };
        let hook_has_perm = self.hook_bridge.has_pending_for_session(sid);
        let has_queued_prompts = read_unpoisoned(&self.queued_sessions).contains(sid);

        let is_local_busy = live_has_turn || live_has_perm || hook_has_perm;
        let status = if hook_has_perm || live_has_perm {
            SessionStatus::WaitingPermission
        } else if live_has_turn && session.status != SessionStatus::WaitingPermission {
            SessionStatus::Running
        } else {
            session.status
        };
        let is_external_busy = !is_local_busy
            && matches!(
                status,
                SessionStatus::Running | SessionStatus::WaitingPermission
            );

        let trimmed_ws = session.workspace_path.trim();
        let workspace_path = if trimmed_ws.is_empty() || trimmed_ws.contains('\0') {
            String::new()
        } else {
            std::fs::canonicalize(trimmed_ws)
                .map(|canon| canon.to_string_lossy().into_owned())
                .unwrap_or_else(|_| trimmed_ws.to_string())
        };

        Some(WorkflowSessionRef {
            id: session.id,
            workspace_path,
            project_name: session.project_name,
            title: session.title,
            summary: session.summary,
            agent_type: session.agent_type,
            status,
            is_local_busy,
            is_external_busy,
            has_queued_prompts,
            parent_session_id: session.parent_session_id,
            group_id: session.group_id,
        })
    }

    fn is_session_busy(&self, session_id: &str) -> bool {
        let sid = session_id.trim();
        if sid.is_empty() {
            return false;
        }
        let live_busy = {
            let live = read_unpoisoned(&self.live);
            live.streaming_turns.contains_key(sid)
                || live
                    .pending_permissions
                    .values()
                    .any(|perm| perm.belongs_to_session(sid))
        };
        live_busy || self.hook_bridge.has_pending_for_session(sid)
    }

    fn extract_session_output(&self, session_id: &str) -> String {
        self.extract_session_output_with_limit(session_id, MAX_PREV_OUTPUT_CHARS, false)
    }

    fn extract_session_output_raw(&self, session_id: &str) -> String {
        self.extract_session_output_with_limit(session_id, MAX_PLANNING_OUTPUT_CHARS, true)
    }

    fn validate_and_normalize_step_attachments(
        &self,
        attachments: &[agent_desk_core::models::PromptAttachment],
        workspace_path: &str,
        allowed_workflow_run_id: Option<&str>,
    ) -> Result<Vec<agent_desk_core::models::PromptAttachment>, WorkflowError> {
        let allowed_roots = self.current_allowed_roots();
        let resolved = resolve_prompt_attachments(
            self.settings_store.as_deref(),
            Some(self.paths.hub_db.as_path()),
            Some(workspace_path),
            attachments,
            allowed_roots.as_deref(),
            self.home_dir.as_deref(),
            None,
            allowed_workflow_run_id,
        )
        .map_err(map_attachment_error_to_workflow)?;
        Ok(resolved.into_iter().map(|r| r.attachment).collect())
    }

    fn start_new_session(
        &self,
        params: WorkflowStartSessionParams,
    ) -> Result<String, WorkflowError> {
        let WorkflowStartSessionParams {
            workflow_run_id,
            agent_type,
            workspace_path,
            prompt,
            attachments,
            model,
            hidden_context,
            session_title,
            parent_session_id,
            group_id,
            worktree,
        } = params;
        let settings_default_model = self.validate_agent_for_dispatch(&agent_type)?;
        if prompt.trim().is_empty() && attachments.is_empty() {
            return Err(WorkflowError::InvalidInput {
                code: "invalid_prompt",
                message: "prompt must not be empty".to_string(),
            });
        }
        let allowed_roots = self.current_allowed_roots();
        let canonical_ws = validate_workspace_dir(&workspace_path, allowed_roots.as_deref())
            .map_err(|err| WorkflowError::InvalidInput {
                code: "invalid_workspace",
                message: err.message,
            })?;
        let clean_ws = canonical_ws.to_string_lossy().into_owned();
        let normalized_model = model
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty())
            .or(settings_default_model);
        let dispatched_prompt = build_dispatched_prompt(hidden_context.as_deref(), &prompt);
        let resolved = resolve_prompt_attachments(
            self.settings_store.as_deref(),
            Some(self.paths.hub_db.as_path()),
            Some(&clean_ws),
            &attachments,
            allowed_roots.as_deref(),
            self.home_dir.as_deref(),
            None,
            Some(workflow_run_id.as_str()).filter(|s| !s.trim().is_empty()),
        )
        .map_err(map_attachment_error_to_workflow)?;
        let upload_ids =
            collect_upload_attachment_ids(&[agent_desk_core::workflow::WorkflowStepSpec {
                attachments: resolved.iter().map(|r| r.attachment.clone()).collect(),
                ..Default::default()
            }]);
        let dispatched_content = agent_desk_core::acp::build_acp_prompt_text(
            dispatched_prompt.as_deref().unwrap_or(&prompt),
            &resolved,
        );

        let clean_title = session_title
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        let clean_parent = parent_session_id
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty());
        let clean_group = if clean_parent.is_some() {
            None
        } else {
            group_id
                .map(|g| g.trim().to_string())
                .filter(|g| !g.is_empty())
        };

        let (tx_ok, rx) = mpsc::sync_channel::<Result<(String, usize), String>>(1);
        let tx_err = tx_ok.clone();
        let store_opt = self.settings_store.clone();
        let ws_tx = self.ws_tx.clone();
        let ui_event_tx = Arc::clone(&self.ui_event_tx);
        let bridge_sync = Arc::clone(&self.bridge_sync);
        let workflow_run_id_for_cb = workflow_run_id.clone();
        let prompt_for_cb = prompt.clone();
        let dispatched_content_for_cb = dispatched_content.clone();
        let resolved_for_cb = resolved
            .iter()
            .map(|r| r.attachment.clone())
            .collect::<Vec<_>>();
        let upload_ids_for_cb = upload_ids.clone();
        let record_agent = agent_type.clone();
        let ws_for_cb = clean_ws.clone();
        let project_path_for_name = worktree
            .as_ref()
            .map(|wt| wt.repo_root.trim())
            .filter(|r| !r.is_empty())
            .unwrap_or(&clean_ws);
        let project_for_cb = extract_project_name_from_path(project_path_for_name)
            .unwrap_or_else(|| "workspace".to_string());
        let worktree_for_cb = worktree.filter(|wt| !wt.repo_root.trim().is_empty());
        let _paths_for_cb = self.paths.clone();
        let live_for_cb = Arc::clone(&self.live);

        let on_created: SessionCreatedCallback = Box::new(move |new_sid: &str| {
            let mut updated_metadata = false;
            if let Some(ref store) = store_opt {
                let now_ms = now_epoch_ms();
                if matches!(
                    record_agent,
                    AgentType::Cline
                        | AgentType::Cursor
                        | AgentType::Devin
                        | AgentType::OpenCode
                        | AgentType::Codex
                ) {
                    if let Err(err) = record_agent_session_created(
                        store,
                        &record_agent,
                        new_sid,
                        &ws_for_cb,
                        &project_for_cb,
                        &prompt_for_cb,
                        now_ms,
                    ) {
                        eprintln!(
                            "[agent-desk-server] warning: failed to save workflow {} session {new_sid}: {err}",
                            record_agent.display_name()
                        );
                    } else {
                        updated_metadata = true;
                    }
                }
                if let Some(ref parent_id) = clean_parent {
                    if let Err(err) = link_new_session_parent_raw(store, new_sid, parent_id, now_ms)
                    {
                        eprintln!(
                            "[agent-desk-server] warning: failed to link workflow parent for {new_sid}: {err}"
                        );
                    } else {
                        updated_metadata = true;
                    }
                } else if let Some(ref grp_id) = clean_group {
                    if let Err(err) = link_new_session_group_raw(store, new_sid, grp_id, now_ms) {
                        eprintln!(
                            "[agent-desk-server] warning: failed to link workflow group for {new_sid}: {err}"
                        );
                    } else {
                        updated_metadata = true;
                    }
                }
                if let Some(ref title) = clean_title {
                    if let Err(err) = set_session_title(store, new_sid, title) {
                        eprintln!(
                            "[agent-desk-server] warning: failed to set workflow session title for {new_sid}: {err}"
                        );
                    } else {
                        updated_metadata = true;
                    }
                }
                if let Some(ref wt_info) = worktree_for_cb {
                    if let Err(err) = set_session_worktree(store, new_sid, wt_info) {
                        eprintln!(
                            "[agent-desk-server] warning: failed to save workflow session worktree for {new_sid}: {err}"
                        );
                    } else {
                        updated_metadata = true;
                    }
                }
                if !resolved_for_cb.is_empty() {
                    let binding = agent_desk_core::attachments::MessageAttachmentBinding {
                        id: String::new(),
                        session_id: new_sid.to_string(),
                        clean_content: prompt_for_cb.clone(),
                        dispatched_content: dispatched_content_for_cb.clone(),
                        normalized_match_keys: Vec::new(),
                        baseline_user_count: 0,
                        attachments: resolved_for_cb.clone(),
                        created_at_ms: now_epoch_ms(),
                    };
                    if let Err(err) = record_message_attachment_binding(store, binding) {
                        eprintln!(
                            "[agent-desk-server] warning: failed to record workflow attachment binding for {new_sid}: {err}"
                        );
                    }
                    if !workflow_run_id_for_cb.trim().is_empty()
                        && let Err(err) = attach_workflow_uploads_to_session(
                            store,
                            &workflow_run_id_for_cb,
                            new_sid,
                            &upload_ids_for_cb,
                        )
                    {
                        eprintln!(
                            "[agent-desk-server] warning: failed to attach workflow uploads for {new_sid}: {err}"
                        );
                    }
                }
            }
            if updated_metadata {
                emit_metadata_resync_parts(&ws_tx, &ui_event_tx);
            }
            let _ = &live_for_cb;
            bridge_sync.mark_pending_workflow_session(new_sid);
            let seq_before = bridge_sync.session_created_seq(new_sid);
            let _ = tx_ok.send(Ok((new_sid.to_string(), seq_before)));
        });

        let on_create_failed: SessionCreateFailedCallback = Box::new(move |err: String| {
            let _ = tx_err.send(Err(err));
        });

        self.acp
            .start_session_for_agent(
                agent_type,
                clean_ws,
                prompt,
                StartSessionOptions {
                    model: normalized_model,
                    dispatched_prompt,
                    attachments: resolved,
                    on_created: Some(on_created),
                    on_create_failed: Some(on_create_failed),
                    suppress_create_failed_event: false,
                },
            )
            .map_err(|err| WorkflowError::RunnerUnavailable(err.to_string()))?;

        let deadline = Instant::now() + NEW_SESSION_HANDSHAKE_TIMEOUT;
        loop {
            if *self.shutdown_rx.borrow() {
                return Err(WorkflowError::RunnerUnavailable(
                    "Workflow server shutting down".to_string(),
                ));
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(WorkflowError::RunnerUnavailable(
                    "Timed out waiting for ACP session creation".to_string(),
                ));
            }
            let wait_for = deadline
                .saturating_duration_since(now)
                .min(HANDSHAKE_POLL_INTERVAL);
            match rx.recv_timeout(wait_for) {
                Ok(Ok((new_sid, seq_before))) => {
                    self.bridge_sync.wait_for_session_created(
                        &new_sid,
                        seq_before,
                        &self.shutdown_rx,
                        BRIDGE_SYNC_WAIT_TIMEOUT,
                    );
                    return Ok(new_sid);
                }
                Ok(Err(msg)) => return Err(WorkflowError::RunnerUnavailable(msg)),
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(WorkflowError::RunnerUnavailable(
                        "ACP session creation worker disconnected".to_string(),
                    ));
                }
            }
        }
    }

    fn send_prompt(&self, params: WorkflowSendPromptParams) -> Result<(), WorkflowError> {
        let WorkflowSendPromptParams {
            workflow_run_id,
            session_id,
            workspace_path,
            prompt,
            attachments,
            model,
            hidden_context,
        } = params;
        let sid = session_id.trim();
        if sid.is_empty() {
            return Err(WorkflowError::InvalidInput {
                code: "invalid_session_id",
                message: "session_id must not be empty".to_string(),
            });
        }
        if prompt.trim().is_empty() && attachments.is_empty() {
            return Err(WorkflowError::InvalidInput {
                code: "invalid_prompt",
                message: "prompt must not be empty".to_string(),
            });
        }
        let allowed_roots = self.current_allowed_roots();
        let canonical_ws = validate_workspace_dir(&workspace_path, allowed_roots.as_deref())
            .map_err(|err| WorkflowError::InvalidInput {
                code: "invalid_workspace",
                message: err.message,
            })?;
        let clean_ws = canonical_ws.to_string_lossy().into_owned();
        let session_agent_type = self
            .get_session(sid)
            .map(|s| s.agent_type)
            .or_else(|| agent_type_from_session_id(sid))
            .unwrap_or(AgentType::Antigravity);
        let dispatch_target = resolve_workflow_dispatch_target(
            self.settings_store.as_deref(),
            &self.paths.hub_db,
            sid,
            &session_agent_type,
        );
        let settings_default_model =
            self.validate_agent_for_dispatch(&dispatch_target.target_agent)?;
        let normalized_model = model
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty())
            .or(dispatch_target.remembered_model)
            .or(settings_default_model);
        let dispatched_prompt = build_dispatched_prompt(hidden_context.as_deref(), &prompt);
        let resolved = resolve_prompt_attachments(
            self.settings_store.as_deref(),
            Some(self.paths.hub_db.as_path()),
            Some(&clean_ws),
            &attachments,
            allowed_roots.as_deref(),
            self.home_dir.as_deref(),
            Some(sid),
            Some(workflow_run_id.as_str()).filter(|s| !s.trim().is_empty()),
        )
        .map_err(map_attachment_error_to_workflow)?;
        let upload_ids =
            collect_upload_attachment_ids(&[agent_desk_core::workflow::WorkflowStepSpec {
                attachments: resolved.iter().map(|r| r.attachment.clone()).collect(),
                ..Default::default()
            }]);
        let dispatched_content = agent_desk_core::acp::build_acp_prompt_text(
            dispatched_prompt.as_deref().unwrap_or(&prompt),
            &resolved,
        );
        let baseline_user_count = {
            let merged = load_merged_snapshot_blocking(
                &self.paths,
                self.settings_store.as_deref(),
                &self.live,
                now_epoch_ms(),
            )
            .map(|(meta, _)| meta)
            .ok();
            if let Some(meta) = merged {
                if let Some(session) = meta.snapshot.sessions.iter().find(|s| s.id == sid) {
                    load_session_messages_with_store(
                        &self.paths,
                        session,
                        self.settings_store.as_deref(),
                    )
                    .unwrap_or_default()
                    .iter()
                    .filter(|m| m.role == "user" && !m.is_branch_context)
                    .count()
                } else {
                    0
                }
            } else {
                0
            }
        };
        let attachment_attachments: Vec<_> =
            resolved.iter().map(|r| r.attachment.clone()).collect();
        let mut binding_id: Option<String> = None;
        if !attachment_attachments.is_empty()
            && let Some(store) = self.settings_store.as_ref()
        {
            let binding = agent_desk_core::attachments::MessageAttachmentBinding {
                id: String::new(),
                session_id: sid.to_string(),
                clean_content: prompt.clone(),
                dispatched_content: dispatched_content.clone(),
                normalized_match_keys: Vec::new(),
                baseline_user_count,
                attachments: attachment_attachments.clone(),
                created_at_ms: now_epoch_ms(),
            };
            let bid = record_message_attachment_binding(store.as_ref(), binding)
                .map_err(map_attachment_error_to_workflow)?;
            if !bid.is_empty() {
                binding_id = Some(bid);
            }
        }

        let seq_before = self
            .bridge_sync
            .turn_started_seq(&dispatch_target.primary_id);
        if dispatch_target.is_multi_agent {
            if dispatch_target.backend_id != dispatch_target.primary_id {
                self.acp.register_peer_route(
                    &dispatch_target.backend_id,
                    &dispatch_target.primary_id,
                    dispatch_target.target_agent.clone(),
                    normalized_model.clone(),
                );
            }
            self.acp.set_active_turn_meta(
                &dispatch_target.primary_id,
                ActiveTurnMeta {
                    agent_type: dispatch_target.target_agent.clone(),
                    model: normalized_model.clone(),
                    backend_session_id: dispatch_target.backend_id.clone(),
                },
            );
        }
        let send_res = self.acp.send_prompt_for_agent(
            dispatch_target.target_agent,
            dispatch_target.backend_id,
            clean_ws,
            prompt,
            SendPromptOptions {
                model: normalized_model,
                dispatched_prompt,
                attachments: resolved,
            },
        );
        if let Err(err) = send_res {
            if dispatch_target.is_multi_agent {
                self.acp.clear_active_turn_meta(&dispatch_target.primary_id);
            }
            if let (Some(store), Some(bid)) = (self.settings_store.as_ref(), binding_id.as_deref())
            {
                let _ = remove_message_attachment_binding(store, sid, bid);
            }
            let msg = err.to_string();
            if msg
                .to_ascii_lowercase()
                .contains("already has an active turn")
            {
                return Err(WorkflowError::Conflict {
                    code: "session_active",
                    message: msg,
                });
            }
            return Err(WorkflowError::RunnerUnavailable(msg));
        }

        if let Some(store) = self.settings_store.as_ref()
            && !workflow_run_id.trim().is_empty()
            && !upload_ids.is_empty()
        {
            attach_workflow_uploads_to_session(store, &workflow_run_id, sid, &upload_ids)
                .map_err(map_attachment_error_to_workflow)?;
        }

        self.bridge_sync.wait_for_turn_started(
            &dispatch_target.primary_id,
            seq_before,
            &self.shutdown_rx,
            BRIDGE_SYNC_WAIT_TIMEOUT,
        );
        Ok(())
    }

    fn stop_session(&self, session_id: &str) -> bool {
        let sid = session_id.trim();
        if sid.is_empty() {
            return false;
        }
        stop_session_coordinated_blocking(
            &self.acp,
            &self.hook_bridge,
            &self.live,
            &self.ws_tx,
            &self.ui_event_tx,
            &self.paths,
            self.settings_store.as_deref(),
            sid,
        )
        .is_ok()
    }
}

/// [`WorkflowNotifier`] implementation forwarding state changes to WS/UI resync, push alerts to
/// `PushService`, and per-run auto-approve sweeps across ACP + Hook permissions.
impl FeatureBrainstormLauncher for ServerWorkflowRunner {
    fn start_brainstorm_session(
        &self,
        workspace_path: &str,
        title: &str,
        group_id: &str,
        agent_type: AgentType,
        model: &str,
        auto_approve: bool,
        prompt: &str,
        _now_ms: i64,
    ) -> Result<String, String> {
        let model_opt = {
            let trimmed = model.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        };
        let title_opt = {
            let trimmed = title.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        };
        let group_opt = {
            let trimmed = group_id.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        };
        let sid = self
            .start_new_session(WorkflowStartSessionParams {
                workflow_run_id: String::new(),
                agent_type,
                workspace_path: workspace_path.to_string(),
                prompt: prompt.to_string(),
                attachments: Vec::new(),
                model: model_opt,
                hidden_context: None,
                session_title: title_opt,
                parent_session_id: None,
                group_id: group_opt,
                worktree: None,
            })
            .map_err(|err| err.to_string())?;
        if auto_approve {
            let trimmed_sid = sid.trim();
            if !trimmed_sid.is_empty() {
                match self.auto_approve.set_scope_persisted(
                    AutoApproveScope::Session,
                    Some(trimmed_sid),
                    true,
                    self.settings_store.as_deref(),
                ) {
                    Ok(cfg) => {
                        let _ = self.ws_tx.send(WsServerMessage::AutoApproveChanged {
                            auto_approve: cfg.clone(),
                        });
                        emit_ui_event_to(&self.ui_event_tx, ServerUiEvent::AutoApproveChanged(cfg));
                    }
                    Err(err) => {
                        eprintln!(
                            "[agent-desk-server] warning: failed to persist brainstorm auto-approve for {trimmed_sid}: {err}"
                        );
                    }
                }
                let effective_cfg = self.auto_approve.effective_config();
                let session_projects = collect_session_projects_for_auto_approve(
                    &self.paths,
                    self.settings_store.as_deref(),
                    &self.live,
                    now_epoch_ms(),
                );
                let _ = sweep_pending_permissions_for_auto_approve(
                    &self.acp,
                    &self.hook_bridge,
                    &self.live,
                    &self.ws_tx,
                    &self.ui_event_tx,
                    &effective_cfg,
                    &session_projects,
                );
            }
        }
        Ok(sid)
    }
}

/// Builds a normalized [`NewNotificationInput`] for a workflow checkpoint or status alert.
pub(crate) fn build_workflow_notification_input(
    alert: &WorkflowPushAlert,
    now_ms: i64,
) -> NewNotificationInput {
    let (kind, severity) = match alert.alert_kind {
        WorkflowPushAlertKind::Checkpoint => (
            NotificationKind::WorkflowCheckpoint,
            NotificationSeverity::Warning,
        ),
        WorkflowPushAlertKind::Completed => (
            NotificationKind::WorkflowStatus,
            NotificationSeverity::Success,
        ),
        WorkflowPushAlertKind::Error => (
            NotificationKind::WorkflowStatus,
            NotificationSeverity::Error,
        ),
        WorkflowPushAlertKind::Paused => (
            NotificationKind::WorkflowStatus,
            NotificationSeverity::Warning,
        ),
    };
    let title = trimmed_non_empty(&alert.title).unwrap_or_else(|| kind.default_title().to_string());
    let (subtitle, mut body) = split_prefixed_body(&alert.workflow_name, &alert.body);
    if subtitle.is_none() && body.is_empty() {
        body = kind.default_body().to_string();
    }

    let run_id = alert.run_id.trim();
    let feature_id = trimmed_non_empty(&alert.feature_id);
    let session_id = trimmed_non_empty(&alert.session_id);
    let target = (!run_id.is_empty() || feature_id.is_some() || session_id.is_some()).then(|| {
        NotificationTarget::WorkflowRun {
            run_id: run_id.to_string(),
            feature_id,
            session_id,
        }
    });

    let tag = alert.tag.trim();
    let dedupe_key = match alert.alert_kind {
        WorkflowPushAlertKind::Checkpoint => {
            let legacy_prefix = format!("wf-cp-{run_id}-");
            if !run_id.is_empty()
                && let Some(step_id) = tag.strip_prefix(&legacy_prefix)
                && !step_id.trim().is_empty()
            {
                Some(format!("wf-cp:{run_id}:{}", step_id.trim()))
            } else if tag.starts_with("wf-cp:") {
                Some(tag.to_string())
            } else if let Some(rest) = tag.strip_prefix("wf-cp-")
                && !rest.trim().is_empty()
            {
                Some(format!("wf-cp:{}", rest.trim()))
            } else if !run_id.is_empty() {
                Some(format!("wf-cp:{run_id}"))
            } else {
                trimmed_non_empty(tag)
            }
        }
        WorkflowPushAlertKind::Completed => (!run_id.is_empty())
            .then(|| format!("wf-done:{run_id}"))
            .or_else(|| trimmed_non_empty(tag)),
        WorkflowPushAlertKind::Error => (!run_id.is_empty())
            .then(|| format!("wf-err:{run_id}"))
            .or_else(|| trimmed_non_empty(tag)),
        WorkflowPushAlertKind::Paused => (!run_id.is_empty())
            .then(|| format!("wf-pause:{run_id}"))
            .or_else(|| trimmed_non_empty(tag)),
    };

    NewNotificationInput {
        kind,
        severity: Some(severity),
        title,
        subtitle,
        body,
        project_name: trimmed_non_empty(&alert.project_name),
        target,
        dedupe_key,
        created_at_ms: Some(now_ms),
    }
}

pub(crate) struct ServerWorkflowNotifier {
    pub(crate) paths: WorkspacePaths,
    pub(crate) settings_store: Option<Arc<SettingsStore>>,
    pub(crate) acp: Arc<AgentRuntime>,
    pub(crate) auto_approve: Arc<AutoApproveManager>,
    pub(crate) hook_bridge: Arc<HookBridge>,
    pub(crate) live: Arc<RwLock<ServerLiveState>>,
    pub(crate) ws_tx: broadcast::Sender<WsServerMessage>,
    pub(crate) ui_event_tx: Arc<Mutex<Vec<mpsc::Sender<ServerUiEvent>>>>,
    pub(crate) notifications: Arc<ServerNotificationHub>,
}

impl WorkflowNotifier for ServerWorkflowNotifier {
    fn on_state_changed(&self) {
        emit_metadata_resync_parts(&self.ws_tx, &self.ui_event_tx);
    }

    fn on_push(&self, alert: WorkflowPushAlert) {
        let now_ms = now_epoch_ms();
        self.notifications
            .publish(build_workflow_notification_input(&alert, now_ms), now_ms);
    }

    fn sweep_auto_approve_for_run(&self) {
        let effective_cfg = self.auto_approve.effective_config();
        let session_projects = collect_session_projects_for_auto_approve(
            &self.paths,
            self.settings_store.as_deref(),
            &self.live,
            now_epoch_ms(),
        );
        let _ = sweep_pending_permissions_for_auto_approve(
            &self.acp,
            &self.hook_bridge,
            &self.live,
            &self.ws_tx,
            &self.ui_event_tx,
            &effective_cfg,
            &session_projects,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_desk_core::acp::{AcpConfig, AcpEvent, AcpUpdateKind};
    use agent_desk_core::models::Session;
    use agent_desk_core::workspace::subagent_transcript_path;

    fn make_test_runner(temp_dir: &std::path::Path) -> (ServerWorkflowRunner, Arc<SettingsStore>) {
        let paths = WorkspacePaths::from_home(temp_dir);
        let store =
            Arc::new(SettingsStore::open(temp_dir.join(".agent-desk").join("state.db")).unwrap());
        let (acp, _rx) = AgentRuntime::new(AcpConfig::default_antigravity(Some(temp_dir)));
        let (ws_tx, _) = broadcast::channel(16);
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        let runner = ServerWorkflowRunner {
            paths,
            allowed_roots: Arc::new(RwLock::new(None)),
            home_dir: None,
            settings_store: Some(Arc::clone(&store)),
            acp: Arc::new(acp),
            auto_approve: Arc::new(AutoApproveManager::new(Default::default())),
            hook_bridge: Arc::new(HookBridge::new(false)),
            live: Arc::new(RwLock::new(ServerLiveState::default())),
            queued_sessions: Arc::new(RwLock::new(HashSet::new())),
            ws_tx,
            ui_event_tx: Arc::new(Mutex::new(Vec::new())),
            shutdown_rx,
            bridge_sync: Arc::new(AcpBridgeSync::new()),
        };
        (runner, store)
    }

    #[test]
    fn extract_session_output_prioritizes_live_cache_then_transcript_then_summary() {
        let temp_dir = std::env::temp_dir().join(format!(
            "agent-desk-wf-bridge-out-{}-{}",
            std::process::id(),
            now_epoch_ms()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();
        let (runner, _store) = make_test_runner(&temp_dir);

        let sid = "s-bridge-out";
        let tx_path = subagent_transcript_path(&runner.paths, sid).unwrap();
        std::fs::create_dir_all(tx_path.parent().unwrap()).unwrap();
        std::fs::write(
            &tx_path,
            concat!(
                r#"{"step_index":0,"source":"USER","type":"USER_INPUT","content":"hi"}"#,
                "\n",
                r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","content":"From transcript"}"#,
                "\n",
                r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","content":"","tool_calls":[{"name":"run_command","args":{"CommandLine":"ls"}}]}"#,
                "\n"
            ),
        )
        .unwrap();

        {
            let mut live = runner.live.write().unwrap();
            live.synthetic_sessions.insert(
                sid.to_string(),
                Session {
                    id: sid.to_string(),
                    agent_type: AgentType::Antigravity,
                    summary: "From summary".to_string(),
                    ..Session::default()
                },
            );
            live.apply_acp_event(
                &AcpEvent::TurnStarted {
                    session_id: sid.to_string(),
                    prompt: "hi".to_string(),
                    attachments: Vec::new(),
                },
                1_000,
            );
            live.apply_acp_event(
                &AcpEvent::Update {
                    session_id: sid.to_string(),
                    kind: AcpUpdateKind::AgentMessageChunk,
                    text: "From live cache".to_string(),
                    tool: None,
                },
                1_010,
            );
            live.apply_acp_event(
                &AcpEvent::TurnCompleted {
                    session_id: sid.to_string(),
                    cancelled: false,
                    error: None,
                },
                1_020,
            );
        }

        // 1. Prioritizes live cache.
        assert_eq!(runner.extract_session_output(sid), "From live cache");

        // 2. Falls back to transcript when live cache is cleared (skipping tool-only lines).
        runner.live.write().unwrap().last_completed_outputs.clear();
        assert_eq!(runner.extract_session_output(sid), "From transcript");

        // 3. Falls back to session.summary when transcript has no assistant answer.
        let _ = std::fs::remove_file(&tx_path);
        runner
            .live
            .write()
            .unwrap()
            .synthetic_sessions
            .get_mut(sid)
            .unwrap()
            .summary = "From summary".to_string();
        assert_eq!(runner.extract_session_output(sid), "From summary");

        runner.acp.shutdown();
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn extract_session_output_raw_preserves_long_planning_json_from_live_and_transcript() {
        let temp_dir = std::env::temp_dir().join(format!(
            "agent-desk-wf-bridge-raw-{}-{}",
            std::process::id(),
            now_epoch_ms()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();
        let (runner, _store) = make_test_runner(&temp_dir);

        let sid = "s-bridge-raw";
        let tasks_json: Vec<String> = (1..=20)
            .map(|i| {
                format!(
                    r#"{{"title":"Task {i}","description":"{}"}}"#,
                    "b".repeat(250)
                )
            })
            .collect();
        let full_json = format!(
            "```json\n{{\"title\":\"Big Plan\",\"tasks\":[{}]}}\n```",
            tasks_json.join(",")
        );
        assert!(full_json.chars().count() > 5_000);

        let tx_path = subagent_transcript_path(&runner.paths, sid).unwrap();
        std::fs::create_dir_all(tx_path.parent().unwrap()).unwrap();
        let tx_line = serde_json::json!({
            "step_index": 0,
            "source": "MODEL",
            "type": "PLANNER_RESPONSE",
            "content": full_json,
        });
        std::fs::write(&tx_path, format!("{tx_line}\n")).unwrap();

        {
            let mut live = runner.live.write().unwrap();
            live.apply_acp_event(
                &AcpEvent::TurnStarted {
                    session_id: sid.to_string(),
                    prompt: "plan".to_string(),
                    attachments: Vec::new(),
                },
                1_000,
            );
            live.apply_acp_event(
                &AcpEvent::Update {
                    session_id: sid.to_string(),
                    kind: AcpUpdateKind::AgentMessageChunk,
                    text: full_json.clone(),
                    tool: None,
                },
                1_010,
            );
            live.apply_acp_event(
                &AcpEvent::TurnCompleted {
                    session_id: sid.to_string(),
                    cancelled: false,
                    error: None,
                },
                1_020,
            );
        }

        // 1. Live cache: standard output capped at 4000, raw output preserves full JSON.
        assert_eq!(
            runner.extract_session_output(sid).chars().count(),
            MAX_PREV_OUTPUT_CHARS
        );
        assert_eq!(runner.extract_session_output_raw(sid), full_json);

        // 2. Transcript fallback: standard output capped at 4000, raw output preserves full JSON.
        {
            let mut live = runner.live.write().unwrap();
            live.last_completed_outputs.clear();
            live.last_completed_outputs_raw.clear();
        }
        assert_eq!(
            runner.extract_session_output(sid).chars().count(),
            MAX_PREV_OUTPUT_CHARS
        );
        assert_eq!(runner.extract_session_output_raw(sid), full_json);

        // 3. TurnStarted clears both live caches.
        runner.live.write().unwrap().apply_acp_event(
            &AcpEvent::TurnStarted {
                session_id: sid.to_string(),
                prompt: "next".to_string(),
                attachments: Vec::new(),
            },
            1_030,
        );
        assert!(
            !runner
                .live
                .read()
                .unwrap()
                .last_completed_outputs_raw
                .contains_key(sid)
        );

        runner.acp.shutdown();
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn get_session_distinguishes_local_busy_vs_external_ide_busy_vs_queued() {
        let temp_dir = std::env::temp_dir().join(format!(
            "agent-desk-wf-bridge-busy-{}-{}",
            std::process::id(),
            now_epoch_ms()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();
        let (runner, _store) = make_test_runner(&temp_dir);

        let proj_dir = temp_dir.join("proj");
        std::fs::create_dir_all(&proj_dir).unwrap();

        // Seed external busy session in read-only hub.db (no local turn/hook).
        {
            let hub = SettingsStore::open(runner.paths.hub_db.clone()).unwrap();
            hub.set_kv(
                "session",
                "s-ext",
                &serde_json::json!({
                    "id": "s-ext",
                    "agentType": "antigravity",
                    "workspacePath": proj_dir.display().to_string(),
                    "projectName": "proj",
                    "title": "External",
                    "status": "running",
                    "updatedAt": 1_700_000_000_000_i64
                })
                .to_string(),
            )
            .unwrap();
        }

        let ext_ref = runner.get_session("s-ext").unwrap();
        assert!(!ext_ref.is_local_busy);
        assert!(ext_ref.is_external_busy);
        assert!(!runner.is_session_busy("s-ext"));

        // Add local streaming turn + queued prompt -> becomes local_busy, NOT external_busy.
        runner.live.write().unwrap().apply_acp_event(
            &AcpEvent::TurnStarted {
                session_id: "s-ext".to_string(),
                prompt: "go".to_string(),
                attachments: Vec::new(),
            },
            1_700_000_000_100,
        );
        runner
            .queued_sessions
            .write()
            .unwrap()
            .insert("s-ext".to_string());

        let local_ref = runner.get_session("s-ext").unwrap();
        assert!(local_ref.is_local_busy);
        assert!(!local_ref.is_external_busy);
        assert!(local_ref.has_queued_prompts);
        assert!(runner.is_session_busy("s-ext"));

        runner.acp.shutdown();
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn workflow_push_url_targets_feature_when_linked() {
        use agent_desk_core::workflow::{
            StartRunInput, WorkflowEngine, WorkflowEngineConfig, WorkflowRunStatus,
            WorkflowSessionMode, WorkflowSessionRunner, WorkflowStepKind, WorkflowStepSpec,
        };

        struct StubRunner(String);
        impl WorkflowSessionRunner for StubRunner {
            fn validate_workspace_path(
                &self,
                raw_path: &str,
            ) -> Result<(String, String), WorkflowError> {
                Ok((raw_path.to_string(), "proj".to_string()))
            }
            fn get_session(&self, session_id: &str) -> Option<WorkflowSessionRef> {
                Some(WorkflowSessionRef {
                    id: session_id.to_string(),
                    workspace_path: self.0.clone(),
                    status: SessionStatus::Running,
                    is_local_busy: true,
                    ..WorkflowSessionRef::default()
                })
            }
            fn is_session_busy(&self, _session_id: &str) -> bool {
                true
            }
            fn extract_session_output(&self, _session_id: &str) -> String {
                "done".to_string()
            }
            fn start_new_session(
                &self,
                _params: WorkflowStartSessionParams,
            ) -> Result<String, WorkflowError> {
                Ok("s-feat-push-1".to_string())
            }
            fn send_prompt(&self, _params: WorkflowSendPromptParams) -> Result<(), WorkflowError> {
                Ok(())
            }
            fn stop_session(&self, _session_id: &str) -> bool {
                true
            }
        }

        let temp_dir = std::env::temp_dir().join(format!(
            "agent-desk-wf-bridge-push-{}-{}",
            std::process::id(),
            now_epoch_ms()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        let ws = temp_dir.join("proj");
        std::fs::create_dir_all(&ws).unwrap();

        let (runner, store) = make_test_runner(&temp_dir);
        let (push_tx, mut push_rx) =
            tokio::sync::mpsc::unbounded_channel::<crate::push::PushPayload>();
        let notifications = Arc::new(ServerNotificationHub::new(
            Some(Arc::clone(&store)),
            runner.ws_tx.clone(),
            Arc::clone(&runner.ui_event_tx),
            Some(push_tx),
        ));
        let notifier = Arc::new(ServerWorkflowNotifier {
            paths: runner.paths.clone(),
            settings_store: Some(Arc::clone(&store)),
            acp: Arc::clone(&runner.acp),
            auto_approve: Arc::new(AutoApproveManager::new(
                agent_desk_core::auto_approve::AutoApproveConfig::default(),
            )),
            hook_bridge: Arc::clone(&runner.hook_bridge),
            live: Arc::clone(&runner.live),
            ws_tx: runner.ws_tx.clone(),
            ui_event_tx: Arc::clone(&runner.ui_event_tx),
            notifications: Arc::clone(&notifications),
        });
        let engine = WorkflowEngine::new(WorkflowEngineConfig {
            paths: runner.paths.clone(),
            settings_store: Some(store),
            runner: Some(Arc::new(StubRunner(ws.to_string_lossy().into_owned()))),
            notifier: Some(notifier),
            node_id: "test".to_string(),
        });
        let run = engine
            .start_run(
                StartRunInput {
                    name: "Feature Push".to_string(),
                    project_name: "proj".to_string(),
                    workspace_path: ws.to_string_lossy().into_owned(),
                    feature_id: "feat-1".to_string(),
                    steps: vec![
                        WorkflowStepSpec {
                            title: "Run task".to_string(),
                            kind: WorkflowStepKind::AgentPrompt,
                            session_mode: Some(WorkflowSessionMode::New),
                            prompt: "do it".to_string(),
                            ..WorkflowStepSpec::default()
                        },
                        WorkflowStepSpec {
                            title: "Confirm".to_string(),
                            kind: WorkflowStepKind::Checkpoint,
                            ..WorkflowStepSpec::default()
                        },
                    ],
                    ..StartRunInput::default()
                },
                now_epoch_ms(),
            )
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Ok(cur) = engine.get_run(&run.id)
                && !cur.current_session_id.is_empty()
            {
                break;
            }
            assert!(Instant::now() < deadline, "timed out starting run");
            std::thread::sleep(Duration::from_millis(10));
        }
        engine.handle_session_completed("s-feat-push-1", now_epoch_ms());
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            if let Ok(cur) = engine.get_run(&run.id)
                && cur.status == WorkflowRunStatus::WaitingCheckpoint
            {
                break;
            }
            assert!(Instant::now() < deadline, "timed out waiting checkpoint");
            std::thread::sleep(Duration::from_millis(10));
        }

        let payload = push_rx.try_recv().expect("expected workflow push alert");
        assert_eq!(payload.url, "/#/features?feature=feat-1");
        assert!(payload.tag.starts_with(&format!("wf-cp:{}:", run.id)));
        let rows = notifications
            .list(&agent_desk_core::notifications::NotificationListFilter::default())
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, NotificationKind::WorkflowCheckpoint);
        assert_eq!(
            rows[0].target,
            Some(NotificationTarget::WorkflowRun {
                run_id: run.id.clone(),
                feature_id: Some("feat-1".to_string()),
                session_id: Some("s-feat-push-1".to_string()),
            })
        );

        engine.shutdown();
        runner.acp.shutdown();
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn workflow_on_push_routes_all_alert_kinds_dedupes_and_gates_preferences() {
        use agent_desk_core::notifications::{
            NotificationListFilter, NotificationPreferencesPatch,
        };

        let temp_dir = std::env::temp_dir().join(format!(
            "agent-desk-wf-bridge-kinds-{}-{}",
            std::process::id(),
            now_epoch_ms()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();
        let (runner, store) = make_test_runner(&temp_dir);
        let (push_tx, mut push_rx) =
            tokio::sync::mpsc::unbounded_channel::<crate::push::PushPayload>();
        let notifications = Arc::new(ServerNotificationHub::new(
            Some(Arc::clone(&store)),
            runner.ws_tx.clone(),
            Arc::clone(&runner.ui_event_tx),
            Some(push_tx),
        ));
        let notifier = ServerWorkflowNotifier {
            paths: runner.paths.clone(),
            settings_store: Some(Arc::clone(&store)),
            acp: Arc::clone(&runner.acp),
            auto_approve: Arc::new(AutoApproveManager::new(
                agent_desk_core::auto_approve::AutoApproveConfig::default(),
            )),
            hook_bridge: Arc::clone(&runner.hook_bridge),
            live: Arc::clone(&runner.live),
            ws_tx: runner.ws_tx.clone(),
            ui_event_tx: Arc::clone(&runner.ui_event_tx),
            notifications: Arc::clone(&notifications),
        };

        let cp_s1 = WorkflowPushAlert {
            kind: "warn".to_string(),
            tag: "wf-cp-run-1-step-1".to_string(),
            title: "Workflow checkpoint".to_string(),
            body: "Ship v1 — Review diff".to_string(),
            url: "/#/workflows?tab=runs&run=run-1".to_string(),
            session_id: "sess-1".to_string(),
            alert_kind: WorkflowPushAlertKind::Checkpoint,
            run_id: "run-1".to_string(),
            feature_id: String::new(),
            project_name: "Demo".to_string(),
            workflow_name: "Ship v1".to_string(),
        };
        let mut cp_s2 = cp_s1.clone();
        cp_s2.tag = "wf-cp-run-1-step-2".to_string();

        notifier.on_push(cp_s1.clone());
        // Repeating same checkpoint step is exact-deduped.
        notifier.on_push(cp_s1);
        // Different step produces a distinct notification.
        notifier.on_push(cp_s2);
        notifier.on_push(WorkflowPushAlert {
            alert_kind: WorkflowPushAlertKind::Completed,
            tag: "wf-done-run-1".to_string(),
            title: "Workflow completed".to_string(),
            body: "Ship v1".to_string(),
            run_id: "run-1".to_string(),
            workflow_name: "Ship v1".to_string(),
            project_name: "Demo".to_string(),
            ..Default::default()
        });
        notifier.on_push(WorkflowPushAlert {
            alert_kind: WorkflowPushAlertKind::Error,
            tag: "wf-err-run-1".to_string(),
            title: "Workflow error".to_string(),
            body: "Ship v1 — Tests failed".to_string(),
            run_id: "run-1".to_string(),
            workflow_name: "Ship v1".to_string(),
            project_name: "Demo".to_string(),
            ..Default::default()
        });
        notifier.on_push(WorkflowPushAlert {
            alert_kind: WorkflowPushAlertKind::Paused,
            tag: "wf-pause-run-1".to_string(),
            title: "Workflow paused".to_string(),
            body: "Ship v1 — Waiting".to_string(),
            run_id: "run-1".to_string(),
            workflow_name: "Ship v1".to_string(),
            project_name: "Demo".to_string(),
            ..Default::default()
        });

        let rows = notifications
            .list(&NotificationListFilter::default())
            .unwrap();
        assert_eq!(rows.len(), 5);
        assert!(rows.iter().any(|r| {
            r.kind == NotificationKind::WorkflowCheckpoint
                && r.dedupe_key.as_deref() == Some("wf-cp:run-1:step-1")
                && r.subtitle.as_deref() == Some("Ship v1")
                && r.body == "Review diff"
        }));
        assert!(
            rows.iter()
                .any(|r| r.dedupe_key.as_deref() == Some("wf-cp:run-1:step-2"))
        );
        assert!(rows.iter().any(|r| {
            r.kind == NotificationKind::WorkflowStatus
                && r.severity == NotificationSeverity::Success
                && r.dedupe_key.as_deref() == Some("wf-done:run-1")
        }));
        assert!(rows.iter().any(|r| {
            r.kind == NotificationKind::WorkflowStatus
                && r.severity == NotificationSeverity::Error
                && r.dedupe_key.as_deref() == Some("wf-err:run-1")
        }));
        assert!(rows.iter().any(|r| {
            r.kind == NotificationKind::WorkflowStatus
                && r.severity == NotificationSeverity::Warning
                && r.dedupe_key.as_deref() == Some("wf-pause:run-1")
        }));
        while push_rx.try_recv().is_ok() {}

        // Independent preference gating: disable workflow_checkpoint only.
        notifications
            .update_preferences(&NotificationPreferencesPatch {
                workflow_checkpoint: Some(false),
                ..Default::default()
            })
            .unwrap();
        notifier.on_push(WorkflowPushAlert {
            alert_kind: WorkflowPushAlertKind::Checkpoint,
            tag: "wf-cp-run-2-step-1".to_string(),
            run_id: "run-2".to_string(),
            workflow_name: "Ship v2".to_string(),
            ..Default::default()
        });
        assert_eq!(notifications.unread_count().unwrap(), 5);
        assert!(push_rx.try_recv().is_err());
        // workflow_status still allowed.
        notifier.on_push(WorkflowPushAlert {
            alert_kind: WorkflowPushAlertKind::Completed,
            tag: "wf-done-run-2".to_string(),
            run_id: "run-2".to_string(),
            workflow_name: "Ship v2".to_string(),
            ..Default::default()
        });
        assert_eq!(notifications.unread_count().unwrap(), 6);
        assert!(push_rx.try_recv().is_ok());

        // Disable workflow_status -> suppresses workflow_status while checkpoint stays off.
        notifications
            .update_preferences(&NotificationPreferencesPatch {
                workflow_status: Some(false),
                ..Default::default()
            })
            .unwrap();
        notifier.on_push(WorkflowPushAlert {
            alert_kind: WorkflowPushAlertKind::Error,
            tag: "wf-err-run-3".to_string(),
            run_id: "run-3".to_string(),
            workflow_name: "Ship v3".to_string(),
            ..Default::default()
        });
        assert_eq!(notifications.unread_count().unwrap(), 6);
        assert!(push_rx.try_recv().is_err());

        runner.acp.shutdown();
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn server_workflow_runner_rejects_disabled_agent_and_routes_enabled_agent() {
        use agent_desk_core::acp::{AcpStarter, AcpTransport};
        use agent_desk_core::agent_store::{load_agent_messages, load_agent_sessions};
        use agent_desk_core::coding_agents::CodingAgentSettings;
        use agent_desk_core::models::CoreError;
        use std::io::{BufRead, BufReader, Read, Write};

        #[derive(Clone)]
        struct PipeEnd(Arc<(Mutex<PipeState>, Condvar)>);
        #[derive(Default)]
        struct PipeState {
            buf: std::collections::VecDeque<u8>,
            closed: bool,
        }
        impl PipeEnd {
            fn pair() -> (Self, Self) {
                let s = Arc::new((Mutex::new(PipeState::default()), Condvar::new()));
                (Self(Arc::clone(&s)), Self(s))
            }
        }
        impl Read for PipeEnd {
            fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
                let (m, cv) = &*self.0;
                let mut st = m.lock().unwrap();
                while st.buf.is_empty() && !st.closed {
                    st = cv.wait(st).unwrap();
                }
                let n = out.len().min(st.buf.len());
                for slot in out.iter_mut().take(n) {
                    *slot = st.buf.pop_front().unwrap();
                }
                Ok(n)
            }
        }
        impl Write for PipeEnd {
            fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
                let (m, cv) = &*self.0;
                let mut st = m.lock().unwrap();
                if st.closed {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::BrokenPipe,
                        "closed",
                    ));
                }
                st.buf.extend(data);
                cv.notify_all();
                Ok(data.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        impl Drop for PipeEnd {
            fn drop(&mut self) {
                let (m, cv) = &*self.0;
                m.lock().unwrap().closed = true;
                cv.notify_all();
            }
        }

        struct ScriptedOpenCodeStarter {
            seen_models: Arc<Mutex<Vec<Option<String>>>>,
            seen_prompts: Arc<Mutex<Vec<String>>>,
        }
        impl AcpStarter for ScriptedOpenCodeStarter {
            fn start(&self, _binary: &str, _args: &[String]) -> Result<AcpTransport, CoreError> {
                let (c2s_r, c2s_w) = PipeEnd::pair();
                let (s2c_r, mut s2c_w) = PipeEnd::pair();
                let c2s_ctrl = c2s_w.0.clone();
                let s2c_ctrl = s2c_w.0.clone();
                let seen_models = Arc::clone(&self.seen_models);
                let seen_prompts = Arc::clone(&self.seen_prompts);
                let handle = std::thread::spawn(move || {
                    let mut reader = BufReader::new(c2s_r);
                    let mut line = String::new();
                    while reader.read_line(&mut line).unwrap_or(0) > 0 {
                        let Ok(val) = serde_json::from_str::<serde_json::Value>(&line) else {
                            line.clear();
                            continue;
                        };
                        line.clear();
                        let method = val.get("method").and_then(|v| v.as_str()).unwrap_or("");
                        let Some(id) = val.get("id").cloned() else {
                            continue;
                        };
                        let send_json = |w: &mut PipeEnd, v: &serde_json::Value| {
                            let mut raw = serde_json::to_vec(v).unwrap();
                            raw.push(b'\n');
                            let _ = w.write_all(&raw);
                        };
                        match method {
                            "initialize" => send_json(
                                &mut s2c_w,
                                &serde_json::json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": { "protocolVersion": 1 }
                                }),
                            ),
                            "session/new" => send_json(
                                &mut s2c_w,
                                &serde_json::json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": { "sessionId": "oc-raw-1" }
                                }),
                            ),
                            "session/set_config_option" => {
                                if val.pointer("/params/configId").and_then(|v| v.as_str())
                                    == Some("model")
                                {
                                    let m = val
                                        .pointer("/params/value")
                                        .and_then(|v| v.as_str())
                                        .map(str::to_string);
                                    seen_models.lock().unwrap().push(m);
                                }
                                send_json(
                                    &mut s2c_w,
                                    &serde_json::json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "result": {}
                                    }),
                                );
                            }
                            "session/set_model" => {
                                let m = val
                                    .pointer("/params/modelId")
                                    .and_then(|v| v.as_str())
                                    .map(str::to_string);
                                seen_models.lock().unwrap().push(m);
                                send_json(
                                    &mut s2c_w,
                                    &serde_json::json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "result": {}
                                    }),
                                );
                            }
                            "session/prompt" => {
                                let text = val
                                    .pointer("/params/prompt/0/text")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                seen_prompts.lock().unwrap().push(text);
                                send_json(
                                    &mut s2c_w,
                                    &serde_json::json!({
                                        "jsonrpc": "2.0",
                                        "method": "session/update",
                                        "params": {
                                            "sessionId": "oc-raw-1",
                                            "update": {
                                                "sessionUpdate": "agent_message_chunk",
                                                "content": { "type": "text", "text": "OpenCode reply" }
                                            }
                                        }
                                    }),
                                );
                                send_json(
                                    &mut s2c_w,
                                    &serde_json::json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "result": { "stopReason": "end_turn" }
                                    }),
                                );
                            }
                            _ => send_json(
                                &mut s2c_w,
                                &serde_json::json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {}
                                }),
                            ),
                        }
                    }
                });
                Ok(AcpTransport {
                    stdin: Box::new(c2s_w),
                    stdout: Box::new(s2c_r),
                    stderr: None,
                    pid: None,
                    shutdown: Box::new(move || {
                        for ctrl in [c2s_ctrl, s2c_ctrl] {
                            let (m, cv) = &*ctrl;
                            m.lock().unwrap().closed = true;
                            cv.notify_all();
                        }
                        let _ = handle.join();
                    }),
                })
            }
        }

        let temp_dir = std::env::temp_dir().join(format!(
            "agent-desk-wf-bridge-multi-{}-{}",
            std::process::id(),
            now_epoch_ms()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        let ws = temp_dir.join("proj");
        std::fs::create_dir_all(&ws).unwrap();
        let ws_str = ws.to_string_lossy().into_owned();

        let paths = WorkspacePaths::from_home(&temp_dir);
        let store =
            Arc::new(SettingsStore::open(temp_dir.join(".agent-desk").join("state.db")).unwrap());
        let seen_models = Arc::new(Mutex::new(Vec::new()));
        let seen_prompts = Arc::new(Mutex::new(Vec::new()));
        let oc_cfg = AcpConfig {
            binary_path: Some(PathBuf::from("fake-opencode")),
            starter: Arc::new(ScriptedOpenCodeStarter {
                seen_models: Arc::clone(&seen_models),
                seen_prompts: Arc::clone(&seen_prompts),
            }),
            ..AcpConfig::default_opencode(Some(&temp_dir))
        };
        let (acp, acp_rx) = AgentRuntime::from_all_configs(
            AcpConfig::default_antigravity(Some(&temp_dir)),
            None,
            None,
            None,
            Some(oc_cfg),
            None,
            None,
        );
        acp.attach_settings_store(Arc::clone(&store));
        let acp = Arc::new(acp);
        let live = Arc::new(RwLock::new(ServerLiveState::default()));
        let bridge_sync = Arc::new(AcpBridgeSync::new());
        let live_for_ev = Arc::clone(&live);
        let sync_for_ev = Arc::clone(&bridge_sync);
        let ev_thread = std::thread::spawn(move || {
            while let Ok(ev) = acp_rx.recv() {
                if let AcpEvent::SessionCreated { ref session_id, .. } = ev {
                    sync_for_ev.record_session_created(session_id);
                }
                if let AcpEvent::TurnStarted { ref session_id, .. } = ev {
                    sync_for_ev.record_turn_started(session_id);
                }
                live_for_ev
                    .write()
                    .unwrap()
                    .apply_acp_event(&ev, now_epoch_ms());
            }
        });

        let mut settings = CodingAgentSettings {
            disabled_agents: vec![AgentType::Codex],
            ..CodingAgentSettings::default()
        };
        settings
            .default_models
            .insert("opencode".to_string(), "oc-fast".to_string());
        live.write().unwrap().apply_coding_agent_settings(settings);

        let (ws_tx, _) = broadcast::channel(16);
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        let runner = ServerWorkflowRunner {
            paths,
            allowed_roots: Arc::new(RwLock::new(None)),
            home_dir: None,
            settings_store: Some(Arc::clone(&store)),
            acp: Arc::clone(&acp),
            auto_approve: Arc::new(AutoApproveManager::new(Default::default())),
            hook_bridge: Arc::new(HookBridge::new(false)),
            live: Arc::clone(&live),
            queued_sessions: Arc::new(RwLock::new(HashSet::new())),
            ws_tx,
            ui_event_tx: Arc::new(Mutex::new(Vec::new())),
            shutdown_rx,
            bridge_sync,
        };

        // 1. Disabled agent rejected with agent_disabled.
        let disabled_err = runner
            .start_new_session(WorkflowStartSessionParams {
                agent_type: AgentType::Codex,
                workspace_path: ws_str.clone(),
                prompt: "hi".to_string(),
                ..WorkflowStartSessionParams::default()
            })
            .unwrap_err();
        assert_eq!(disabled_err.code(), Some("agent_disabled"));

        // 2. Enabled but unavailable agent rejected with agent_unavailable.
        let unavail_err = runner
            .start_new_session(WorkflowStartSessionParams {
                agent_type: AgentType::Cursor,
                workspace_path: ws_str.clone(),
                prompt: "hi".to_string(),
                ..WorkflowStartSessionParams::default()
            })
            .unwrap_err();
        assert_eq!(unavail_err.code(), Some("agent_unavailable"));

        // 3. Enabled & available OpenCode routes start, persists session, uses default model.
        let sid = runner
            .start_new_session(WorkflowStartSessionParams {
                agent_type: AgentType::OpenCode,
                workspace_path: ws_str.clone(),
                prompt: "first prompt".to_string(),
                ..WorkflowStartSessionParams::default()
            })
            .expect("opencode session should start");
        assert!(sid.starts_with("opencode-"), "got {sid}");

        let persisted = load_agent_sessions(&store);
        assert!(
            persisted
                .iter()
                .any(|s| s.id == sid && s.agent_type == AgentType::OpenCode),
            "opencode session must be persisted in state.db"
        );

        let deadline = Instant::now() + Duration::from_secs(3);
        while runner.is_session_busy(&sid) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(15));
        }

        // 4. send_prompt routes follow-up to OpenCode and persists user message.
        runner
            .send_prompt(WorkflowSendPromptParams {
                session_id: sid.clone(),
                workspace_path: ws_str,
                prompt: "follow-up prompt".to_string(),
                ..WorkflowSendPromptParams::default()
            })
            .expect("follow-up prompt should route to opencode");

        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if seen_prompts.lock().unwrap().len() >= 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(
            seen_prompts
                .lock()
                .unwrap()
                .iter()
                .any(|p| p.contains("follow-up prompt"))
        );
        assert!(
            seen_models
                .lock()
                .unwrap()
                .iter()
                .any(|m| m.as_deref() == Some("oc-fast")),
            "expected default model oc-fast, got {:?}",
            *seen_models.lock().unwrap()
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            let msgs = load_agent_messages(&store, &sid);
            if msgs
                .iter()
                .any(|m| m.role == "user" && m.content == "follow-up prompt")
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        let msgs = load_agent_messages(&store, &sid);
        assert!(
            msgs.iter()
                .any(|m| m.role == "user" && m.content == "follow-up prompt"),
            "follow-up user message should be persisted: {msgs:?}"
        );

        acp.shutdown();
        let _ = ev_thread.join();
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn send_prompt_routes_handoff_session_to_active_peer_backend_id() {
        use agent_desk_core::acp::{AcpStarter, AcpTransport};
        use agent_desk_core::coding_agents::CodingAgentSettings;
        use agent_desk_core::handoff::{SessionAgentMeta, save_session_agent_meta};
        use agent_desk_core::models::CoreError;
        use std::io::{BufRead, BufReader, Read, Write};
        use std::sync::{Condvar, Mutex as StdMutex};

        #[derive(Default)]
        struct PipeBuf {
            bytes: std::collections::VecDeque<u8>,
            closed: bool,
        }
        struct PipeEnd(Arc<(StdMutex<PipeBuf>, Condvar)>);
        impl PipeEnd {
            fn pair() -> (Self, Self) {
                let s = Arc::new((StdMutex::new(PipeBuf::default()), Condvar::new()));
                (Self(Arc::clone(&s)), Self(s))
            }
        }
        impl Read for PipeEnd {
            fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
                let (mu, cv) = &*self.0;
                let mut g = mu.lock().unwrap();
                while g.bytes.is_empty() && !g.closed {
                    g = cv.wait(g).unwrap();
                }
                let n = out.len().min(g.bytes.len());
                for b in &mut out[..n] {
                    *b = g.bytes.pop_front().unwrap();
                }
                Ok(n)
            }
        }
        impl Write for PipeEnd {
            fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
                let (mu, cv) = &*self.0;
                let mut g = mu.lock().unwrap();
                if g.closed {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::BrokenPipe,
                        "closed",
                    ));
                }
                g.bytes.extend(data);
                cv.notify_all();
                Ok(data.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        impl Drop for PipeEnd {
            fn drop(&mut self) {
                let (mu, cv) = &*self.0;
                let mut g = mu.lock().unwrap();
                g.closed = true;
                cv.notify_all();
            }
        }

        struct ScriptedAgyStarter {
            seen_load_sids: Arc<Mutex<Vec<String>>>,
            seen_prompt_sids: Arc<Mutex<Vec<String>>>,
        }
        impl AcpStarter for ScriptedAgyStarter {
            fn start(&self, _binary: &str, _args: &[String]) -> Result<AcpTransport, CoreError> {
                let (c2s_r, c2s_w) = PipeEnd::pair();
                let (s2c_r, mut s2c_w) = PipeEnd::pair();
                let c2s_ctrl = c2s_w.0.clone();
                let s2c_ctrl = s2c_w.0.clone();
                let seen_load_sids = Arc::clone(&self.seen_load_sids);
                let seen_prompt_sids = Arc::clone(&self.seen_prompt_sids);
                let handle = std::thread::spawn(move || {
                    let mut reader = BufReader::new(c2s_r);
                    let mut line = String::new();
                    while reader.read_line(&mut line).unwrap_or(0) > 0 {
                        let Ok(val) = serde_json::from_str::<serde_json::Value>(&line) else {
                            line.clear();
                            continue;
                        };
                        line.clear();
                        let method = val.get("method").and_then(|v| v.as_str()).unwrap_or("");
                        let Some(id) = val.get("id").cloned() else {
                            continue;
                        };
                        let send_json = |w: &mut PipeEnd, v: &serde_json::Value| {
                            let mut raw = serde_json::to_vec(v).unwrap();
                            raw.push(b'\n');
                            let _ = w.write_all(&raw);
                        };
                        match method {
                            "initialize" => send_json(
                                &mut s2c_w,
                                &serde_json::json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": { "protocolVersion": 1 }
                                }),
                            ),
                            "session/load" => {
                                let sid = val
                                    .pointer("/params/sessionId")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                seen_load_sids.lock().unwrap().push(sid.clone());
                                if sid == "agy-peer-1" {
                                    send_json(
                                        &mut s2c_w,
                                        &serde_json::json!({
                                            "jsonrpc": "2.0",
                                            "id": id,
                                            "result": {}
                                        }),
                                    );
                                } else {
                                    send_json(
                                        &mut s2c_w,
                                        &serde_json::json!({
                                            "jsonrpc": "2.0",
                                            "id": id,
                                            "error": {
                                                "code": -32002,
                                                "message": format!("Session not found: {sid}")
                                            }
                                        }),
                                    );
                                }
                            }
                            "session/prompt" => {
                                let sid = val
                                    .pointer("/params/sessionId")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                seen_prompt_sids.lock().unwrap().push(sid);
                                send_json(
                                    &mut s2c_w,
                                    &serde_json::json!({
                                        "jsonrpc": "2.0",
                                        "id": id,
                                        "result": { "stopReason": "end_turn" }
                                    }),
                                );
                            }
                            _ => send_json(
                                &mut s2c_w,
                                &serde_json::json!({
                                    "jsonrpc": "2.0",
                                    "id": id,
                                    "result": {}
                                }),
                            ),
                        }
                    }
                });
                Ok(AcpTransport {
                    stdin: Box::new(c2s_w),
                    stdout: Box::new(s2c_r),
                    stderr: None,
                    pid: None,
                    shutdown: Box::new(move || {
                        for ctrl in [&c2s_ctrl, &s2c_ctrl] {
                            let (mu, cv) = &**ctrl;
                            mu.lock().unwrap().closed = true;
                            cv.notify_all();
                        }
                        let _ = handle.join();
                    }),
                })
            }
        }

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp_dir = std::env::temp_dir().join(format!(
            "agent-desk-wf-handoff-route-{}-{nanos}",
            std::process::id()
        ));
        let ws = temp_dir.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let ws_str = std::fs::canonicalize(&ws)
            .unwrap()
            .to_string_lossy()
            .into_owned();

        let paths = WorkspacePaths::from_home(&temp_dir);
        let store =
            Arc::new(SettingsStore::open(temp_dir.join(".agent-desk").join("state.db")).unwrap());
        let mut settings = CodingAgentSettings::default();
        settings.default_models.insert(
            "antigravity".to_string(),
            "gemini-helium-medium".to_string(),
        );

        let primary_sid = "cursor-handoff-1";
        record_agent_session_created(
            &store,
            &AgentType::Cursor,
            primary_sid,
            &ws_str,
            "ws",
            "Retry task",
            now_epoch_ms(),
        )
        .unwrap();
        let mut meta = SessionAgentMeta {
            primary_backend_agent: Some(AgentType::Cursor),
            active_agent: Some(AgentType::Antigravity),
            model: "gemini-helium-medium".to_string(),
            ..SessionAgentMeta::default()
        };
        meta.model_by_agent.insert(
            AgentType::Antigravity.as_str().to_string(),
            "gemini-helium-medium".to_string(),
        );
        meta.peer_sessions.insert(
            AgentType::Antigravity.as_str().to_string(),
            "agy-peer-1".to_string(),
        );
        save_session_agent_meta(&store, primary_sid, &meta).unwrap();

        let seen_load_sids = Arc::new(Mutex::new(Vec::new()));
        let seen_prompt_sids = Arc::new(Mutex::new(Vec::new()));
        let agy_cfg = AcpConfig {
            binary_path: Some(PathBuf::from("fake-agy")),
            starter: Arc::new(ScriptedAgyStarter {
                seen_load_sids: Arc::clone(&seen_load_sids),
                seen_prompt_sids: Arc::clone(&seen_prompt_sids),
            }),
            ..AcpConfig::default_antigravity(Some(&temp_dir))
        };
        let (acp, acp_rx) =
            AgentRuntime::from_all_configs(agy_cfg, None, None, None, None, None, None);
        acp.attach_settings_store(Arc::clone(&store));
        let acp = Arc::new(acp);
        let live = Arc::new(RwLock::new(ServerLiveState::default()));
        live.write().unwrap().apply_coding_agent_settings(settings);
        let bridge_sync = Arc::new(AcpBridgeSync::new());
        let sync_for_ev = Arc::clone(&bridge_sync);
        let ev_thread = std::thread::spawn(move || {
            while let Ok(ev) = acp_rx.recv() {
                if let agent_desk_core::acp::manager::AcpEvent::TurnStarted { session_id, .. } = ev
                {
                    sync_for_ev.record_turn_started(&session_id);
                }
            }
        });

        let (ws_tx, _) = broadcast::channel(8);
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        let runner = ServerWorkflowRunner {
            paths,
            allowed_roots: Arc::new(RwLock::new(Some(vec![ws.clone()]))),
            home_dir: Some(temp_dir.clone()),
            settings_store: Some(Arc::clone(&store)),
            acp: Arc::clone(&acp),
            auto_approve: Arc::new(AutoApproveManager::new(Default::default())),
            hook_bridge: Arc::new(HookBridge::new(false)),
            live,
            queued_sessions: Arc::new(RwLock::new(HashSet::new())),
            ws_tx,
            ui_event_tx: Arc::new(Mutex::new(Vec::new())),
            shutdown_rx,
            bridge_sync,
        };

        runner
            .send_prompt(WorkflowSendPromptParams {
                session_id: primary_sid.to_string(),
                workspace_path: ws_str,
                prompt: "retry step 2".to_string(),
                ..WorkflowSendPromptParams::default()
            })
            .expect("handoff session retry should route to agy peer session id");

        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if !seen_prompt_sids.lock().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(15));
        }

        assert_eq!(
            *seen_load_sids.lock().unwrap(),
            vec!["agy-peer-1".to_string()]
        );
        assert_eq!(
            *seen_prompt_sids.lock().unwrap(),
            vec!["agy-peer-1".to_string()]
        );

        acp.shutdown();
        let _ = ev_thread.join();
        let _ = std::fs::remove_dir_all(&temp_dir);
    }
}
