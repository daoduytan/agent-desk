use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use agent_desk_core::AppInfo;
use agent_desk_core::acp::{AcpEvent, AcpUpdateKind, AgentModelInfo, PendingPermissionInfo};
use agent_desk_core::agent_store::{
    SESSION_STOPPED_SUMMARY, agent_type_from_session_id, format_error_summary,
};
use agent_desk_core::antigravity::clean_session_summary;
use agent_desk_core::auto_approve::AutoApproveConfig;
use agent_desk_core::coding_agent_quota::CodingAgentQuota;
use agent_desk_core::coding_agents::{AgentDiscoveryStatus, CodingAgentSettings};
use agent_desk_core::model_catalog::AgentModelCatalog;
use agent_desk_core::models::{
    AgentType, ProjectCloneJob, PromptAttachment, Session, SessionStatus,
};
use agent_desk_core::network::AccessEndpoint;
use agent_desk_core::notifications::{NotificationPreferences, NotificationRecord};
use agent_desk_core::streaming::{StreamingBlock, apply_streaming_update};
use agent_desk_core::workflow::{
    MAX_PLANNING_OUTPUT_CHARS, MAX_PREV_OUTPUT_CHARS, is_tool_only_message_content, tail_chars,
};
use agent_desk_core::workspace::SUBAGENT_STOP_GUARD_MS;
use serde::Serialize;

const SYNTHETIC_TITLE_MAX_CHARS: usize = 60;

/// Live ACP turn currently streaming on the embedded server before disk refresh.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerStreamingTurn {
    pub session_id: String,
    pub user_prompt: String,
    #[serde(default)]
    pub attachments: Vec<PromptAttachment>,
    pub assistant_text: String,
    pub thought_text: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub activity: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocks: Vec<StreamingBlock>,
    #[serde(skip)]
    pub next_block_seq: u64,
    #[serde(skip)]
    pub pending_assistant_break: bool,
    #[serde(skip)]
    pub pending_thought_break: bool,
    #[serde(rename = "startedAt")]
    pub started_at_ms: i64,
}

/// Outbound JSON message sent from the embedded server over `/ws`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum WsServerMessage {
    Hello {
        app: AppInfo,
        pending_permissions: Vec<PendingPermissionInfo>,
        streaming_turns: Vec<ServerStreamingTurn>,
        available_models: Vec<AgentModelInfo>,
        default_model_id: Option<String>,
        models_catalog: Box<AgentModelCatalog>,
        coding_agent_settings: CodingAgentSettings,
        agent_discovery_statuses: Vec<AgentDiscoveryStatus>,
        #[serde(default)]
        coding_agent_quotas: BTreeMap<String, CodingAgentQuota>,
        session_errors: HashMap<String, String>,
        keep_awake: bool,
        remote_intercept: bool,
        auto_approve: AutoApproveConfig,
        unread_notifications_count: usize,
        notification_preferences: NotificationPreferences,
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
    ModelsCatalogUpdated {
        models_catalog: AgentModelCatalog,
        #[serde(default)]
        agent_discovery_statuses: Vec<AgentDiscoveryStatus>,
        available_models: Vec<AgentModelInfo>,
        default_model_id: Option<String>,
    },
    CodingAgentSettingsUpdated {
        coding_agent_settings: CodingAgentSettings,
        default_model_id: Option<String>,
    },
    CodingAgentQuotasUpdated {
        coding_agent_quotas: BTreeMap<String, CodingAgentQuota>,
    },
    AcpEvent {
        event: AcpEvent,
    },
    KeepAwakeChanged {
        keep_awake: bool,
    },
    RemoteInterceptChanged {
        remote_intercept: bool,
    },
    AutoApproveChanged {
        auto_approve: AutoApproveConfig,
    },
    AccessUrlsUpdated {
        access_urls: Vec<AccessEndpoint>,
    },
    ProjectCloneJobsUpdated {
        project_clone_jobs: Vec<ProjectCloneJob>,
    },
    GitForgeUpdated,
    ExtensionsUpdated {
        skills_changed: bool,
    },
    Resync,
}

/// Pure in-memory live ACP overlay shared by REST handlers and WebSocket subscribers.
#[derive(Debug, Default, Clone)]
pub struct ServerLiveState {
    pub synthetic_sessions: HashMap<String, Session>,
    pub streaming_turns: HashMap<String, ServerStreamingTurn>,
    pub pending_permissions: HashMap<String, PendingPermissionInfo>,
    pub available_models: Vec<AgentModelInfo>,
    pub default_model_id: Option<String>,
    pub models_catalog: AgentModelCatalog,
    pub coding_agent_settings: CodingAgentSettings,
    pub agent_discovery_statuses: Vec<AgentDiscoveryStatus>,
    pub coding_agent_quotas: BTreeMap<String, CodingAgentQuota>,
    pub session_errors: HashMap<String, String>,
    pub stopped_subagents: HashMap<String, i64>,
    pub last_completed_outputs: HashMap<String, String>,
    pub last_completed_outputs_raw: HashMap<String, String>,
    pub recent_acp_completions: HashMap<String, i64>,
}

/// Window (15 seconds) during which an ACP `TurnCompleted` suppresses duplicate
/// completion/error pushes from the background LS status poller.
pub const RECENT_ACP_COMPLETION_TTL_MS: i64 = 15_000;

impl ServerLiveState {
    fn recompute_default_model_id(&mut self) {
        if let Some(effective) = self
            .coding_agent_settings
            .resolve_effective_default_model(&self.models_catalog, &AgentType::Antigravity)
        {
            self.default_model_id = Some(effective);
        } else if self
            .default_model_id
            .as_deref()
            .is_some_and(|id| !self.available_models.iter().any(|m| m.id == id))
        {
            self.default_model_id = None;
        }
    }

    /// Replaces user coding agent settings and recomputes effective Antigravity default model.
    pub fn apply_coding_agent_settings(&mut self, settings: CodingAgentSettings) {
        self.coding_agent_settings = settings;
        self.recompute_default_model_id();
    }

    /// Replaces the cached per-agent model catalog and mirrors Antigravity's slice
    /// into legacy `available_models` / `default_model_id` fields (respecting user overrides).
    pub fn apply_models_catalog(&mut self, catalog: AgentModelCatalog) {
        self.models_catalog = catalog;
        self.available_models = self.models_catalog.antigravity.clone();
        self.recompute_default_model_id();
    }

    /// Replaces both the model catalog and per-agent discovery statuses.
    pub fn apply_models_catalog_with_statuses(
        &mut self,
        catalog: AgentModelCatalog,
        statuses: Vec<AgentDiscoveryStatus>,
    ) {
        self.agent_discovery_statuses = statuses;
        self.apply_models_catalog(catalog);
    }

    /// Records that an ACP `TurnCompleted` already handled completion/error notifications
    /// for `session_id` at `now_ms`, pruning expired entries.
    pub fn record_recent_acp_completion(&mut self, session_id: &str, now_ms: i64) {
        self.recent_acp_completions
            .retain(|_, ts| now_ms.saturating_sub(*ts) < RECENT_ACP_COMPLETION_TTL_MS);
        let sid = session_id.trim();
        if !sid.is_empty() {
            self.recent_acp_completions.insert(sid.to_string(), now_ms);
        }
    }

    /// Returns `true` when `session_id` had an ACP `TurnCompleted` within [`RECENT_ACP_COMPLETION_TTL_MS`].
    pub fn is_recent_acp_completion(&self, session_id: &str, now_ms: i64) -> bool {
        self.recent_acp_completions
            .get(session_id.trim())
            .is_some_and(|ts| now_ms.saturating_sub(*ts) < RECENT_ACP_COMPLETION_TTL_MS)
    }

