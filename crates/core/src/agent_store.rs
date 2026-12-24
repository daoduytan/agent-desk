//! Persistence for agent sessions created by the app (Cline, Cursor/Grok Build, Devin, OpenCode) in `state.db`.
//!
//! Uses the existing `kv_records` table via [`SettingsStore`]:
//! - bucket `agent_session`, id = app session id (`<prefix><base>`), payload = JSON [`Session`].
//! - bucket `agent_session_message`, id = `<session_id>:<step zero-padded>`, payload = JSON [`ChatMessage`].

use std::collections::{HashMap, HashSet};

use crate::acp::{AcpEvent, AcpUpdateKind};
use crate::antigravity::{clean_session_summary, extract_summary_from_messages};
use crate::models::{
    AgentType, ChatMessage, CoreError, Session, SessionLifecycleState, SessionStatus,
};
use crate::settings_store::SettingsStore;

/// Summary shown when a user stops/cancels an active turn.
pub const SESSION_STOPPED_SUMMARY: &str = "Đã dừng bởi người dùng";

/// Formats an error string into a concise single-line session summary.
pub fn format_error_summary(err: &str) -> String {
    let cleaned = clean_session_summary(err);
    if cleaned.is_empty() {
        return "Lỗi xử lý".to_string();
    }
    let lower = cleaned.to_ascii_lowercase();
    if lower.starts_with("error:") || lower.starts_with("lỗi:") {
        cleaned
    } else {
        clean_session_summary(&format!("Lỗi: {cleaned}"))
    }
}

/// Bucket holding JSON-encoded [`Session`] records created by the app for non-hub agents.
pub const AGENT_SESSION_BUCKET: &str = "agent_session";

/// Bucket holding JSON-encoded [`ChatMessage`] records for app-managed agent sessions.
pub const AGENT_MESSAGE_BUCKET: &str = "agent_session_message";

/// App-facing session id prefix for Cline sessions.
pub const CLINE_SESSION_PREFIX: &str = "cline-";
/// App-facing session id prefix for Grok Build (Cursor) sessions.
pub const CURSOR_SESSION_PREFIX: &str = "cursor-";
/// App-facing session id prefix for Devin sessions.
pub const DEVIN_SESSION_PREFIX: &str = "devin-";
/// App-facing session id prefix for OpenCode sessions.
pub const OPENCODE_SESSION_PREFIX: &str = "opencode-";
/// App-facing session id prefix for Codex sessions.
pub const CODEX_SESSION_PREFIX: &str = "codex-";

/// Derives the agent that owns an app-managed session id from its prefix.
pub fn agent_type_from_session_id(session_id: &str) -> Option<AgentType> {
    let id = session_id.trim();
    if id.starts_with(CLINE_SESSION_PREFIX) {
        Some(AgentType::Cline)
    } else if id.starts_with(CURSOR_SESSION_PREFIX) {
        Some(AgentType::Cursor)
    } else if id.starts_with(DEVIN_SESSION_PREFIX) {
        Some(AgentType::Devin)
    } else if id.starts_with(OPENCODE_SESSION_PREFIX) {
        Some(AgentType::OpenCode)
    } else if id.starts_with(CODEX_SESSION_PREFIX) {
        Some(AgentType::Codex)
    } else {
        None
    }
}

fn message_key(session_id: &str, step_index: i64) -> String {
    format!("{session_id}:{:010}", step_index.max(0))
}

fn title_from_prompt(prompt: &str, agent_type: &AgentType) -> String {
    let first_line = prompt
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    if first_line.is_empty() {
        return format!("Phiên {}", agent_type.display_name());
    }
    let mut title: String = first_line.chars().take(80).collect();
    if first_line.chars().count() > 80 {
        title.push('…');
    }
    title
}

/// Saves (inserts or replaces) an agent session record.
pub fn save_agent_session(store: &SettingsStore, session: &Session) -> Result<(), CoreError> {
    let payload = serde_json::to_string(session)
        .map_err(|err| CoreError::Parse(format!("failed to serialize agent session: {err}")))?;
    store.set_kv(AGENT_SESSION_BUCKET, session.id.trim(), &payload)
}

/// Loads all stored agent sessions, skipping corrupt payloads with a warning.
pub fn load_agent_sessions(store: &SettingsStore) -> Vec<Session> {
    let rows = match store.list_bucket(AGENT_SESSION_BUCKET) {
        Ok(rows) => rows,
        Err(err) => {
            eprintln!("[agent-desk] warning: failed to list agent_session bucket: {err}");
            return Vec::new();
        }
    };
    let mut sessions = Vec::with_capacity(rows.len());
    for (id, payload) in rows {
        match serde_json::from_str::<Session>(&payload) {
            Ok(session) if !session.id.trim().is_empty() => sessions.push(session),
            Ok(_) => eprintln!(
                "[agent-desk] warning: ignoring agent_session `{id}` with empty session id"
            ),
            Err(err) => {
                eprintln!("[agent-desk] warning: ignoring corrupt agent_session `{id}`: {err}")
            }
        }
    }
    sessions
}

