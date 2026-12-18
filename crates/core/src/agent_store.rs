//! Persistence for agent sessions created by the app (Cline) in `state.db`.
//!
//! Uses the existing `kv_records` table via [`SettingsStore`]:
//! - bucket `agent_session`, id = app session id (`cline-<base>`), payload = JSON [`Session`].
//! - bucket `agent_session_message`, id = `<session_id>:<step zero-padded>`, payload = JSON [`ChatMessage`].

use crate::acp::{AcpEvent, AcpUpdateKind};
use crate::models::{
    AgentType, ChatMessage, CoreError, Session, SessionLifecycleState, SessionStatus,
};
use crate::settings_store::SettingsStore;

/// Bucket holding JSON-encoded [`Session`] records created by the app for non-hub agents.
pub const AGENT_SESSION_BUCKET: &str = "agent_session";

/// Bucket holding JSON-encoded [`ChatMessage`] records for app-managed agent sessions.
pub const AGENT_MESSAGE_BUCKET: &str = "agent_session_message";

/// App-facing session id prefix for Cline sessions.
pub const CLINE_SESSION_PREFIX: &str = "cline-";

fn message_key(session_id: &str, step_index: i64) -> String {
    format!("{session_id}:{:010}", step_index.max(0))
}

fn title_from_prompt(prompt: &str) -> String {
    let first_line = prompt
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    if first_line.is_empty() {
        return "Phiên Cline".to_string();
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

/// Builds or updates the stored session metadata for a newly created Cline session.
///
/// Called from `on_created` callbacks before `SessionCreated` is emitted so the
/// session is visible in snapshots right away. Non-Cline ids are ignored.
pub fn record_cline_session_created(
    store: &SettingsStore,
    session_id: &str,
    workspace_path: &str,
    project_name: &str,
    prompt: &str,
    now_ms: i64,
) -> Result<(), CoreError> {
    if !session_id.starts_with(CLINE_SESSION_PREFIX) {
        return Ok(());
    }
    let mut session = load_session_opt(store, session_id).unwrap_or_else(|| Session {
        id: session_id.to_string(),
        agent_type: AgentType::Cline,
        title: title_from_prompt(prompt),
        lifecycle_state: SessionLifecycleState::Active,
        ..Session::default()
    });
    if session.title.trim().is_empty() {
        session.title = title_from_prompt(prompt);
    }
    session.agent_type = AgentType::Cline;
    session.workspace_path = workspace_path.to_string();
    if session.project_name.trim().is_empty() {
        session.project_name = project_name.to_string();
    }
    session.status = SessionStatus::Running;
    session.updated_at_ms = now_ms;
    save_agent_session(store, &session)
}

/// Persists one ACP event for an app-created Cline session into `state.db`.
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
            if !session_id.starts_with(CLINE_SESSION_PREFIX) {
                return Ok(());
            }
            record_cline_session_created(
                store,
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
                    agent_type: Some(AgentType::Cline),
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
        } if session_id.starts_with(CLINE_SESSION_PREFIX) => {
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
        AcpEvent::TurnStarted {
            session_id,
            prompt,
            attachments,
        } => {
            if !session_id.starts_with(CLINE_SESSION_PREFIX) {
                return Ok(());
            }
            let mut messages = load_agent_messages(store, session_id);
            // Skip duplicate user message when SessionCreated already recorded the
            // same initial prompt (no assistant reply exists after it yet).
            let already_recorded = messages.last().is_some_and(|last| {
                last.role == "user" && last.content == *prompt && last.attachments == *attachments
            });
            if already_recorded {
                if let Some(mut session) = load_session_opt(store, session_id) {
                    session.status = SessionStatus::Running;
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
                agent_type: Some(AgentType::Cline),
                created_at_ms: now_ms,
                ..ChatMessage::default()
            };
            save_agent_message(store, &user_msg)?;
            messages.push(user_msg);
            if let Some(mut session) = load_session_opt(store, session_id) {
                if session.title.trim().is_empty() {
                    session.title = title_from_prompt(prompt);
                }
                session.status = SessionStatus::Running;
                session.updated_at_ms = now_ms;
                save_agent_session(store, &session)?;
            }
            Ok(())
        }
        AcpEvent::Update {
            session_id,
            kind,
            text,
        } => {
            if !session_id.starts_with(CLINE_SESSION_PREFIX) {
                return Ok(());
            }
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
                    agent_type: Some(AgentType::Cline),
                    created_at_ms: now_ms,
                    ..ChatMessage::default()
                });
            match kind {
                AcpUpdateKind::AgentMessageChunk => assistant.content.push_str(text),
                AcpUpdateKind::AgentThoughtChunk => assistant.thinking.push_str(text),
                AcpUpdateKind::ToolActivity | AcpUpdateKind::OtherSummary => {
                    assistant.tool_args = text.clone();
                }
            }
            save_agent_message(store, &assistant)
        }
        AcpEvent::TurnCompleted {
            session_id, error, ..
        } => {
            if !session_id.starts_with(CLINE_SESSION_PREFIX) {
                return Ok(());
            }
            if let Some(mut session) = load_session_opt(store, session_id) {
                session.status = if error.is_some() {
                    SessionStatus::Error
                } else {
                    SessionStatus::Idle
                };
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
}
