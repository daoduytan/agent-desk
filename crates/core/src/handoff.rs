//! Cross-agent handoff state, delta prompt builder, multi-agent message ledger,
//! and turn coordinator for switching seamlessly among all 6 supported agents.
//!
//! Writes strictly to `~/.agent-desk/state.db` (`session_agent_meta` and
//! `multi_agent_message` buckets); `~/.agent-manager/hub.db` stays read-only.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::acp::{
    AcpEvent, AcpUpdateKind, CLINE_IMAGE_UNSUPPORTED_CODE, SendPromptOptions, StartSessionOptions,
};
use crate::agent_runtime::{ActiveTurnMeta, AgentRuntime};
use crate::agent_store::{
    agent_type_from_session_id, delete_agent_session, load_agent_sessions, save_agent_session,
};
use crate::attachments::ResolvedPromptAttachment;
use crate::branch::pack_handoff_prompt;
use crate::hub_reader::{load_hub_peer_owners, load_hub_session_agent_meta};
use crate::message_order::normalize_session_message_order;
use crate::models::{
    AgentType, ChatMessage, CoreError, Session, SessionStatus, deserialize_null_default,
    deserialize_timestamp_ms,
};
use crate::settings_store::SettingsStore;
use crate::workspace::{WorkspacePaths, load_session_messages_raw};

/// Maximum UTF-8 byte length allowed for a delta handoff sentinel block.
pub const MAX_DELTA_HANDOFF_BYTES: usize = 10_000;

/// Sentinel watermark meaning `target_agent` has not yet seen any turn in this session.
pub const UNSEEN_WATERMARK: i64 = i64::MIN;

/// `state.db` bucket holding JSON [`SessionAgentMeta`] records keyed by `primary_id`.
pub const BUCKET_SESSION_AGENT_META: &str = "session_agent_meta";

/// `state.db` bucket holding unified JSON [`ChatMessage`] rows for multi-agent sessions.
pub const BUCKET_MULTI_AGENT_MESSAGE: &str = "multi_agent_message";

const BUCKET_DELETED_SESSION: &str = "deleted_session";

/// Full read/write cross-agent metadata matching Go's `session_agent_meta` JSON schema.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionAgentMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary_backend_agent: Option<AgentType>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_agent: Option<AgentType>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub model: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub model_by_agent: HashMap<String, String>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub peer_sessions: HashMap<String, String>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub handoff_watermarks: HashMap<String, i64>,
    #[serde(
        rename = "updatedAt",
        alias = "updatedAtMs",
        alias = "updated_at_ms",
        deserialize_with = "deserialize_timestamp_ms"
    )]
    pub updated_at_ms: i64,
}

impl SessionAgentMeta {
    /// Returns `true` when this session has switched across agents or owns peer backends.
    pub fn is_multi_agent(&self) -> bool {
        if !self.peer_sessions.is_empty() {
            return true;
        }
        if let (Some(primary), Some(active)) = (&self.primary_backend_agent, &self.active_agent)
            && primary != active
        {
            return true;
        }
        false
    }

    /// Returns the original primary backend agent, falling back to `fallback`.
    pub fn primary_agent(&self, fallback: &AgentType) -> AgentType {
        self.primary_backend_agent
            .clone()
            .unwrap_or_else(|| fallback.clone())
    }

    /// Returns the currently active agent, falling back to `fallback`.
    pub fn active_agent_or(&self, fallback: &AgentType) -> AgentType {
        self.active_agent
            .clone()
            .unwrap_or_else(|| fallback.clone())
    }

    /// Returns the remembered non-empty model ID for `agent`, if any.
    pub fn model_for_agent(&self, agent: &AgentType) -> Option<String> {
        self.model_by_agent
            .get(agent.as_str())
            .map(|m| m.trim())
            .filter(|m| !m.is_empty())
            .map(str::to_string)
    }

    /// Returns the backend session ID owned by `target_agent`, or `None` if a peer must be created.
    pub fn backend_session_id_for(
        &self,
        primary_id: &str,
        primary_agent: &AgentType,
        target_agent: &AgentType,
    ) -> Option<String> {
        if target_agent == primary_agent {
            return Some(primary_id.to_string());
        }
        self.peer_sessions
            .get(target_agent.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    }

    /// Returns all unique non-empty peer session IDs owned by this primary session.
    pub fn all_peer_session_ids(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for peer_id in self.peer_sessions.values() {
            let trimmed = peer_id.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
                out.push(trimmed.to_string());
            }
        }
        out.sort();
        out
    }
}

/// Returns `true` when `agent` is one of the 6 supported interactive agents.
pub fn is_supported_handoff_agent(agent: &AgentType) -> bool {
    matches!(
        agent,
        AgentType::Antigravity
            | AgentType::Cline
            | AgentType::Cursor
            | AgentType::Devin
            | AgentType::OpenCode
            | AgentType::Codex
    )
}

/// Sign-safe sortable key for `multi_agent_message` rows in `state.db`.
pub fn multi_agent_message_key(session_id: &str, step_index: i64) -> String {
    let sid = session_id.trim();
    if step_index < 0 {
        format!("{sid}:n{:010}", step_index.unsigned_abs())
    } else {
        format!("{sid}:p{:010}", step_index)
    }
}

/// Builds a delta handoff prompt for `target_agent`, including only messages with
/// `step_index > watermark` that either came from a different agent or belong to
/// `is_branch_context`, packed within [`MAX_DELTA_HANDOFF_BYTES`].
pub fn build_delta_handoff_prompt(
    target_agent: AgentType,
    watermark: i64,
    messages: &[ChatMessage],
    user_prompt: &str,
) -> (String, bool) {
    let filtered: Vec<ChatMessage> = messages
        .iter()
        .filter(|msg| {
            msg.step_index > watermark
                && (msg.is_branch_context || msg.agent_type.as_ref() != Some(&target_agent))
        })
        .cloned()
        .collect();
    let intro = format!(
        "Handoff context for {} (messages since previous handoff):",
        target_agent.as_str()
    );
    pack_handoff_prompt(&intro, &filtered, user_prompt, MAX_DELTA_HANDOFF_BYTES)
}

/// Loads `session_agent_meta/{primary_id}` from `state.db`.
pub fn load_session_agent_meta(
    store: &SettingsStore,
    primary_id: &str,
) -> Result<Option<SessionAgentMeta>, CoreError> {
    let sid = primary_id.trim();
    if sid.is_empty() {
        return Ok(None);
    }
    let Some(raw) = store.get_kv(BUCKET_SESSION_AGENT_META, sid)? else {
        return Ok(None);
    };
    let meta = serde_json::from_str::<SessionAgentMeta>(&raw)
        .map_err(|err| CoreError::Parse(format!("corrupt session_agent_meta '{sid}': {err}")))?;
    Ok(Some(meta))
}

/// Loads all valid `session_agent_meta` entries from `state.db`, skipping corrupt payloads.
pub fn load_all_session_agent_meta(store: &SettingsStore) -> HashMap<String, SessionAgentMeta> {
    let rows = match store.list_bucket(BUCKET_SESSION_AGENT_META) {
        Ok(rows) => rows,
        Err(err) => {
            eprintln!("[agent-desk] warning: failed to list session_agent_meta: {err}");
            return HashMap::new();
        }
    };
    let mut out = HashMap::with_capacity(rows.len());
    for (id, payload) in rows {
        let sid = id.trim();
        if sid.is_empty() {
            continue;
        }
        match serde_json::from_str::<SessionAgentMeta>(&payload) {
            Ok(meta) => {
                out.insert(sid.to_string(), meta);
            }
            Err(err) => {
                eprintln!(
                    "[agent-desk] warning: ignoring corrupt session_agent_meta '{sid}': {err}"
                );
            }
        }
    }
    out
}

