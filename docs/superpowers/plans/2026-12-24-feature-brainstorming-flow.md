# Feature Brainstorming Flow Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add an interactive `/brainstorming`-style human-in-the-loop flow (`Brainstorm` → `Draft Spec` → `Approve Spec` → `Generate Tasks` → `Confirm`) before creating executable tasks in a Feature, while keeping `Quick Plan` and `Manual` creation modes.

**Architecture:** Reuse the existing Chat session (`brainstorm_session_id`) for multi-turn brainstorming via a thin `FeatureBrainstormLauncher` trait implemented by `ServerWorkflowRunner` in `crates/server`, and reuse `WorkflowEngine` for `Draft Spec`, `Generate Tasks`, and task execution. Persist `spec_markdown`, `spec_approved`, `brainstorm_session_id`, `spec_draft_run_id`, `spec_error`, and `spec_exported_path` inside the `Feature` record in `state.db` (`#[serde(default)]` for backwards compatibility). Phase 1 delivers `crates/core`, `crates/server`, and Desktop GPUI (`crates/app`); Phase 2 (Mobile PWA `web/`) will be planned separately after Phase 1 lands.

**Tech Stack:** Rust (Edition 2024, Cargo workspace), SQLite (`SettingsStore` JSON bucket `"feature"`), `axum` HTTP server + WS resync, GPUI (`crates/app`).

**Spec:** [2026-12-24-feature-brainstorming-flow-design.md](../specs/2026-12-24-feature-brainstorming-flow-design.md)

## Global Constraints

- **0 new dependencies:** Do not add or upgrade any Rust crate in `Cargo.toml`/`Cargo.lock` or npm package in `web/package.json`.
- **Crate boundaries:** `crates/core` must not depend on `gpui`/`axum`/`tokio`; `crates/server` must not depend on `gpui`.
- **Backwards compatibility:** Existing `Feature` and `WorkflowRun` records in `state.db` lacking the new fields must deserialize cleanly via `#[serde(default, ...)]`.
- **Read-only brainstorm:** Never write files to the workspace repo during brainstorming or spec drafting; only write `docs/superpowers/specs/YYYY-MM-DD-<slug>-design.md` when the user invokes `export_spec_to_repo`, validating the target stays inside `workspace_path/docs/superpowers/specs/`.
- **Error handling & locks:** No `.unwrap()`/`.expect()` in production code; never hold `FeatureManager::mu` or `WorkflowEngine::mu` across `AgentRuntime`, `WorkflowEngine`, `WorkflowTaskHook`, or filesystem calls.
- **External data:** Never write to `~/.agent-manager/hub.db`.
- **Verification gates (every push/PR):**
  - `cargo fmt --all -- --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo test --workspace`
  - `cargo build --bin agent-desk`

## Review Focus

- **Legacy `Feature` JSON missing all new brainstorm/spec fields** → deserializes with empty strings / `false` / `None`, and computes `Draft`/`Ready`/`Done` identically to before.
- **Editing `spec_markdown` after approval (`update_spec`)** → clears `spec_approved = false` and `spec_approved_at_ms = None` so `trigger_plan` requires re-approval unless `skip_spec_check: true`.
- **Calling `trigger_plan` on a brainstormed Feature before `spec_approved`** → returns `InvalidTransition("spec_not_approved")`; calling with `skip_spec_check: true` succeeds and builds the planning prompt from `requirement` + `note` only (ignoring unapproved `spec_markdown`).
- **Path traversal / symlink escape in `export_spec_to_repo`** → slugified filename only inside `workspace_path/docs/superpowers/specs/`, rejecting any path that escapes or contains `..` / NUL bytes.
- **Startup reconcile with an active/paused `spec_draft_run_id`** → clears `spec_draft_run_id` and records `spec_error = "Interrupted on app restart"` without touching `spec_markdown` or `brainstorm_session_id`.

---

## File Structure

