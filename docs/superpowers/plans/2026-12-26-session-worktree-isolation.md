# Session Worktree Isolation (MVP) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add optional git worktree isolation when creating regular Agent Desk sessions (toggle + smart nudge + branch badge), reusing `crates/core/src/worktree.rs` and `state.db` KV persistence without changing the default Direct mode.

**Architecture:** Extend `Session` with an optional `worktree: Option<SessionWorktreeInfo>` persisted in `state.db` under `BUCKET_SESSION_WORKTREE`. Add a `prepare_session_worktree` helper in `crates/core/src/worktree.rs` that branches from `HEAD` without switching the primary checkout, and hook creation/rollback into the existing `StartSessionOptions::{on_created, on_create_failed}` callbacks in both `crates/server` (`POST /api/sessions`) and `crates/app` (desktop composer). Compute smart-nudge suggestions purely from objective state (other active session on the same workspace or dirty git tree) and display a branch badge on isolated sessions.

**Tech Stack:** Rust (Edition 2024, Cargo Workspace), `serde`, `rusqlite` (`SettingsStore`), `axum` (`agent-desk-server`), GPUI (`agent-desk-app`).

**Spec:** [2026-12-26-session-worktree-isolation-design.md](../specs/2026-12-26-session-worktree-isolation-design.md)

## Global Constraints

- Default mode remains **Direct** (`isolate_worktree: false`); never create a worktree silently.
- Dependency boundaries from `AGENTS.md`: `crates/core` has zero `gpui`/`axum` deps; `crates/server` has zero `gpui` deps.
- No new SQL schema migrations — reuse `kv_records` in `state.db` via `SettingsStore`.
- Reuse `crates/core/src/worktree.rs` helpers (`sanitize_segment`, `current_branch_and_dirty`, `validate_branch_name`, `branch_exists`, `run_git_checked`, `remove_worktree_and_branch`).
- Never auto-delete a worktree or branch when a session closes or is deleted (only rollback if launching the session itself fails).
- Reject non-git directories, detached `HEAD`, and invalid segment/branch names with explicit errors (`git_worktree_unavailable`); never silently fall back to Direct mode.
- Keep `project_name` pointing to the original project so isolated sessions stay grouped under the right project in the sidebar.
- Verification gate before finishing:
  - `cargo fmt --all -- --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo test --workspace`
  - `cargo build --bin agent-desk`

## Review Focus

1. **Detached `HEAD` on `repo_root`:** Calling `prepare_session_worktree` when `HEAD` is detached must return `Err(CoreError::Git(...))` mentioning detached HEAD, not create a branch named `"HEAD"`.
2. **Duplicate branch name collision:** Requesting an explicit `branch_name` that already exists locally (or auto-generating a colliding key) must return `Err(CoreError::Git(...))` without clobbering the existing branch or leaving an orphan directory.
3. **Branching or sub-session + `isolateWorktree: true`:** Combining `isolateWorktree: true` with `branchFromSessionId` or `parentSessionId` is out of scope for MVP and should be rejected with `400` (`invalid_worktree_request`) or handled cleanly — rejecting explicitly prevents confusing split-state where a child/branch session lives in a different checkout than its parent.
4. **Launch failure rollback:** When `start_session_for_agent` fails synchronously OR invokes `on_create_failed` asynchronously after worktree creation, both the `.worktrees/ad-session-<key>` directory and the newly created branch must be removed cleanly.
5. **Backward-compatible `Session` JSON & non-git smart nudge:** Older `Session` JSON without `worktree` must deserialize to `worktree: None` (and omit `worktree` when serializing `None`), and checking smart nudge on a non-git directory must treat `is_dirty = false` without surfacing an error banner.

---

### File Map

| File | Responsibility |
|------|----------------|
| `crates/core/src/models.rs` | Add `SessionWorktreeInfo` struct and optional `worktree` field on `Session`. |
| `crates/core/src/worktree.rs` | Add `prepare_session_worktree` and `generate_session_worktree_key` helpers (plus tests for detached HEAD, non-git dir, duplicate branch). |
| `crates/core/src/metadata.rs` | Add `BUCKET_SESSION_WORKTREE`, read/write/clear helpers, and merge `session.worktree` when building snapshots. |
| `crates/server/src/routes.rs` | Extend `CreateSessionRequest` with `isolate_worktree` / `worktree_branch`, prepare worktree, bind `on_created` persistence + `on_create_failed`/sync rollback, keep `project_name` anchored to original repo. |
| `crates/app/src/state.rs` | Add worktree draft fields to `NewSessionDraft` and pure helper `SessionWorktreeNudge` for objective smart-nudge evaluation. |
| `crates/app/src/view.rs` | Refresh git dirty status on draft open / project change and wire `prepare_session_worktree` + persistence + rollback into `start_session_for_agent`. |
| `crates/app/src/chat_view.rs` | Render the **Tách worktree** toggle, optional branch input, and 1-line smart-nudge chip in the new-session composer. |
| `crates/app/src/inbox_view.rs` & `crates/app/src/top_bar.rs` | Render the compact branch badge (`worktree_branch`) when `session.worktree` is `Some`. |