/// Persists `session_agent_meta/{primary_id}` into `state.db`.
pub fn save_session_agent_meta(
    store: &SettingsStore,
    primary_id: &str,
    meta: &SessionAgentMeta,
) -> Result<(), CoreError> {
    let sid = primary_id.trim();
    if sid.is_empty() {
        return Err(CoreError::Parse(
            "session_agent_meta primary_id must not be empty".to_string(),
        ));
    }
    let payload = serde_json::to_string(meta).map_err(|err| {
        CoreError::Parse(format!("failed to serialize session_agent_meta: {err}"))
    })?;
    store.set_kv(BUCKET_SESSION_AGENT_META, sid, &payload)
}

/// Deletes `session_agent_meta/{primary_id}` from `state.db`.
pub fn delete_session_agent_meta(store: &SettingsStore, primary_id: &str) -> Result<(), CoreError> {
    let sid = primary_id.trim();
    if sid.is_empty() {
        return Ok(());
    }
    store.delete_kv(BUCKET_SESSION_AGENT_META, sid)
}

/// Loads effective `session_agent_meta`, preferring writable `state.db` over read-only `hub.db`.
pub fn load_effective_session_agent_meta(
    store: Option<&SettingsStore>,
    hub_db: &Path,
    primary_id: &str,
) -> Result<Option<SessionAgentMeta>, CoreError> {
    let sid = primary_id.trim();
    if sid.is_empty() {
        return Ok(None);
    }
    if let Some(store) = store
        && let Some(meta) = load_session_agent_meta(store, sid)?
    {
        return Ok(Some(meta));
    }
    load_hub_session_agent_meta(hub_db, sid)
}

/// Builds a `{ peer_id -> primary_id }` lookup map from a loaded `session_agent_meta` map.
pub fn collect_peer_owners_from_map(
    metas: &HashMap<String, SessionAgentMeta>,
) -> HashMap<String, String> {
    let mut owners = HashMap::new();
    for (primary_id, meta) in metas {
        for peer_id in meta.all_peer_session_ids() {
            if peer_id != *primary_id {
                owners.insert(peer_id, primary_id.clone());
            }
        }
    }
    owners
}

/// Collects `{ peer_id -> primary_id }` from writable `state.db`.
pub fn collect_state_peer_owners(store: &SettingsStore) -> HashMap<String, String> {
    collect_peer_owners_from_map(&load_all_session_agent_meta(store))
}

/// Resolves the primary owner session ID for `session_id` if it is a peer in `state.db` or `hub.db`.
pub fn resolve_peer_owner(
    store: Option<&SettingsStore>,
    hub_db: &Path,
    session_id: &str,
) -> Option<String> {
    let sid = session_id.trim();
    if sid.is_empty() {
        return None;
    }
    if let Some(store) = store {
        let state_owners = collect_state_peer_owners(store);
        if let Some(owner) = state_owners.get(sid) {
            return Some(owner.clone());
        }
    }
    load_hub_peer_owners(hub_db)
        .ok()
        .and_then(|owners| owners.get(sid).cloned())
}

/// Loads all unified multi-agent chat messages for `primary_id` ordered by `step_index`.
pub fn load_multi_agent_messages(store: &SettingsStore, primary_id: &str) -> Vec<ChatMessage> {
    let sid = primary_id.trim();
    if sid.is_empty() {
        return Vec::new();
    }
    let prefix = format!("{sid}:");
    let rows = match store.list_bucket(BUCKET_MULTI_AGENT_MESSAGE) {
        Ok(rows) => rows,
        Err(err) => {
            eprintln!("[agent-desk] warning: failed to list multi_agent_message: {err}");
            return Vec::new();
        }
    };
    let mut messages = Vec::new();
    for (id, payload) in rows {
        if !id.starts_with(&prefix) {
            continue;
        }
        match serde_json::from_str::<ChatMessage>(&payload) {
            Ok(msg) if msg.session_id.trim() == sid => messages.push(msg),
            Ok(_) => {}
            Err(err) => {
                eprintln!(
                    "[agent-desk] warning: ignoring corrupt multi_agent_message '{id}': {err}"
                );
            }
        }
    }
    messages.sort_by(|a, b| {
        a.step_index
            .cmp(&b.step_index)
            .then_with(|| a.created_at_ms.cmp(&b.created_at_ms))
            .then_with(|| a.id.cmp(&b.id))
    });
    messages
}

/// Extracts the latest single-line summary for each requested multi-agent primary session ID
/// in a single scan of `BUCKET_MULTI_AGENT_MESSAGE`.
pub fn load_latest_multi_agent_summaries(
    store: &SettingsStore,
    needed_ids: &std::collections::HashSet<String>,
) -> HashMap<String, String> {
    if needed_ids.is_empty() {
        return HashMap::new();
    }
    let rows = match store.list_bucket(BUCKET_MULTI_AGENT_MESSAGE) {
        Ok(rows) => rows,
        Err(err) => {
            eprintln!("[agent-desk] warning: failed to list multi_agent_message: {err}");
            return HashMap::new();
        }
    };
    let mut by_session: HashMap<String, Vec<ChatMessage>> = HashMap::new();
    for (id, payload) in rows {
        let Some((sid, _)) = id.rsplit_once(':') else {
            continue;
        };
        if !needed_ids.contains(sid) {
            continue;
        }
        if let Ok(msg) = serde_json::from_str::<ChatMessage>(&payload)
            && msg.session_id.trim() == sid
        {
            by_session.entry(sid.to_string()).or_default().push(msg);
        }
    }
    let mut out = HashMap::with_capacity(by_session.len());
    for (sid, mut msgs) in by_session {
        msgs.sort_by(|a, b| {
            a.step_index
                .cmp(&b.step_index)
                .then_with(|| a.created_at_ms.cmp(&b.created_at_ms))
                .then_with(|| a.id.cmp(&b.id))
        });
        let summary = crate::antigravity::extract_summary_from_messages(&msgs);
        if !summary.is_empty() {
            out.insert(sid, summary);
        }
    }
    out
}

/// Saves (inserts or replaces) one message in the `multi_agent_message` ledger.
pub fn save_multi_agent_message(store: &SettingsStore, msg: &ChatMessage) -> Result<(), CoreError> {
    let sid = msg.session_id.trim();
    let payload = serde_json::to_string(msg).map_err(|err| {
        CoreError::Parse(format!("failed to serialize multi_agent_message: {err}"))
    })?;
    let key = multi_agent_message_key(sid, msg.step_index);
    store.set_kv(BUCKET_MULTI_AGENT_MESSAGE, &key, &payload)
}

/// Atomically replaces all `multi_agent_message` rows belonging to `primary_id`.
pub fn replace_multi_agent_messages_atomic(
    store: &SettingsStore,
    primary_id: &str,
    messages: &[ChatMessage],
) -> Result<(), CoreError> {
    let sid = primary_id.trim();
    if sid.is_empty() {
        return Ok(());
    }
    let prefix = format!("{sid}:");
    store.with_transaction(|tx| {
        for (id, _) in tx.list_bucket(BUCKET_MULTI_AGENT_MESSAGE)? {
            if id.starts_with(&prefix) {
                tx.delete_kv(BUCKET_MULTI_AGENT_MESSAGE, &id)?;
            }
        }
        for msg in messages {
            let payload = serde_json::to_string(msg).map_err(|err| {
                CoreError::Parse(format!("failed to serialize multi_agent_message: {err}"))
            })?;
            let key = multi_agent_message_key(sid, msg.step_index);
            tx.set_kv(BUCKET_MULTI_AGENT_MESSAGE, &key, &payload)?;
        }
        Ok(())
    })
}