- **Modify:** `crates/core/src/feature/models.rs` — add `FeatureStartMode`, new `Feature` fields, `FeatureStatus::{Brainstorming, SpecReview}`, updated `Feature::progress()`.
- **Modify:** `crates/core/src/feature/planner.rs` — add `build_brainstorm_kickoff_prompt`, `build_spec_draft_prompt`, `extract_spec_markdown`, and `build_planning_prompt_from_spec`.
- **Modify:** `crates/core/src/feature/mod.rs` — re-export new public types/helpers (`FeatureStartMode`, `FeatureBrainstormLauncher`, prompt helpers).
- **Modify:** `crates/core/src/workflow/models.rs` — add `is_feature_spec_draft: bool` on `WorkflowRun`.
- **Modify:** `crates/core/src/workflow/engine.rs` — add `is_feature_spec_draft: bool` on `StartRunInput`, propagate it to `WorkflowRun` and `WorkflowTaskHook` (`on_step_completed`, `on_step_failed`, `on_run_terminal`, `on_step_session_linked` — or a clean `is_spec_draft` parameter / helper method with default impl to avoid breaking external mocks).
- **Modify:** `crates/core/src/feature/manager.rs` — add `FeatureBrainstormLauncher`, `start_mode` on `CreateFeatureInput`, `start_brainstorm`, `draft_spec`, `update_spec`, `approve_spec`, `export_spec_to_repo`, `skip_spec_check` on `trigger_plan`, and `spec_draft_run_id` handling in hooks & `reconcile_on_startup`.
- **Modify:** `crates/server/src/workflow_bridge.rs` — implement `FeatureBrainstormLauncher` on `ServerWorkflowRunner` and register it on `FeatureManager`.
- **Modify:** `crates/server/src/feature_routes.rs` — add `/brainstorm`, `/spec/draft`, `/spec`, `/spec/approve`, `/spec/export`, accept `startMode` in `POST /api/features`, and `skipSpecCheck` in `POST /api/features/{id}/plan`.
- **Modify:** `crates/app/src/feature_state.rs` — add `start_mode` to `FeatureDraft`, `spec_editor_text`/`spec_preview_mode` state, status labels for `Brainstorming` and `SpecReview`, and pure step-indicator helpers.
- **Modify:** `crates/app/src/feature_view.rs` — add `Brainstorm / Quick Plan / Manual` segmented toggle in create form, 4-step header (`Brainstorm → Spec → Draft Tasks → Confirm`), Brainstorm/Spec/Export/Approve/Generate Tasks actions.
- **Modify:** `crates/app/src/chat_view.rs` (and wire helper from `view.rs` if needed) — compact context bar when the active chat session matches an unconfirmed Feature's `brainstorm_session_id` (`Back to Feature` + `Draft Spec`).

---

### Task 1: Core Feature Models & Status Derivation

**Files:**
- Modify: `crates/core/src/feature/models.rs`
- Modify: `crates/core/src/feature/mod.rs`

**Interfaces:**
- Produces:
  - `pub enum FeatureStartMode { Brainstorm, QuickPlan, Manual }` (`#[serde(rename_all = "snake_case")]`, `#[default] Brainstorm`) with `pub fn as_str(self) -> &'static str`
  - `Feature` fields (`#[serde(default, ...)]`):
    - `pub brainstorm_session_id: String`
    - `pub spec_markdown: String`
    - `pub spec_approved: bool`
    - `pub spec_approved_at_ms: Option<i64>` (`rename = "specApprovedAt"`, aliases `"specApprovedAtMs"`, `"spec_approved_at_ms"`)
    - `pub spec_exported_path: String`
    - `pub spec_draft_run_id: String`
    - `pub spec_error: String`
  - `FeatureStatus::{Brainstorming, SpecReview}` (`as_str()` returns `"brainstorming"` / `"spec_review"`; `is_active()` returns `true` for `Planning | WaitingConfirm | Running | Paused`, `false` for `Brainstorming | SpecReview`).

- [ ] **Step 1: Write failing unit tests in `crates/core/src/feature/models.rs`**

Add tests:
- `legacy_feature_json_without_brainstorm_fields_deserializes_cleanly` — parses minimal legacy JSON (no `brainstormSessionId`, `specMarkdown`, `specApproved`, etc.) and asserts defaults + `FeatureStatus::Draft`.
- `feature_progress_status_priority_brainstorming_and_spec_review` — verifies:
  1. `spec_draft_run_id` active (`Running`) → `FeatureStatus::Planning`
  2. unconfirmed, `tasks` empty, `plan_error` non-empty → `FeatureStatus::PlanFailed`
  3. unconfirmed, `!spec_approved`, `!spec_markdown.trim().is_empty()`, `tasks` empty → `FeatureStatus::SpecReview`
  4. unconfirmed, `!spec_approved`, `!brainstorm_session_id.trim().is_empty()`, `tasks` empty → `FeatureStatus::Brainstorming`
  5. unconfirmed, `spec_approved = true`, `tasks` empty → `FeatureStatus::Draft`
  6. unconfirmed, `tasks` non-empty (even if `brainstorm_session_id` non-empty) → `FeatureStatus::Draft`