    /// Applies one [`AcpEvent`] from `AcpManager` into the in-memory overlay.
    pub fn apply_acp_event(&mut self, event: &AcpEvent, now_ms: i64) {
        match event {
            AcpEvent::SessionCreated {
                session_id,
                workspace_path,
                project_name,
                prompt,
                attachments,
                ..
            } => {
                let resolved_project = {
                    let trimmed = project_name.trim();
                    if trimmed.is_empty() {
                        project_name_from_path(workspace_path)
                    } else {
                        trimmed.to_string()
                    }
                };
                let synthetic = Session {
                    id: session_id.clone(),
                    agent_type: agent_type_from_session_id(session_id)
                        .unwrap_or(AgentType::Antigravity),
                    workspace_path: workspace_path.clone(),
                    project_name: resolved_project,
                    title: title_from_prompt_or_attachments(prompt, attachments),
                    summary: clean_session_summary(prompt),
                    status: SessionStatus::Running,
                    lifecycle_state: None,
                    is_multi_agent: false,
                    updated_at_ms: now_ms,
                    ..Session::default()
                };
                self.synthetic_sessions
                    .insert(session_id.clone(), synthetic);
                self.session_errors.remove(session_id);
                self.last_completed_outputs.remove(session_id);
                self.last_completed_outputs_raw.remove(session_id);
                self.streaming_turns.insert(
                    session_id.clone(),
                    ServerStreamingTurn {
                        session_id: session_id.clone(),
                        user_prompt: prompt.clone(),
                        attachments: attachments.clone(),
                        started_at_ms: now_ms,
                        ..ServerStreamingTurn::default()
                    },
                );
            }
            AcpEvent::SessionCreateFailed { .. } => {
                // No session_id to attach; event is still broadcast over `/ws`.
            }
            AcpEvent::TurnStarted {
                session_id,
                prompt,
                attachments,
                ..
            } => {
                self.session_errors.remove(session_id);
                self.last_completed_outputs.remove(session_id);
                self.last_completed_outputs_raw.remove(session_id);
                self.streaming_turns.insert(
                    session_id.clone(),
                    ServerStreamingTurn {
                        session_id: session_id.clone(),
                        user_prompt: prompt.clone(),
                        attachments: attachments.clone(),
                        started_at_ms: now_ms,
                        ..ServerStreamingTurn::default()
                    },
                );
                self.update_synthetic_session_status(session_id, SessionStatus::Running, now_ms);
                if let Some(synth) = self.synthetic_sessions.get_mut(session_id) {
                    synth.activity.clear();
                    if synth.summary.trim().is_empty() {
                        synth.summary = clean_session_summary(prompt);
                    }
                }
            }
            AcpEvent::Update {
                session_id,
                kind,
                text,
                tool,
            } => {
                if let Some(synth) = self.synthetic_sessions.get_mut(session_id) {
                    synth.updated_at_ms = now_ms;
                }
                match kind {
                    AcpUpdateKind::AgentMessageChunk => {
                        let turn = self.streaming_turn_or_minimal(session_id, now_ms);
                        if turn.pending_assistant_break
                            && !turn.assistant_text.is_empty()
                            && !turn.assistant_text.ends_with('\n')
                            && !text.starts_with('\n')
                        {
                            turn.assistant_text.push_str("\n\n");
                        }
                        turn.pending_assistant_break = false;
                        turn.assistant_text.push_str(text);
                        apply_streaming_update(
                            &mut turn.blocks,
                            &mut turn.next_block_seq,
                            *kind,
                            text,
                            tool.as_ref(),
                        );
                    }
                    AcpUpdateKind::AgentThoughtChunk => {
                        let turn = self.streaming_turn_or_minimal(session_id, now_ms);
                        if turn.pending_thought_break
                            && !turn.thought_text.is_empty()
                            && !turn.thought_text.ends_with('\n')
                            && !text.starts_with('\n')
                        {
                            turn.thought_text.push_str("\n\n");
                        }
                        turn.pending_thought_break = false;
                        turn.thought_text.push_str(text);
                        apply_streaming_update(
                            &mut turn.blocks,
                            &mut turn.next_block_seq,
                            *kind,
                            text,
                            tool.as_ref(),
                        );
                    }
                    AcpUpdateKind::ToolActivity => {
                        let cleaned = clean_session_summary(text);
                        if !cleaned.is_empty()
                            && let Some(synth) = self.synthetic_sessions.get_mut(session_id)
                        {
                            synth.activity = cleaned.clone();
                        }
                        let turn = self.streaming_turn_or_minimal(session_id, now_ms);
                        if !turn.assistant_text.trim().is_empty() {
                            turn.pending_assistant_break = true;
                        }
                        if !turn.thought_text.trim().is_empty() {
                            turn.pending_thought_break = true;
                        }
                        if !cleaned.is_empty() {
                            turn.activity = cleaned;
                        }
                        apply_streaming_update(
                            &mut turn.blocks,
                            &mut turn.next_block_seq,
                            *kind,
                            text,
                            tool.as_ref(),
                        );
                    }
                    AcpUpdateKind::OtherSummary => {
                        let cleaned = clean_session_summary(text);
                        if !cleaned.is_empty() {
                            if let Some(synth) = self.synthetic_sessions.get_mut(session_id) {
                                synth.activity = cleaned.clone();
                            }
                            if let Some(turn) = self.streaming_turns.get_mut(session_id) {
                                turn.activity = cleaned;
                            }
                        }
                    }
                }
            }
            AcpEvent::PermissionRequested(info) => {
                self.pending_permissions
                    .insert(info.id.clone(), info.clone());
                if let Some(synth) = self.synthetic_sessions.get_mut(info.effective_session_id()) {
                    synth.updated_at_ms = now_ms;
                }
            }
            AcpEvent::PermissionResolved { perm_id, .. } => {
                self.pending_permissions.remove(perm_id);
            }
            AcpEvent::TurnCompleted {
                session_id,
                cancelled,
                error,
            } => {
                let finished_turn = self.streaming_turns.remove(session_id);
                let completed_summary = if let Some(err) = error {
                    Some(format_error_summary(err))
                } else if *cancelled {
                    Some(SESSION_STOPPED_SUMMARY.to_string())
                } else if let Some(turn) = finished_turn.as_ref() {
                    let cleaned = clean_session_summary(&turn.assistant_text);
                    (!cleaned.is_empty()).then_some(cleaned)
                } else {
                    None
                };
                if !*cancelled
                    && error.is_none()
                    && let Some(turn) = finished_turn
                {
                    let trimmed = turn.assistant_text.trim();
                    if !trimmed.is_empty() && !is_tool_only_message_content(trimmed) {
                        self.last_completed_outputs.insert(
                            session_id.clone(),
                            tail_chars(trimmed, MAX_PREV_OUTPUT_CHARS),
                        );
                        self.last_completed_outputs_raw.insert(
                            session_id.clone(),
                            tail_chars(trimmed, MAX_PLANNING_OUTPUT_CHARS),
                        );
                    }
                }
                self.pending_permissions.retain(|id, perm| {
                    crate::ls_poller::is_external_permission_id(id)
                        || !perm.belongs_to_session(session_id)
                });

                if let Some(err) = error {
                    self.session_errors.insert(session_id.clone(), err.clone());
                    self.update_synthetic_session_status(session_id, SessionStatus::Error, now_ms);
                } else {
                    self.update_synthetic_session_status(session_id, SessionStatus::Idle, now_ms);
                }
                if let Some(synth) = self.synthetic_sessions.get_mut(session_id) {
                    synth.activity.clear();
                    if let Some(summary) = completed_summary {
                        synth.summary = summary;
                    }
                }
            }
            AcpEvent::ContextUsageUpdated { session_id, usage } => {
                if let Some(synth) = self.synthetic_sessions.get_mut(session_id) {
                    synth.context_usage = Some(usage.clone());
                }
            }
            AcpEvent::ModelsDiscovered {
                agent_type,
                session_id,
                models,
                current_model_id,
            } => {
                let effective_agent = agent_type
                    .clone()
                    .or_else(|| session_id.as_deref().and_then(agent_type_from_session_id))
                    .unwrap_or(AgentType::Antigravity);
                if !models.is_empty() {
                    self.models_catalog.set_models_for(
                        &effective_agent,
                        models.clone(),
                        current_model_id.as_deref(),
                        Some(now_ms),
                    );
                }
                let normalized_current = current_model_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .map(str::to_string);
                if let (Some(sid), Some(cur)) =
                    (session_id.as_deref(), normalized_current.as_deref())
                    && let Some(synth) = self.synthetic_sessions.get_mut(sid)
                {
                    synth.model = cur.to_string();
                }
                if effective_agent == AgentType::Antigravity {
                    if !models.is_empty() {
                        self.available_models = self.models_catalog.antigravity.clone();
                    }
                    if session_id.is_none() || !models.is_empty() {
                        if let Some(user_override) = self
                            .coding_agent_settings
                            .default_model_for(&AgentType::Antigravity)
                        {
                            self.default_model_id = Some(user_override.to_string());
                        } else if let Some(cur) = normalized_current {
                            self.default_model_id = Some(cur);
                        } else if let Some(default_id) = self
                            .available_models
                            .iter()
                            .find(|model| model.is_default)
                            .map(|model| model.id.clone())
                        {
                            self.default_model_id = Some(default_id);
                        }
                    }
                }
            }
            AcpEvent::ProcessExited { reason } => {
                let has_acp_permissions = self
                    .pending_permissions
                    .keys()
                    .any(|id| !crate::ls_poller::is_external_permission_id(id));
                if !self.streaming_turns.is_empty() || has_acp_permissions {
                    let interrupted_ids: Vec<String> =
                        self.streaming_turns.keys().cloned().collect();
                    for sid in &interrupted_ids {
                        self.session_errors.insert(sid.clone(), reason.clone());
                        self.update_synthetic_session_status(sid, SessionStatus::Error, now_ms);
                    }
                    self.streaming_turns.clear();
                    self.pending_permissions
                        .retain(|id, _| crate::ls_poller::is_external_permission_id(id));
                }
            }
        }
    }

