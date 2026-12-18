//! Canonical chronological ordering and atomic reindexing for multi-agent sessions.
//!
//! Mirrors `../agent-manager/internal/store/message_order.go`:
//! - Groups messages carrying `source_step_index` by `(agent_type, backend_session_id)`.
//! - Clamps small backwards timestamp jumps (`<= 2s`) to `+1ns` so source order holds.
//! - Rejects missing timestamps (`created_at_ms <= 0`) or backwards jumps `> 2s`.
//! - Atomically reindexes live `multi_agent_message` rows (`0..n-1`) while preserving
//!   negative `is_branch_context` snapshots, and remaps `handoff_watermarks` plus
//!   `session_branch.origin.sourceStepIndex`.

use std::collections::{HashMap, HashSet};

use crate::handoff::{
    BUCKET_MULTI_AGENT_MESSAGE, BUCKET_SESSION_AGENT_META, SessionAgentMeta,
    multi_agent_message_key,
};
use crate::models::{AgentType, ChatMessage, CoreError};
use crate::settings_store::SettingsStore;

/// Largest tolerated backwards timestamp jump (in milliseconds) within one backend sequence.
pub const MAX_BACKWARD_JUMP_MS: i64 = 2_000;

const MAX_BACKWARD_JUMP_NS: i128 = (MAX_BACKWARD_JUMP_MS as i128) * 1_000_000;
const BUCKET_DELETED_SESSION: &str = "deleted_session";
const BUCKET_SESSION_BRANCH: &str = "session_branch";

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct BackendKey {
    agent_type: Option<AgentType>,
    backend_session_id: String,
}

struct OrderEntry {
    msg: ChatMessage,
    effective_ns: i128,
}

/// Returns a canonical total ordering of `msgs` by effective nanosecond timestamp,
/// then by `step_index`, or `None` when timestamps are unusable (missing/non-positive
/// `created_at_ms` or backwards jump `> MAX_BACKWARD_JUMP_MS` within one backend sequence).
pub fn canonical_message_order(msgs: &[ChatMessage]) -> Option<Vec<ChatMessage>> {
    let mut entries: Vec<OrderEntry> = msgs
        .iter()
        .map(|msg| OrderEntry {
            msg: msg.clone(),
            effective_ns: (msg.created_at_ms as i128).saturating_mul(1_000_000),
        })
        .collect();

    let mut sequences: HashMap<BackendKey, Vec<usize>> = HashMap::new();
    for (idx, msg) in msgs.iter().enumerate() {
        if msg.source_step_index.is_some() {
            let key = BackendKey {
                agent_type: msg.agent_type.clone(),
                backend_session_id: msg.backend_session_id.clone(),
            };
            sequences.entry(key).or_default().push(idx);
        }
    }

    for mut indexes in sequences.into_values() {
        indexes.sort_by(|&a, &b| {
            msgs[a]
                .source_step_index
                .unwrap_or(0)
                .cmp(&msgs[b].source_step_index.unwrap_or(0))
        });

        let mut prev_ns: Option<i128> = None;
        for idx in indexes {
            let created_ms = msgs[idx].created_at_ms;
            if created_ms <= 0 {
                return None;
            }
            let mut effective_ns = (created_ms as i128).saturating_mul(1_000_000);
            if let Some(prev) = prev_ns {
                if prev.saturating_sub(effective_ns) > MAX_BACKWARD_JUMP_NS {
                    return None;
                }
                if effective_ns <= prev {
                    effective_ns = prev.saturating_add(1);
                }
            }
            entries[idx].effective_ns = effective_ns;
            prev_ns = Some(effective_ns);
        }
    }

    for entry in &entries {
        if entry.msg.source_step_index.is_none() && entry.msg.created_at_ms <= 0 {
            return None;
        }
    }

    entries.sort_by(|a, b| {
        a.effective_ns
            .cmp(&b.effective_ns)
            .then_with(|| a.msg.step_index.cmp(&b.msg.step_index))
    });

    Some(entries.into_iter().map(|entry| entry.msg).collect())
}

/// Maps a step cursor to the nearest surviving step at or below it.
/// Negative sentinels (e.g. `UNSEEN_WATERMARK` or branch context) are returned unchanged.
pub fn remap_step_boundary(
    old_to_new: &HashMap<i64, i64>,
    old_steps: &[i64],
    old_step: i64,
) -> i64 {
    if old_step < 0 {
        return old_step;
    }
    if let Some(&mapped) = old_to_new.get(&old_step) {
        return mapped;
    }
    let idx = old_steps.partition_point(|&step| step <= old_step);
    if idx > 0 {
        return old_to_new
            .get(&old_steps[idx - 1])
            .copied()
            .unwrap_or(old_step);
    }
    if let Some(&first_step) = old_steps.get(idx) {
        return old_to_new
            .get(&first_step)
            .copied()
            .map(|step| step.saturating_sub(1))
            .unwrap_or(-1);
    }
    -1
}