---

### Task 1: `SessionWorktreeInfo` model & `prepare_session_worktree` helper (`agent-desk-core`)

**Files:**
- Modify: `crates/core/src/models.rs` (around `Session`, line 442)
- Modify: `crates/core/src/worktree.rs` (after `prepare_step_worktree`, plus `#[cfg(test)] mod tests`)

**Interfaces:**
- Produces:
  - `pub struct SessionWorktreeInfo { pub repo_root: String, pub worktree_path: String, pub worktree_branch: String, pub base_branch: String }` (derives `Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize`, `#[serde(rename_all = "camelCase", default)]`)
  - `Session::worktree: Option<SessionWorktreeInfo>` (`#[serde(default, skip_serializing_if = "Option::is_none")]`)
  - `pub fn generate_session_worktree_key() -> String`
  - `pub fn prepare_session_worktree(repo_root: &Path, session_key: &str, branch_name: Option<&str>) -> Result<(WorktreeHandle, String), CoreError>`

- [ ] **Step 1: Write failing unit tests for model serde and `prepare_session_worktree`**

Add to `crates/core/src/models.rs` tests:
- `session_worktree_serde_roundtrip_and_omitted_when_none`: verifies `Session` with `worktree: None` omits `"worktree"` key in JSON and legacy JSON without `"worktree"` deserializes to `None`; `Some(SessionWorktreeInfo { ... })` round-trips camelCase keys (`repoRoot`, `worktreePath`, `worktreeBranch`, `baseBranch`).

Add to `crates/core/src/worktree.rs` tests:
- `prepare_session_worktree_creates_branch_and_dir_without_switching_repo_head`: creates temp git repo on `main`, calls `prepare_session_worktree(&repo, "abc12345", None)`, asserts `base_branch == "main"`, `handle.branch == "ad/session-abc12345"`, `handle.path == repo.join(".worktrees/ad-session-abc12345")`, `handle.path.exists()`, and `current_branch_and_dirty(&repo)` still reports `("main", false)`.
- `prepare_session_worktree_respects_custom_branch_name`: passes `Some("feat/my-task")`, asserts `handle.branch == "feat/my-task"`.
- `prepare_session_worktree_rejects_non_git_dir`: calls on empty tempdir, asserts `Err(CoreError::Git(_))`.
- `prepare_session_worktree_rejects_invalid_segment`: passes `"../escape"`, asserts `Err(CoreError::Git(_))`.
- `prepare_session_worktree_rejects_detached_head`: checks out commit SHA directly in temp git repo, asserts `Err(CoreError::Git(msg))` containing `"detached"`.
- `prepare_session_worktree_rejects_existing_branch`: creates branch `"feat/taken"` first, calls `prepare_session_worktree(&repo, "k1", Some("feat/taken"))`, asserts `Err(CoreError::Git(_))` and `.worktrees/ad-session-k1` does not exist.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p agent-desk-core prepare_session_worktree session_worktree_serde`
Expected: FAIL (missing `SessionWorktreeInfo`, `Session::worktree`, `prepare_session_worktree`).

- [ ] **Step 3: Implement `SessionWorktreeInfo` and `prepare_session_worktree`**

- In `crates/core/src/models.rs`: add `SessionWorktreeInfo` and `pub worktree: Option<SessionWorktreeInfo>` on `Session`.
- In `crates/core/src/worktree.rs`:
  - `generate_session_worktree_key()` returns an 8-char lowercase hex string derived from an atomic counter + current Unix nanos (guaranteed `[a-z0-9]`, passes `sanitize_segment`).
  - `prepare_session_worktree(repo_root, session_key, branch_name)`:
    - Validates `session_key` with `sanitize_segment`.
    - Calls `current_branch_and_dirty(repo_root)`; if `base_branch == "HEAD"`, returns `Err(CoreError::Git("cannot isolate worktree from detached HEAD; checkout a branch first".into()))`.
    - Resolves target branch: trimmed non-empty `branch_name` validated via `validate_branch_name`, or `format!("ad/session-{key_seg}")`.
    - If `branch_exists(repo_root, &target_branch)?` is true, returns `Err(CoreError::Git(format!("branch '{target_branch}' already exists")))`.
    - Creates `<repo_root>/.worktrees` and runs `git worktree add -b <target_branch> <path> HEAD`.
    - Returns `Ok((WorktreeHandle { path, branch: target_branch }, base_branch))`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p agent-desk-core prepare_session_worktree session_worktree_serde`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/models.rs crates/core/src/worktree.rs