- `feature_start_mode_serde_round_trip` — checks `"brainstorm"`, `"quick_plan"`, `"manual"`.

- [ ] **Step 2: Run unit tests to verify they fail**

Run: `cargo test -p agent-desk-core feature::models::tests`
Expected: FAIL (missing `FeatureStartMode`, `Brainstorming`, `SpecReview`, and new `Feature` fields).

- [ ] **Step 3: Implement model additions in `crates/core/src/feature/models.rs` and re-export `FeatureStartMode` from `crates/core/src/feature/mod.rs` and `crates/core/src/lib.rs`**

Update `Feature::progress()` to check `spec_draft_run_id` alongside `planning_run_id` (passed via `active_run_status`) and apply the exact priority order from spec Section 5.1.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p agent-desk-core feature::models::tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/feature/models.rs crates/core/src/feature/mod.rs crates/core/src/lib.rs
git commit -m "feat(core): add brainstorm and spec fields to feature models"
```

---

### Task 2: Brainstorm, Spec Draft & Spec-Driven Planning Prompts

**Files:**
- Modify: `crates/core/src/feature/planner.rs`
- Modify: `crates/core/src/feature/mod.rs`

**Interfaces:**
- Produces:
  - `pub fn build_brainstorm_kickoff_prompt(requirement: &str, existing_title: &str) -> String`
  - `pub fn build_spec_draft_prompt(requirement: &str, existing_title: &str, note: &str) -> String`
  - `pub fn extract_spec_markdown(raw_output: &str) -> Result<String, String>`
  - `pub fn build_planning_prompt_from_spec(requirement: &str, existing_title: &str, spec_markdown: &str, note: &str) -> String`

- [ ] **Step 1: Write failing unit tests in `crates/core/src/feature/planner.rs`**

Add tests:
- `brainstorm_kickoff_prompt_enforces_readonly_and_single_question_turn` — asserts prompt contains read-only instruction, single-question instruction, instruction NOT to emit task JSON yet, title, and requirement.
- `spec_draft_prompt_requests_concise_markdown_only` — asserts prompt includes required sections (goal/scope/approach/design/open questions), optional reviewer note, and read-only rule.
- `extract_spec_markdown_trims_and_unwraps_single_markdown_fence` — verifies plain markdown returns trimmed, single outer ` ```markdown ... ``` ` (or ` ```md `) unwraps, multiple blocks stay verbatim, and empty/whitespace returns `Err`.
- `planning_prompt_from_spec_embeds_approved_spec` — asserts `spec_markdown` is embedded and empty spec falls back to `build_planning_prompt`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p agent-desk-core feature::planner::tests`
Expected: FAIL (functions not defined).

- [ ] **Step 3: Implement the four functions in `crates/core/src/feature/planner.rs` and re-export from `crates/core/src/feature/mod.rs`**

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p agent-desk-core feature::planner::tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/feature/planner.rs crates/core/src/feature/mod.rs
git commit -m "feat(core): add brainstorm kickoff, spec draft, and spec-driven planning prompts"
```

---

### Task 3: `WorkflowRun` & `WorkflowTaskHook` Support for `is_feature_spec_draft`

**Files:**
- Modify: `crates/core/src/workflow/models.rs`
- Modify: `crates/core/src/workflow/engine.rs`

**Interfaces:**
- Produces:
  - `WorkflowRun::is_feature_spec_draft: bool` (`#[serde(default, deserialize_with = "deserialize_null_default")]`)
  - `StartRunInput::is_feature_spec_draft: bool`
  - Default-implemented methods on `WorkflowTaskHook` (so existing test mocks keep compiling untouched):
    - `fn on_spec_draft_completed(&self, feature_id: &str, run_id: &str, output_summary: &str, now_ms: i64) { let _ = (feature_id, run_id, output_summary, now_ms); }`
    - `fn on_spec_draft_failed(&self, feature_id: &str, run_id: &str, error_message: &str, now_ms: i64) { let _ = (feature_id, run_id, error_message, now_ms); }`
    - `fn on_spec_draft_terminal(&self, feature_id: &str, run_id: &str, status: WorkflowRunStatus, now_ms: i64) { let _ = (feature_id, run_id, status, now_ms); }`