/// Atomically reindexes a multi-agent session's committed `multi_agent_message` rows into
/// canonical chronological order and remaps `handoff_watermarks` plus matching child
/// `session_branch.origin.sourceStepIndex` records.
///
/// Returns `Ok(false)` when the session is deleted, has fewer than two live messages,
/// is already strictly ordered, or has untrustworthy timestamps.
pub fn normalize_session_message_order(
    store: &SettingsStore,
    session_id: &str,
    now_ms: i64,
) -> Result<bool, CoreError> {
    let sid = session_id.trim();
    if sid.is_empty() {
        return Ok(false);
    }

    let prefix = format!("{sid}:");
    store.with_transaction(|tx| {
        if tx.get_kv(BUCKET_DELETED_SESSION, sid)?.is_some() {
            return Ok(false);
        }

        let mut existing_keys = Vec::new();
        let mut branch_msgs = Vec::new();
        let mut live_msgs = Vec::new();
        for (id, payload) in tx.list_bucket(BUCKET_MULTI_AGENT_MESSAGE)? {
            if !id.starts_with(&prefix) {
                continue;
            }
            existing_keys.push(id);
            let Ok(msg) = serde_json::from_str::<ChatMessage>(&payload) else {
                continue;
            };
            if msg.session_id.trim() != sid {
                continue;
            }
            if msg.is_branch_context || msg.step_index < 0 {
                branch_msgs.push(msg);
            } else {
                live_msgs.push(msg);
            }
        }

        if live_msgs.len() < 2 {
            return Ok(false);
        }

        let mut old_steps: Vec<i64> = live_msgs.iter().map(|m| m.step_index).collect();
        old_steps.sort();

        let Some(mut ordered) = canonical_message_order(&live_msgs) else {
            return Ok(false);
        };

        let already_ordered = ordered
            .windows(2)
            .all(|pair| pair[1].step_index > pair[0].step_index);
        if already_ordered {
            return Ok(false);
        }

        let mut old_to_new: HashMap<i64, i64> = HashMap::with_capacity(ordered.len());
        for (idx, msg) in ordered.iter_mut().enumerate() {
            let new_step = i64::try_from(idx).unwrap_or(i64::MAX);
            old_to_new.insert(msg.step_index, new_step);
            msg.step_index = new_step;
            msg.id = format!("{sid}:{new_step}");
        }

        for key in existing_keys {
            tx.delete_kv(BUCKET_MULTI_AGENT_MESSAGE, &key)?;
        }
        for msg in branch_msgs.iter().chain(ordered.iter()) {
            let payload = serde_json::to_string(msg).map_err(|err| {
                CoreError::Parse(format!("failed to serialize multi-agent message: {err}"))
            })?;
            let key = multi_agent_message_key(sid, msg.step_index);
            tx.set_kv(BUCKET_MULTI_AGENT_MESSAGE, &key, &payload)?;
        }

        if let Some(meta_raw) = tx.get_kv(BUCKET_SESSION_AGENT_META, sid)?
            && let Ok(mut meta) = serde_json::from_str::<SessionAgentMeta>(&meta_raw)
            && !meta.handoff_watermarks.is_empty()
        {
            for step in meta.handoff_watermarks.values_mut() {
                *step = remap_step_boundary(&old_to_new, &old_steps, *step);
            }
            meta.updated_at_ms = now_ms.max(meta.updated_at_ms);
            let meta_payload = serde_json::to_string(&meta).map_err(|err| {
                CoreError::Parse(format!("failed to serialize session_agent_meta: {err}"))
            })?;
            tx.set_kv(BUCKET_SESSION_AGENT_META, sid, &meta_payload)?;
        }

        for (branch_id, branch_raw) in tx.list_bucket(BUCKET_SESSION_BRANCH)? {
            let Ok(mut doc) = serde_json::from_str::<serde_json::Value>(&branch_raw) else {
                continue;
            };
            let should_remap = doc
                .get("origin")
                .and_then(|o| o.as_object())
                .and_then(|origin| {
                    let src_sid = origin.get("sourceSessionId")?.as_str()?.trim();
                    let src_step = origin.get("sourceStepIndex")?.as_i64()?;
                    (src_sid == sid && src_step >= 0).then_some(src_step)
                });
            if let Some(old_step) = should_remap {
                let remapped = remap_step_boundary(&old_to_new, &old_steps, old_step);
                if remapped != old_step
                    && let Some(origin_obj) = doc.get_mut("origin").and_then(|o| o.as_object_mut())
                {
                    origin_obj.insert(
                        "sourceStepIndex".to_string(),
                        serde_json::Value::from(remapped),
                    );
                    let updated = serde_json::to_string(&doc).map_err(|err| {
                        CoreError::Parse(format!("failed to serialize session_branch: {err}"))
                    })?;
                    tx.set_kv(BUCKET_SESSION_BRANCH, &branch_id, &updated)?;
                }
            }
        }

        Ok(true)
    })
}