/// Deletes `session_agent_meta`, all `multi_agent_message` rows, and peer session data
/// (writing `deleted_session` tombstones for each peer so Antigravity/hub peers never resurrect).
/// Returns the peer session IDs that belonged to `primary_id`.
pub fn delete_multi_agent_session_data(
    store: &SettingsStore,
    primary_id: &str,
    now_ms: i64,
) -> Result<Vec<String>, CoreError> {
    let sid = primary_id.trim();
    if sid.is_empty() {
        return Ok(Vec::new());
    }
    let peer_ids = load_session_agent_meta(store, sid)?
        .map(|meta| meta.all_peer_session_ids())
        .unwrap_or_default();

    let prefix = format!("{sid}:");
    store.with_transaction(|tx| {
        tx.delete_kv(BUCKET_SESSION_AGENT_META, sid)?;
        for (id, _) in tx.list_bucket(BUCKET_MULTI_AGENT_MESSAGE)? {
            if id.starts_with(&prefix) {
                tx.delete_kv(BUCKET_MULTI_AGENT_MESSAGE, &id)?;
            }
        }
        let tombstone = serde_json::json!({ "deletedAt": now_ms }).to_string();
        for peer_id in &peer_ids {
            if peer_id != sid {
                tx.set_kv(BUCKET_DELETED_SESSION, peer_id, &tombstone)?;
            }
        }
        Ok(())
    })?;

    for peer_id in &peer_ids {
        if peer_id != sid {
            let _ = delete_agent_session(store, peer_id);
        }
    }
    Ok(peer_ids)
}

fn next_step_index(messages: &[ChatMessage]) -> i64 {
    messages
        .iter()
        .map(|m| m.step_index)
        .max()
        .map(|step| step.saturating_add(1))
        .unwrap_or(0)
        .max(0)
}

fn current_assistant_step(messages: &[ChatMessage]) -> i64 {
    messages
        .iter()
        .filter(|m| m.role == "user" && !m.is_branch_context && m.step_index >= 0)
        .map(|m| m.step_index)
        .max()
        .map(|step| step.saturating_add(1))
        .unwrap_or(0)
}

fn next_source_step_for(
    messages: &[ChatMessage],
    agent_type: &AgentType,
    backend_session_id: &str,
) -> i64 {
    messages
        .iter()
        .filter(|m| {
            m.agent_type.as_ref() == Some(agent_type) && m.backend_session_id == backend_session_id
        })
        .filter_map(|m| m.source_step_index)
        .max()
        .map(|step| step.saturating_add(1))
        .unwrap_or(0)
}

fn update_agent_session_status_and_summary(
    store: &SettingsStore,
    session_id: &str,
    status: SessionStatus,
    summary: Option<String>,
    now_ms: i64,
) {
    if let Some(mut sess) = load_agent_sessions(store)
        .into_iter()
        .find(|s| s.id == session_id)
    {
        sess.status = status;
        if status != SessionStatus::Running {
            sess.activity.clear();
        }
        if let Some(next_summary) = summary
            && !next_summary.trim().is_empty()
        {
            sess.summary = next_summary;
        }
        sess.updated_at_ms = now_ms;
        let _ = save_agent_session(store, &sess);
    }
}