- [ ] **Step 1: Write failing unit tests in `crates/core/src/workflow/engine.rs`**

Add a test `spec_draft_run_invokes_spec_draft_hook_callbacks_without_calling_task_plan_callbacks` confirming:
- Starting a run with `is_feature_spec_draft: true` persists the flag on `WorkflowRun`.
- Step completion invokes `on_spec_draft_completed` with the full output (not `on_step_completed` with `is_planning: true`).
- Step failure invokes `on_spec_draft_failed`.
- Run reaching terminal status invokes `on_spec_draft_terminal`.
- `on_step_session_linked` is NOT called for task execution when `is_feature_spec_draft: true`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p agent-desk-core workflow::engine::tests::spec_draft_run_invokes`
Expected: FAIL (missing `is_feature_spec_draft` and hook methods).

- [ ] **Step 3: Implement `is_feature_spec_draft` propagation in `workflow/models.rs` and `workflow/engine.rs`**

Ensure the hook callbacks remain strictly outside `WorkflowEngine::mu`. Keep `WorkflowRun` legacy JSON deserialization defaulting `is_feature_spec_draft` to `false`.

- [ ] **Step 4: Run workflow tests**

Run: `cargo test -p agent-desk-core workflow::`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/workflow/models.rs crates/core/src/workflow/engine.rs
git commit -m "feat(core): route feature spec draft workflow runs through task hook"
```

---

### Task 4: `FeatureManager` Brainstorm, Spec & Export Lifecycle

**Files:**
- Modify: `crates/core/src/feature/manager.rs`
- Modify: `crates/core/src/feature/mod.rs`
- Modify: `crates/core/src/lib.rs`

**Interfaces:**
- Produces:
  - `pub trait FeatureBrainstormLauncher: Send + Sync` with:
    ```rust
    fn start_brainstorm_session(
        &self,
        workspace_path: &str,
        title: &str,
        group_id: &str,
        agent_type: AgentType,
        model: &str,
        auto_approve: bool,
        prompt: &str,
        now_ms: i64,
    ) -> Result<String, String>;
    ```
  - `pub fn set_brainstorm_launcher(&self, launcher: Arc<dyn FeatureBrainstormLauncher>)` on `FeatureManager`
  - `CreateFeatureInput::start_mode: Option<FeatureStartMode>` (resolution: explicit `start_mode`; else `auto_plan == Some(true)` → `QuickPlan`; `auto_plan == Some(false)` → `Manual`; both `None` → `Brainstorm`)
  - Methods on `FeatureManager`:
    - `pub fn start_brainstorm(&self, id: &str, now_ms: i64) -> Result<FeatureView, FeatureError>`
    - `pub fn draft_spec(&self, id: &str, note: Option<&str>, now_ms: i64) -> Result<FeatureView, FeatureError>`
    - `pub fn update_spec(&self, id: &str, spec_markdown: &str, now_ms: i64) -> Result<FeatureView, FeatureError>`
    - `pub fn approve_spec(&self, id: &str, now_ms: i64) -> Result<FeatureView, FeatureError>`
    - `pub fn export_spec_to_repo(&self, id: &str, now_ms: i64) -> Result<(FeatureView, String), FeatureError>`
    - `pub fn trigger_plan_with_options(&self, id: &str, note: Option<&str>, skip_spec_check: bool, now_ms: i64) -> Result<FeatureView, FeatureError>` (existing `trigger_plan` delegates with `skip_spec_check = false`)
  - `WorkflowTaskHook` impl overrides `on_spec_draft_completed`, `on_spec_draft_failed`, `on_spec_draft_terminal`.
  - `reconcile_on_startup` also cleans up stale/paused `spec_draft_run_id` and records `spec_error = ERR_INTERRUPTED_ON_RESTART`.

- [ ] **Step 1: Write failing unit tests in `crates/core/src/feature/manager.rs`**