git commit -m "feat(core): add SessionWorktreeInfo model and prepare_session_worktree helper"
```

---

### Task 2: Persist `SessionWorktreeInfo` in `state.db` (`crates/core/src/metadata.rs`)

**Files:**
- Modify: `crates/core/src/metadata.rs` (alongside `BUCKET_SESSION_BRANCH`)

**Interfaces:**
- Consumes: `SessionWorktreeInfo`, `Session::worktree` (Task 1)
- Produces:
  - `pub fn set_session_worktree(store: &SettingsStore, session_id: &str, info: &SessionWorktreeInfo) -> Result<(), MetadataError>`
  - `pub fn get_session_worktree(store: &SettingsStore, session_id: &str) -> Result<Option<SessionWorktreeInfo>, MetadataError>`
  - `pub fn clear_session_worktree(store: &SettingsStore, session_id: &str) -> Result<(), MetadataError>`
  - Snapshot overlay fills `session.worktree` for every session with a stored record.

- [ ] **Step 1: Write failing unit tests in `crates/core/src/metadata.rs`**

- `session_worktree_roundtrip_and_clear`: opens temp `SettingsStore`, asserts `get_session_worktree` returns `None`, calls `set_session_worktree`, asserts `get_session_worktree` returns `Some(info)`, calls `clear_session_worktree`, asserts `None`.
- `session_worktree_rejects_empty_session_id`: asserts `Err(MetadataError::InvalidInput { .. })`.
- `session_worktree_merged_into_snapshot_session`: verifies merging metadata populates `session.worktree`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p agent-desk-core session_worktree_`
Expected: FAIL (functions not defined).

- [ ] **Step 3: Implement `BUCKET_SESSION_WORKTREE` helpers and snapshot merge**

- Add `const BUCKET_SESSION_WORKTREE: &str = "session_worktree";` and register it in the bucket list alongside `BUCKET_SESSION_PARENT` / `BUCKET_SESSION_BRANCH` (~line 802).
- Implement `set_session_worktree`, `get_session_worktree`, `clear_session_worktree` using `serde_json` payloads in `SettingsStore`, mirroring `get_session_branch` (~line 1635).
- In the metadata overlay merge function where `session.branch_origin` and `session.parent_session_id` are applied, load `BUCKET_SESSION_WORKTREE` entries and populate `session.worktree`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p agent-desk-core session_worktree_`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/metadata.rs
git commit -m "feat(core): persist session worktree metadata in state.db"
```

---

### Task 3: Server API support for `isolateWorktree` (`crates/server/src/routes.rs`)

**Files:**
- Modify: `crates/server/src/routes.rs` (`CreateSessionRequest` and `create_session`)
- Test: `crates/server/tests/http_ws_api.rs`

**Interfaces:**
- Consumes: `prepare_session_worktree`, `generate_session_worktree_key`, `remove_worktree_and_branch`, `WorktreeHandle`, `SessionWorktreeInfo`, `set_session_worktree` (Tasks 1–2)
- Produces:
  - `CreateSessionRequest::{isolate_worktree: bool, worktree_branch: Option<String>}` (camelCase: `isolateWorktree`, `worktreeBranch`)

- [ ] **Step 1: Write failing integration tests in `crates/server/tests/http_ws_api.rs`**

