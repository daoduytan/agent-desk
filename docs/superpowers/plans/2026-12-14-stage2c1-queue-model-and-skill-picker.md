# Stage 2C-1 — Antigravity Message Queue, Model Picker & Skill Picker Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Enhance the Antigravity Composer in `agent-desk` with an interactive **Message Queue** (type & queue prompts while a turn is running, auto-send on clean completion, pause on stop/error), a live **Model Picker** (discover `availableModels`/`currentModelId` from ACP `session/new` & `session/load` and apply `session/set_model` before `session/prompt`), and a **Skill Picker** (background scan of global, plugin, builtin, and workspace `SKILL.md` files + builtin slash commands) with zero new external dependencies and `~/.agent-manager/hub.db` remaining 100% read-only.

**Architecture:** Stage 2C-1 splits into **Phase 2C1-Core (`crates/core`, Tasks 1–2)** and **Phase 2C1-App (`crates/app`, Tasks 3–5)**. `crates/core` extends `acp::{wire, manager}` with model catalog parsing, `AcpEvent::ModelsDiscovered`, `start_session_with_model` / `send_prompt_with_model`, and `session/set_model`, and adds `crates/core/src/skills.rs` matching `../agent-manager/internal/node/antigravity/skills.go`. `crates/app` adds `ComposerView::{content, insert_skill_command}`, extends `WorkspaceState` with `ComposerEligibility::QueueWhileBusy`, `queued_prompts`, model selection, and skill filtering, wires `ComposerQueueStrip`, `ModelPickerPopover`, and `SkillPickerPopover` into `AgentDeskView` with background skill loading and zero-flicker auto-dispatch, and verifies end-to-end with scripted ACP integration tests.

**Tech Stack:** Rust (`rustc 1.95+`, edition `2024`), existing workspace crates only (`std`, `serde`, `serde_json`, `rusqlite`, `gpui = "0.2.2"`).