/// Startup repair: scans `multi_agent_message` for sessions containing more than one
/// `(agent_type, backend_session_id)` backend sequence and runs
/// [`normalize_session_message_order`] on each. Returns the number of sessions reindexed.
pub fn normalize_loaded_multi_agent_sessions(store: &SettingsStore, now_ms: i64) -> usize {
    let rows = match store.list_bucket(BUCKET_MULTI_AGENT_MESSAGE) {
        Ok(rows) => rows,
        Err(err) => {
            eprintln!("[agent-desk] warning: failed to scan multi_agent_message on startup: {err}");
            return 0;
        }
    };

    let mut backends_by_session: HashMap<String, HashSet<BackendKey>> = HashMap::new();
    for (_id, payload) in rows {
        let Ok(msg) = serde_json::from_str::<ChatMessage>(&payload) else {
            continue;
        };
        let sid = msg.session_id.trim();
        if sid.is_empty() {
            continue;
        }
        backends_by_session
            .entry(sid.to_string())
            .or_default()
            .insert(BackendKey {
                agent_type: msg.agent_type,
                backend_session_id: msg.backend_session_id,
            });
    }

    let mut candidate_ids: Vec<String> = backends_by_session
        .into_iter()
        .filter_map(|(sid, backends)| (backends.len() > 1).then_some(sid))
        .collect();
    candidate_ids.sort();

    let mut normalized = 0usize;
    for sid in candidate_ids {
        match normalize_session_message_order(store, &sid, now_ms) {
            Ok(true) => normalized = normalized.saturating_add(1),
            Ok(false) => {}
            Err(err) => {
                eprintln!(
                    "[agent-desk] warning: startup normalize_session_message_order({sid}) failed: {err}"
                );
            }
        }
    }
    normalized
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::handoff::{
        UNSEEN_WATERMARK, load_multi_agent_messages, load_session_agent_meta,
        save_multi_agent_message, save_session_agent_meta,
    };
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "agent-desk-msg-order-{label}-{}-{seq}",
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

    fn make_msg(
        sid: &str,
        step: i64,
        agent: AgentType,
        backend: &str,
        source_step: Option<i64>,
        created_at_ms: i64,
        content: &str,
    ) -> ChatMessage {
        ChatMessage {
            id: format!("{sid}:{step}"),
            session_id: sid.to_string(),
            step_index: step,
            role: "assistant".to_string(),
            content: content.to_string(),
            agent_type: Some(agent),
            backend_session_id: backend.to_string(),
            source_step_index: source_step,
            created_at_ms,
            ..ChatMessage::default()
        }
    }

    #[test]
    fn canonical_order_clamps_small_backward_jump_and_preserves_source_order() {
        let msgs = vec![
            make_msg("s1", 0, AgentType::Codex, "codex-1", Some(0), 10_500, "c0"),
            make_msg("s1", 1, AgentType::Codex, "codex-1", Some(1), 10_000, "c1"),
            make_msg("s1", 2, AgentType::Antigravity, "s1", Some(0), 10_100, "a0"),
        ];
        let ordered = canonical_message_order(&msgs).expect("<=2s jump should succeed");
        let contents: Vec<&str> = ordered.iter().map(|m| m.content.as_str()).collect();
        // c0 is 10_500ms, c1 clamped to 10_500ms + 1ns, a0 is 10_100ms -> a0, c0, c1.
        assert_eq!(contents, vec!["a0", "c0", "c1"]);
    }

    #[test]
    fn canonical_order_rejects_large_backward_jump_and_missing_timestamps() {
        let large_jump = vec![
            make_msg("s1", 0, AgentType::Codex, "codex-1", Some(0), 20_000, "c0"),
            make_msg("s1", 1, AgentType::Codex, "codex-1", Some(1), 17_999, "c1"),
        ];
        assert!(canonical_message_order(&large_jump).is_none());

        let missing_ts = vec![
            make_msg("s1", 0, AgentType::Codex, "codex-1", None, 10_000, "c0"),
            make_msg("s1", 1, AgentType::Codex, "codex-1", None, 0, "c1"),
        ];
        assert!(canonical_message_order(&missing_ts).is_none());
    }

    #[test]
    fn remap_step_boundary_handles_sentinels_exact_gaps_and_before_first() {
        let old_steps = vec![2, 5, 9];
        let mut old_to_new = HashMap::new();
        old_to_new.insert(2, 0);
        old_to_new.insert(5, 1);
        old_to_new.insert(9, 2);

        assert_eq!(
            remap_step_boundary(&old_to_new, &old_steps, UNSEEN_WATERMARK),
            UNSEEN_WATERMARK
        );
        assert_eq!(remap_step_boundary(&old_to_new, &old_steps, -1), -1);
        assert_eq!(remap_step_boundary(&old_to_new, &old_steps, 5), 1);
        assert_eq!(remap_boundary_gap(&old_to_new, &old_steps, 7), 1);
        assert_eq!(remap_step_boundary(&old_to_new, &old_steps, 1), -1);
        assert_eq!(remap_step_boundary(&old_to_new, &old_steps, 12), 2);
    }

    fn remap_boundary_gap(map: &HashMap<i64, i64>, steps: &[i64], step: i64) -> i64 {
        remap_step_boundary(map, steps, step)
    }

    #[test]
    fn normalize_reindexes_inverted_messages_remaps_watermarks_branch_and_keeps_negative_snapshots()
    {
        let (_dir, store) = temp_store("reindex");
        let branch_ctx = ChatMessage {
            id: "s1:branch:0".to_string(),
            session_id: "s1".to_string(),
            step_index: -1,
            role: "user".to_string(),
            content: "parent".to_string(),
            is_branch_context: true,
            created_at_ms: 1_797_642_000_500,
            ..ChatMessage::default()
        };
        save_multi_agent_message(&store, &branch_ctx).unwrap();
        // Stored out of chronological order: codex step 0 happened AFTER agy step 1.
        save_multi_agent_message(
            &store,
            &make_msg(
                "s1",
                0,
                AgentType::Codex,
                "codex-1",
                Some(0),
                1_797_642_005_000,
                "late-codex",
            ),
        )
        .unwrap();
        save_multi_agent_message(
            &store,
            &make_msg(
                "s1",
                1,
                AgentType::Antigravity,
                "s1",
                Some(0),
                1_797_642_001_000,
                "early-agy",
            ),
        )
        .unwrap();
        save_multi_agent_message(
            &store,
            &make_msg(
                "s1",
                2,
                AgentType::OpenCode,
                "opencode-1",
                Some(0),
                1_797_642_003_000,
                "mid-oc",
            ),
        )
        .unwrap();

        let mut meta = SessionAgentMeta {
            primary_backend_agent: Some(AgentType::Antigravity),
            active_agent: Some(AgentType::OpenCode),
            updated_at_ms: 1_797_642_005_000,
            ..SessionAgentMeta::default()
        };
        meta.handoff_watermarks
            .insert(AgentType::Codex.as_str().to_string(), 1);
        meta.handoff_watermarks
            .insert(AgentType::OpenCode.as_str().to_string(), UNSEEN_WATERMARK);
        save_session_agent_meta(&store, "s1", &meta).unwrap();

        store
            .set_kv(
                BUCKET_SESSION_BRANCH,
                "child-1",
                r#"{"origin":{"sourceSessionId":"s1","sourceSessionTitle":"Root","sourceStepIndex":2,"snapshotCount":1,"createdAt":1797642006000},"snapshotMessages":[]}"#,
            )
            .unwrap();

        // Already ordered no-op on empty session.
        assert!(!normalize_session_message_order(&store, "missing", 1_797_642_009_000).unwrap());

        let count = normalize_loaded_multi_agent_sessions(&store, 1_797_642_009_000);
        assert_eq!(count, 1);

        let msgs = load_multi_agent_messages(&store, "s1");
        let summary: Vec<(i64, &str, bool)> = msgs
            .iter()
            .map(|m| (m.step_index, m.content.as_str(), m.is_branch_context))
            .collect();
        assert_eq!(
            summary,
            vec![
                (-1, "parent", true),
                (0, "early-agy", false),
                (1, "mid-oc", false),
                (2, "late-codex", false),
            ]
        );

        let updated_meta = load_session_agent_meta(&store, "s1").unwrap().unwrap();
        assert_eq!(updated_meta.handoff_watermarks.get("codex"), Some(&0));
        assert_eq!(
            updated_meta.handoff_watermarks.get("opencode"),
            Some(&UNSEEN_WATERMARK)
        );

        let child_branch: serde_json::Value = serde_json::from_str(
            &store
                .get_kv(BUCKET_SESSION_BRANCH, "child-1")
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            child_branch["origin"]["sourceStepIndex"].as_i64(),
            Some(1),
            "old step 2 (mid-oc) moved to step 1"
        );

        // Second pass is an idempotent no-op.
        assert!(!normalize_session_message_order(&store, "s1", 10_000).unwrap());
    }
}
