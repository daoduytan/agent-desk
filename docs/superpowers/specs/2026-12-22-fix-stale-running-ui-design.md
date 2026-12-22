# Fix Stale Running UI After Turn Completion & Remove External-Running Banner

- **Date:** 2026-12-22
- **Branch:** `fix/stale-running-ui`
- **Crates:** `agent-desk-core`, `agent-desk-server`, `agent-desk-app`

---

## 1. Problem Statement

When a session finishes a turn inside `agent-desk`, the UI can get stuck displaying `Running` (badge + yellow external-running banner above the Composer):

1. `WorkspaceState::apply_acp_event(TurnCompleted)` clears `streaming_turns` and sets `last_completed_at_ms = Some(now_ms)` only in memory.
2. `AgentDeskView::handle_acp_event` immediately runs `load_snapshot_and_overrides` (0ms after `TurnCompleted`) and calls `replace_snapshot_with_meta`, which replaces `self.snapshot` from disk and discards the in-memory `last_completed_at_ms`.
3. Because `agent-desk` never persisted `session_completed_at` into `state.db` (and keeps `hub.db` strictly read-only), if `agy` has not yet flushed `CASCADE_RUN_STATUS_IDLE` / `not_fully_idle = 0` to `conversation_summaries.db`, the reload reads `SessionStatus::Running`.
4. `sync_subagent_polling` only polls when `has_any_active_subagent_for_poll()` is `true` (active subagents or `waiting_subagents_hint`). When `raw_status_running == true`, `waiting_subagents_hint` is `false`, so no background reload ever runs — leaving the UI stuck on `Running` indefinitely until manual refresh.
5. In addition, the yellow banner `"This session appears active in another app — you can still send if it has finished."` does not exist in the Go reference app (`../agent-manager`) and creates confusion whenever a session briefly reports `Running` from disk.

---

## 2. Design

### 2.1. `crates/core` — Persist `session_completed_at` in `state.db`

- Add `BUCKET_SESSION_COMPLETED_AT = "session_completed_at"` and `SessionCompletedAtOverride { completed_at_ms: Option<i64>, updated_at_ms: i64 }` in `crates/core/src/metadata.rs`.
- Add `session_completed_at: HashMap<String, SessionCompletedAtOverride>` to `StateOverrides`, loaded in `read_state_overrides_tx` and deleted in `delete_sessions_tx`.
- Add `pub fn set_session_completed_at(store: &SettingsStore, session_id: &str, completed_at_ms: Option<i64>, now_ms: i64) -> Result<Option<i64>, MetadataError>`:
  - `Some(ts)` stores `completedAt: Some(ts.max(1)), updatedAt: now_ms.max(1)`.
  - `None` stores `completedAt: None, updatedAt: now_ms.max(1)` (clearing an earlier completion when a new turn starts).
- In `apply_state_overrides_to_session`:
  - When `Some(completed_ms)`: set `sess.last_completed_at_ms` to `max(existing, completed_ms)`; if `effective_completed > 0 && sess.status == SessionStatus::Running && effective_completed >= sess.updated_at_ms`, set `sess.status = SessionStatus::Idle` and clear `sess.activity`.
  - When `None` (cleared at `updated_at_ms`): clear `sess.last_completed_at_ms` only if `existing <= updated_at_ms` (so a newer Go completion in `hub.db` is never shadowed by an older clear tombstone).
- `workspace.rs` already computes `completed_after_update = sess.last_completed_at_ms.is_some_and(|c| c > 0 && c >= sess.updated_at_ms)` right after `apply_state_overrides_to_session`, so Antigravity summaries (`raw_running` and `waiting_subagents_hint`) immediately respect `state.db` completion timestamps across Desktop GPUI, Server API, and restarts.

### 2.2. `crates/server` — Record `session_completed_at` on ACP Turn Lifecycle

- In `crates/server/src/runtime.rs` (`handle_acp_bridge_event`), when `settings_store` is `Some(store)`:
  - On `AcpEvent::SessionCreated` / `AcpEvent::TurnStarted`: call `set_session_completed_at(store, sid, None, now_ms)` (log warning on error).
  - On `AcpEvent::TurnCompleted { cancelled: false, error: None, .. }`: call `set_session_completed_at(store, sid, Some(now_ms), now_ms)` (log warning on error).

### 2.3. `crates/app` — In-Memory Guard, External-Running Polling & Banner Removal

- **Persist before immediate reload:** In `AgentDeskView::handle_acp_event` (`crates/app/src/view.rs`), when `self.settings_store` is `Some(store)`:
  - On `SessionCreated` / `TurnStarted`: clear `session_completed_at` via `set_session_completed_at(store, sid, None, now_ms)`.
  - On `TurnCompleted { cancelled: false, error: None }`: persist `set_session_completed_at(store, sid, Some(now_ms), now_ms)` *before* `load_snapshot_and_overrides` runs.
- **In-memory fallback & Stop guard (`crates/app/src/state.rs`):**
  - Track `local_completed_at: HashMap<String, i64>` (set on `TurnCompleted { cancelled: false, error: None }`, cleared on `TurnStarted`/`SessionCreated`) and `stopped_sessions: HashMap<String, i64>` (8-second guard set on `TurnCompleted { cancelled: true, error: None }`, cleared on `TurnStarted`/`SessionCreated`).
  - In `replace_snapshot_with_meta`:
    - Re-apply `local_completed_at` when `completed_ms >= sess.updated_at_ms` (preserving `last_completed_at_ms` and suppressing stale `base_session_statuses == Running` and `waiting_subagents_hints`), and prune entries once `sess.updated_at_ms > completed_ms`.
    - Prune expired `stopped_sessions` (`>= SUBAGENT_STOP_GUARD_MS`) and while active (`stopped_at >= sess.updated_at_ms`), suppress stale `base_session_statuses == Running` and `waiting_subagents_hints`.
- **Poll external `Running` sessions:**
  - Add `WorkspaceState::has_any_external_running_session_for_poll(&self) -> bool` returning `true` when any session in `self.snapshot.sessions` satisfies `self.has_external_running_status(session)`.
  - Include `self.state.has_any_external_running_session_for_poll()` in `AgentDeskView::sync_subagent_polling`, so any externally running session (or delayed flush after Stop/Error) auto-refreshes every 3s and stops polling immediately once idle (0% CPU when idle).
- **Remove yellow external-running banner:**
  - Remove `render_external_running_notice` call from `crates/app/src/chat_view.rs`.
  - Remove `render_external_running_notice`, `should_show_external_running_notice`, and its unit test from `crates/app/src/view.rs`.
  - Keep `WorkspaceState::has_external_running_status` for workflow attach eligibility (`workflow_view.rs`) and external-running polling.