**Spec:** [2026-12-14-stage2c1-queue-model-and-skill-picker-design.md](file:///Users/daotan/Documents/my-project/agent-desk-with-rust/docs/superpowers/specs/2026-12-14-stage2c1-queue-model-and-skill-picker-design.md)

## Global Constraints

- Platform: macOS (GPUI `0.2.2`; pass `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` to `cargo`; never hardcode it in `.cargo/config.toml`).
- **Zero new external dependencies:** Do **not** add any crate to `Cargo.toml` / `Cargo.lock`.
- Dependency boundaries (`AGENTS.md`): `crates/core` must not depend on `gpui` or HTTP crates; `crates/server` stays unchanged in Stage 2C-1.
- Keep `~/.agent-manager/hub.db` **100% read-only**; never write to `hub.db` or modify `../agent-manager`.
- Backward-compatible `AcpManager` wrappers: keep `start_session(workspace_path, prompt)` and `send_prompt(session_id, workspace_path, prompt)` delegating to `start_session_with_model(..., None)` / `send_prompt_with_model(..., None)` so existing callers & tests remain intact.
- Never block GPUI's UI thread (skill directory scanning runs on `cx.background_executor()`, ACP `session/set_model` runs on ACP worker thread with `ACP_HANDSHAKE_TIMEOUT` + `cancel_flag`).
- Never auto-dispatch queued prompts after cancellation (`Dừng`) or turn error; never lose a queued prompt on synchronous `send_prompt_with_model` error (`requeue_prompt_front`).
- All 4 mandatory `AGENTS.md` gates must pass with 0 errors and 0 warnings (`cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk`).

## Review Focus

1. **`session/set_model` deduplication, cancellation & restart reset (`crates/core/src/acp/manager.rs`):** Skip `session/set_model` when target matches `session_models[session_id]`, call `session/set_model` with `cancel_flag` & `ACP_HANDSHAKE_TIMEOUT` when switching models, clear `session_models` on subprocess restart/exit, and transfer `draft_selected_model` to `selected_model_by_session[session_id]` on `SessionCreated` — pinned in Task 1, Task 3 & Task 5.
2. **YAML frontmatter & UTF-8 skill discovery parity (`crates/core/src/skills.rs`):** Handle CRLF/LF, single-line & block-scalar (`|`, `|-`, `|+`, `>`, `>-`, `>+`) descriptions, UTF-8-safe 95-char truncation, exact precedence order, case-insensitive `(workspace_path, name)` dedupe, and workspace-over-global precedence in `skills_for_workspace` — pinned in Task 2.
3. **Eligibility precedence & Queue pause/auto-dispatch safety (`crates/app/src/{state,view}.rs`):** Check `workspace_path.trim().is_empty()` (`DisabledNoWorkspacePath`) BEFORE `is_local_turn_active` (`QueueWhileBusy`); only pop `dispatch_next_queued` on `TurnCompleted { cancelled: false, error: None }`; pre-insert optimistic `StreamingTurn` on `Ok(())` to avoid 1-frame UI flicker; `requeue_prompt_front` on sync error; `Sửa` preserves unsent composer text — pinned in Task 3, Task 4 & Task 5.
4. **Bounded popovers & focus/picker hygiene (`crates/app/src/view.rs`):** `ComposerQueueStrip` (`max_h(140px)`), `ModelPickerPopover` / `SkillPickerPopover` (`max_h(220px)`) are mutually exclusive, scrollable, never push Composer off screen, close on session switch/draft toggle/selection, and re-focus Composer via `window.focus` after inserting a skill — pinned in Task 4.

---

## Phase 2C1-Core — `crates/core` (ACP Models & Skill Discovery)

### Task 1: ACP Model Catalog Parsing & `session/set_model` (`crates/core/src/acp/{wire.rs, manager.rs, mod.rs}`)

**Files:**
- Modify: `crates/core/src/acp/wire.rs`
- Modify: `crates/core/src/acp/manager.rs`
- Modify: `crates/core/src/acp/mod.rs` (re-export `AgentModelInfo`, `ParsedAcpModels`, `parse_acp_models`, `build_session_set_model_params`)

**Interfaces:**
- Consumes: `serde`, `serde_json`, `crate::acp::client::*`, `crate::models::CoreError`
- Produces (in `agent_desk_core::acp`):
  - `pub struct AgentModelInfo { pub id: String, pub name: String, pub is_default: bool }`
  - `pub struct ParsedAcpModels { pub models: Vec<AgentModelInfo>, pub current_model_id: Option<String> }`
  - `pub fn parse_acp_models(result: &Value) -> ParsedAcpModels`
  - `pub fn build_session_set_model_params(session_id: &str, model_id: &str) -> Value`
  - New `AcpEvent` variant: `ModelsDiscovered { session_id: Option<String>, models: Vec<AgentModelInfo>, current_model_id: Option<String> }`
  - New `AcpManager` methods:
    - `pub fn start_session_with_model(&self, workspace_path: String, prompt: String, model: Option<String>) -> Result<(), CoreError>` (existing `start_session` delegates with `None`)
    - `pub fn send_prompt_with_model(&self, session_id: String, workspace_path: String, prompt: String, model: Option<String>) -> Result<(), CoreError>` (existing `send_prompt` delegates with `None`)

- [ ] **Step 1: Write failing unit tests in `crates/core/src/acp/wire.rs` and `crates/core/src/acp/manager.rs`**

Tests to include:
1. `wire::tests::parse_acp_models_dedupes_sets_default_and_builds_set_model_params`
2. `manager::tests::start_session_and_send_prompt_discover_models_and_call_set_model_only_when_changed` (verifies `ModelsDiscovered` on `session/new`, calls `session/set_model` when target != current, skips redundant `session/set_model` on same model, calls `session/set_model` when switching model, and clears `session_models` on EOF restart so `session/load` re-discovers and sets model again)

- [ ] **Step 2: Run test to verify RED failure**

Run: `cargo test -p agent-desk-core acp`
Expected: FAIL with missing types/methods.

- [ ] **Step 3: Implement ACP model wire types, `session_models` tracking, `ModelsDiscovered`, and `ensure_session_model` across `wire.rs`, `manager.rs`, and `mod.rs`**

Match `../agent-manager/internal/node/antigravity/acp.go:217-252` and `:1592-1673` (`ACP_HANDSHAKE_TIMEOUT`, `cancel_flag`, clear `session_models` on fresh process / `on_exit` matching `proc_seq`). Also update exhaustive `AcpEvent` match in `crates/app/src/state.rs` only if needed so workspace compiles cleanly (check with `cargo test --workspace` — wait: add a temporary no-op arm in `state.rs` ONLY if `state.rs` matches `AcpEvent` exhaustively, or check right away!).

- [ ] **Step 4: Verify tests, fmt, and clippy pass**

Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check && DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings && DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace`
Expected: PASS with 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/acp/ crates/app/src/state.rs
git commit -m "feat(core): add ACP model discovery and session/set_model support"
```

---

### Task 2: Skill Frontmatter Parser & Installed Skill Discovery (`crates/core/src/skills.rs`)

**Files:**
- Create: `crates/core/src/skills.rs`
- Modify: `crates/core/src/lib.rs` (add `pub mod skills;`)

**Interfaces:**
- Consumes: `std::{collections::HashSet, fs, path::{Path, PathBuf}}`
- Produces (in `agent_desk_core::skills`):
  - `pub struct SkillInfo { pub name: String, pub description: String, pub source: String, pub path: String, pub workspace_path: String }`
  - `pub fn parse_skill_frontmatter(content: &str, fallback_name: &str) -> SkillInfo`
  - `pub fn discover_installed_skills(home_dir: Option<&Path>, workspace_paths: &[PathBuf]) -> Vec<SkillInfo>`
  - `pub fn skills_for_workspace<'a>(all_skills: &'a [SkillInfo], workspace_path: &str) -> Vec<&'a SkillInfo>`

- [ ] **Step 1: Write failing unit tests in `crates/core/src/skills.rs` and add `pub mod skills;` in `crates/core/src/lib.rs`**

Tests to include:
1. `parse_skill_frontmatter_handles_single_line_block_scalars_crlf_quotes_and_utf8_truncation`
2. `discover_installed_skills_scans_precedence_dedupes_and_includes_builtin_slash_commands` (temp home dir with global, plugin, builtin, and workspace `.agents/skills` / `.claude/skills` / `.opencode/skills`, hidden dir skipped, missing `SKILL.md` skipped)
3. `skills_for_workspace_filters_by_project_and_prefers_workspace_over_global_on_collision`

- [ ] **Step 2: Run test to verify RED failure**

Run: `cargo test -p agent-desk-core skills`
Expected: FAIL with missing types/functions.

- [ ] **Step 3: Implement `crates/core/src/skills.rs`**

Match `../agent-manager/internal/node/antigravity/skills.go` (`ParseSkillFrontmatter`, `DiscoverInstalledSkills` precedence order + 10 builtin slash commands, UTF-8 safe 95-char truncation).

- [ ] **Step 4: Verify tests, fmt, and clippy pass**

Run: `cargo fmt --all -- --check && cargo clippy -p agent-desk-core --all-targets -- -D warnings && cargo test -p agent-desk-core`
Expected: PASS with 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/lib.rs crates/core/src/skills.rs
git commit -m "feat(core): add SKILL.md frontmatter parser and installed skill discovery"
```

---

## Phase 2C1-App — `crates/app` Composer, Queue, Model Picker & Skill Picker

### Task 3: `ComposerView` Skill/Content Helpers & Pure Queue/Model/Skill State (`crates/app/src/composer.rs`, `crates/app/src/state.rs`)

**Files:**
- Modify: `crates/app/src/composer.rs`
- Modify: `crates/app/src/state.rs`
- Modify (minimal compile arm if needed for `DisabledBusyLocalTurn` -> `QueueWhileBusy` rename): `crates/app/src/view.rs`

**Interfaces:**
- Consumes: `agent_desk_core::acp::{AcpEvent, AgentModelInfo}`, `agent_desk_core::skills::{SkillInfo, skills_for_workspace}`
- Produces:
  - In `crates/app/src/composer.rs`:
    - `ComposerState::insert_skill_command(&mut self, skill_name: &str)`
    - `ComposerView::content(&self) -> &str`
    - `ComposerView::insert_skill_command(&mut self, skill_name: &str, cx: &mut Context<Self>)`
  - In `crates/app/src/state.rs`:
    - `ComposerEligibility::QueueWhileBusy` (replaces `DisabledBusyLocalTurn`) + `ComposerEligibility::is_editable(&self) -> bool`
    - `pub struct QueuedPrompt { pub id: u64, pub prompt: String, pub model: Option<String> }`
    - `AcpUiEffect::dispatch_next_queued: Option<(String, QueuedPrompt)>`
    - New `WorkspaceState` fields: `queued_prompts: HashMap<String, VecDeque<QueuedPrompt>>`, `available_models: Vec<AgentModelInfo>`, `default_model_id: Option<String>`, `selected_model_by_session: HashMap<String, String>`, `draft_selected_model: Option<String>`, `installed_skills: Vec<SkillInfo>`, `model_picker_open: bool`, `skill_picker_open: bool`
    - New `WorkspaceState` methods:
      - `enqueue_prompt`, `requeue_prompt_front`, `remove_queued_prompt`, `take_queued_prompt_by_id`, `clear_queued_prompts`, `queued_prompts_for_active`
      - `effective_model_for_active`, `set_model_for_active`, `model_display_label`
      - `set_installed_skills`, `active_skills`
      - `toggle_model_picker`, `toggle_skill_picker`, `close_composer_pickers`
      - `merge_queued_prompt_into_draft(existing: &str, queued_prompt: &str) -> String` (pure helper for `Sửa` action!)
    - Lifecycle updates:
      - `composer_eligibility()` checks `workspace_path.trim().is_empty()` BEFORE `is_local_turn_active`.
      - `SessionCreated` transfers `draft_selected_model.take()` into `selected_model_by_session[session_id]` so draft model choice is preserved.
      - `ModelsDiscovered` updates `available_models`, `default_model_id`, and `selected_model_by_session` (only if session has no manual choice yet).
      - `TurnCompleted { session_id, cancelled, error }` pops front of `queued_prompts[session_id]` into `effect.dispatch_next_queued` ONLY when `!cancelled && error.is_none()`.
      - `select_session`, `begin_new_session_draft`, `cancel_new_session_draft` call `close_composer_pickers()`.

- [ ] **Step 1: Write failing unit tests in `crates/app/src/composer.rs` and `crates/app/src/state.rs`**

Tests to include:
1. `composer::tests::insert_skill_command_formats_avoids_duplicate_and_clears_ime_mark`
2. `state::tests::composer_eligibility_returns_queue_while_busy_after_workspace_check`
3. `state::tests::message_queue_auto_dispatches_on_clean_completion_and_pauses_on_cancel_or_error` (plus enqueue, edit merge helper, remove, clear, requeue_front)
4. `state::tests::model_and_skill_picker_state_preserves_draft_model_and_closes_mutually_exclusively`

- [ ] **Step 2: Run test to verify RED failure**

Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app`
Expected: FAIL with missing types/methods.

- [ ] **Step 3: Implement `composer.rs` and `state.rs` extensions (and update `DisabledBusyLocalTurn` match arm in `view.rs` so workspace compiles cleanly)**

Use targeted `#[allow(dead_code)]` ONLY on Task 3 methods not yet called by `view.rs` (to be removed cleanly in Task 4).

- [ ] **Step 4: Verify tests, fmt, and clippy pass**

Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check && DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings && DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace`
Expected: PASS with 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/composer.rs crates/app/src/state.rs crates/app/src/view.rs
git commit -m "feat(app): add message queue, model picker, and skill picker state"
```

---

### Task 4: Wire Queue Strip, Model Picker, Skill Picker & Auto-Dispatch UI (`crates/app/src/view.rs`)

**Files:**
- Modify: `crates/app/src/view.rs`
- Modify: `crates/app/src/state.rs` (remove temporary Task 3 `#[allow(dead_code)]` attributes)
- Modify: `crates/app/src/composer.rs` (remove temporary `#[allow(dead_code)]` if any)

**Interfaces:**
- Consumes: `agent_desk_core::skills::discover_installed_skills`, `crate::composer::*`, `crate::state::*`
- Produces:
  - Pure view helper in `crates/app/src/view.rs`:
    - `pub fn composer_placeholder_for_eligibility(eligibility: &ComposerEligibility) -> &'static str`
  - Updated `AgentDeskView`:
    - Background `request_skills_discovery(cx)` running `discover_installed_skills` on `cx.background_executor().spawn(...)` (called in `AgentDeskView::new` and `reload()`).
    - Bottom stack in Column 3: `PermissionCard(s)` -> `ComposerQueueStrip` (`max_h(px(140.0)).overflow_y_scroll()`) -> `ModelPickerPopover` OR `SkillPickerPopover` (`max_h(px(220.0)).overflow_y_scroll()`) -> `ExternalRunningNotice` -> `ComposerBar`.
    - `ComposerQueueStrip`: shows `Hàng chờ (N) · Tự gửi khi xong` (when `is_local_turn_active`) or `· Đang tạm dừng` (when idle), `Xóa hết` when `N > 1`, per-item index, truncated prompt, model badge, **`Gửi ngay`** (when paused), **`Sửa`** (merges into Composer via `merge_queued_prompt_into_draft`, sets model, focuses Composer), **`Xóa`**.
    - `ComposerBar` toolbar: **`Model: <label>`** toggle chip + **`/ Skill`** toggle button (disabled/muted when `!eligibility.is_editable()`).
    - `ComposerBar` actions: when `QueueWhileBusy` renders BOTH **`Xếp hàng`** (blue `#2563eb`) AND **`Dừng`** (red `#dc2626`); when `Enabled` renders **`Gửi`**.
    - `submit_prompt`: dispatches `start_session_with_model` (draft), `enqueue_prompt` (`QueueWhileBusy`), or `send_prompt_with_model` (`Enabled`) using `self.state.effective_model_for_active()`.
    - `handle_acp_event`: when `effect.dispatch_next_queued = Some((sid, q))`, resolves `workspace_path` and calls `acp.send_prompt_with_model(sid, workspace_path, q.prompt.clone(), q.model.clone())`; on `Ok(())` pre-inserts optimistic `StreamingTurn` into `self.state.streaming_turns` (zero 1-frame flicker!) and syncs chat list; on `Err(e)` calls `requeue_prompt_front` and records `session_errors`.
    - Clicking a skill in `SkillPickerPopover`: calls `self.composer.update(cx, |c, cx| c.insert_skill_command(&name, cx))`, closes picker, and calls `window.focus(&self.composer.read(cx).focus_handle().clone())`.

- [ ] **Step 1: Write failing unit tests for `composer_placeholder_for_eligibility` and updated `composer_disabled_hint` in `crates/app/src/view.rs`**

- [ ] **Step 2: Run test to verify RED failure**

Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app view::tests`
Expected: FAIL with missing helper / updated assertions.

- [ ] **Step 3: Implement Queue Strip, Model Picker, Skill Picker, background skill scan, and zero-flicker auto-dispatch in `crates/app/src/view.rs`, and remove all temporary `#[allow(dead_code)]` attributes**

- [ ] **Step 4: Verify all 4 mandatory `AGENTS.md` quality gates pass**

Run:
```bash
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo build --bin agent-desk
```
Expected: ALL 4 commands exit `0` with 0 errors and 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/composer.rs crates/app/src/state.rs crates/app/src/view.rs
git commit -m "feat(app): wire ComposerQueueStrip, Model Picker, and Skill Picker in AgentDeskView"
```

---

### Task 5: End-to-End Queue + Model Switch + Skill Integration Test & Polish

**Files:**
- Modify: `crates/app/src/state.rs` (add end-to-end integration test driving `AcpManager` + `WorkspaceState` + `discover_installed_skills`)
- Modify (only if integration tests reveal an edge case): `crates/core/src/{acp/*, skills.rs}`, `crates/app/src/{composer,state,view}.rs`

- [ ] **Step 1: Add end-to-end integration test in `crates/app/src/state.rs`**

Test `e2e_acp_model_discovery_set_model_and_queue_auto_dispatch_then_pause_on_cancel`:
- Scripted fake ACP server advertises 2 models on `session/new` (`currentModelId = "model-a"`).
- User starts draft session with `draft_selected_model = Some("model-b")` -> verifies `ModelsDiscovered` populates `available_models`, `draft_selected_model` transfers to `selected_model_by_session`, and server receives `session/set_model("model-b")` before turn 1's `session/prompt`.
- While turn 1 is active (`ComposerEligibility::QueueWhileBusy`), user enqueues turn 2 (with `model = Some("model-a")`) and turn 3 (with `model = None`).
- Turn 1 completes cleanly -> `apply_acp_event` returns `dispatch_next_queued = Some(turn 2)` -> dispatched via `acp.send_prompt_with_model` -> server receives `session/set_model("model-a")` before turn 2's `session/prompt`.
- User cancels turn 2 (`acp.cancel_session`) -> `TurnCompleted { cancelled: true }` does NOT pop turn 3 -> turn 3 stays safely queued for manual `Gửi ngay`!

- [ ] **Step 2: Run all 4 mandatory `AGENTS.md` quality gates**

Run:
```bash
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo build --bin agent-desk
```
Expected: ALL 4 commands exit `0` with 0 errors and 0 warnings.

- [ ] **Step 3: Commit**

```bash
git add crates/app/src/state.rs
git commit -m "test(app): add end-to-end ACP model switch and message queue integration test"
```