- `create_session_isolate_worktree_false_keeps_direct_workspace`: verifies existing default behavior is unchanged (`isolateWorktree` omitted or `false`).
- `create_session_isolate_worktree_rejects_non_git_workspace`: sends `isolateWorktree: true` for a plain non-git tempdir, asserts HTTP `400` and JSON error `code == "git_worktree_unavailable"`.
- `create_session_isolate_worktree_rejects_branch_or_subsession`: sends `isolateWorktree: true` together with `parentSessionId` (or `branchFromSessionId`), asserts HTTP `400` and `code == "invalid_worktree_request"`.
- `create_session_isolate_worktree_rolls_back_on_sync_launch_failure`: sends `isolateWorktree: true` against a valid temp git repo when launch fails synchronously, asserts no `.worktrees/ad-session-*` directory remains and no stray `ad/session-*` branch remains.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p agent-desk-server create_session_isolate_worktree`
Expected: FAIL (fields/validation missing).

- [ ] **Step 3: Implement worktree preparation, metadata persistence, and rollback in `create_session`**

In `crates/server/src/routes.rs`:
- Add `#[serde(default)] isolate_worktree: bool` and `#[serde(default)] worktree_branch: Option<String>` to `CreateSessionRequest`.
- When `body.isolate_worktree`:
  1. If `clean_branch_from.is_some() || has_parent`, return `ApiError::with_code(StatusCode::BAD_REQUEST, "invalid_worktree_request", "Worktree isolation is not supported for branched or sub-sessions")`.
  2. Call `prepare_session_worktree(Path::new(&repo_root), &session_key, body.worktree_branch.as_deref())`; map `CoreError` to `ApiError::with_code(StatusCode::BAD_REQUEST, "git_worktree_unavailable", err.to_string())`.
  3. Set `launch.workspace_path` to `handle.path.to_string_lossy().into_owned()` while preserving the original `repo_root` and `project_name`.
  4. Wrap `launch.options.on_created` to call `set_session_worktree(&store, new_sid, &worktree_info)` (and keep `project_name` anchored to the original project).
  5. Wrap `launch.options.on_create_failed` to call `remove_worktree_and_branch(&repo_root_path, &handle_for_fail, true)`.
  6. If `state.acp.start_session_for_agent(...)` returns `Err(_)`, also call `remove_worktree_and_branch(&repo_root_path, &handle, true)` before returning the error.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p agent-desk-server create_session_isolate_worktree`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/server/src/routes.rs crates/server/tests/http_ws_api.rs
git commit -m "feat(server): support optional isolateWorktree in create_session"
```

---

### Task 4: Desktop state & smart-nudge logic (`crates/app/src/state.rs` & `crates/app/src/view.rs`)

**Files:**
- Modify: `crates/app/src/state.rs` (`NewSessionDraft` + `SessionWorktreeNudge` helper)
- Modify: `crates/app/src/view.rs` (draft open/project switch dirty check + `start_session_for_agent` wiring around line 8898)

**Interfaces:**
- Consumes: `prepare_session_worktree`, `generate_session_worktree_key`, `current_branch_and_dirty`, `remove_worktree_and_branch`, `SessionWorktreeInfo`, `set_session_worktree` (Tasks 1–2)
- Produces:
  - `NewSessionDraft::{isolate_worktree: bool, worktree_branch_input: String, workspace_git_dirty: bool}`
  - `pub struct SessionWorktreeNudge { pub active_sibling_count: usize, pub workspace_dirty: bool }`
  - `impl SessionWorktreeNudge { pub fn should_suggest(&self) -> bool; pub fn message(&self) -> Option<String> }`
  - `AgentDeskState::worktree_nudge_for_draft(&self) -> SessionWorktreeNudge`

- [ ] **Step 1: Write failing unit tests in `crates/app/src/state.rs`**

- `worktree_nudge_silent_when_clean_and_no_active_sibling`: asserts `!nudge.should_suggest()` and `nudge.message().is_none()`.
- `worktree_nudge_suggests_when_active_session_shares_workspace`: populates `state.sessions` with an active/running session on the same `workspace_path`, asserts `nudge.active_sibling_count == 1`, `nudge.should_suggest()`, and message mentions another running session.
- `worktree_nudge_suggests_when_workspace_git_dirty`: sets `draft.workspace_git_dirty = true`, asserts `nudge.should_suggest()` and message mentions uncommitted changes.
- `worktree_nudge_ignores_other_workspaces_and_idle_sessions`: ensures idle/completed sessions on the same workspace or running sessions on another workspace do not trigger a nudge.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p agent-desk-app worktree_nudge_`
Expected: FAIL (types/methods not defined).

- [ ] **Step 3: Implement draft fields, `SessionWorktreeNudge`, and `view.rs` launch wiring**

- In `crates/app/src/state.rs`: add `isolate_worktree: bool`, `worktree_branch_input: String`, and `workspace_git_dirty: bool` to `NewSessionDraft`; add `SessionWorktreeNudge` and `AgentDeskState::worktree_nudge_for_draft`.
- In `crates/app/src/view.rs`:
  - Helper to refresh `draft.workspace_git_dirty` using `current_branch_and_dirty(Path::new(&draft.workspace_path)).map(|(_, dirty)| dirty).unwrap_or(false)` when opening a new-session draft or switching its project.
  - When submitting a draft with `draft.isolate_worktree == true` (and not a branch/sub-session): call `prepare_session_worktree`, pass `handle.path` as the launched workspace path, persist `SessionWorktreeInfo` in `on_created` via `set_session_worktree`, and rollback via `remove_worktree_and_branch(..., true)` on `on_create_failed` or sync `Err`. Surface any `prepare_session_worktree` error clearly in the UI status/error message without falling back to Direct.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p agent-desk-app worktree_nudge_`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/state.rs crates/app/src/view.rs