    /// Records an optimistic stop guard (`SUBAGENT_STOP_GUARD_MS`) for `subagent_id`
    /// while pruning expired entries.
    pub fn record_subagent_stopped(&mut self, subagent_id: &str, now_ms: i64) {
        let sub_id = subagent_id.trim();
        if sub_id.is_empty() {
            return;
        }
        self.stopped_subagents
            .retain(|_, stopped_at| now_ms.saturating_sub(*stopped_at) < SUBAGENT_STOP_GUARD_MS);
        self.stopped_subagents.insert(sub_id.to_string(), now_ms);
    }

    /// Prunes expired stop guards (`>= SUBAGENT_STOP_GUARD_MS`) and returns active guards.
    pub fn active_stopped_subagents(&mut self, now_ms: i64) -> HashMap<String, i64> {
        self.stopped_subagents
            .retain(|_, stopped_at| now_ms.saturating_sub(*stopped_at) < SUBAGENT_STOP_GUARD_MS);
        self.stopped_subagents.clone()
    }

    /// Computes live display status with priority:
    /// `WaitingPermission` > `Running` > `Error` > existing session status.
    pub fn effective_status(&self, session: &Session) -> SessionStatus {
        if self
            .pending_permissions
            .values()
            .any(|perm| perm.belongs_to_session(&session.id))
        {
            SessionStatus::WaitingPermission
        } else if self.streaming_turns.contains_key(&session.id) {
            SessionStatus::Running
        } else if self.session_errors.contains_key(&session.id) {
            SessionStatus::Error
        } else {
            session.status
        }
    }

    /// Merges undiscovered synthetic sessions with disk sessions, computes effective status,
    /// and sorts descending by `updated_at_ms` (tie-breaking by `id` ascending).
    pub fn merge_sessions(&self, mut disk_sessions: Vec<Session>) -> Vec<Session> {
        let disk_ids: HashSet<String> = disk_sessions
            .iter()
            .map(|session| session.id.clone())
            .collect();

        for (id, synth) in &self.synthetic_sessions {
            if !disk_ids.contains(id) {
                disk_sessions.push(synth.clone());
            }
        }

        for session in &mut disk_sessions {
            session.status = self.effective_status(session);
        }

        disk_sessions.sort_by(|a, b| {
            b.updated_at_ms
                .cmp(&a.updated_at_ms)
                .then_with(|| a.id.cmp(&b.id))
        });
        disk_sessions
    }

    /// Drops synthetic sessions whose IDs have already appeared on disk.
    pub fn prune_known_sessions(&mut self, disk_ids: &HashSet<String>) {
        self.synthetic_sessions
            .retain(|id, _| !disk_ids.contains(id));
    }

    /// Returns pending permissions sorted deterministically by `(created_at_ms, id)`.
    pub fn sorted_pending_permissions(&self) -> Vec<PendingPermissionInfo> {
        let mut perms: Vec<PendingPermissionInfo> =
            self.pending_permissions.values().cloned().collect();
        perms.sort_by(|a, b| {
            a.created_at_ms
                .cmp(&b.created_at_ms)
                .then_with(|| a.id.cmp(&b.id))
        });
        perms
    }

    /// Returns active streaming turns sorted deterministically by `(started_at_ms, session_id)`.
    pub fn sorted_streaming_turns(&self) -> Vec<ServerStreamingTurn> {
        let mut turns: Vec<ServerStreamingTurn> = self.streaming_turns.values().cloned().collect();
        turns.sort_by(|a, b| {
            a.started_at_ms
                .cmp(&b.started_at_ms)
                .then_with(|| a.session_id.cmp(&b.session_id))
        });
        turns
    }

    /// Builds the initial WebSocket `hello` snapshot message for a newly connected client.
    pub fn hello_message(
        &self,
        app_info: &AppInfo,
        keep_awake: bool,
        remote_intercept: bool,
        auto_approve: AutoApproveConfig,
        unread_notifications_count: usize,
        notification_preferences: NotificationPreferences,
    ) -> WsServerMessage {
        WsServerMessage::Hello {
            app: app_info.clone(),
            pending_permissions: self.sorted_pending_permissions(),
            streaming_turns: self.sorted_streaming_turns(),
            available_models: self.available_models.clone(),
            default_model_id: self.default_model_id.clone(),
            models_catalog: Box::new(self.models_catalog.clone()),
            coding_agent_settings: self.coding_agent_settings.clone(),
            agent_discovery_statuses: self.agent_discovery_statuses.clone(),
            coding_agent_quotas: self.coding_agent_quotas.clone(),
            session_errors: self.session_errors.clone(),
            keep_awake,
            remote_intercept,
            auto_approve,
            unread_notifications_count,
            notification_preferences,
        }
    }

    fn streaming_turn_or_minimal(
        &mut self,
        session_id: &str,
        now_ms: i64,
    ) -> &mut ServerStreamingTurn {
        self.streaming_turns
            .entry(session_id.to_string())
            .or_insert_with(|| ServerStreamingTurn {
                session_id: session_id.to_string(),
                started_at_ms: now_ms,
                ..ServerStreamingTurn::default()
            })
    }

    fn update_synthetic_session_status(
        &mut self,
        session_id: &str,
        status: SessionStatus,
        now_ms: i64,
    ) {
        if let Some(synth) = self.synthetic_sessions.get_mut(session_id) {
            synth.status = status;
            synth.updated_at_ms = now_ms;
        }
    }
}