/// Deletes an agent session and all of its stored messages.
pub fn delete_agent_session(store: &SettingsStore, session_id: &str) -> Result<(), CoreError> {
    let sid = session_id.trim();
    if sid.is_empty() {
        return Ok(());
    }
    store.delete_kv(AGENT_SESSION_BUCKET, sid)?;
    let prefix = format!("{sid}:");
    for (id, _) in store.list_bucket(AGENT_MESSAGE_BUCKET)? {
        if id.starts_with(&prefix) {
            store.delete_kv(AGENT_MESSAGE_BUCKET, &id)?;
        }
    }
    Ok(())
}

/// Saves (inserts or replaces) a single chat message for an agent session.
pub fn save_agent_message(store: &SettingsStore, msg: &ChatMessage) -> Result<(), CoreError> {
    let payload = serde_json::to_string(msg)
        .map_err(|err| CoreError::Parse(format!("failed to serialize agent message: {err}")))?;
    let key = message_key(msg.session_id.trim(), msg.step_index);
    store.set_kv(AGENT_MESSAGE_BUCKET, &key, &payload)
}

/// Loads stored messages for `session_id` ordered by `step_index`.
pub fn load_agent_messages(store: &SettingsStore, session_id: &str) -> Vec<ChatMessage> {
    let sid = session_id.trim();
    if sid.is_empty() {
        return Vec::new();
    }
    let prefix = format!("{sid}:");
    let rows = match store.list_bucket(AGENT_MESSAGE_BUCKET) {
        Ok(rows) => rows,
        Err(err) => {
            eprintln!("[agent-desk] warning: failed to list agent_session_message bucket: {err}");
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
            Ok(_) => eprintln!(
                "[agent-desk] warning: ignoring agent message `{id}` with mismatched session id"
            ),
            Err(err) => {
                eprintln!("[agent-desk] warning: ignoring corrupt agent message `{id}`: {err}")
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

/// Extracts the latest single-line summary for each requested app-managed session ID
/// in a single scan of `AGENT_MESSAGE_BUCKET`.
pub fn load_latest_agent_summaries(
    store: &SettingsStore,
    needed_ids: &HashSet<String>,
) -> HashMap<String, String> {
    if needed_ids.is_empty() {
        return HashMap::new();
    }
    let rows = match store.list_bucket(AGENT_MESSAGE_BUCKET) {
        Ok(rows) => rows,
        Err(err) => {
            eprintln!("[agent-desk] warning: failed to list agent_session_message bucket: {err}");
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
        let summary = extract_summary_from_messages(&msgs);
        if !summary.is_empty() {
            out.insert(sid, summary);
        }
    }
    out
}

fn load_session_opt(store: &SettingsStore, session_id: &str) -> Option<Session> {
    load_agent_sessions(store)
        .into_iter()
        .find(|session| session.id == session_id)
}

fn next_step_index(messages: &[ChatMessage]) -> i64 {
    messages
        .iter()
        .map(|m| m.step_index)
        .max()
        .map(|step| step.saturating_add(1))
        .unwrap_or(0)
}

fn current_assistant_step(messages: &[ChatMessage]) -> i64 {
    messages
        .iter()
        .filter(|m| m.role == "user")
        .map(|m| m.step_index)
        .max()
        .map(|step| step.saturating_add(1))
        .unwrap_or(0)
}

/// Builds or updates the stored session metadata for a newly created app-managed session.
///
/// Called from `on_created` callbacks before `SessionCreated` is emitted so the
/// session is visible in snapshots right away. Ids whose prefix does not match
/// `agent_type` are ignored.
pub fn record_agent_session_created(
    store: &SettingsStore,
    agent_type: &AgentType,
    session_id: &str,
    workspace_path: &str,
    project_name: &str,
    prompt: &str,
    now_ms: i64,
) -> Result<(), CoreError> {
    if agent_type_from_session_id(session_id).as_ref() != Some(agent_type) {
        return Ok(());
    }
    let mut session = load_session_opt(store, session_id).unwrap_or_else(|| Session {
        id: session_id.to_string(),
        agent_type: agent_type.clone(),
        title: title_from_prompt(prompt, agent_type),
        summary: clean_session_summary(prompt),
        lifecycle_state: SessionLifecycleState::Active,
        ..Session::default()
    });
    if session.title.trim().is_empty() {
        session.title = title_from_prompt(prompt, agent_type);
    }
    if session.summary.trim().is_empty() {
        session.summary = clean_session_summary(prompt);
    }
    session.agent_type = agent_type.clone();
    session.workspace_path = workspace_path.to_string();
    if session.project_name.trim().is_empty() {
        session.project_name = project_name.to_string();
    }
    session.status = SessionStatus::Running;
    session.updated_at_ms = now_ms;
    save_agent_session(store, &session)
}

/// Persists one ACP event for an app-managed session (Cline, Cursor, Devin) into `state.db`.
///
/// Events for other session ids (Antigravity) are ignored. Errors are returned so
/// callers can log without breaking the chat flow.
pub fn record_agent_acp_event(
    store: &SettingsStore,
    event: &AcpEvent,
    now_ms: i64,
) -> Result<(), CoreError> {
    match event {
        AcpEvent::SessionCreated {
            session_id,
            workspace_path,
            project_name,
            prompt,
            attachments,
        } => {
            let Some(agent_type) = agent_type_from_session_id(session_id) else {
                return Ok(());
            };
            record_agent_session_created(
                store,
                &agent_type,
                session_id,
                workspace_path,
                project_name,
                prompt,
                now_ms,
            )?;
            // `start_session` emits SessionCreated without a TurnStarted event, so
            // record the initial user prompt as the first message when absent.
            let messages = load_agent_messages(store, session_id);
            if messages.is_empty() {
                let user_msg = ChatMessage {
                    id: format!("{session_id}:msg-0"),
                    session_id: session_id.clone(),
                    step_index: 0,
                    role: "user".to_string(),
                    content: prompt.clone(),
                    attachments: attachments.clone(),
                    agent_type: Some(agent_type),
                    created_at_ms: now_ms,
                    ..ChatMessage::default()
                };
                save_agent_message(store, &user_msg)?;
            }
            Ok(())
        }
        AcpEvent::ModelsDiscovered {
            session_id: Some(session_id),
            current_model_id: Some(model_id),
            ..
        } if agent_type_from_session_id(session_id).is_some() => {
            let Some(mut session) = load_session_opt(store, session_id) else {
                return Ok(());
            };
            if session.model != *model_id {
                session.model = model_id.clone();
                session.updated_at_ms = now_ms;
                save_agent_session(store, &session)?;
            }
            Ok(())
        }
        AcpEvent::ContextUsageUpdated { session_id, usage }
            if agent_type_from_session_id(session_id).is_some() =>
        {
            let Some(mut session) = load_session_opt(store, session_id) else {
                return Ok(());
            };
            let mut next_usage = usage.clone();
            if next_usage.model.is_none() && !session.model.trim().is_empty() {
                next_usage.model = Some(session.model.clone());
            }
            if next_usage.context_window_limit.is_none()
                && let Some(model) = next_usage.model.as_deref()
            {
                next_usage.context_window_limit =
                    crate::context_usage::lookup_model_context_window(model);
            }
            if session.context_usage.as_ref() != Some(&next_usage) {
                session.context_usage = Some(next_usage);
                save_agent_session(store, &session)?;
            }
            Ok(())
        }
        AcpEvent::TurnStarted {
            session_id,
            prompt,
            attachments,
        } => {
            let Some(agent_type) = agent_type_from_session_id(session_id) else {
                return Ok(());
            };
            let mut messages = load_agent_messages(store, session_id);
            // Skip duplicate user message when SessionCreated already recorded the
            // same initial prompt (no assistant reply exists after it yet).
            let already_recorded = messages.last().is_some_and(|last| {
                last.role == "user" && last.content == *prompt && last.attachments == *attachments
            });
            if already_recorded {
                if let Some(mut session) = load_session_opt(store, session_id) {
                    if session.summary.trim().is_empty() {
                        session.summary = clean_session_summary(prompt);
                    }
                    session.status = SessionStatus::Running;
                    session.activity.clear();
                    session.updated_at_ms = now_ms;
                    save_agent_session(store, &session)?;
                }
                return Ok(());
            }
            let step = next_step_index(&messages);
            let user_msg = ChatMessage {
                id: format!("{session_id}:msg-{step}"),
                session_id: session_id.clone(),
                step_index: step,
                role: "user".to_string(),
                content: prompt.clone(),
                attachments: attachments.clone(),
                agent_type: Some(agent_type.clone()),
                created_at_ms: now_ms,
                ..ChatMessage::default()
            };
            save_agent_message(store, &user_msg)?;
            messages.push(user_msg);
            if let Some(mut session) = load_session_opt(store, session_id) {
                if session.title.trim().is_empty() {
                    session.title = title_from_prompt(prompt, &agent_type);
                }
                if session.summary.trim().is_empty() {
                    session.summary = clean_session_summary(prompt);
                }
                session.status = SessionStatus::Running;
                session.activity.clear();
                session.updated_at_ms = now_ms;
                save_agent_session(store, &session)?;
            }
            Ok(())
        }
        AcpEvent::Update {
            session_id,
            kind,
            text,
            ..
        } => {
            let Some(agent_type) = agent_type_from_session_id(session_id) else {
                return Ok(());
            };
            let messages = load_agent_messages(store, session_id);
            let step = current_assistant_step(&messages);
            let mut assistant = messages
                .iter()
                .find(|m| m.role == "assistant" && m.step_index == step)
                .cloned()
                .unwrap_or_else(|| ChatMessage {
                    id: format!("{session_id}:msg-{step}"),
                    session_id: session_id.clone(),
                    step_index: step,
                    role: "assistant".to_string(),
                    agent_type: Some(agent_type),
                    created_at_ms: now_ms,
                    ..ChatMessage::default()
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
            save_agent_message(store, &assistant)
        }
        AcpEvent::TurnCompleted {
            session_id,
            cancelled,
            error,
        } => {
            if agent_type_from_session_id(session_id).is_none() {
                return Ok(());
            }
            if let Some(mut session) = load_session_opt(store, session_id) {
                session.status = if error.is_some() {
                    SessionStatus::Error
                } else {
                    SessionStatus::Idle
                };
                session.activity.clear();
                if let Some(err) = error {
                    session.summary = format_error_summary(err);
                } else if *cancelled {
                    session.summary = SESSION_STOPPED_SUMMARY.to_string();
                } else {
                    let messages = load_agent_messages(store, session_id);
                    let next_summary = extract_summary_from_messages(&messages);
                    if !next_summary.is_empty() {
                        session.summary = next_summary;
                    }
                }
                session.updated_at_ms = now_ms;
                save_agent_session(store, &session)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::PromptAttachment;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let id = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "agent-desk-agent-store-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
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

    fn temp_store(label: &str) -> (TempDir, SettingsStore) {
        let dir = TempDir::new(label);
        let store = SettingsStore::open(dir.path().join("state.db")).unwrap();
        (dir, store)
    }

    fn sample_session(id: &str) -> Session {
        Session {
            id: id.to_string(),
            agent_type: AgentType::Cline,
            workspace_path: "/ws/proj".to_string(),
            project_name: "proj".to_string(),
            title: "Fix bug".to_string(),
            ..Session::default()
        }
    }

    fn sample_message(sid: &str, step: i64, role: &str, content: &str) -> ChatMessage {
        ChatMessage {
            id: format!("{sid}:msg-{step}"),
            session_id: sid.to_string(),
            step_index: step,
            role: role.to_string(),
            content: content.to_string(),
            agent_type: Some(AgentType::Cline),
            created_at_ms: step * 10,
            ..ChatMessage::default()
        }
    }

    #[test]
    fn save_load_and_delete_agent_session_and_messages() {
        let (_dir, store) = temp_store("roundtrip");
        let session = sample_session("cline-abc");
        save_agent_session(&store, &session).unwrap();

        let loaded = load_agent_sessions(&store);
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, "cline-abc");
        assert_eq!(loaded[0].agent_type, AgentType::Cline);
        assert_eq!(loaded[0].title, "Fix bug");

        // Messages are sorted by step_index regardless of write order.
        save_agent_message(&store, &sample_message("cline-abc", 2, "assistant", "done")).unwrap();
        save_agent_message(&store, &sample_message("cline-abc", 0, "user", "hi")).unwrap();
        save_agent_message(
            &store,
            &sample_message("cline-abc", 1, "assistant", "working"),
        )
        .unwrap();
        save_agent_message(&store, &sample_message("cline-other", 0, "user", "other")).unwrap();

        let msgs = load_agent_messages(&store, "cline-abc");
        let contents: Vec<&str> = msgs.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(contents, vec!["hi", "working", "done"]);
        assert_eq!(load_agent_messages(&store, "cline-other").len(), 1);

        // Deleting the session removes both its session record and its messages only.
        delete_agent_session(&store, "cline-abc").unwrap();
        assert!(load_agent_sessions(&store).is_empty());
        assert!(load_agent_messages(&store, "cline-abc").is_empty());
        assert_eq!(load_agent_messages(&store, "cline-other").len(), 1);

        // Re-open to verify durability on disk.
        drop(store);
        let store = SettingsStore::open(_dir.path().join("state.db")).unwrap();
        assert_eq!(load_agent_messages(&store, "cline-other").len(), 1);
    }

    #[test]
    fn corrupt_payloads_are_ignored_safely() {
        let (_dir, store) = temp_store("corrupt");
        save_agent_session(&store, &sample_session("cline-good")).unwrap();
        store
            .set_kv(AGENT_SESSION_BUCKET, "cline-bad", "{not-json")
            .unwrap();
        save_agent_message(&store, &sample_message("cline-good", 0, "user", "ok")).unwrap();
        store
            .set_kv(AGENT_MESSAGE_BUCKET, "cline-good:0000000001", "[]")
            .unwrap();

        let sessions = load_agent_sessions(&store);
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "cline-good");
        let msgs = load_agent_messages(&store, "cline-good");
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].content, "ok");
    }

    #[test]
    fn record_agent_acp_event_persists_full_cline_turn() {
        let (_dir, store) = temp_store("events");
        let sid = "cline-xyz";

        record_agent_acp_event(
            &store,
            &AcpEvent::SessionCreated {
                session_id: sid.to_string(),
                workspace_path: "/ws/demo".to_string(),
                project_name: "demo".to_string(),
                prompt: "  Build a table\nsecond line".to_string(),
                attachments: Vec::new(),
            },
            1700000000100,
        )
        .unwrap();

        let session = load_agent_sessions(&store).pop().unwrap();
        assert_eq!(session.title, "Build a table");
        assert_eq!(session.project_name, "demo");
        assert_eq!(session.status, SessionStatus::Running);
        assert_eq!(session.agent_type, AgentType::Cline);

        record_agent_acp_event(
            &store,
            &AcpEvent::ModelsDiscovered {
                agent_type: Some(AgentType::Cline),
                session_id: Some(sid.to_string()),
                models: Vec::new(),
                current_model_id: Some("cline-default".to_string()),
            },
            1700000000110,
        )
        .unwrap();

        let att = PromptAttachment {
            id: "att-1".to_string(),
            kind: "upload".to_string(),
            name: "notes.txt".to_string(),
            ..PromptAttachment::default()
        };
        record_agent_acp_event(
            &store,
            &AcpEvent::TurnStarted {
                session_id: sid.to_string(),
                prompt: "hello".to_string(),
                attachments: vec![att.clone()],
            },
            1700000000200,
        )
        .unwrap();
        record_agent_acp_event(
            &store,
            &AcpEvent::Update {
                session_id: sid.to_string(),
                kind: AcpUpdateKind::AgentThoughtChunk,
                text: "thinking...".to_string(),
                tool: None,
            },
            1700000000210,
        )
        .unwrap();
        record_agent_acp_event(
            &store,
            &AcpEvent::Update {
                session_id: sid.to_string(),
                kind: AcpUpdateKind::AgentMessageChunk,
                text: "Hello ".to_string(),
                tool: None,
            },
            1700000000220,
        )
        .unwrap();
        record_agent_acp_event(
            &store,
            &AcpEvent::Update {
                session_id: sid.to_string(),
                kind: AcpUpdateKind::AgentMessageChunk,
                text: "world".to_string(),
                tool: None,
            },
            1700000000230,
        )
        .unwrap();
        record_agent_acp_event(
            &store,
            &AcpEvent::TurnCompleted {
                session_id: sid.to_string(),
                cancelled: false,
                error: None,
            },
            1700000000300,
        )
        .unwrap();

        let msgs = load_agent_messages(&store, sid);
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[0].role, "user");
        assert_eq!(msgs[0].content, "  Build a table\nsecond line");
        assert_eq!(msgs[1].role, "user");
        assert_eq!(msgs[1].content, "hello");
        assert_eq!(msgs[1].attachments, vec![att]);
        assert_eq!(msgs[2].role, "assistant");
        assert_eq!(msgs[2].content, "Hello world");
        assert_eq!(msgs[2].thinking, "thinking...");

        let session = load_agent_sessions(&store).pop().unwrap();
        assert_eq!(session.model, "cline-default");
        assert_eq!(session.status, SessionStatus::Idle);
        assert_eq!(session.updated_at_ms, 1700000000300);

        // Error completion marks the session as error, and second turn starts at step 2.
        record_agent_acp_event(
            &store,
            &AcpEvent::TurnStarted {
                session_id: sid.to_string(),
                prompt: "again".to_string(),
                attachments: Vec::new(),
            },
            1700000000400,
        )
        .unwrap();
        record_agent_acp_event(
            &store,
            &AcpEvent::TurnCompleted {
                session_id: sid.to_string(),
                cancelled: false,
                error: Some("boom".to_string()),
            },
            1700000000500,
        )
        .unwrap();
        let msgs = load_agent_messages(&store, sid);
        assert_eq!(msgs.len(), 4);
        assert_eq!(msgs[3].step_index, 3);
        let session = load_agent_sessions(&store).pop().unwrap();
        assert_eq!(session.status, SessionStatus::Error);

        // Non-cline events are ignored.
        record_agent_acp_event(
            &store,
            &AcpEvent::SessionCreated {
                session_id: "other-agent".to_string(),
                workspace_path: "/ws/x".to_string(),
                project_name: "x".to_string(),
                prompt: "ignored".to_string(),
                attachments: Vec::new(),
            },
            600,
        )
        .unwrap();
        assert_eq!(load_agent_sessions(&store).len(), 1);
    }

    #[test]
    fn agent_type_from_session_id_maps_app_prefixes() {
        assert_eq!(
            agent_type_from_session_id("cline-1"),
            Some(AgentType::Cline)
        );
        assert_eq!(
            agent_type_from_session_id("cursor-1"),
            Some(AgentType::Cursor)
        );
        assert_eq!(
            agent_type_from_session_id("devin-1"),
            Some(AgentType::Devin)
        );
        assert_eq!(
            agent_type_from_session_id("opencode-1"),
            Some(AgentType::OpenCode)
        );
        assert_eq!(
            agent_type_from_session_id("codex-1"),
            Some(AgentType::Codex)
        );
        assert_eq!(agent_type_from_session_id("agy-1"), None);
    }

    #[test]
    fn record_agent_session_created_supports_cursor_and_devin() {
        let (_dir, store) = temp_store("created-cd");
        record_agent_session_created(
            &store,
            &AgentType::Cursor,
            "cursor-1",
            "/ws/cursor-proj",
            "cursor-proj",
            "first line\nsecond line",
            100,
        )
        .unwrap();
        let sessions = load_agent_sessions(&store);
        let cursor = sessions
            .iter()
            .find(|s| s.id == "cursor-1")
            .expect("cursor session");
        assert_eq!(cursor.agent_type, AgentType::Cursor);
        assert_eq!(cursor.title, "first line");
        assert_eq!(cursor.workspace_path, "/ws/cursor-proj");
        assert_eq!(cursor.project_name, "cursor-proj");
        assert_eq!(cursor.status, SessionStatus::Running);

        // Prefix/agent mismatch is ignored.
        record_agent_session_created(
            &store,
            &AgentType::Devin,
            "cursor-2",
            "/ws/x",
            "x",
            "hi",
            200,
        )
        .unwrap();
        assert!(
            load_agent_sessions(&store)
                .iter()
                .all(|s| s.id != "cursor-2")
        );

        // Blank prompt falls back to the agent display name.
        record_agent_session_created(
            &store,
            &AgentType::Devin,
            "devin-1",
            "/ws/devin-proj",
            "devin-proj",
            "   ",
            300,
        )
        .unwrap();
        let devin = load_agent_sessions(&store)
            .into_iter()
            .find(|s| s.id == "devin-1")
            .expect("devin session");
        assert_eq!(devin.agent_type, AgentType::Devin);
        assert_eq!(devin.title, "Phiên Devin");
    }

    #[test]
    fn record_agent_acp_event_persists_cursor_and_devin_turns() {
        let (_dir, store) = temp_store("events-cd");
        for (sid, agent) in [
            ("cursor-x", AgentType::Cursor),
            ("devin-x", AgentType::Devin),
            ("opencode-x", AgentType::OpenCode),
        ] {
            record_agent_acp_event(
                &store,
                &AcpEvent::SessionCreated {
                    session_id: sid.to_string(),
                    workspace_path: "/ws/p".to_string(),
                    project_name: "p".to_string(),
                    prompt: "hello".to_string(),
                    attachments: Vec::new(),
                },
                100,
            )
            .unwrap();
            record_agent_acp_event(
                &store,
                &AcpEvent::TurnStarted {
                    session_id: sid.to_string(),
                    prompt: "next".to_string(),
                    attachments: Vec::new(),
                },
                200,
            )
            .unwrap();
            record_agent_acp_event(
                &store,
                &AcpEvent::Update {
                    session_id: sid.to_string(),
                    kind: AcpUpdateKind::AgentMessageChunk,
                    text: "reply".to_string(),
                    tool: None,
                },
                300,
            )
            .unwrap();
            record_agent_acp_event(
                &store,
                &AcpEvent::TurnCompleted {
                    session_id: sid.to_string(),
                    cancelled: false,
                    error: None,
                },
                400,
            )
            .unwrap();
            let msgs = load_agent_messages(&store, sid);
            assert_eq!(msgs.len(), 3, "{sid}");
            assert!(
                msgs.iter().all(|m| m.agent_type == Some(agent.clone())),
                "{sid}: {msgs:?}"
            );
            let session = load_agent_sessions(&store)
                .into_iter()
                .find(|s| s.id == sid)
                .expect("session");
            assert_eq!(session.agent_type, agent);
            assert_eq!(session.status, SessionStatus::Idle);
        }
        // Non app-managed ids are ignored.
        record_agent_acp_event(
            &store,
            &AcpEvent::SessionCreated {
                session_id: "agy-1".to_string(),
                workspace_path: "/ws/p".to_string(),
                project_name: "p".to_string(),
                prompt: "ignored".to_string(),
                attachments: Vec::new(),
            },
            500,
        )
        .unwrap();
        assert!(load_agent_sessions(&store).iter().all(|s| s.id != "agy-1"));
    }

    #[test]
    fn record_agent_session_created_supports_opencode_and_delete_cleans_messages() {
        let (_dir, store) = temp_store("created-oc");
        record_agent_session_created(
            &store,
            &AgentType::OpenCode,
            "opencode-1",
            "/ws/opencode-proj",
            "opencode-proj",
            "   ",
            100,
        )
        .unwrap();
        let opencode = load_agent_sessions(&store)
            .into_iter()
            .find(|s| s.id == "opencode-1")
            .expect("opencode session");
        assert_eq!(opencode.agent_type, AgentType::OpenCode);
        assert_eq!(opencode.title, "Phiên OpenCode");
        assert_eq!(opencode.workspace_path, "/ws/opencode-proj");
        assert_eq!(opencode.project_name, "opencode-proj");

        // Prefix/agent mismatch is ignored.
        record_agent_session_created(
            &store,
            &AgentType::OpenCode,
            "cursor-9",
            "/ws/x",
            "x",
            "hi",
            200,
        )
        .unwrap();
        assert!(
            load_agent_sessions(&store)
                .iter()
                .all(|s| s.id != "cursor-9")
        );

        save_agent_message(
            &store,
            &ChatMessage {
                id: "opencode-1:msg-0".to_string(),
                session_id: "opencode-1".to_string(),
                step_index: 0,
                role: "user".to_string(),
                content: "hello".to_string(),
                agent_type: Some(AgentType::OpenCode),
                created_at_ms: 1,
                ..ChatMessage::default()
            },
        )
        .unwrap();
        assert_eq!(load_agent_messages(&store, "opencode-1").len(), 1);
        delete_agent_session(&store, "opencode-1").unwrap();
        assert!(load_agent_messages(&store, "opencode-1").is_empty());
        assert!(
            load_agent_sessions(&store)
                .iter()
                .all(|s| s.id != "opencode-1")
        );
    }

    #[test]
    fn record_agent_session_created_supports_codex_and_delete_cleans_messages() {
        let (_dir, store) = temp_store("created-codex");
        record_agent_session_created(
            &store,
            &AgentType::Codex,
            "codex-1",
            "/ws/codex-proj",
            "codex-proj",
            "   ",
            100,
        )
        .unwrap();
        let codex = load_agent_sessions(&store)
            .into_iter()
            .find(|s| s.id == "codex-1")
            .expect("codex session");
        assert_eq!(codex.agent_type, AgentType::Codex);
        assert_eq!(codex.title, "Phiên Codex");
        assert_eq!(codex.workspace_path, "/ws/codex-proj");
        assert_eq!(codex.project_name, "codex-proj");

        record_agent_acp_event(
            &store,
            &AcpEvent::Update {
                session_id: "codex-1".to_string(),
                kind: AcpUpdateKind::AgentMessageChunk,
                text: "codex reply".to_string(),
                tool: None,
            },
            200,
        )
        .unwrap();
        let msgs = load_agent_messages(&store, "codex-1");
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].agent_type, Some(AgentType::Codex));

        delete_agent_session(&store, "codex-1").unwrap();
        assert!(load_agent_messages(&store, "codex-1").is_empty());
        assert!(
            load_agent_sessions(&store)
                .iter()
                .all(|s| s.id != "codex-1")
        );
    }

    #[test]
    fn record_agent_acp_event_updates_summary_on_create_complete_error_and_cancel() {
        let (_dir, store) = temp_store("summary-lifecycle");
        record_agent_acp_event(
            &store,
            &AcpEvent::SessionCreated {
                session_id: "cline-sum-1".to_string(),
                workspace_path: "/ws/app".to_string(),
                project_name: "app".to_string(),
                prompt: "Kiểm tra lỗi summary\nChi tiết thêm".to_string(),
                attachments: Vec::new(),
            },
            100,
        )
        .unwrap();
        let created = load_session_opt(&store, "cline-sum-1").unwrap();
        assert_eq!(created.summary, "Kiểm tra lỗi summary");

        record_agent_acp_event(
            &store,
            &AcpEvent::Update {
                session_id: "cline-sum-1".to_string(),
                kind: AcpUpdateKind::AgentMessageChunk,
                text: "Đã sửa xong summary cho session.\nXem chi tiết bên dưới.".to_string(),
                tool: None,
            },
            200,
        )
        .unwrap();
        record_agent_acp_event(
            &store,
            &AcpEvent::TurnCompleted {
                session_id: "cline-sum-1".to_string(),
                cancelled: false,
                error: None,
            },
            300,
        )
        .unwrap();
        let done = load_session_opt(&store, "cline-sum-1").unwrap();
        assert_eq!(done.status, SessionStatus::Idle);
        assert_eq!(done.summary, "Đã sửa xong summary cho session.");
        assert!(done.activity.is_empty());

        record_agent_acp_event(
            &store,
            &AcpEvent::TurnCompleted {
                session_id: "cline-sum-1".to_string(),
                cancelled: false,
                error: Some("Process exited with code 1".to_string()),
            },
            400,
        )
        .unwrap();
        let errored = load_session_opt(&store, "cline-sum-1").unwrap();
        assert_eq!(errored.status, SessionStatus::Error);
        assert_eq!(errored.summary, "Lỗi: Process exited with code 1");

        // Cancel on a session with no assistant message falls back to stopped summary.
        record_agent_session_created(
            &store,
            &AgentType::Codex,
            "codex-cancel-1",
            "/ws/app",
            "app",
            "Chạy tác vụ",
            500,
        )
        .unwrap();
        record_agent_acp_event(
            &store,
            &AcpEvent::TurnCompleted {
                session_id: "codex-cancel-1".to_string(),
                cancelled: true,
                error: None,
            },
            600,
        )
        .unwrap();
        let cancelled = load_session_opt(&store, "codex-cancel-1").unwrap();
        assert_eq!(cancelled.summary, "Đã dừng bởi người dùng");
    }

    #[test]
    fn load_latest_agent_summaries_backfills_only_requested_sessions() {
        let (_dir, store) = temp_store("latest-summaries");
        save_agent_message(
            &store,
            &ChatMessage {
                id: "cline-a:msg-0".to_string(),
                session_id: "cline-a".to_string(),
                step_index: 0,
                role: "user".to_string(),
                content: "Prompt A".to_string(),
                ..ChatMessage::default()
            },
        )
        .unwrap();
        save_agent_message(
            &store,
            &ChatMessage {
                id: "cline-a:msg-1".to_string(),
                session_id: "cline-a".to_string(),
                step_index: 1,
                role: "assistant".to_string(),
                content: "Trả lời mới nhất của A\nDòng phụ".to_string(),
                ..ChatMessage::default()
            },
        )
        .unwrap();
        save_agent_message(
            &store,
            &ChatMessage {
                id: "cline-b:msg-0".to_string(),
                session_id: "cline-b".to_string(),
                step_index: 0,
                role: "assistant".to_string(),
                content: "Ignored because not requested".to_string(),
                ..ChatMessage::default()
            },
        )
        .unwrap();

        let needed = std::collections::HashSet::from(["cline-a".to_string()]);
        let summaries = load_latest_agent_summaries(&store, &needed);
        assert_eq!(
            summaries.get("cline-a").map(String::as_str),
            Some("Trả lời mới nhất của A")
        );
        assert!(!summaries.contains_key("cline-b"));
    }

    #[test]
    fn context_usage_updated_event_persists_usage_and_backfills_model_limit() {
        use crate::context_usage::{ContextUsageSource, SessionContextUsage};

        let (_dir, store) = temp_store("context-usage");
        record_agent_acp_event(
            &store,
            &AcpEvent::SessionCreated {
                session_id: "codex-usage-1".to_string(),
                workspace_path: "/tmp/ws".to_string(),
                project_name: "ws".to_string(),
                prompt: "hi".to_string(),
                attachments: Vec::new(),
            },
            100,
        )
        .unwrap();
        record_agent_acp_event(
            &store,
            &AcpEvent::ModelsDiscovered {
                agent_type: Some(AgentType::Codex),
                session_id: Some("codex-usage-1".to_string()),
                models: Vec::new(),
                current_model_id: Some("gpt-5-codex".to_string()),
            },
            101,
        )
        .unwrap();

        let incoming = SessionContextUsage {
            source: ContextUsageSource::Exact,
            input_tokens: 1_000,
            output_tokens: 250,
            reasoning_tokens: 50,
            cache_read_tokens: 600,
            total_tokens: 1_300,
            context_window_limit: None,
            model: None,
            updated_at_ms: Some(102),
        };
        record_agent_acp_event(
            &store,
            &AcpEvent::ContextUsageUpdated {
                session_id: "codex-usage-1".to_string(),
                usage: incoming,
            },
            102,
        )
        .unwrap();

        let session = load_session_opt(&store, "codex-usage-1").expect("session saved");
        let saved = session.context_usage.expect("context_usage persisted");
        assert_eq!(saved.source, ContextUsageSource::Exact);
        assert_eq!(saved.total_tokens, 1_300);
        assert_eq!(saved.model.as_deref(), Some("gpt-5-codex"));
        assert_eq!(saved.context_window_limit, Some(400_000));
    }
}