git commit -m "feat(app): wire worktree isolation toggle state and launch rollback"
```

---

### Task 5: Desktop UI — Composer toggle, smart-nudge chip & branch badge (`crates/app`)

**Files:**
- Modify: `crates/app/src/chat_view.rs` (new-session composer section)
- Modify: `crates/app/src/inbox_view.rs` (session item row metadata line)
- Modify: `crates/app/src/top_bar.rs` (active session header badge)

**Interfaces:**
- Consumes: `NewSessionDraft::{isolate_worktree, worktree_branch_input}`, `AgentDeskState::worktree_nudge_for_draft`, `Session::worktree` (Tasks 1 & 4)

- [ ] **Step 1: Add the **Tách worktree** toggle and smart-nudge chip in `crates/app/src/chat_view.rs`**

- Only shown when creating a standalone new session (`draft.branch_source.is_none() && draft.parent_session_id.is_none()`).
- Compact toggle button labeled `Tách worktree` using existing `ui_kit.rs` styling; clicking toggles `draft.isolate_worktree` and calls `cx.notify()`.
- When `draft.isolate_worktree` is `false` and `self.state.worktree_nudge_for_draft().message()` is `Some(msg)`, show a 1-line muted nudge bar with `msg` and a `Bật` action that sets `draft.isolate_worktree = true`.
- When `draft.isolate_worktree` is `true`, show a subtle 1-line hint displaying `ad/session-...` (or custom branch name if provided).

- [ ] **Step 2: Render the branch badge for isolated sessions in `crates/app/src/inbox_view.rs` and `crates/app/src/top_bar.rs`**

- When `session.worktree` is `Some(info)`, display a compact muted badge with `info.worktree_branch` (using the existing git-branch icon if available in `icons.rs`) and tooltip/text showing `base_branch` and `worktree_path`.
- Leave Direct mode sessions (`session.worktree.is_none()`) visually unchanged.

- [ ] **Step 3: Run full verification gate**

Run:
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --bin agent-desk
```
Expected: All 4 commands succeed with 0 errors and 0 warnings.

- [ ] **Step 4: Commit**

```bash
git add crates/app/src/chat_view.rs crates/app/src/inbox_view.rs crates/app/src/top_bar.rs
git commit -m "feat(app): add worktree toggle, smart nudge, and branch badge UI"
```

---

## Self-Review Checklist

- **Spec coverage:**
  - Optional toggle (`isolateWorktree: false` default) -> Tasks 3, 4, 5.
  - Reuse `crates/core/src/worktree.rs` -> Task 1 (`prepare_session_worktree`).
  - Persist metadata in `state.db` (`BUCKET_SESSION_WORKTREE`) -> Task 2.
  - Preserve `project_name` so sidebar groups correctly -> Tasks 3, 4.
  - Smart nudge from active sibling session / dirty tree -> Task 4, 5.
  - Branch badge on session item & header -> Task 5.
  - Rollback on launch failure -> Tasks 3, 4.
  - Non-goals respected (no auto-cleanup on session close/delete, no merge/conflict UI in MVP, no PWA `web/` UI in this round).
- **Review Focus pinned:** Detached `HEAD`, duplicate branch, branch/sub-session rejection, launch failure rollback, backward-compatible serde & non-git smart nudge all have explicit tests in Tasks 1, 3, and 4.
- **Type consistency:** `SessionWorktreeInfo`, `Session::worktree`, `prepare_session_worktree`, `generate_session_worktree_key`, `set_session_worktree`, `get_session_worktree`, `clear_session_worktree`, `SessionWorktreeNudge` match across all tasks.