fn title_from_prompt(prompt: &str) -> String {
    let first_line = prompt
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    if first_line.is_empty() {
        return "New session".to_string();
    }
    let mut chars = first_line.chars();
    let mut out: String = chars.by_ref().take(SYNTHETIC_TITLE_MAX_CHARS).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

/// Derives the synthetic session title: the first non-empty prompt line wins;
/// when the prompt is blank but attachments are present, the first attachment
/// name is used (`name (+N)` for multiple).
fn title_from_prompt_or_attachments(prompt: &str, attachments: &[PromptAttachment]) -> String {
    let from_prompt = title_from_prompt(prompt);
    if from_prompt != "New session" || attachments.is_empty() {
        return from_prompt;
    }
    let first_name = attachments
        .first()
        .map(|att| att.name.trim())
        .filter(|name| !name.is_empty())
        .unwrap_or("attachment");
    let mut title = if attachments.len() > 1 {
        format!("{first_name} (+{})", attachments.len() - 1)
    } else {
        first_name.to_string()
    };
    if title.chars().count() > SYNTHETIC_TITLE_MAX_CHARS {
        let mut chars = title.chars();
        let mut out: String = chars.by_ref().take(SYNTHETIC_TITLE_MAX_CHARS).collect();
        if chars.next().is_some() {
            out.push('…');
        }
        title = out;
    }
    title
}

fn project_name_from_path(path: &str) -> String {
    Path::new(path.trim())
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or("Workspace")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_desk_core::acp::AcpUpdateKind;
    use agent_desk_core::models::{AgentType, SessionStatus};
    use serde_json::Value;

    fn make_perm(id: &str, session_id: &str, created_at_ms: i64) -> PendingPermissionInfo {
        PendingPermissionInfo {
            id: id.to_string(),
            session_id: session_id.to_string(),
            tool_name: "run_command".to_string(),
            summary: format!("Run tool for {id}"),
            args_json: r#"{"cmd":"cargo test"}"#.to_string(),
            created_at_ms,
            questions: Vec::new(),
            parent_session_id: None,
            subagent_name: None,
        }
    }

    fn make_disk_session(id: &str, status: SessionStatus, updated_at_ms: i64) -> Session {
        Session {
            id: id.to_string(),
            agent_type: AgentType::Antigravity,
            workspace_path: "/tmp/repo".to_string(),
            project_name: "repo".to_string(),
            title: format!("Session {id}"),
            status,
            lifecycle_state: None,
            updated_at_ms,
            ..Session::default()
        }
    }

    #[test]
    fn apply_acp_event_tracks_synthetic_session_streaming_permissions_and_completion() {
        let mut live = ServerLiveState::default();

        // 1. SessionCreated with multiline Vietnamese UTF-8 prompt > 60 chars and blank project_name fallback.
        let long_vn_prompt = "\n   \n  Hãy giúp tôi kiểm tra toàn bộ luồng đồng bộ hóa tiếng Việt rất dài vượt quá sáu mươi ký tự nhé!  \nDòng thứ hai";
        live.apply_acp_event(
            &AcpEvent::SessionCreated {
                session_id: "s-new".to_string(),
                workspace_path: "/Users/dev/my-workspace".to_string(),
                project_name: "   ".to_string(),
                prompt: long_vn_prompt.to_string(),
                attachments: Vec::new(),
            },
            1_000,
        );

        let synth = live
            .synthetic_sessions
            .get("s-new")
            .expect("synthetic session should be inserted");
        assert_eq!(synth.id, "s-new");
        assert_eq!(synth.agent_type, AgentType::Antigravity);
        assert_eq!(synth.workspace_path, "/Users/dev/my-workspace");
        assert_eq!(synth.project_name, "my-workspace");
        assert_eq!(synth.status, SessionStatus::Running);
        assert_eq!(synth.lifecycle_state, None);
        assert!(!synth.is_multi_agent);
        assert_eq!(synth.updated_at_ms, 1_000);
        assert!(synth.title.ends_with('…'));
        assert_eq!(synth.title.chars().count(), 61);
        assert!(synth.title.starts_with("Hãy giúp tôi kiểm tra"));

        // Exact 60-character Vietnamese title is not truncated.
        let exact_60: String = "ă".repeat(60);
        assert_eq!(title_from_prompt(&exact_60), exact_60);
        assert_eq!(
            title_from_prompt(&format!("{exact_60}b")),
            format!("{exact_60}…")
        );

        // Blank prompt falls back to "Phiên mới".
        live.apply_acp_event(
            &AcpEvent::SessionCreated {
                session_id: "s-blank".to_string(),
                workspace_path: "/Users/dev/other".to_string(),
                project_name: "CustomName".to_string(),
                prompt: "   \n\t  ".to_string(),
                attachments: Vec::new(),
            },
            1_050,
        );
        let blank_synth = live.synthetic_sessions.get("s-blank").unwrap();
        assert_eq!(blank_synth.title, "New session");
        assert_eq!(blank_synth.project_name, "CustomName");

        // 2. Streaming updates preserve whitespace & newlines verbatim and non-text updates only bump updated_at_ms.
        live.apply_acp_event(
            &AcpEvent::Update {
                session_id: "s-new".to_string(),
                kind: AcpUpdateKind::AgentMessageChunk,
                text: "Hello ".to_string(),
                tool: None,
            },
            1_100,
        );
        live.apply_acp_event(
            &AcpEvent::Update {
                session_id: "s-new".to_string(),
                kind: AcpUpdateKind::AgentMessageChunk,
                text: " world\n".to_string(),
                tool: None,
            },
            1_150,
        );
        live.apply_acp_event(
            &AcpEvent::Update {
                session_id: "s-new".to_string(),
                kind: AcpUpdateKind::AgentThoughtChunk,
                text: "  step 1\n".to_string(),
                tool: None,
            },
            1_200,
        );
        live.apply_acp_event(
            &AcpEvent::Update {
                session_id: "s-new".to_string(),
                kind: AcpUpdateKind::AgentThoughtChunk,
                text: "step 2 ".to_string(),
                tool: None,
            },
            1_250,
        );
        live.apply_acp_event(
            &AcpEvent::Update {
                session_id: "s-new".to_string(),
                kind: AcpUpdateKind::ToolActivity,
                text: "Running cargo test".to_string(),
                tool: None,
            },
            1_300,
        );
        live.apply_acp_event(
            &AcpEvent::Update {
                session_id: "s-new".to_string(),
                kind: AcpUpdateKind::OtherSummary,
                text: "Plan updated".to_string(),
                tool: None,
            },
            1_350,
        );

        let turn = live.streaming_turns.get("s-new").unwrap();
        assert_eq!(turn.user_prompt, long_vn_prompt);
        assert_eq!(turn.assistant_text, "Hello  world\n");
        assert_eq!(turn.thought_text, "  step 1\nstep 2 ");
        assert_eq!(turn.started_at_ms, 1_000);
        assert_eq!(live.synthetic_sessions["s-new"].updated_at_ms, 1_350);

        // Update for a session without an existing streaming turn creates a minimal turn.
        live.apply_acp_event(
            &AcpEvent::Update {
                session_id: "s-orphan".to_string(),
                kind: AcpUpdateKind::AgentMessageChunk,
                text: " delta ".to_string(),
                tool: None,
            },
            1_400,
        );
        let orphan_turn = live.streaming_turns.get("s-orphan").unwrap();
        assert_eq!(orphan_turn.user_prompt, "");
        assert_eq!(orphan_turn.assistant_text, " delta ");
        assert_eq!(orphan_turn.started_at_ms, 1_400);

        live.apply_acp_event(
            &AcpEvent::Update {
                session_id: "s-thought-orphan".to_string(),
                kind: AcpUpdateKind::AgentThoughtChunk,
                text: "\nponder ".to_string(),
                tool: None,
            },
            1_410,
        );
        let thought_orphan = live.streaming_turns.get("s-thought-orphan").unwrap();
        assert_eq!(thought_orphan.thought_text, "\nponder ");
        assert_eq!(thought_orphan.started_at_ms, 1_410);
        live.streaming_turns.remove("s-thought-orphan");

        // 3. Permissions requested & resolved.
        live.apply_acp_event(
            &AcpEvent::PermissionRequested(make_perm("p-1", "s-new", 1_500)),
            1_500,
        );
        live.apply_acp_event(
            &AcpEvent::PermissionRequested(make_perm("p-2", "s-new", 1_510)),
            1_510,
        );
        live.apply_acp_event(
            &AcpEvent::PermissionRequested(make_perm("p-other", "s-blank", 1_520)),
            1_520,
        );
        live.apply_acp_event(
            &AcpEvent::PermissionRequested(make_perm("hook-perm-turn", "s-new", 1_530)),
            1_530,
        );
        assert_eq!(live.pending_permissions.len(), 4);

        live.apply_acp_event(
            &AcpEvent::PermissionResolved {
                perm_id: "p-1".to_string(),
                session_id: "s-new".to_string(),
            },
            1_550,
        );
        assert!(!live.pending_permissions.contains_key("p-1"));
        assert!(live.pending_permissions.contains_key("p-2"));

        // 4. TurnCompleted clears turn and ACP permissions for that session only, while retaining hook-perm-*.
        live.apply_acp_event(
            &AcpEvent::TurnCompleted {
                session_id: "s-new".to_string(),
                cancelled: false,
                error: None,
            },
            1_600,
        );
        assert!(!live.streaming_turns.contains_key("s-new"));
        assert!(!live.pending_permissions.contains_key("p-2"));
        assert!(live.pending_permissions.contains_key("hook-perm-turn"));
        assert!(live.pending_permissions.contains_key("p-other"));
        live.pending_permissions.remove("hook-perm-turn");
        assert_eq!(live.synthetic_sessions["s-new"].status, SessionStatus::Idle);
        assert_eq!(live.synthetic_sessions["s-new"].updated_at_ms, 1_600);
        assert!(!live.session_errors.contains_key("s-new"));

        // 5. TurnCompleted with error records session error & marks synthetic session Error.
        live.apply_acp_event(
            &AcpEvent::TurnCompleted {
                session_id: "s-blank".to_string(),
                cancelled: false,
                error: Some("model timeout".to_string()),
            },
            1_700,
        );
        assert_eq!(
            live.session_errors.get("s-blank").map(String::as_str),
            Some("model timeout")
        );
        assert_eq!(
            live.synthetic_sessions["s-blank"].status,
            SessionStatus::Error
        );
        assert!(!live.pending_permissions.contains_key("p-other"));

        // 6. TurnStarted clears prior error and restarts streaming turn.
        live.apply_acp_event(
            &AcpEvent::TurnStarted {
                session_id: "s-blank".to_string(),
                prompt: "Retry prompt".to_string(),
                attachments: Vec::new(),
            },
            1_800,
        );
        assert!(!live.session_errors.contains_key("s-blank"));
        assert_eq!(
            live.synthetic_sessions["s-blank"].status,
            SessionStatus::Running
        );
        assert_eq!(live.synthetic_sessions["s-blank"].updated_at_ms, 1_800);
        assert_eq!(live.streaming_turns["s-blank"].user_prompt, "Retry prompt");

        // 7. SessionCreateFailed leaves existing state untouched.
        let synth_count_before = live.synthetic_sessions.len();
        let err_count_before = live.session_errors.len();
        live.apply_acp_event(
            &AcpEvent::SessionCreateFailed {
                workspace_path: "/tmp/bad".to_string(),
                prompt: "hello".to_string(),
                error: "spawn failed".to_string(),
            },
            1_850,
        );
        assert_eq!(live.synthetic_sessions.len(), synth_count_before);
        assert_eq!(live.session_errors.len(), err_count_before);

        // 8. ModelsDiscovered updates models and default_model_id.
        live.apply_acp_event(
            &AcpEvent::ModelsDiscovered {
                agent_type: Some(AgentType::Antigravity),
                session_id: Some("s-blank".to_string()),
                models: vec![
                    AgentModelInfo {
                        id: "m-1".to_string(),
                        name: "Model One".to_string(),
                        provider: String::new(),
                        is_default: false,
                    },
                    AgentModelInfo {
                        id: "m-2".to_string(),
                        name: "Model Two".to_string(),
                        provider: String::new(),
                        is_default: true,
                    },
                ],
                current_model_id: None,
            },
            1_900,
        );
        assert_eq!(live.available_models.len(), 2);
        assert_eq!(live.default_model_id.as_deref(), Some("m-2"));

        live.apply_acp_event(
            &AcpEvent::ModelsDiscovered {
                agent_type: Some(AgentType::Antigravity),
                session_id: None,
                models: vec![],
                current_model_id: Some(" m-1 ".to_string()),
            },
            1_950,
        );
        assert_eq!(live.available_models.len(), 2);
        assert_eq!(live.default_model_id.as_deref(), Some("m-1"));

        // 9. ProcessExited records error for interrupted streaming turns and clears ACP permissions,
        //    while preserving HTTP hook permissions (`hook-perm-*`).
        live.apply_acp_event(
            &AcpEvent::PermissionRequested(make_perm("p-live", "s-blank", 1_960)),
            1_960,
        );
        live.apply_acp_event(
            &AcpEvent::PermissionRequested(make_perm("hook-perm-1", "s-hook", 1_965)),
            1_965,
        );
        live.apply_acp_event(
            &AcpEvent::ProcessExited {
                reason: "acp exited with status 1".to_string(),
            },
            2_000,
        );
        assert!(live.streaming_turns.is_empty());
        assert!(!live.pending_permissions.contains_key("p-live"));
        assert!(live.pending_permissions.contains_key("hook-perm-1"));
        assert_eq!(live.pending_permissions.len(), 1);
        assert_eq!(
            live.session_errors.get("s-blank").map(String::as_str),
            Some("acp exited with status 1")
        );
        assert_eq!(
            live.session_errors.get("s-orphan").map(String::as_str),
            Some("acp exited with status 1")
        );
        assert_eq!(
            live.synthetic_sessions["s-blank"].status,
            SessionStatus::Error
        );
        assert_eq!(live.synthetic_sessions["s-blank"].updated_at_ms, 2_000);
        assert_eq!(live.synthetic_sessions["s-new"].status, SessionStatus::Idle);

        // Subsequent ProcessExited while idle (with only hook-perm-* remaining) is a clean no-op.
        live.apply_acp_event(
            &AcpEvent::ProcessExited {
                reason: "idle exit".to_string(),
            },
            2_100,
        );
        assert!(!live.session_errors.contains_key("s-new"));
        assert_eq!(live.synthetic_sessions["s-new"].status, SessionStatus::Idle);
        assert!(live.pending_permissions.contains_key("hook-perm-1"));
    }

    #[test]
    fn merge_sessions_applies_effective_status_priority_and_prunes_disk_duplicates() {
        let mut live = ServerLiveState::default();

        // Synthetic sessions: one will also exist on disk, one will stay synthetic-only.
        live.apply_acp_event(
            &AcpEvent::SessionCreated {
                session_id: "s-disk-dup".to_string(),
                workspace_path: "/tmp/repo".to_string(),
                project_name: "repo".to_string(),
                prompt: "Synthetic dup".to_string(),
                attachments: Vec::new(),
            },
            300,
        );
        live.apply_acp_event(
            &AcpEvent::SessionCreated {
                session_id: "s-synth-only".to_string(),
                workspace_path: "/tmp/repo".to_string(),
                project_name: "repo".to_string(),
                prompt: "Brand new".to_string(),
                attachments: Vec::new(),
            },
            500,
        );

        // Priority setup:
        // - s-wait has pending permission + streaming turn + error => WaitingPermission
        live.session_errors
            .insert("s-wait".to_string(), "old error".to_string());
        live.streaming_turns.insert(
            "s-wait".to_string(),
            ServerStreamingTurn {
                session_id: "s-wait".to_string(),
                user_prompt: "hi".to_string(),
                started_at_ms: 400,
                ..ServerStreamingTurn::default()
            },
        );
        live.pending_permissions
            .insert("perm-b".to_string(), make_perm("perm-b", "s-wait", 200));
        live.pending_permissions
            .insert("perm-a".to_string(), make_perm("perm-a", "s-wait", 200));

        // - s-run has streaming turn + error => Running
        live.session_errors
            .insert("s-run".to_string(), "stale error".to_string());
        live.streaming_turns.insert(
            "s-run".to_string(),
            ServerStreamingTurn {
                session_id: "s-run".to_string(),
                user_prompt: "go".to_string(),
                started_at_ms: 350,
                ..ServerStreamingTurn::default()
            },
        );

        // - s-err has error only => Error
        live.session_errors
            .insert("s-err".to_string(), "failed".to_string());

        let disk = vec![
            make_disk_session("s-wait", SessionStatus::Idle, 400),
            make_disk_session("s-run", SessionStatus::Idle, 400),
            make_disk_session("s-err", SessionStatus::Idle, 250),
            make_disk_session("s-idle", SessionStatus::Idle, 100),
            make_disk_session("s-disk-dup", SessionStatus::Idle, 350),
        ];

        let merged = live.merge_sessions(disk);

        // 5 disk + 1 non-duplicate synthetic = 6 sessions, sorted by updated_at_ms DESC then id ASC.
        let ids: Vec<&str> = merged.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "s-synth-only", // 500
                "s-run",        // 400 (tie-broken before s-wait by id ASC)
                "s-wait",       // 400
                "s-disk-dup",   // 350 (disk version kept, no duplicate)
                "s-err",        // 250
                "s-idle",       // 100
            ]
        );

        let status_by_id: HashMap<&str, SessionStatus> =
            merged.iter().map(|s| (s.id.as_str(), s.status)).collect();
        assert_eq!(status_by_id["s-wait"], SessionStatus::WaitingPermission);
        assert_eq!(status_by_id["s-run"], SessionStatus::Running);
        assert_eq!(status_by_id["s-disk-dup"], SessionStatus::Running);
        assert_eq!(status_by_id["s-synth-only"], SessionStatus::Running);
        assert_eq!(status_by_id["s-err"], SessionStatus::Error);
        assert_eq!(status_by_id["s-idle"], SessionStatus::Idle);

        // Deterministic helper sorts.
        let perms = live.sorted_pending_permissions();
        assert_eq!(
            perms.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            vec!["perm-a", "perm-b"]
        );
        let turns = live.sorted_streaming_turns();
        assert_eq!(
            turns
                .iter()
                .map(|t| t.session_id.as_str())
                .collect::<Vec<_>>(),
            vec!["s-disk-dup", "s-run", "s-wait", "s-synth-only"]
        );

        // Prune known disk sessions from synthetic_sessions.
        let disk_ids: HashSet<String> = ["s-disk-dup".to_string(), "s-idle".to_string()]
            .into_iter()
            .collect();
        live.prune_known_sessions(&disk_ids);
        assert!(!live.synthetic_sessions.contains_key("s-disk-dup"));
        assert!(live.synthetic_sessions.contains_key("s-synth-only"));
    }

    #[test]
    fn ws_server_message_serializes_hello_acp_event_and_resync_without_tag_collision() {
        let mut live = ServerLiveState::default();
        live.available_models.push(AgentModelInfo {
            id: "claude-sonnet".to_string(),
            name: "Claude Sonnet".to_string(),
            provider: String::new(),
            is_default: true,
        });
        live.default_model_id = Some("claude-sonnet".to_string());
        live.session_errors
            .insert("s-err".to_string(), "boom".to_string());
        live.streaming_turns.insert(
            "s-1".to_string(),
            ServerStreamingTurn {
                session_id: "s-1".to_string(),
                user_prompt: "hello".to_string(),
                assistant_text: "hi".to_string(),
                thought_text: "thinking".to_string(),
                started_at_ms: 12345,
                ..ServerStreamingTurn::default()
            },
        );
        live.pending_permissions
            .insert("perm-1".to_string(), make_perm("perm-1", "s-1", 12346));

        let mut auto_cfg = agent_desk_core::auto_approve::AutoApproveConfig {
            global: true,
            ..Default::default()
        };
        auto_cfg.projects.insert("agent-desk".to_string(), true);

        let notif_prefs = NotificationPreferences {
            git_new_pr: false,
            app_update: false,
            ..NotificationPreferences::default()
        };
        let hello = live.hello_message(
            &AppInfo::default(),
            true,
            true,
            auto_cfg.clone(),
            7,
            notif_prefs.clone(),
        );
        let hello_json: Value = serde_json::to_value(&hello).expect("hello should serialize");
        assert_eq!(hello_json["type"], "hello");
        assert_eq!(hello_json["app"]["name"], "Agent Desk");
        assert_eq!(hello_json["app"]["defaultDataDirName"], ".agent-manager");
        assert_eq!(hello_json["defaultModelId"], "claude-sonnet");
        assert_eq!(hello_json["availableModels"][0]["isDefault"], true);
        assert_eq!(hello_json["streamingTurns"][0]["sessionId"], "s-1");
        assert_eq!(hello_json["streamingTurns"][0]["startedAt"], 12345);
        assert_eq!(hello_json["pendingPermissions"][0]["id"], "perm-1");
        assert_eq!(hello_json["pendingPermissions"][0]["createdAt"], 12346);
        assert_eq!(hello_json["sessionErrors"]["s-err"], "boom");
        assert_eq!(hello_json["keepAwake"], true);
        assert_eq!(hello_json["remoteIntercept"], true);
        assert_eq!(hello_json["autoApprove"]["global"], true);
        assert_eq!(hello_json["autoApprove"]["projects"]["agent-desk"], true);
        assert_eq!(hello_json["unreadNotificationsCount"], 7);
        assert_eq!(hello_json["notificationPreferences"]["enabled"], true);
        assert_eq!(hello_json["notificationPreferences"]["gitNewPr"], false);
        assert_eq!(hello_json["notificationPreferences"]["appUpdate"], false);

        let sample_notif = NotificationRecord {
            id: "notif-1".to_string(),
            category: agent_desk_core::notifications::NotificationCategory::Git,
            kind: agent_desk_core::notifications::NotificationKind::GitNewPr,
            severity: agent_desk_core::notifications::NotificationSeverity::Info,
            title: "PR #12".to_string(),
            subtitle: Some("org/repo".to_string()),
            body: "Add feature".to_string(),
            project_name: Some("repo".to_string()),
            target: Some(
                agent_desk_core::notifications::NotificationTarget::PullRequest {
                    repo_id: "repo-1".to_string(),
                    number: 12,
                },
            ),
            dedupe_key: Some("git-pr:repo-1:12".to_string()),
            created_at_ms: 12347,
            read_at_ms: None,
        };
        let notif_created_json: Value =
            serde_json::to_value(&WsServerMessage::NotificationCreated {
                notification: sample_notif,
                unread_count: 3,
            })
            .expect("notificationCreated should serialize");
        assert_eq!(notif_created_json["type"], "notificationCreated");
        assert_eq!(notif_created_json["unreadCount"], 3);
        assert_eq!(notif_created_json["notification"]["id"], "notif-1");
        assert_eq!(notif_created_json["notification"]["kind"], "git_new_pr");

        let notif_changed_json: Value =
            serde_json::to_value(&WsServerMessage::NotificationsChanged { unread_count: 2 })
                .expect("notificationsChanged should serialize");
        assert_eq!(
            notif_changed_json,
            serde_json::json!({ "type": "notificationsChanged", "unreadCount": 2 })
        );

        let notif_prefs_json: Value =
            serde_json::to_value(&WsServerMessage::NotificationPreferencesUpdated {
                preferences: notif_prefs,
            })
            .expect("notificationPreferencesUpdated should serialize");
        assert_eq!(notif_prefs_json["type"], "notificationPreferencesUpdated");
        assert_eq!(notif_prefs_json["preferences"]["enabled"], true);
        assert_eq!(notif_prefs_json["preferences"]["gitNewPr"], false);
        assert_eq!(notif_prefs_json["preferences"]["appUpdate"], false);

        let auto_approve_json: Value = serde_json::to_value(&WsServerMessage::AutoApproveChanged {
            auto_approve: auto_cfg.clone(),
        })
        .expect("autoApproveChanged should serialize");
        assert_eq!(auto_approve_json["type"], "autoApproveChanged");
        assert_eq!(auto_approve_json["autoApprove"]["global"], true);
        assert_eq!(
            auto_approve_json["autoApprove"]["projects"]["agent-desk"],
            true
        );

        let keep_awake_json: Value =
            serde_json::to_value(&WsServerMessage::KeepAwakeChanged { keep_awake: false })
                .expect("keepAwakeChanged should serialize");
        assert_eq!(
            keep_awake_json,
            serde_json::json!({ "type": "keepAwakeChanged", "keepAwake": false })
        );

        let remote_intercept_json: Value =
            serde_json::to_value(&WsServerMessage::RemoteInterceptChanged {
                remote_intercept: true,
            })
            .expect("remoteInterceptChanged should serialize");
        assert_eq!(
            remote_intercept_json,
            serde_json::json!({ "type": "remoteInterceptChanged", "remoteIntercept": true })
        );

        let perm_msg = WsServerMessage::AcpEvent {
            event: AcpEvent::PermissionRequested(make_perm("perm-9", "s-9", 999)),
        };
        let perm_json: Value = serde_json::to_value(&perm_msg).expect("acpEvent should serialize");
        assert_eq!(perm_json["type"], "acpEvent");
        assert_eq!(perm_json["event"]["kind"], "permissionRequested");
        assert_eq!(perm_json["event"]["data"]["id"], "perm-9");
        assert_eq!(perm_json["event"]["data"]["createdAt"], 999);

        let turn_msg = WsServerMessage::AcpEvent {
            event: AcpEvent::TurnStarted {
                session_id: "s-2".to_string(),
                prompt: "hi".to_string(),
                attachments: Vec::new(),
            },
        };
        let turn_json: Value =
            serde_json::to_value(&turn_msg).expect("turnStarted should serialize");
        assert_eq!(turn_json["type"], "acpEvent");
        assert_eq!(turn_json["event"]["kind"], "turnStarted");
        assert_eq!(turn_json["event"]["data"]["sessionId"], "s-2");
        assert_eq!(turn_json["event"]["data"]["prompt"], "hi");

        let resync_json: Value =
            serde_json::to_value(&WsServerMessage::Resync).expect("resync should serialize");
        assert_eq!(resync_json, serde_json::json!({ "type": "resync" }));
    }

    #[test]
    fn stopped_subagents_guard_prunes_after_8000ms_and_effective_status_tracks_child_permissions() {
        let mut live = ServerLiveState::default();
        live.record_subagent_stopped("sub-1", 10_000);
        live.record_subagent_stopped("sub-2", 14_000);

        let active_at_17999 = live.active_stopped_subagents(17_999);
        assert_eq!(active_at_17999.get("sub-1"), Some(&10_000));
        assert_eq!(active_at_17999.get("sub-2"), Some(&14_000));

        let active_at_18000 = live.active_stopped_subagents(18_000);
        assert!(!active_at_18000.contains_key("sub-1"));
        assert_eq!(active_at_18000.get("sub-2"), Some(&14_000));
        assert!(!live.stopped_subagents.contains_key("sub-1"));

        let mut child_perm = make_perm("hook-perm-sub", "sub-child", 19_000);
        child_perm.parent_session_id = Some("parent-1".to_string());
        child_perm.subagent_name = Some("Auditor".to_string());
        live.pending_permissions
            .insert(child_perm.id.clone(), child_perm);
        live.streaming_turns.insert(
            "parent-1".to_string(),
            ServerStreamingTurn {
                session_id: "parent-1".to_string(),
                user_prompt: "run".to_string(),
                started_at_ms: 18_500,
                ..ServerStreamingTurn::default()
            },
        );

        let parent = make_disk_session("parent-1", SessionStatus::Idle, 18_500);
        assert_eq!(
            live.effective_status(&parent),
            SessionStatus::WaitingPermission
        );
    }

    #[test]
    fn apply_acp_event_subagent_permission_updates_synthetic_parent_and_clears_on_parent_turn_completed()
     {
        let mut live = ServerLiveState::default();
        live.apply_acp_event(
            &AcpEvent::SessionCreated {
                session_id: "s-parent".to_string(),
                workspace_path: "/tmp/repo".to_string(),
                project_name: "repo".to_string(),
                prompt: "Parent prompt".to_string(),
                attachments: Vec::new(),
            },
            1_000,
        );
        assert_eq!(live.synthetic_sessions["s-parent"].updated_at_ms, 1_000);

        let mut child_acp_perm = make_perm("acp-perm-sub", "sub-1", 1_500);
        child_acp_perm.parent_session_id = Some("s-parent".to_string());
        child_acp_perm.subagent_name = Some("Worker".to_string());
        live.apply_acp_event(&AcpEvent::PermissionRequested(child_acp_perm), 1_500);

        assert_eq!(live.synthetic_sessions["s-parent"].updated_at_ms, 1_500);

        let mut child_hook_perm = make_perm("hook-perm-sub", "sub-1", 1_510);
        child_hook_perm.parent_session_id = Some("s-parent".to_string());
        live.apply_acp_event(&AcpEvent::PermissionRequested(child_hook_perm), 1_510);

        live.apply_acp_event(
            &AcpEvent::PermissionRequested(make_perm("acp-perm-parent", "s-parent", 1_520)),
            1_520,
        );

        let mut other_child_perm = make_perm("acp-perm-other", "sub-other", 1_530);
        other_child_perm.parent_session_id = Some("s-other".to_string());
        live.apply_acp_event(&AcpEvent::PermissionRequested(other_child_perm), 1_530);

        live.apply_acp_event(
            &AcpEvent::TurnCompleted {
                session_id: "s-parent".to_string(),
                cancelled: false,
                error: None,
            },
            1_600,
        );

        assert!(!live.pending_permissions.contains_key("acp-perm-sub"));
        assert!(!live.pending_permissions.contains_key("acp-perm-parent"));
        assert!(live.pending_permissions.contains_key("hook-perm-sub"));
        assert!(live.pending_permissions.contains_key("acp-perm-other"));
        assert_eq!(
            live.synthetic_sessions["s-parent"].status,
            SessionStatus::Idle
        );
        assert_eq!(live.synthetic_sessions["s-parent"].updated_at_ms, 1_600);
    }

    #[test]
    fn turn_completed_caches_non_tool_assistant_output_and_turn_started_clears_it() {
        let mut live = ServerLiveState::default();
        let long_prefix = "x".repeat(50);
        let tail_vn: String = "ăâêôơưđ".chars().cycle().take(4_000).collect();
        let full_answer = format!("{long_prefix}{tail_vn}");

        live.apply_acp_event(
            &AcpEvent::TurnStarted {
                session_id: "s-live".to_string(),
                prompt: "First".to_string(),
                attachments: Vec::new(),
            },
            1_000,
        );
        live.apply_acp_event(
            &AcpEvent::Update {
                session_id: "s-live".to_string(),
                kind: AcpUpdateKind::AgentMessageChunk,
                text: full_answer,
                tool: None,
            },
            1_050,
        );
        live.apply_acp_event(
            &AcpEvent::TurnCompleted {
                session_id: "s-live".to_string(),
                cancelled: false,
                error: None,
            },
            1_100,
        );
        assert!(!live.streaming_turns.contains_key("s-live"));
        assert_eq!(
            live.last_completed_outputs
                .get("s-live")
                .map(String::as_str),
            Some(tail_vn.as_str())
        );

        // TurnStarted clears prior cached output.
        live.apply_acp_event(
            &AcpEvent::TurnStarted {
                session_id: "s-live".to_string(),
                prompt: "Second".to_string(),
                attachments: Vec::new(),
            },
            1_200,
        );
        assert!(!live.last_completed_outputs.contains_key("s-live"));

        // Tool-only assistant text is not cached.
        live.apply_acp_event(
            &AcpEvent::Update {
                session_id: "s-live".to_string(),
                kind: AcpUpdateKind::AgentMessageChunk,
                text: "Running command: cargo test".to_string(),
                tool: None,
            },
            1_250,
        );
        live.apply_acp_event(
            &AcpEvent::TurnCompleted {
                session_id: "s-live".to_string(),
                cancelled: false,
                error: None,
            },
            1_300,
        );
        assert!(!live.last_completed_outputs.contains_key("s-live"));

        // Cancelled and errored turns are not cached.
        for (cancelled, error) in [(true, None), (false, Some("boom".to_string()))] {
            live.apply_acp_event(
                &AcpEvent::TurnStarted {
                    session_id: "s-live".to_string(),
                    prompt: "Retry".to_string(),
                    attachments: Vec::new(),
                },
                1_400,
            );
            live.apply_acp_event(
                &AcpEvent::Update {
                    session_id: "s-live".to_string(),
                    kind: AcpUpdateKind::AgentMessageChunk,
                    text: "Should not cache".to_string(),
                    tool: None,
                },
                1_450,
            );
            live.apply_acp_event(
                &AcpEvent::TurnCompleted {
                    session_id: "s-live".to_string(),
                    cancelled,
                    error,
                },
                1_500,
            );
            assert!(!live.last_completed_outputs.contains_key("s-live"));
        }
    }

    #[test]
    fn models_discovered_isolates_agents_and_session_created_infers_prefix() {
        let mut live = ServerLiveState::default();
        live.apply_acp_event(
            &AcpEvent::SessionCreated {
                session_id: "codex-1".to_string(),
                workspace_path: "/ws".to_string(),
                project_name: "ws".to_string(),
                prompt: "hi".to_string(),
                attachments: Vec::new(),
            },
            1_000,
        );
        assert_eq!(
            live.synthetic_sessions
                .get("codex-1")
                .map(|s| &s.agent_type),
            Some(&AgentType::Codex)
        );

        live.apply_acp_event(
            &AcpEvent::ModelsDiscovered {
                agent_type: Some(AgentType::Antigravity),
                session_id: None,
                models: vec![AgentModelInfo {
                    id: "agy-1".to_string(),
                    name: "AGY 1".to_string(),
                    provider: String::new(),
                    is_default: true,
                }],
                current_model_id: Some("agy-1".to_string()),
            },
            1_100,
        );
        live.apply_acp_event(
            &AcpEvent::ModelsDiscovered {
                agent_type: Some(AgentType::Codex),
                session_id: Some("codex-1".to_string()),
                models: vec![AgentModelInfo {
                    id: "gpt-5-codex".to_string(),
                    name: "GPT-5 Codex".to_string(),
                    provider: "openai".to_string(),
                    is_default: true,
                }],
                current_model_id: Some("gpt-5-codex".to_string()),
            },
            1_200,
        );
        live.apply_acp_event(
            &AcpEvent::ModelsDiscovered {
                agent_type: Some(AgentType::Cline),
                session_id: Some("cline-1".to_string()),
                models: vec![AgentModelInfo {
                    id: "anthropic/claude".to_string(),
                    name: "Claude".to_string(),
                    provider: "anthropic".to_string(),
                    is_default: true,
                }],
                current_model_id: Some("anthropic/claude".to_string()),
            },
            1_300,
        );

        assert_eq!(live.available_models.len(), 1);
        assert_eq!(live.available_models[0].id, "agy-1");
        assert_eq!(live.default_model_id.as_deref(), Some("agy-1"));
        assert_eq!(live.models_catalog.codex[0].id, "gpt-5-codex");
        assert_eq!(live.models_catalog.cline[0].id, "anthropic/claude");
        assert_eq!(
            live.synthetic_sessions
                .get("codex-1")
                .map(|s| s.model.as_str()),
            Some("gpt-5-codex")
        );

        // Session-only update for codex-1 updates session.model without wiping catalog.
        live.apply_acp_event(
            &AcpEvent::ModelsDiscovered {
                agent_type: Some(AgentType::Codex),
                session_id: Some("codex-1".to_string()),
                models: Vec::new(),
                current_model_id: Some("gpt-5-mini".to_string()),
            },
            1_400,
        );
        assert_eq!(live.models_catalog.codex.len(), 1);
        assert_eq!(
            live.synthetic_sessions
                .get("codex-1")
                .map(|s| s.model.as_str()),
            Some("gpt-5-mini")
        );
    }

    #[test]
    fn external_ls_and_hook_permissions_survive_turn_completed_and_process_exited() {
        let mut live = ServerLiveState::default();

        let ls_id = "perm-s1-ls-a1b2c3d4-4-runCommand";
        let hook_id = "hook-perm-1";
        let acp_id = "acp-perm-1";

        live.pending_permissions
            .insert(ls_id.to_string(), make_perm(ls_id, "s1", 1_000));
        live.pending_permissions
            .insert(hook_id.to_string(), make_perm(hook_id, "s1", 1_001));
        live.pending_permissions
            .insert(acp_id.to_string(), make_perm(acp_id, "s1", 1_002));

        live.apply_acp_event(
            &AcpEvent::TurnCompleted {
                session_id: "s1".to_string(),
                cancelled: false,
                error: None,
            },
            1_100,
        );
        assert!(live.pending_permissions.contains_key(ls_id));
        assert!(live.pending_permissions.contains_key(hook_id));
        assert!(!live.pending_permissions.contains_key(acp_id));

        live.pending_permissions
            .insert(acp_id.to_string(), make_perm(acp_id, "s1", 1_150));
        live.apply_acp_event(
            &AcpEvent::ProcessExited {
                reason: "boom".to_string(),
            },
            1_200,
        );
        assert!(live.pending_permissions.contains_key(ls_id));
        assert!(live.pending_permissions.contains_key(hook_id));
        assert!(!live.pending_permissions.contains_key(acp_id));
    }

    #[test]
    fn synthetic_session_tracks_summary_and_activity_across_turn_lifecycle() {
        let mut live = ServerLiveState::default();
        live.apply_acp_event(
            &AcpEvent::SessionCreated {
                session_id: "cline-live-1".to_string(),
                workspace_path: "/ws/app".to_string(),
                project_name: "app".to_string(),
                prompt: "Phân tích bug\nChi tiết".to_string(),
                attachments: Vec::new(),
            },
            1_000,
        );
        assert_eq!(
            live.synthetic_sessions["cline-live-1"].summary,
            "Phân tích bug"
        );

        live.apply_acp_event(
            &AcpEvent::Update {
                session_id: "cline-live-1".to_string(),
                kind: AcpUpdateKind::ToolActivity,
                text: "Đang đọc workspace.rs".to_string(),
                tool: None,
            },
            1_100,
        );
        assert_eq!(
            live.synthetic_sessions["cline-live-1"].activity,
            "Đang đọc workspace.rs"
        );

        live.apply_acp_event(
            &AcpEvent::Update {
                session_id: "cline-live-1".to_string(),
                kind: AcpUpdateKind::AgentMessageChunk,
                text: "Đã tìm ra nguyên nhân gốc.\nXem chi tiết".to_string(),
                tool: None,
            },
            1_200,
        );
        live.apply_acp_event(
            &AcpEvent::TurnCompleted {
                session_id: "cline-live-1".to_string(),
                cancelled: false,
                error: None,
            },
            1_300,
        );
        let sess = &live.synthetic_sessions["cline-live-1"];
        assert_eq!(sess.summary, "Đã tìm ra nguyên nhân gốc.");
        assert!(sess.activity.is_empty());
    }

    #[test]
    fn live_state_populates_structured_streaming_blocks_and_preserves_activity_on_empty_completion()
    {
        use agent_desk_core::acp::{AcpToolStatus, AcpToolUpdate};
        use agent_desk_core::streaming::StreamingBlock;

        let mut live = ServerLiveState::default();
        live.apply_acp_event(
            &AcpEvent::TurnStarted {
                session_id: "s-struct".to_string(),
                prompt: "check files".to_string(),
                attachments: Vec::new(),
            },
            1_000,
        );
        live.apply_acp_event(
            &AcpEvent::Update {
                session_id: "s-struct".to_string(),
                kind: AcpUpdateKind::AgentThoughtChunk,
                text: "plan".to_string(),
                tool: None,
            },
            1_010,
        );
        live.apply_acp_event(
            &AcpEvent::Update {
                session_id: "s-struct".to_string(),
                kind: AcpUpdateKind::ToolActivity,
                text: "Đang chạy lệnh: ls".to_string(),
                tool: Some(AcpToolUpdate {
                    tool_call_id: "c1".to_string(),
                    tool_name: "run_command".to_string(),
                    title: "run_command: ls".to_string(),
                    status: AcpToolStatus::Running,
                    args: "{\"command\":\"ls\"}".to_string(),
                    output: String::new(),
                    output_append: false,
                }),
            },
            1_020,
        );
        live.apply_acp_event(
            &AcpEvent::Update {
                session_id: "s-struct".to_string(),
                kind: AcpUpdateKind::ToolActivity,
                text: "file.rs".to_string(),
                tool: Some(AcpToolUpdate {
                    tool_call_id: "c1".to_string(),
                    tool_name: "run_command".to_string(),
                    title: String::new(),
                    status: AcpToolStatus::Running,
                    args: String::new(),
                    output: "file.rs\n".to_string(),
                    output_append: true,
                }),
            },
            1_030,
        );
        live.apply_acp_event(
            &AcpEvent::Update {
                session_id: "s-struct".to_string(),
                kind: AcpUpdateKind::ToolActivity,
                text: String::new(),
                tool: Some(AcpToolUpdate {
                    tool_call_id: "c1".to_string(),
                    status: AcpToolStatus::Completed,
                    ..AcpToolUpdate::default()
                }),
            },
            1_040,
        );
        live.apply_acp_event(
            &AcpEvent::Update {
                session_id: "s-struct".to_string(),
                kind: AcpUpdateKind::AgentMessageChunk,
                text: "Done".to_string(),
                tool: None,
            },
            1_050,
        );

        let turn = live.streaming_turns.get("s-struct").expect("turn exists");
        assert_eq!(turn.activity, "file.rs");
        assert_eq!(turn.blocks.len(), 3);
        assert!(matches!(&turn.blocks[0], StreamingBlock::Thinking { text, .. } if text == "plan"));
        match &turn.blocks[1] {
            StreamingBlock::ToolGroup { calls, .. } => {
                assert_eq!(calls.len(), 1);
                assert_eq!(calls[0].id, "c1");
                assert_eq!(calls[0].status, AcpToolStatus::Completed);
                assert_eq!(calls[0].output, "file.rs\n");
            }
            other => panic!("expected ToolGroup, got {other:?}"),
        }
        assert!(
            matches!(&turn.blocks[2], StreamingBlock::AssistantText { text, .. } if text == "Done")
        );

        let hello = live.hello_message(
            &AppInfo::default(),
            false,
            false,
            AutoApproveConfig::default(),
            0,
            NotificationPreferences::default(),
        );
        let hello_json = serde_json::to_value(hello).expect("hello json");
        let first_turn = &hello_json["streamingTurns"][0];
        assert_eq!(first_turn["blocks"][1]["kind"], "toolGroup");
        assert_eq!(first_turn["blocks"][1]["calls"][0]["status"], "completed");
    }

    #[test]
    fn live_state_tool_activity_creates_minimal_turn_and_preserves_paragraph_breaks() {
        use agent_desk_core::acp::{AcpToolStatus, AcpToolUpdate};
        use agent_desk_core::streaming::StreamingBlock;

        let mut live = ServerLiveState::default();
        live.apply_acp_event(
            &AcpEvent::Update {
                session_id: "s-min".to_string(),
                kind: AcpUpdateKind::ToolActivity,
                text: "read_file: lib.rs".to_string(),
                tool: Some(AcpToolUpdate {
                    tool_call_id: "t1".to_string(),
                    tool_name: "read_file".to_string(),
                    title: "read_file: lib.rs".to_string(),
                    status: AcpToolStatus::Running,
                    ..AcpToolUpdate::default()
                }),
            },
            2_000,
        );
        let min_turn = live.streaming_turns.get("s-min").expect("minimal turn");
        assert_eq!(min_turn.blocks.len(), 1);
        assert!(matches!(
            &min_turn.blocks[0],
            StreamingBlock::ToolGroup { .. }
        ));

        live.apply_acp_event(
            &AcpEvent::TurnStarted {
                session_id: "s-para".to_string(),
                prompt: "go".to_string(),
                attachments: Vec::new(),
            },
            3_000,
        );
        live.apply_acp_event(
            &AcpEvent::Update {
                session_id: "s-para".to_string(),
                kind: AcpUpdateKind::AgentMessageChunk,
                text: "Part 1".to_string(),
                tool: None,
            },
            3_010,
        );
        live.apply_acp_event(
            &AcpEvent::Update {
                session_id: "s-para".to_string(),
                kind: AcpUpdateKind::ToolActivity,
                text: "run_command: ls".to_string(),
                tool: None,
            },
            3_020,
        );
        live.apply_acp_event(
            &AcpEvent::Update {
                session_id: "s-para".to_string(),
                kind: AcpUpdateKind::AgentMessageChunk,
                text: "Part 2".to_string(),
                tool: None,
            },
            3_030,
        );
        assert_eq!(
            live.streaming_turns["s-para"].assistant_text,
            "Part 1\n\nPart 2"
        );
        live.apply_acp_event(
            &AcpEvent::TurnCompleted {
                session_id: "s-para".to_string(),
                cancelled: false,
                error: None,
            },
            3_040,
        );
        assert_eq!(
            live.last_completed_outputs
                .get("s-para")
                .map(String::as_str),
            Some("Part 1\n\nPart 2")
        );
    }
}