Add tests using a local `MockBrainstormLauncher`:
- `create_feature_defaults_to_brainstorm_mode_and_records_session`
- `create_feature_brainstorm_launch_failure_persists_feature_with_spec_error`
- `create_feature_respects_legacy_auto_plan_flags` (`Some(true)` → `QuickPlan`, `Some(false)` → `Manual`)
- `start_brainstorm_preserves_existing_spec_and_resets_approval`
- `draft_spec_run_updates_spec_markdown_and_enters_spec_review`
- `draft_spec_failure_preserves_previous_spec_markdown_and_sets_spec_error`
- `update_spec_after_approval_resets_spec_approved`
- `trigger_plan_requires_spec_approval_when_brainstorm_started_unless_skip_spec_check`
- `trigger_plan_with_skip_spec_check_ignores_unapproved_spec`
- `trigger_plan_embeds_approved_spec_markdown`
- `export_spec_to_repo_writes_under_docs_superpowers_specs_and_blocks_traversal`
- `reconcile_on_startup_clears_interrupted_spec_draft_run_id`

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p agent-desk-core feature::manager::tests`
Expected: FAIL.

- [ ] **Step 3: Implement `FeatureBrainstormLauncher` and the new `FeatureManager` methods**

Ensure:
- `resolve_run_status` checks `spec_draft_run_id` in addition to `planning_run_id` and `active_run_id`.
- `ensure_not_busy_and_reserve` rejects if `spec_draft_run_id` is active.
- `export_spec_to_repo` builds a safe ASCII slug (fallback `"feature"`), writes to `<workspace>/docs/superpowers/specs/YYYY-MM-DD-<slug>-design.md` (if `spec_exported_path` already points to a safe relative path inside `docs/superpowers/specs/`, reuse it; otherwise avoid overwriting an unrelated existing file with `-2`, `-3`, ...), canonicalizes parent dirs, and rejects any escaping path or NUL bytes.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p agent-desk-core feature::`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/feature/manager.rs crates/core/src/feature/mod.rs crates/core/src/lib.rs
git commit -m "feat(core): implement feature brainstorm, spec approval, and repo export lifecycle"
```

---

### Task 5: Server Bridge & `/api/features*` REST Endpoints

**Files:**
- Modify: `crates/server/src/workflow_bridge.rs`
- Modify: `crates/server/src/feature_routes.rs`
- Modify: `crates/server/src/lib.rs` (only where `FeatureManager` is constructed/wired, to call `set_brainstorm_launcher`)

**Interfaces:**
- Produces:
  - `impl FeatureBrainstormLauncher for ServerWorkflowRunner` (reuses `start_new_session` so session creation, `AcpBridgeSync`, model selection, and `group_id` linking match existing multi-agent workflow behavior).
  - Routes on `/api/features*`:
    - `POST /api/features` accepts optional `startMode: "brainstorm" | "quick_plan" | "manual"`.
    - `POST /api/features/{id}/brainstorm` → `200 FeatureView`
    - `POST /api/features/{id}/spec/draft` (body `{ note?: string }`) → `200 FeatureView`
    - `PATCH /api/features/{id}/spec` (body `{ specMarkdown: string }`) → `200 FeatureView`
    - `POST /api/features/{id}/spec/approve` → `200 FeatureView`
    - `POST /api/features/{id}/spec/export` → `200 { feature: FeatureView, exportedPath: string }`
    - `POST /api/features/{id}/plan` accepts optional `skipSpecCheck: bool`.

- [ ] **Step 1: Write failing integration tests in `crates/server/src/feature_routes.rs`**

Add tests exercising:
- `POST /api/features` with `startMode: "manual"`, then `PATCH /api/features/{id}/spec`, `POST /api/features/{id}/spec/approve`, and `POST /api/features/{id}/spec/export` (asserts file exists on disk under `<tmp>/docs/superpowers/specs/`).
- `POST /api/features/{id}/plan` returning conflict when `spec_not_approved` (after brainstorm session is set) and succeeding when `skipSpecCheck: true`.
- Update any existing test in `feature_routes.rs` that omitted both `startMode` and `autoPlan` expecting `QuickPlan` to pass `autoPlan: true` explicitly (or assert `Brainstorm` default).

- [ ] **Step 2: Run server feature tests to verify they fail**

Run: `cargo test -p agent-desk-server feature_routes::`
Expected: FAIL (missing routes).

- [ ] **Step 3: Implement `ServerWorkflowRunner`'s `FeatureBrainstormLauncher` and wire it + add the 5 new routes in `feature_routes.rs`**

- [ ] **Step 4: Run server tests**

Run: `cargo test -p agent-desk-server feature_routes::`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/server/src/workflow_bridge.rs crates/server/src/feature_routes.rs crates/server/src/lib.rs
git commit -m "feat(server): expose feature brainstorm and spec endpoints"
```

