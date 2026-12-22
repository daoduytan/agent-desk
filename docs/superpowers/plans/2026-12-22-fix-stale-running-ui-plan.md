# Plan: Fix Stale Running UI After Turn Completion & Remove External-Running Banner

**Spec:** [2026-12-22-fix-stale-running-ui-design.md](../specs/2026-12-22-fix-stale-running-ui-design.md)
**Branch / Worktree:** `fix/stale-running-ui` (`.worktrees/fix-stale-running-ui`)

---

## Tasks (Strict TDD: RED → GREEN → REFACTOR)

1. **`crates/core` (`metadata.rs` + `workspace.rs`):**
   - **RED:** Add unit tests in `metadata.rs` (roundtrip `set_session_completed_at` set/clear, timestamp shadowing against newer/older `hub.db` `last_completed_at_ms`, cleanup on `delete_session`) and `workspace.rs` (Antigravity `CASCADE_RUN_STATUS_RUNNING` / `not_fully_idle` suppressed by `state.db` `session_completed_at`, re-run with newer `updated_at_ms` returns `Running`).
   - **GREEN:** Implement `BUCKET_SESSION_COMPLETED_AT`, `SessionCompletedAtOverride`, `set_session_completed_at`, `read_session_completed_at_bucket`, `apply_state_overrides_to_session`, and `delete_sessions_tx` cleanup.
2. **`crates/server` (`runtime.rs`):**
   - **RED:** Add unit test verifying `handle_acp_bridge_event` persists `session_completed_at` in `state.db` on `TurnCompleted { cancelled: false, error: None }` and clears it on `TurnStarted`.
   - **GREEN:** Wire `set_session_completed_at` in `handle_acp_bridge_event`.
3. **`crates/app` (`state.rs`, `view.rs`, `chat_view.rs`):**
   - **RED:** Add unit tests in `state.rs` verifying:
     - `replace_snapshot_with_meta` preserves `local_completed_at` and clears stale disk `Running` / `waiting_subagents_hints` after `TurnCompleted`, while allowing a newer external turn (`updated_at_ms > completed_ms`) to show `Running`.
     - `TurnCompleted { cancelled: true, error: None }` activates 8s `stopped_sessions` guard against stale disk `Running` without setting `last_completed_at_ms`, and expires after 8s.
     - `has_any_external_running_session_for_poll()` returns `true` for externally running sessions and `false` for idle or local active turns.
   - **GREEN:** Implement `local_completed_at`, `stopped_sessions`, `has_any_external_running_session_for_poll`, wire `set_session_completed_at` + external-running polling in `view.rs`, and remove `render_external_running_notice` / `should_show_external_running_notice` from `chat_view.rs` and `view.rs`.
4. **Verification Gates:**
   - Run `cargo fmt --all -- --check`
   - Run `cargo clippy --workspace --all-targets -- -D warnings`
   - Run `cargo test --workspace`
   - Run `cargo build --bin agent-desk`
5. **Commit:** Commit cleanly on `fix/stale-running-ui`.