/// Persists one primary-rewritten ACP event into the unified `multi_agent_message` ledger
/// when the session is multi-agent (or has active turn metadata).
///
/// Returns `Ok(false)` for single-agent sessions so callers fall back to `agent_store`.
pub fn record_multi_agent_acp_event(
    store: &SettingsStore,
    event: &AcpEvent,
    turn_meta: Option<&ActiveTurnMeta>,
    now_ms: i64,
) -> Result<bool, CoreError> {
    let event_sid = match event {
        AcpEvent::TurnStarted { session_id, .. }
        | AcpEvent::Update { session_id, .. }
        | AcpEvent::TurnCompleted { session_id, .. } => session_id.trim(),
        AcpEvent::ModelsDiscovered {
            session_id: Some(session_id),
            ..
        } => session_id.trim(),
        _ => return Ok(false),
    };
    if event_sid.is_empty() {
        return Ok(false);
    }

    let meta_opt = load_session_agent_meta(store, event_sid)?;
    let is_multi = turn_meta.is_some()
        || meta_opt
            .as_ref()
            .is_some_and(SessionAgentMeta::is_multi_agent);
    if !is_multi {
        return Ok(false);
    }

    let fallback_agent = agent_type_from_session_id(event_sid).unwrap_or(AgentType::Antigravity);
    let active_agent = turn_meta
        .map(|tm| tm.agent_type.clone())
        .or_else(|| meta_opt.as_ref().and_then(|m| m.active_agent.clone()))
        .unwrap_or(fallback_agent);
    let active_model = turn_meta
        .and_then(|tm| tm.model.clone())
        .or_else(|| {
            meta_opt
                .as_ref()
                .and_then(|m| m.model_for_agent(&active_agent))
        })
        .or_else(|| meta_opt.as_ref().map(|m| m.model.clone()))
        .unwrap_or_default();
    let active_backend_id = turn_meta
        .map(|tm| tm.backend_session_id.clone())
        .or_else(|| {
            meta_opt.as_ref().and_then(|m| {
                let primary = m.primary_agent(&active_agent);
                m.backend_session_id_for(event_sid, &primary, &active_agent)
            })
        })
        .unwrap_or_else(|| event_sid.to_string());

    match event {
        AcpEvent::TurnStarted {
            session_id,
            prompt,
            attachments,
        } => {
            let messages = load_multi_agent_messages(store, session_id);
            let already_recorded = messages.last().is_some_and(|last| {
                last.role == "user"
                    && !last.is_branch_context
                    && last.content == *prompt
                    && last.attachments == *attachments
                    && last.agent_type.as_ref() == Some(&active_agent)
            });
            if !already_recorded {
                let step = next_step_index(&messages);
                let source_step =
                    next_source_step_for(&messages, &active_agent, &active_backend_id);
                let user_msg = ChatMessage {
                    id: format!("{session_id}:{step}"),
                    session_id: session_id.clone(),
                    step_index: step,
                    role: "user".to_string(),
                    content: prompt.clone(),
                    attachments: attachments.clone(),
                    agent_type: Some(active_agent),
                    model: active_model,
                    backend_session_id: active_backend_id,
                    source_step_index: Some(source_step),
                    created_at_ms: now_ms,
                    ..ChatMessage::default()
                };
                save_multi_agent_message(store, &user_msg)?;
            }
            update_agent_session_status_and_summary(
                store,
                session_id,
                SessionStatus::Running,
                None,
                now_ms,
            );
            Ok(true)
        }
        AcpEvent::Update {
            session_id,
            kind,
            text,
            ..
        } => {
            let messages = load_multi_agent_messages(store, session_id);
            let step = current_assistant_step(&messages);
            let mut assistant = messages
                .iter()
                .find(|m| m.role == "assistant" && m.step_index == step && !m.is_branch_context)
                .cloned()
                .unwrap_or_else(|| {
                    let source_step =
                        next_source_step_for(&messages, &active_agent, &active_backend_id);
                    ChatMessage {
                        id: format!("{session_id}:{step}"),
                        session_id: session_id.clone(),
                        step_index: step,
                        role: "assistant".to_string(),
                        agent_type: Some(active_agent.clone()),
                        model: active_model.clone(),
                        backend_session_id: active_backend_id.clone(),
                        source_step_index: Some(source_step),
                        created_at_ms: now_ms,
                        ..ChatMessage::default()
                    }
                });
            match kind {
                AcpUpdateKind::AgentMessageChunk => assistant.content.push_str(text),
                AcpUpdateKind::AgentThoughtChunk => assistant.thinking.push_str(text),
                AcpUpdateKind::ToolActivity | AcpUpdateKind::OtherSummary => {
                    if !text.trim().is_empty() {
                        assistant.tool_args = text.clone();
                    }
                }
            }
            save_multi_agent_message(store, &assistant)?;
            Ok(true)
        }
        AcpEvent::ModelsDiscovered {
            session_id: Some(session_id),
            current_model_id: Some(model_id),
            ..
        } => {
            let trimmed = model_id.trim();
            if !trimmed.is_empty()
                && let Some(mut meta) = meta_opt
            {
                let mut changed = false;
                if meta.active_agent.as_ref() == Some(&active_agent) && meta.model != trimmed {
                    meta.model = trimmed.to_string();
                    changed = true;
                }
                if meta
                    .model_by_agent
                    .get(active_agent.as_str())
                    .map(String::as_str)
                    != Some(trimmed)
                {
                    meta.model_by_agent
                        .insert(active_agent.as_str().to_string(), trimmed.to_string());
                    changed = true;
                }
                if changed {
                    meta.updated_at_ms = now_ms;
                    save_session_agent_meta(store, session_id, &meta)?;
                }
            }
            Ok(true)
        }
        AcpEvent::TurnCompleted {
            session_id,
            cancelled,
            error,
        } => {
            if let Some(mut meta) = meta_opt {
                meta.updated_at_ms = now_ms.max(meta.updated_at_ms);
                save_session_agent_meta(store, session_id, &meta)?;
            }
            let status = if error.is_some() {
                SessionStatus::Error
            } else {
                SessionStatus::Idle
            };
            let _ = normalize_session_message_order(store, session_id, now_ms)?;
            let next_summary = if let Some(err) = error {
                Some(crate::agent_store::format_error_summary(err))
            } else if *cancelled {
                Some(crate::agent_store::SESSION_STOPPED_SUMMARY.to_string())
            } else {
                let ledger = load_multi_agent_messages(store, session_id);
                let extracted = crate::antigravity::extract_summary_from_messages(&ledger);
                (!extracted.is_empty()).then_some(extracted)
            };
            update_agent_session_status_and_summary(
                store,
                session_id,
                status,
                next_summary,
                now_ms,
            );
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Optional callback invoked when lazy peer session creation fails asynchronously.
pub type PeerCreateFailedCallback = Box<dyn FnOnce(String) + Send>;

/// Inputs for [`dispatch_session_prompt`].
pub struct HandoffDispatchRequest {
    pub session: Session,
    pub target_agent: AgentType,
    pub prompt: String,
    pub model: Option<String>,
    pub settings_default_model: Option<String>,
    pub attachments: Vec<ResolvedPromptAttachment>,
    pub now_ms: i64,
    pub on_peer_create_failed: Option<PeerCreateFailedCallback>,
}

/// Result of dispatching a prompt through [`dispatch_session_prompt`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandoffDispatchOutcome {
    pub primary_session_id: String,
    pub target_agent: AgentType,
    pub is_multi_agent: bool,
    pub delta_handoff_applied: bool,
    pub spawning_peer: bool,
}

fn normalize_pre_messages(
    primary_id: &str,
    primary_agent: &AgentType,
    existing_meta: Option<&SessionAgentMeta>,
    raw: Vec<ChatMessage>,
) -> Vec<ChatMessage> {
    raw.into_iter()
        .map(|mut msg| {
            msg.session_id = primary_id.to_string();
            if msg.id.trim().is_empty() {
                msg.id = format!("{primary_id}:{}", msg.step_index);
            }
            if msg.agent_type.is_none() {
                msg.agent_type = Some(primary_agent.clone());
            }
            if msg.backend_session_id.trim().is_empty() {
                let msg_agent = msg.agent_type.as_ref().unwrap_or(primary_agent);
                if msg_agent == primary_agent {
                    msg.backend_session_id = primary_id.to_string();
                } else if let Some(peer_id) = existing_meta.and_then(|meta| {
                    meta.backend_session_id_for(primary_id, primary_agent, msg_agent)
                }) {
                    msg.backend_session_id = peer_id;
                }
            }
            if msg.source_step_index.is_none() && !msg.is_branch_context && msg.step_index >= 0 {
                msg.source_step_index = Some(msg.step_index);
            }
            msg
        })
        .collect()
}

/// Dispatches a prompt to a session across any of the 6 supported agents, lazily creating
/// or reusing peer backend sessions and injecting delta handoff context when switching agents.
pub fn dispatch_session_prompt(
    runtime: &Arc<AgentRuntime>,
    paths: &WorkspacePaths,
    store: Option<&Arc<SettingsStore>>,
    req: HandoffDispatchRequest,
) -> Result<HandoffDispatchOutcome, CoreError> {
    let target_agent = req.target_agent;
    if !is_supported_handoff_agent(&target_agent) {
        return Err(CoreError::Acp(format!(
            "agent `{}` is not supported for prompts",
            target_agent.as_str()
        )));
    }
    let workspace_path = req.session.workspace_path.trim().to_string();
    if workspace_path.is_empty() {
        return Err(CoreError::Acp(
            "session does not have a workspace path".to_string(),
        ));
    }
    if !runtime.has_agent(&target_agent) {
        return Err(CoreError::Acp(format!(
            "agent `{}` is not enabled",
            target_agent.as_str()
        )));
    }
    if target_agent == AgentType::Cline
        && req.attachments.iter().any(|item| item.attachment.is_image)
    {
        return Err(CoreError::Acp(format!(
            "{CLINE_IMAGE_UNSUPPORTED_CODE}: Cline only supports text files, not images."
        )));
    }

    let store_ref = store.map(Arc::as_ref);
    let primary_id = resolve_peer_owner(store_ref, &paths.hub_db, &req.session.id)
        .unwrap_or_else(|| req.session.id.trim().to_string());
    let existing_meta = load_effective_session_agent_meta(store_ref, &paths.hub_db, &primary_id)?;

    let session_fallback_agent =
        agent_type_from_session_id(&primary_id).unwrap_or_else(|| req.session.agent_type.clone());
    let primary_agent = existing_meta
        .as_ref()
        .map(|m| m.primary_agent(&session_fallback_agent))
        .unwrap_or(session_fallback_agent);
    let prev_agent = existing_meta
        .as_ref()
        .map(|m| m.active_agent_or(&req.session.agent_type))
        .unwrap_or_else(|| req.session.agent_type.clone());

    let explicit_model = req
        .model
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty());
    let settings_default_model = req
        .settings_default_model
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty());
    let remembered_model = existing_meta
        .as_ref()
        .and_then(|m| m.model_for_agent(&target_agent))
        .or_else(|| {
            if target_agent == req.session.agent_type {
                let s = req.session.model.trim();
                (!s.is_empty()).then(|| s.to_string())
            } else {
                None
            }
        });
    let normalized_model = explicit_model
        .clone()
        .or_else(|| remembered_model.clone())
        .or_else(|| settings_default_model.clone());

    let existing_is_multi = req.session.is_multi_agent
        || existing_meta
            .as_ref()
            .is_some_and(SessionAgentMeta::is_multi_agent);
    let is_multi_agent =
        existing_is_multi || target_agent != prev_agent || target_agent != primary_agent;

    if !is_multi_agent {
        let send_model = explicit_model.clone().or_else(|| {
            if req.session.model.trim().is_empty() {
                settings_default_model.clone()
            } else {
                None
            }
        });
        runtime.send_prompt_for_agent(
            target_agent.clone(),
            primary_id.clone(),
            workspace_path,
            req.prompt,
            SendPromptOptions {
                model: send_model,
                dispatched_prompt: None,
                attachments: req.attachments,
            },
        )?;
        return Ok(HandoffDispatchOutcome {
            primary_session_id: primary_id,
            target_agent,
            is_multi_agent: false,
            delta_handoff_applied: false,
            spawning_peer: false,
        });
    }

    let Some(store_arc) = store.cloned() else {
        return Err(CoreError::Acp(
            "metadata store is unavailable for multi-agent handoff".to_string(),
        ));
    };

    let ledger_msgs = load_multi_agent_messages(&store_arc, &primary_id);
    let ledger_was_empty = ledger_msgs.is_empty();
    let pre_msgs = if !ledger_was_empty {
        ledger_msgs
    } else {
        let mut seed_session = req.session.clone();
        seed_session.id = primary_id.clone();
        seed_session.agent_type = primary_agent.clone();
        seed_session.is_multi_agent = existing_is_multi;
        let raw = load_session_messages_raw(paths, &seed_session, Some(store_arc.as_ref()))?;
        normalize_pre_messages(&primary_id, &primary_agent, existing_meta.as_ref(), raw)
    };

    let base_meta = existing_meta.clone().unwrap_or_default();
    let watermark = base_meta
        .handoff_watermarks
        .get(target_agent.as_str())
        .copied()
        .unwrap_or(UNSEEN_WATERMARK);
    let (handoff_prompt, delta_applied) =
        build_delta_handoff_prompt(target_agent.clone(), watermark, &pre_msgs, &req.prompt);
    let dispatched_prompt = delta_applied.then_some(handoff_prompt);

    let max_pre_step = pre_msgs.iter().map(|m| m.step_index).max();
    let mut next_meta = base_meta.clone();
    next_meta.primary_backend_agent = Some(primary_agent.clone());
    next_meta.active_agent = Some(target_agent.clone());
    if let Some(ref model_id) = normalized_model {
        next_meta.model = model_id.clone();
        next_meta
            .model_by_agent
            .insert(target_agent.as_str().to_string(), model_id.clone());
    } else if target_agent != prev_agent {
        next_meta.model.clear();
    }
    if let Some(max_step) = max_pre_step {
        let prev_wm = next_meta
            .handoff_watermarks
            .get(target_agent.as_str())
            .copied()
            .unwrap_or(UNSEEN_WATERMARK);
        next_meta
            .handoff_watermarks
            .insert(target_agent.as_str().to_string(), prev_wm.max(max_step));
    }
    next_meta.updated_at_ms = req.now_ms.max(next_meta.updated_at_ms);

    let existing_backend_id =
        base_meta.backend_session_id_for(&primary_id, &primary_agent, &target_agent);

    if let Some(backend_id) = existing_backend_id {
        if ledger_was_empty && !pre_msgs.is_empty() {
            replace_multi_agent_messages_atomic(&store_arc, &primary_id, &pre_msgs)?;
        }
        save_session_agent_meta(&store_arc, &primary_id, &next_meta)?;

        if backend_id != primary_id {
            runtime.register_peer_route(
                &backend_id,
                &primary_id,
                target_agent.clone(),
                normalized_model.clone(),
            );
        }
        runtime.set_active_turn_meta(
            &primary_id,
            ActiveTurnMeta {
                agent_type: target_agent.clone(),
                model: normalized_model.clone(),
                backend_session_id: backend_id.clone(),
            },
        );

        let send_res = runtime.send_prompt_for_agent(
            target_agent.clone(),
            backend_id,
            workspace_path,
            req.prompt,
            SendPromptOptions {
                model: normalized_model,
                dispatched_prompt,
                attachments: req.attachments,
            },
        );
        if let Err(err) = send_res {
            runtime.clear_active_turn_meta(&primary_id);
            match existing_meta {
                Some(prev) => {
                    let _ = save_session_agent_meta(&store_arc, &primary_id, &prev);
                }
                None => {
                    let _ = delete_session_agent_meta(&store_arc, &primary_id);
                }
            }
            if ledger_was_empty && !pre_msgs.is_empty() {
                let _ = replace_multi_agent_messages_atomic(&store_arc, &primary_id, &[]);
            }
            return Err(err);
        }

        Ok(HandoffDispatchOutcome {
            primary_session_id: primary_id,
            target_agent,
            is_multi_agent: true,
            delta_handoff_applied: delta_applied,
            spawning_peer: false,
        })
    } else {
        runtime.begin_peer_startup(&primary_id)?;

        let rt_created = Arc::clone(runtime);
        let store_created = Arc::clone(&store_arc);
        let primary_created = primary_id.clone();
        let target_created = target_agent.clone();
        let model_created = normalized_model.clone();
        let mut meta_created = next_meta;
        let pre_msgs_created = pre_msgs;

        let rt_failed = Arc::clone(runtime);
        let primary_failed = primary_id.clone();
        let on_peer_create_failed = req.on_peer_create_failed;

        let start_res = runtime.start_session_for_agent(
            target_agent.clone(),
            workspace_path,
            req.prompt,
            StartSessionOptions {
                model: normalized_model,
                dispatched_prompt,
                attachments: req.attachments,
                suppress_create_failed_event: true,
                on_created: Some(Box::new(move |peer_id: &str| {
                    let cancelled = rt_created.finish_peer_startup(&primary_created);
                    // Register peer route BEFORE SessionCreated is emitted so the peer session
                    // is never broadcast or stored as a duplicate top-level session.
                    rt_created.register_peer_route(
                        peer_id,
                        &primary_created,
                        target_created.clone(),
                        model_created.clone(),
                    );
                    meta_created
                        .peer_sessions
                        .insert(target_created.as_str().to_string(), peer_id.to_string());
                    if ledger_was_empty && !pre_msgs_created.is_empty() {
                        let _ = replace_multi_agent_messages_atomic(
                            &store_created,
                            &primary_created,
                            &pre_msgs_created,
                        );
                    }
                    let _ =
                        save_session_agent_meta(&store_created, &primary_created, &meta_created);
                    rt_created.set_active_turn_meta(
                        &primary_created,
                        ActiveTurnMeta {
                            agent_type: target_created,
                            model: model_created,
                            backend_session_id: peer_id.to_string(),
                        },
                    );
                    if cancelled {
                        let _ = rt_created.cancel_session(&primary_created);
                    }
                })),
                on_create_failed: Some(Box::new(move |err: String| {
                    let _ = rt_failed.finish_peer_startup(&primary_failed);
                    if let Some(cb) = on_peer_create_failed {
                        cb(err.clone());
                    }
                    rt_failed.emit_synthetic_event(AcpEvent::TurnCompleted {
                        session_id: primary_failed,
                        cancelled: false,
                        error: Some(err),
                    });
                })),
            },
        );
        if let Err(err) = start_res {
            let _ = runtime.finish_peer_startup(&primary_id);
            return Err(err);
        }

        Ok(HandoffDispatchOutcome {
            primary_session_id: primary_id,
            target_agent,
            is_multi_agent: true,
            delta_handoff_applied: delta_applied,
            spawning_peer: true,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::{AcpConfig, AcpStarter, AcpTransport};
    use crate::antigravity::{HANDOFF_END_MARKER, HANDOFF_START_MARKER};
    use crate::codex::CodexConfig;
    use std::io::{self, BufRead, BufReader, Read, Write};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Condvar, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "agent-desk-handoff-{label}-{}-{seq}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self { path }
        }
        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn temp_store_and_paths(label: &str) -> (TempDir, Arc<SettingsStore>, WorkspacePaths) {
        let dir = TempDir::new(label);
        let store = Arc::new(SettingsStore::open(dir.path().join("state.db")).unwrap());
        let paths = WorkspacePaths::from_home(dir.path());
        (dir, store, paths)
    }

    #[test]
    fn delta_handoff_filters_by_watermark_target_agent_and_branch_context() {
        let msgs = vec![
            ChatMessage {
                id: "m0".into(),
                session_id: "s1".into(),
                step_index: -1,
                role: "user".into(),
                content: "branch note".into(),
                agent_type: Some(AgentType::Codex),
                is_branch_context: true,
                ..Default::default()
            },
            ChatMessage {
                id: "m1".into(),
                session_id: "s1".into(),
                step_index: 0,
                role: "user".into(),
                content: "old agy msg".into(),
                agent_type: Some(AgentType::Antigravity),
                ..Default::default()
            },
            ChatMessage {
                id: "m2".into(),
                session_id: "s1".into(),
                step_index: 1,
                role: "assistant".into(),
                content: "codex own msg".into(),
                agent_type: Some(AgentType::Codex),
                ..Default::default()
            },
            ChatMessage {
                id: "m3".into(),
                session_id: "s1".into(),
                step_index: 2,
                role: "assistant".into(),
                content: "opencode reply".into(),
                agent_type: Some(AgentType::OpenCode),
                ..Default::default()
            },
        ];

        let (prompt, applied) = build_delta_handoff_prompt(AgentType::Codex, 0, &msgs, "continue");
        assert!(applied);
        assert!(prompt.contains(HANDOFF_START_MARKER));
        assert!(prompt.contains(HANDOFF_END_MARKER));
        assert!(!prompt.contains("branch note"), "step -1 <= watermark 0");
        assert!(!prompt.contains("old agy msg"), "step 0 <= watermark 0");
        assert!(!prompt.contains("codex own msg"), "same agent skipped");
        assert!(prompt.contains("opencode reply"));
        assert!(prompt.ends_with("continue"));

        // With UNSEEN_WATERMARK, branch context IS included even if its agent matches target.
        let (unseen_prompt, unseen_applied) =
            build_delta_handoff_prompt(AgentType::Codex, UNSEEN_WATERMARK, &msgs, "start");
        assert!(unseen_applied);
        assert!(unseen_prompt.contains("branch note"));
        assert!(unseen_prompt.contains("old agy msg"));
        assert!(!unseen_prompt.contains("codex own msg"));
        assert!(unseen_prompt.contains("opencode reply"));
    }

    #[test]
    fn session_agent_meta_serde_and_delete_tombstones_peers() {
        let (_dir, store, _paths) = temp_store_and_paths("meta-delete");
        let mut meta = SessionAgentMeta {
            primary_backend_agent: Some(AgentType::Antigravity),
            active_agent: Some(AgentType::Codex),
            model: "gpt-5".into(),
            updated_at_ms: 1234,
            ..Default::default()
        };
        meta.model_by_agent.insert("codex".into(), "gpt-5".into());
        meta.peer_sessions
            .insert("codex".into(), "codex-peer-1".into());
        meta.peer_sessions
            .insert("antigravity".into(), "agy-peer-2".into());
        meta.handoff_watermarks.insert("codex".into(), 3);
        save_session_agent_meta(&store, "s-primary", &meta).unwrap();

        let peer_sess = Session {
            id: "codex-peer-1".into(),
            agent_type: AgentType::Codex,
            workspace_path: "/ws".into(),
            ..Default::default()
        };
        save_agent_session(&store, &peer_sess).unwrap();
        save_multi_agent_message(
            &store,
            &ChatMessage {
                id: "s-primary:0".into(),
                session_id: "s-primary".into(),
                step_index: 0,
                role: "user".into(),
                content: "hello".into(),
                agent_type: Some(AgentType::Antigravity),
                created_at_ms: 100,
                ..Default::default()
            },
        )
        .unwrap();

        let loaded = load_session_agent_meta(&store, "s-primary")
            .unwrap()
            .unwrap();
        assert!(loaded.is_multi_agent());
        assert_eq!(
            loaded.model_for_agent(&AgentType::Codex).as_deref(),
            Some("gpt-5")
        );
        assert_eq!(
            loaded.backend_session_id_for("s-primary", &AgentType::Antigravity, &AgentType::Codex),
            Some("codex-peer-1".into())
        );

        let peers = delete_multi_agent_session_data(&store, "s-primary", 9999).unwrap();
        assert_eq!(
            peers,
            vec!["agy-peer-2".to_string(), "codex-peer-1".to_string()]
        );
        assert!(
            load_session_agent_meta(&store, "s-primary")
                .unwrap()
                .is_none()
        );
        assert!(load_multi_agent_messages(&store, "s-primary").is_empty());
        assert!(
            store
                .get_kv(BUCKET_DELETED_SESSION, "codex-peer-1")
                .unwrap()
                .is_some()
        );
        assert!(
            store
                .get_kv(BUCKET_DELETED_SESSION, "agy-peer-2")
                .unwrap()
                .is_some()
        );
        assert!(load_agent_sessions(&store).is_empty());
    }

    // --- Minimal in-memory pipe harness for scripted multi-agent E2E test ---
    struct PipeBuf {
        buf: Vec<u8>,
        closed: bool,
    }
    struct PipeState {
        inner: Mutex<PipeBuf>,
        cv: Condvar,
    }
    impl PipeState {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                inner: Mutex::new(PipeBuf {
                    buf: Vec::new(),
                    closed: false,
                }),
                cv: Condvar::new(),
            })
        }
        fn close(&self) {
            let mut g = self.inner.lock().unwrap();
            g.closed = true;
            self.cv.notify_all();
        }
    }
    struct PipeReader(Arc<PipeState>);
    impl Read for PipeReader {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            let mut g = self.0.inner.lock().unwrap();
            while g.buf.is_empty() && !g.closed {
                g = self.0.cv.wait(g).unwrap();
            }
            if g.buf.is_empty() {
                return Ok(0);
            }
            let n = out.len().min(g.buf.len());
            out[..n].copy_from_slice(&g.buf[..n]);
            g.buf.drain(..n);
            Ok(n)
        }
    }
    struct PipeWriter(Arc<PipeState>);
    impl Write for PipeWriter {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            let mut g = self.0.inner.lock().unwrap();
            if g.closed {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"));
            }
            g.buf.extend_from_slice(data);
            self.0.cv.notify_all();
            Ok(data.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    struct ScriptedAcpStarter {
        session_id: String,
        prompts: Arc<Mutex<Vec<(String, String)>>>,
        reply_prefix: String,
    }
    impl AcpStarter for ScriptedAcpStarter {
        fn start(&self, _bin: &str, _args: &[String]) -> Result<AcpTransport, CoreError> {
            let to_srv = PipeState::new();
            let to_cli = PipeState::new();
            let to_srv_shut = Arc::clone(&to_srv);
            let to_cli_shut = Arc::clone(&to_cli);
            let reader = BufReader::new(PipeReader(to_srv));
            let mut writer = PipeWriter(to_cli);
            let sid = self.session_id.clone();
            let prompts = Arc::clone(&self.prompts);
            let reply_prefix = self.reply_prefix.clone();

            let handle = thread::spawn(move || {
                for line in reader.lines().map_while(Result::ok) {
                    let Ok(msg) = serde_json::from_str::<serde_json::Value>(&line) else {
                        continue;
                    };
                    let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");
                    let id = msg.get("id").cloned();
                    match method {
                        "initialize" => {
                            let resp = serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "protocolVersion": 1, "agentCapabilities": { "loadSession": true } }
                            });
                            let _ = writeln!(writer, "{resp}");
                        }
                        "session/new" | "session/load" => {
                            let resp = serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "sessionId": sid }
                            });
                            let _ = writeln!(writer, "{resp}");
                        }
                        "session/prompt" => {
                            let req_sid = msg["params"]["sessionId"].as_str().unwrap_or(&sid);
                            let text = msg["params"]["prompt"][0]["text"]
                                .as_str()
                                .unwrap_or("")
                                .to_string();
                            prompts.lock().unwrap().push((req_sid.to_string(), text));
                            let note = serde_json::json!({
                                "jsonrpc": "2.0",
                                "method": "session/update",
                                "params": {
                                    "sessionId": req_sid,
                                    "update": {
                                        "sessionUpdate": "agent_message_chunk",
                                        "content": { "type": "text", "text": format!("{reply_prefix} reply") }
                                    }
                                }
                            });
                            let _ = writeln!(writer, "{note}");
                            let resp = serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "stopReason": "end_turn" }
                            });
                            let _ = writeln!(writer, "{resp}");
                        }
                        _ => {
                            if let Some(id_val) = id {
                                let resp = serde_json::json!({
                                    "jsonrpc": "2.0",
                                    "id": id_val,
                                    "result": {}
                                });
                                let _ = writeln!(writer, "{resp}");
                            }
                        }
                    }
                }
            });

            let handle_cell = Mutex::new(Some(handle));
            Ok(AcpTransport {
                stdin: Box::new(PipeWriter(to_srv_shut.clone())),
                stdout: Box::new(PipeReader(to_cli_shut.clone())),
                stderr: None,
                pid: None,
                shutdown: Box::new(move || {
                    to_srv_shut.close();
                    to_cli_shut.close();
                    if let Some(h) = handle_cell.lock().unwrap().take() {
                        let _ = h.join();
                    }
                }),
            })
        }
    }

    struct ScriptedCodexStarter {
        thread_id: String,
        prompts: Arc<Mutex<Vec<(String, String)>>>,
        reply_prefix: String,
    }
    impl AcpStarter for ScriptedCodexStarter {
        fn start(&self, _bin: &str, _args: &[String]) -> Result<AcpTransport, CoreError> {
            let to_srv = PipeState::new();
            let to_cli = PipeState::new();
            let to_srv_shut = Arc::clone(&to_srv);
            let to_cli_shut = Arc::clone(&to_cli);
            let reader = BufReader::new(PipeReader(to_srv));
            let mut writer = PipeWriter(to_cli);
            let tid = self.thread_id.clone();
            let prompts = Arc::clone(&self.prompts);
            let reply_prefix = self.reply_prefix.clone();

            let handle = thread::spawn(move || {
                for line in reader.lines().map_while(Result::ok) {
                    let Ok(msg) = serde_json::from_str::<serde_json::Value>(&line) else {
                        continue;
                    };
                    let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");
                    let id = msg.get("id").cloned();
                    match method {
                        "initialize" => {
                            let resp = serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "userAgent": "codex-test" }
                            });
                            let _ = writeln!(writer, "{resp}");
                        }
                        "thread/start" | "thread/resume" => {
                            let resp = serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "thread": { "id": tid }, "model": "gpt-5" }
                            });
                            let _ = writeln!(writer, "{resp}");
                        }
                        "turn/start" => {
                            let req_tid = msg["params"]["threadId"].as_str().unwrap_or(&tid);
                            let text = msg["params"]["input"][0]["text"]
                                .as_str()
                                .unwrap_or("")
                                .to_string();
                            prompts.lock().unwrap().push((req_tid.to_string(), text));
                            let resp = serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": { "turn": { "id": "turn-1", "status": "inProgress" } }
                            });
                            let _ = writeln!(writer, "{resp}");
                            let delta = serde_json::json!({
                                "jsonrpc": "2.0",
                                "method": "item/agentMessage/delta",
                                "params": { "threadId": req_tid, "turnId": "turn-1", "itemId": "i1", "delta": format!("{reply_prefix} reply") }
                            });
                            let _ = writeln!(writer, "{delta}");
                            let done = serde_json::json!({
                                "jsonrpc": "2.0",
                                "method": "turn/completed",
                                "params": { "threadId": req_tid, "turn": { "id": "turn-1", "status": "completed" } }
                            });
                            let _ = writeln!(writer, "{done}");
                        }
                        _ => {
                            if let Some(id_val) = id {
                                let resp = serde_json::json!({
                                    "jsonrpc": "2.0",
                                    "id": id_val,
                                    "result": {}
                                });
                                let _ = writeln!(writer, "{resp}");
                            }
                        }
                    }
                }
            });

            let handle_cell = Mutex::new(Some(handle));
            Ok(AcpTransport {
                stdin: Box::new(PipeWriter(to_srv_shut.clone())),
                stdout: Box::new(PipeReader(to_cli_shut.clone())),
                stderr: None,
                pid: None,
                shutdown: Box::new(move || {
                    to_srv_shut.close();
                    to_cli_shut.close();
                    if let Some(h) = handle_cell.lock().unwrap().take() {
                        let _ = h.join();
                    }
                }),
            })
        }
    }

    fn wait_turn_completed(rx: &std::sync::mpsc::Receiver<AcpEvent>, expected_sid: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Ok(ev) = rx.recv_timeout(Duration::from_millis(100)) {
                match ev {
                    AcpEvent::TurnCompleted {
                        session_id, error, ..
                    } if session_id == expected_sid => {
                        assert_eq!(error, None, "turn failed unexpectedly");
                        return;
                    }
                    AcpEvent::SessionCreated { session_id, .. } => {
                        panic!("peer SessionCreated leaked for {session_id}");
                    }
                    _ => {}
                }
            }
        }
        panic!("timed out waiting for TurnCompleted on {expected_sid}");
    }

    #[test]
    fn e2e_cross_agent_handoff_reuses_peer_and_applies_delta_watermarks() {
        let (dir, store, paths) = temp_store_and_paths("e2e");
        let agy_prompts = Arc::new(Mutex::new(Vec::new()));
        let oc_prompts = Arc::new(Mutex::new(Vec::new()));
        let codex_prompts = Arc::new(Mutex::new(Vec::new()));

        let agy_cfg = AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("fake-agy")),
            app_data_dir: "antigravity".into(),
            disable_sandbox: true,
            starter: Arc::new(ScriptedAcpStarter {
                session_id: "agy-primary".into(),
                prompts: Arc::clone(&agy_prompts),
                reply_prefix: "agy".into(),
            }),
            agent_type: AgentType::Antigravity,
        };
        let oc_cfg = AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("fake-oc")),
            app_data_dir: String::new(),
            disable_sandbox: true,
            starter: Arc::new(ScriptedAcpStarter {
                session_id: "oc-1".into(),
                prompts: Arc::clone(&oc_prompts),
                reply_prefix: "opencode".into(),
            }),
            agent_type: AgentType::OpenCode,
        };
        let codex_cfg = CodexConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("fake-codex")),
            starter: Arc::new(ScriptedCodexStarter {
                thread_id: "cx-1".into(),
                prompts: Arc::clone(&codex_prompts),
                reply_prefix: "codex".into(),
            }),
            decision_timeout: Duration::from_secs(5),
        };

        let (rt, rx) = AgentRuntime::from_all_configs(
            agy_cfg,
            None,
            None,
            None,
            Some(oc_cfg),
            Some(codex_cfg),
            None,
        );
        let rt = Arc::new(rt);
        rt.attach_settings_store(Arc::clone(&store));

        // Seed an Antigravity transcript on disk.
        let tx_dir = paths
            .antigravity_brain_dir
            .join("agy-primary")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&tx_dir).unwrap();
        std::fs::write(
            tx_dir.join("transcript.jsonl"),
            concat!(
                r#"{"type":"USER_INPUT","content":"agy seed question","timestamp":"2026-12-19T01:00:00Z"}"#,
                "\n",
                r#"{"type":"PLANNER_RESPONSE","content":"agy seed answer","timestamp":"2026-12-19T01:00:01Z"}"#,
                "\n"
            ),
        )
        .unwrap();

        let ws = dir.path().to_string_lossy().to_string();
        let primary_session = Session {
            id: "agy-primary".into(),
            agent_type: AgentType::Antigravity,
            workspace_path: ws.clone(),
            ..Default::default()
        };

        // 1. Antigravity -> Codex (lazy peer creation + initial handoff)
        let o1 = dispatch_session_prompt(
            &rt,
            &paths,
            Some(&store),
            HandoffDispatchRequest {
                session: primary_session.clone(),
                target_agent: AgentType::Codex,
                prompt: "codex turn 1".into(),
                model: Some("gpt-5".into()),
                settings_default_model: None,
                attachments: Vec::new(),
                now_ms: 1_797_642_010_000,
                on_peer_create_failed: None,
            },
        )
        .unwrap();
        assert!(o1.is_multi_agent && o1.spawning_peer && o1.delta_handoff_applied);
        wait_turn_completed(&rx, "agy-primary");
        {
            let sent = codex_prompts.lock().unwrap();
            assert_eq!(sent.len(), 1);
            assert!(sent[0].1.contains("agy seed question"));
            assert!(sent[0].1.contains("agy seed answer"));
        }

        // 2. Codex -> OpenCode (lazy peer creation + delta includes Codex reply)
        let o2 = dispatch_session_prompt(
            &rt,
            &paths,
            Some(&store),
            HandoffDispatchRequest {
                session: Session {
                    agent_type: AgentType::Codex,
                    is_multi_agent: true,
                    ..primary_session.clone()
                },
                target_agent: AgentType::OpenCode,
                prompt: "opencode turn 2".into(),
                model: None,
                settings_default_model: None,
                attachments: Vec::new(),
                now_ms: 1_797_642_020_000,
                on_peer_create_failed: None,
            },
        )
        .unwrap();
        assert!(o2.is_multi_agent && o2.spawning_peer && o2.delta_handoff_applied);
        wait_turn_completed(&rx, "agy-primary");
        {
            let sent = oc_prompts.lock().unwrap();
            assert_eq!(sent.len(), 1);
            assert!(sent[0].1.contains("codex reply"));
        }

        // 3. OpenCode -> Codex (reuses codex-cx-1; delta has ONLY OpenCode turns, NOT agy seed or codex turn 1)
        let o3 = dispatch_session_prompt(
            &rt,
            &paths,
            Some(&store),
            HandoffDispatchRequest {
                session: Session {
                    agent_type: AgentType::OpenCode,
                    is_multi_agent: true,
                    ..primary_session.clone()
                },
                target_agent: AgentType::Codex,
                prompt: "codex turn 3".into(),
                model: None,
                settings_default_model: None,
                attachments: Vec::new(),
                now_ms: 1_797_642_030_000,
                on_peer_create_failed: None,
            },
        )
        .unwrap();
        assert!(o3.is_multi_agent && !o3.spawning_peer && o3.delta_handoff_applied);
        wait_turn_completed(&rx, "agy-primary");
        {
            let sent = codex_prompts.lock().unwrap();
            assert_eq!(sent.len(), 2);
            assert_eq!(sent[1].0, "cx-1");
            assert!(sent[1].1.contains("opencode turn 2"));
            assert!(sent[1].1.contains("opencode reply"));
            assert!(!sent[1].1.contains("agy seed question"));
            assert!(!sent[1].1.contains("codex turn 1"));
        }

        // 4. Codex -> back to Antigravity (uses primary_id directly)
        let o4 = dispatch_session_prompt(
            &rt,
            &paths,
            Some(&store),
            HandoffDispatchRequest {
                session: Session {
                    agent_type: AgentType::Codex,
                    is_multi_agent: true,
                    ..primary_session
                },
                target_agent: AgentType::Antigravity,
                prompt: "agy turn 4".into(),
                model: None,
                settings_default_model: None,
                attachments: Vec::new(),
                now_ms: 1_797_642_040_000,
                on_peer_create_failed: None,
            },
        )
        .unwrap();
        assert!(o4.is_multi_agent && !o4.spawning_peer && o4.delta_handoff_applied);
        wait_turn_completed(&rx, "agy-primary");
        {
            let sent = agy_prompts.lock().unwrap();
            assert_eq!(sent.len(), 1);
            assert_eq!(sent[0].0, "agy-primary");
            assert!(sent[0].1.contains("codex turn 3"));
            assert!(sent[0].1.contains("opencode reply"));
        }

        let ledger = load_multi_agent_messages(&store, "agy-primary");
        assert!(
            ledger.len() >= 10,
            "expected unified multi-agent ledger: {ledger:?}"
        );
        rt.shutdown();
    }

    struct FailingPeerStarter;
    impl AcpStarter for FailingPeerStarter {
        fn start(&self, _bin: &str, _args: &[String]) -> Result<AcpTransport, CoreError> {
            Err(CoreError::Acp("simulated peer spawn failure".into()))
        }
    }

    #[test]
    fn peer_startup_failure_runs_callback_skips_meta_and_emits_turn_completed_error() {
        let (dir, store, paths) = temp_store_and_paths("peer-fail");
        let agy_cfg = AcpConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("fake-agy")),
            app_data_dir: "antigravity".into(),
            disable_sandbox: true,
            starter: Arc::new(FailingPeerStarter),
            agent_type: AgentType::Antigravity,
        };
        let codex_cfg = CodexConfig {
            home_dir: None,
            binary_path: Some(PathBuf::from("fake-codex")),
            starter: Arc::new(FailingPeerStarter),
            decision_timeout: Duration::from_secs(5),
        };
        let (rt, rx) =
            AgentRuntime::from_all_configs(agy_cfg, None, None, None, None, Some(codex_cfg), None);
        let rt = Arc::new(rt);
        rt.attach_settings_store(Arc::clone(&store));

        let cb_err: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let cb_err_clone = Arc::clone(&cb_err);
        let outcome = dispatch_session_prompt(
            &rt,
            &paths,
            Some(&store),
            HandoffDispatchRequest {
                session: Session {
                    id: "agy-fail-primary".into(),
                    agent_type: AgentType::Antigravity,
                    workspace_path: dir.path().to_string_lossy().to_string(),
                    ..Default::default()
                },
                target_agent: AgentType::Codex,
                prompt: "try codex".into(),
                model: Some("gpt-5".into()),
                settings_default_model: None,
                attachments: Vec::new(),
                now_ms: 1_797_642_050_000,
                on_peer_create_failed: Some(Box::new(move |err| {
                    *cb_err_clone.lock().unwrap() = Some(err);
                })),
            },
        )
        .unwrap();
        assert!(outcome.spawning_peer);

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut saw_turn_error = None;
        while Instant::now() < deadline {
            if let Ok(ev) = rx.recv_timeout(Duration::from_millis(100)) {
                match ev {
                    AcpEvent::SessionCreateFailed { error, .. } => {
                        panic!("SessionCreateFailed must be suppressed for peer startup: {error}");
                    }
                    AcpEvent::TurnCompleted {
                        session_id,
                        cancelled,
                        error,
                    } if session_id == "agy-fail-primary" => {
                        assert!(!cancelled);
                        saw_turn_error = error;
                        break;
                    }
                    _ => {}
                }
            }
        }
        let err_msg = saw_turn_error.expect("expected TurnCompleted error on primary");
        assert!(
            err_msg.contains("simulated peer spawn failure"),
            "got: {err_msg}"
        );
        assert!(
            cb_err
                .lock()
                .unwrap()
                .as_deref()
                .is_some_and(|e| e.contains("simulated peer spawn failure"))
        );
        assert!(
            load_session_agent_meta(&store, "agy-fail-primary")
                .unwrap()
                .is_none(),
            "session_agent_meta must not be created when peer startup fails"
        );
        assert!(load_multi_agent_messages(&store, "agy-fail-primary").is_empty());
        rt.shutdown();
    }
}