---

### Task 6: Desktop GPUI Feature State & View

**Files:**
- Modify: `crates/app/src/feature_state.rs`
- Modify: `crates/app/src/feature_view.rs`

**Interfaces:**
- Produces:
  - `FeatureDraft::start_mode: FeatureStartMode` (default `FeatureStartMode::Brainstorm`), passed in `build_create_input()`.
  - `FeatureState::spec_editor_text: String`, `spec_editor_feature_id: Option<String>`, `spec_preview_mode: bool`.
  - Pure helpers:
    - `feature_status_label(FeatureStatus::Brainstorming)` → `"Brainstorming"`
    - `feature_status_label(FeatureStatus::SpecReview)` → `"Spec Review"`
    - `pub fn feature_pre_confirm_step(feature: &FeatureView) -> u8` (returns `1` Brainstorm, `2` Spec, `3` Draft Tasks, `4` Confirm)
    - `pub fn active_brainstorm_feature_for_session<'a>(features: &'a [FeatureView], session_id: &str) -> Option<&'a FeatureView>` (matches unconfirmed feature whose `brainstorm_session_id == session_id`)

- [ ] **Step 1: Write failing unit tests in `crates/app/src/feature_state.rs`**

Add tests:
- `feature_draft_defaults_to_brainstorm_start_mode`
- `feature_status_labels_cover_brainstorming_and_spec_review`
- `feature_pre_confirm_step_progression`
- `active_brainstorm_feature_for_session_matches_only_unconfirmed_features`

- [ ] **Step 2: Run unit tests to verify they fail**

Run: `cargo test -p agent-desk-app feature_state::`
Expected: FAIL.

- [ ] **Step 3: Implement state additions in `feature_state.rs` and UI controls in `feature_view.rs`**

In `feature_view.rs`:
- Create form: segmented toggle `Brainstorm` / `Quick Plan` / `Manual`.
- Pre-confirm detail header: compact 4-step indicator (`1. Brainstorm` → `2. Spec` → `3. Draft Tasks` → `4. Confirm`).
- Brainstorm phase controls: **Open Brainstorm Chat** (switches active session to `brainstorm_session_id`), **Draft Spec**, and secondary **Skip to Quick Plan**.
- Spec phase controls: Markdown Preview / Edit toggle + Save, **Approve Spec**, **Open Brainstorm Chat**, **Export to repo** (showing `spec_exported_path` when present), and `spec_error` banner if non-empty.
- When `spec_approved`: badge `Spec Approved` + primary **Generate Tasks** button.

- [ ] **Step 4: Run app tests**

Run: `cargo test -p agent-desk-app feature_state::`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/feature_state.rs crates/app/src/feature_view.rs
git commit -m "feat(app): add brainstorm and spec review flow to Features view"
```

---

### Task 7: Desktop GPUI Chat Context Bar & Full Verification Gate

**Files:**
- Modify: `crates/app/src/chat_view.rs`
- Modify: `crates/app/src/view.rs` (only if wiring helper callbacks between `chat_view` and `feature_manager`)

**Interfaces:**
- Consumes: `active_brainstorm_feature_for_session` from Task 6.

- [ ] **Step 1: Add the slim brainstorm context bar at the top of `chat_view.rs`**

Render only when `active_brainstorm_feature_for_session(&self.feature_state.features, &active_session_id)` returns `Some(feature)`:
- Feature title + status badge (`Brainstorming` / `Spec Review` / `Planning`)
- **Back to Feature** button (selects that feature and switches to Features view)
- **Draft Spec** button (triggers `feature_manager.draft_spec(...)`, disabled while a planning/spec run is active)

- [ ] **Step 2: Run full verification gates**

Run:
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --bin agent-desk
```
Expected: 0 errors, 0 warnings, all tests green.

- [ ] **Step 3: Commit**

```bash
git add crates/app/src/chat_view.rs crates/app/src/view.rs
git commit -m "feat(app): show brainstorm context bar in linked feature chat sessions"
```

---

## Follow-Up (Phase 2 — separate plan)

After Phase 1 is verified and merged, draft a focused plan for Mobile PWA (`web/`): status badges for `brainstorming` / `spec_review`, `startMode` toggle in the create form, **Open Brainstorm Chat**, spec preview/edit/approve/export, and context bar in Mobile Chat.
