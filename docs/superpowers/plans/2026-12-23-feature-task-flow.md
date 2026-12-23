# Feature → Tasks Flow (Nhịp 1: Core + Server + Desktop GPUI) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add a `Feature → Tasks` (Kanban + Spec-Driven) workflow where a coding agent analyzes a requirement into `Draft` tasks, the user edits/confirms them, executes either the whole Feature (`auto` or `confirm` between tasks) or a single Task via `WorkflowEngine`, and tracks which Feature and Task are currently running with live completion progress.

**Architecture:** Build a focused `crates/core/src/feature/` module persisted in `state.db` (`SettingsStore`), widen `WorkflowEngine` with `feature_id`/`step.task_id`, multi-agent dispatch, and a lock-free `WorkflowTaskHook`, wire `Arc<FeatureManager>` into `EmbeddedServerHandle` + `/api/features*` REST endpoints + WS/Push, and add a pure `feature_state.rs` + GPUI `feature_view.rs` screen reachable from the top-bar Tools dropdown and Spotlight.

**Tech Stack:** Rust Edition `2024`, `rusqlite` (`state.db`), `serde`/`serde_json`, `axum`/`tokio` (`crates/server`), `gpui 0.2.2` (`crates/app`).

**Spec:** [docs/superpowers/specs/2026-12-23-feature-task-flow-design.md](../specs/2026-12-23-feature-task-flow-design.md)

*(Scope note: This plan delivers **Nhịp 1** — Core, Server API/WS/Push, and Desktop GPUI. **Nhịp 2** — Mobile PWA `web/src/components/FeaturesView.tsx` — will be planned separately once Nhịp 1 merges.)*

## Global Constraints

- **0 new external dependencies:** Do not add or upgrade crates in `Cargo.toml` / `Cargo.lock` or packages in `web/package.json`.
- **Dependency boundaries (`AGENTS.md`):** `crates/core` must not depend on `gpui`, `axum`, or `tokio`; `crates/server` must not depend on `gpui`.
- **Read-only external data:** Never write to `~/.agent-manager/hub.db`; persist all `Feature` / `FeatureTask` records in `~/.agent-desk/state.db`.
- **Single execution engine:** All Feature planning and task execution runs through `WorkflowEngine` (never create a second runner).
- **Lock discipline:** Never hold `WorkflowEngine::mu` when calling `WorkflowTaskHook`, `WorkflowSessionRunner`, or `WorkflowNotifier`.
- **Error safety & IME:** No `.unwrap()` / `.expect()` in production code; use saturating arithmetic; preserve Vietnamese IME input handling in GPUI.
- **Verification gates (0 error, 0 warning):**
  - `cargo fmt --all -- --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo test --workspace`
  - `cargo build --bin agent-desk`

## Review Focus

1. **Malformed or multi-block LLM planning output:** Output with an example JSON block at the top, a final real JSON block, or non-JSON prose must parse the final valid task list, and unparseable output must preserve existing `Draft` tasks and set `plan_error`. (Pinned in Task 2.)
2. **Re-entrant deadlock via `WorkflowTaskHook`:** Calling back into `FeatureManager` or `WorkflowEngine` from `on_update_task_status` / `on_step_*` / `on_run_terminal` must run outside `WorkflowEngine::mu`. (Pinned in Task 4.)
3. **Cancelling a running Feature or Task:** Cancelling a run while a task is `Doing` must return that task to `Todo` (not `Failed`) and clear `active_run_id`, whereas an execution error must mark it `Failed` with `last_error`. (Pinned in Task 3 & Task 4.)
4. **App restart mid-run:** `reconcile_on_startup()` must leave a paused execution `active_run_id` intact for Resume, clear terminal/dangling `active_run_id` while lowering stuck `Doing` tasks to `Failed("Interrupted on app restart")`, and clear interrupted `planning_run_id` with `plan_error`. (Pinned in Task 3.)
5. **Running a Feature with an unreviewed `Review` task ahead in queue:** `run_feature` must reject with `InvalidTransition` / `Conflict` reminding the user to confirm or close the `Review` task instead of silently skipping it. (Pinned in Task 3.)

---

## File Structure

- **Modify:** `crates/core/src/workflow/models.rs` — add `failed` to `VALID_WORKFLOW_TASK_STATUSES`, add `task_id` on `WorkflowStepSpec`, `feature_id` / `is_feature_planning` on `WorkflowRun`, allow non-Antigravity agents in step validation.
- **Modify:** `crates/core/src/workflow/engine.rs` — add `feature_id`/`is_feature_planning` to `StartRunInput`, add `WorkflowTaskHook` trait + `AdvanceOutcome::ApplyTaskStatus` + lock-free effect dispatch, remove Antigravity-only guard.
- **Modify:** `crates/core/src/workflow/controls.rs` — emit `on_run_terminal` / `on_step_started` hook effects on cancel/resume/checkpoint-retry outside lock.
- **Create:** `crates/core/src/feature/mod.rs` — re-exports + `FeatureError`.
- **Create:** `crates/core/src/feature/models.rs` — `Feature`, `FeatureTask`, `FeatureProgress`, `FeatureView`, `FeatureStatus`, `FeatureTaskStatus`, `FeatureAdvanceMode`, ID helpers, status derivation.
- **Create:** `crates/core/src/feature/store.rs` — `SettingsStore` CRUD for bucket `"feature"`, sorting.
- **Create:** `crates/core/src/feature/planner.rs` — read-only planning prompt builder + resilient JSON task parser.
- **Create:** `crates/core/src/feature/compiler.rs` — compile Feature (`auto`/`confirm`) or single Task into `StartRunInput` + contextual task prompt builder.
- **Create:** `crates/core/src/feature/manager.rs` — `FeatureManager`, CRUD, confirm, plan trigger, run trigger, `WorkflowTaskHook` impl, `reconcile_on_startup`.
- **Modify:** `crates/core/src/lib.rs` — `pub mod feature;`.
- **Modify:** `crates/server/src/workflow_bridge.rs` — unlock multi-agent dispatch (`start_session_for_agent` / `send_prompt_for_agent`), route push alert URLs to `/#/features?feature=<id>` when `run.feature_id` is non-empty.
- **Create:** `crates/server/src/feature_routes.rs` — all `/api/features*` handlers + `FeatureError -> ApiError` mapping.
- **Modify:** `crates/server/src/routes.rs` — mount `/api/features*` routes, add `feature_manager: Option<Arc<FeatureManager>>` to `AppServerState`, add `features: Vec<FeatureView>` to `GET /api/state`.
- **Modify:** `crates/server/src/runtime.rs` — instantiate `Arc<FeatureManager>`, attach as `WorkflowTaskHook` to `WorkflowEngine`, call `reconcile_on_startup()`, expose `EmbeddedServerHandle::feature_manager()`.
- **Modify:** `crates/server/src/lib.rs` — register `mod feature_routes;` and re-export if needed.
- **Create:** `crates/app/src/feature_state.rs` — pure `FeatureUiState`, filters, active banner projection, drafts, pure unit tests.
- **Create:** `crates/app/src/feature_view.rs` — GPUI rendering for Features screen (Active Banner, toolbar, master–detail list, draft editor, inline confirm card).
- **Modify:** `crates/app/src/state.rs` — `ChatViewMode::Features`, `open_features(...)`, `features: Vec<FeatureView>` snapshot field, Spotlight entries for Features.
- **Modify:** `crates/app/src/top_bar.rs` — expand `ToolMenuItem` array from 3 to 4 with `ToolMenuId::Features` + badge/status dot.
- **Modify:** `crates/app/src/view.rs` — wire `feature_state`, `feature_view`, HTTP/handle calls to `FeatureManager` & `WorkflowEngine`, `ChatViewMode::Features` dispatch.
- **Modify:** `crates/app/src/main.rs` — declare `mod feature_state; mod feature_view;`.

---

### Task 1: Core Feature Models & State Store

**Files:**
- Create: `crates/core/src/feature/mod.rs`
- Create: `crates/core/src/feature/models.rs`
- Create: `crates/core/src/feature/store.rs`
- Modify: `crates/core/src/lib.rs`

**Interfaces:**
- Consumes: `crate::models::{AgentType, CoreError}`, `crate::settings_store::SettingsStore`, `crate::workflow::{WorkflowError, WorkflowRunStatus}`.
- Produces:
  - `FeatureError` (`NotFound`, `InvalidInput`, `Conflict`, `InvalidTransition`, `Workflow(WorkflowError)`, `Storage(CoreError)`).
  - `FeatureAdvanceMode::{Auto, Confirm}` (default `Confirm`).
  - `FeatureTaskStatus::{Draft, Todo, Reopen, Doing, Review, Done, Failed}`.
  - `FeatureStatus::{Planning, PlanFailed, Draft, WaitingConfirm, Running, Paused, Done, Ready}`.
  - `FeatureTask`, `Feature`, `FeatureProgress`, `FeatureView`.
  - `Feature::progress(&self, active_run_status: Option<WorkflowRunStatus>) -> FeatureProgress`.
  - `Feature::into_view(self, active_run_status: Option<WorkflowRunStatus>) -> FeatureView`.
  - `store::{list_features, get_feature, upsert_feature, delete_feature}` using bucket `"feature"`.

- [ ] **Step 1: Write failing unit tests for models, status/progress derivation, and store CRUD**

In `crates/core/src/feature/models.rs` and `crates/core/src/feature/store.rs` `#[cfg(test)]`:
- `progress_derives_all_feature_statuses`: assert `Planning` when `planning_run_id` active, `PlanFailed` when unconfirmed + empty tasks + `plan_error`, `Draft` when `!confirmed`, `WaitingConfirm` when `WaitingCheckpoint` or task in `Review` with no `Doing`, `Running` when `Running` or task `Doing`, `Paused` when `Paused` or has `Failed` task without active run, `Done` when confirmed + all tasks `Done`, `Ready` otherwise.
- `progress_picks_current_task_and_percent`: 2 of 5 `Done`, 1 `Doing` → `percent == 40`, `current_task_id` points to `Doing` task (fallback priority: `Doing` → `Review` → `Failed`).
- `normalize_orders_keeps_contiguous_indices`: after reordering/removal, `task.order == idx`.
- `store_crud_and_active_first_sort`: save 3 features in temp `SettingsStore`, verify `list_features` sorts active (`Running`/`WaitingConfirm`) before `Draft`/`Done`, then `updated_at_ms DESC, id ASC`; delete removes cleanly.

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test -p agent-desk-core feature::`
Expected: FAIL (module `feature` not defined).

- [ ] **Step 3: Implement `mod.rs`, `models.rs`, `store.rs`, and export `pub mod feature;` in `crates/core/src/lib.rs`**

Use `#[serde(rename_all = "camelCase", default)]` for structs and `#[serde(rename_all = "snake_case")]` for enums. IDs use `feat-<now_ms_hex>-<seq>` and `ftask-<now_ms_hex>-<seq>` with `AtomicU64`. Enforce `MAX_FEATURE_TITLE_CHARS = 160` and `MAX_TASK_TITLE_CHARS = 160`.

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test -p agent-desk-core feature::`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/lib.rs crates/core/src/feature/
git commit -m "feat(core): add feature and task domain models and state store"
```

---

### Task 2: Planning Prompt Builder & Resilient JSON Parser

**Files:**
- Create: `crates/core/src/feature/planner.rs`
- Modify: `crates/core/src/feature/mod.rs`

**Interfaces:**
- Consumes: `FeatureTask`, `FeatureTaskStatus`, `new_task_id`, `MAX_FEATURE_TITLE_CHARS`, `MAX_TASK_TITLE_CHARS`.
- Produces:
  - `pub struct PlannedFeatureDraft { pub title: Option<String>, pub tasks: Vec<PlannedTaskDraft> }`
  - `pub struct PlannedTaskDraft { pub title: String, pub description: String, pub acceptance_criteria: Vec<String> }`
  - `pub fn build_planning_prompt(requirement: &str, existing_title: &str, note: &str) -> String`
  - `pub fn parse_planned_tasks(raw_output: &str) -> Result<PlannedFeatureDraft, String>`
  - `pub const MAX_PLANNED_TASKS: usize = 30;`

- [ ] **Step 1: Write failing tests for prompt builder and parser variants**

In `crates/core/src/feature/planner.rs` `#[cfg(test)]`:
- `planning_prompt_forbids_edits_and_includes_note`: output contains read-only instruction, requirement, optional reviewer note, and fenced JSON schema.
- `parse_prefers_last_json_fence_over_earlier_example`: two ` ```json ` blocks → parses the **last** valid one.
- `parse_accepts_bare_array_and_plain_fence`: handles `[ { "title": ... } ]` inside ` ``` ` without `json` tag.
- `parse_skips_items_without_title_and_caps_at_30`: drops blank-title entries, trims whitespace, caps length at `MAX_PLANNED_TASKS`.
- `parse_falls_back_to_trailing_raw_json_object`: extracts final `{ "title": ..., "tasks": [...] }` when fences are omitted.
- `parse_rejects_prose_without_valid_tasks`: returns `Err(...)`.

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test -p agent-desk-core feature::planner`
Expected: FAIL.

- [ ] **Step 3: Implement `planner.rs` (pure Rust, zero regex crate)**

Implement fence scanner iterating backwards, fallback scanner matching balanced `{...}` / `[...]`, normalization of `title`/`description`/`acceptanceCriteria`, and strict `MAX_PLANNED_TASKS` cap.

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test -p agent-desk-core feature::planner`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/feature/planner.rs crates/core/src/feature/mod.rs
git commit -m "feat(core): add feature planning prompt builder and resilient JSON parser"
```

---

### Task 3: Workflow Engine Extensions (Multi-Agent, `task_id`, `feature_id`, `WorkflowTaskHook`)

**Files:**
- Modify: `crates/core/src/workflow/models.rs`
- Modify: `crates/core/src/workflow/engine.rs`
- Modify: `crates/core/src/workflow/controls.rs`

**Interfaces:**
- Produces:
  - `VALID_WORKFLOW_TASK_STATUSES: [&str; 6] = ["todo", "reopen", "doing", "review", "done", "failed"]`
  - `WorkflowStepSpec.task_id: String`
  - `WorkflowRun.feature_id: String`, `WorkflowRun.is_feature_planning: bool`
  - `StartRunInput.feature_id: String`, `StartRunInput.is_feature_planning: bool`
  - `pub trait WorkflowTaskHook: Send + Sync` with:
    - `on_update_task_status(&self, feature_id: &str, task_id: &str, target_status: &str, run_id: &str, now_ms: i64) -> Result<bool, WorkflowError>`
    - `on_step_started(&self, feature_id: &str, task_id: &str, run_id: &str, now_ms: i64)`
    - `on_step_session_linked(&self, feature_id: &str, task_id: &str, run_id: &str, is_planning: bool, session_id: &str, now_ms: i64)`
    - `on_step_completed(&self, feature_id: &str, task_id: &str, run_id: &str, is_planning: bool, output_summary: &str, now_ms: i64)`
    - `on_step_failed(&self, feature_id: &str, task_id: &str, run_id: &str, is_planning: bool, error_message: &str, now_ms: i64)`
    - `on_run_terminal(&self, feature_id: &str, run_id: &str, is_planning: bool, status: WorkflowRunStatus, now_ms: i64)`
  - `WorkflowEngine::set_task_hook(&self, hook: Arc<dyn WorkflowTaskHook>)` (stored in `RwLock<Option<Arc<dyn WorkflowTaskHook>>>` so `WorkflowEngine` and `FeatureManager` can wire their mutual `Arc` references cleanly without circular constructor args).

- [ ] **Step 1: Write failing unit tests in `crates/core/src/workflow/engine.rs`**

- `update_task_status_invokes_hook_outside_mu_and_marks_completed_when_true`: hook tries `engine.list_runs()` (acquires `mu`) inside `on_update_task_status` returning `Ok(true)` → step becomes `Completed` with no deadlock.
- `update_task_status_skips_when_hook_returns_false_or_unset`: preserves legacy `"No linked Task"` `Skipped` behavior.
- `workflow_engine_dispatches_non_antigravity_agent`: step with `AgentType::Codex` / `OpenCode` passes validation and reaches `runner.start_new_session`.
- `workflow_cancel_emits_on_run_terminal_cancelled_outside_lock`: hook receives `WorkflowRunStatus::Cancelled` after lock release.

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test -p agent-desk-core workflow::engine::tests::update_task_status`
Expected: FAIL.

- [ ] **Step 3: Implement model fields, `WorkflowTaskHook`, `AdvanceOutcome::ApplyTaskStatus`, lock-free effect emissions, and remove Antigravity-only guard**

Keep `UpdateTaskStatus` in `advance_run_locked_with_cache` returning `AdvanceOutcome::ApplyTaskStatus { run_id, step_index, feature_id, task_id, target_status }`. Outer advance loop drops `mu`, calls `hook.on_update_task_status(...)`, re-acquires `mu`, marks step `Completed` on `Ok(true)` or `Skipped(NOTE_NO_LINKED_TASK)` on `Ok(false)` / no hook, and continues. Emit `on_step_started`, `on_step_session_linked`, `on_step_completed`, `on_step_failed`, `on_run_terminal` outside `mu` alongside `WorkflowNotifier`.

- [ ] **Step 4: Run workflow test suite**

Run: `cargo test -p agent-desk-core workflow::`
Expected: PASS (all existing + new tests green).

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/workflow/
git commit -m "feat(core): add WorkflowTaskHook, task_id/feature_id fields, and multi-agent dispatch"
```

---

### Task 4: Compiler & `FeatureManager` (Lifecycle, Hook Sync, Reconcile)

**Files:**
- Create: `crates/core/src/feature/compiler.rs`
- Create: `crates/core/src/feature/manager.rs`
- Modify: `crates/core/src/feature/mod.rs`

**Interfaces:**
- Consumes: `WorkflowEngine`, `WorkflowTaskHook`, `StartRunInput`, `WorkflowStepSpec`, `SettingsStore`, `planner`, `store`, `models`.
- Produces:
  - `compiler::{build_task_prompt, compile_feature_run, compile_single_task_run}`
  - `FeatureManager` with:
    - `new(settings_store: Arc<SettingsStore>, workflow_engine: Arc<WorkflowEngine>, on_change: Option<Arc<dyn Fn() + Send + Sync>>) -> Arc<Self>`
    - `list_views(&self, project_filter: Option<&str>) -> Result<Vec<FeatureView>, FeatureError>`
    - `get_view(&self, id: &str) -> Result<FeatureView, FeatureError>`
    - `create_feature(&self, input: CreateFeatureInput, now_ms: i64) -> Result<FeatureView, FeatureError>`
    - `update_feature(&self, id: &str, input: UpdateFeatureInput, now_ms: i64) -> Result<FeatureView, FeatureError>`
    - `delete_feature(&self, id: &str, now_ms: i64) -> Result<(), FeatureError>`
    - `trigger_plan(&self, id: &str, note: Option<&str>, now_ms: i64) -> Result<FeatureView, FeatureError>`
    - `confirm_feature(&self, id: &str, now_ms: i64) -> Result<FeatureView, FeatureError>`
    - `add_task(&self, feature_id: &str, input: CreateTaskInput, now_ms: i64) -> Result<FeatureView, FeatureError>`
    - `update_task(&self, feature_id: &str, task_id: &str, input: UpdateTaskInput, now_ms: i64) -> Result<FeatureView, FeatureError>`
    - `delete_task(&self, feature_id: &str, task_id: &str, now_ms: i64) -> Result<FeatureView, FeatureError>`
    - `reorder_tasks(&self, feature_id: &str, task_ids: &[String], now_ms: i64) -> Result<FeatureView, FeatureError>`
    - `run_feature(&self, feature_id: &str, advance_mode_override: Option<FeatureAdvanceMode>, start_from_task_id: Option<&str>, now_ms: i64) -> Result<FeatureView, FeatureError>`
    - `run_task(&self, feature_id: &str, task_id: &str, advance_mode_override: Option<FeatureAdvanceMode>, now_ms: i64) -> Result<FeatureView, FeatureError>`
    - `reconcile_on_startup(&self, now_ms: i64)`
  - `impl WorkflowTaskHook for FeatureManager`

- [ ] **Step 1: Write failing tests for compiler and `FeatureManager`**

- `compile_feature_auto_mode`: generates `[Update(doing), AgentPrompt, Update(done)]` per pending task with NO `Checkpoint`.
- `compile_feature_confirm_mode`: generates `[Update(doing), AgentPrompt, Update(review), Checkpoint, Update(done)]` per pending task.
- `compile_single_task_respects_advance_mode`: compiles exactly 1 task.
- `run_feature_rejects_unreviewed_review_task`: returns `Conflict` when a task is in `Review`.
- `planning_reanalyze_keeps_old_draft_on_parse_failure`: failed parse sets `plan_error` without wiping existing `Draft` tasks; successful parse replaces them.
- `confirm_moves_draft_to_todo_and_enables_run`: `confirmed == true`, all `Draft` → `Todo`.
- `cancel_run_resets_doing_task_to_todo`: `on_run_terminal(Cancelled)` moves `Doing` → `Todo` and clears `active_run_id`.
- `reconcile_on_startup_handles_paused_terminal_and_planning`: paused execution run stays attached; terminal/missing clears `active_run_id` and marks `Doing` → `Failed("Interrupted on app restart")`; interrupted planning run clears `planning_run_id` and sets `plan_error`.
- `delete_feature_blocks_when_busy_and_keeps_sessions_when_idle`.

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test -p agent-desk-core feature::compiler feature::manager`
Expected: FAIL.

- [ ] **Step 3: Implement `compiler.rs` and `manager.rs`**

Wire `metadata::create_group` optionally when starting the first execution run if `group_id` is empty. Keep `FeatureManager`'s own `Mutex<()>` strictly for short `state.db` read-modify-write transactions and **never** hold it while calling `workflow_engine` or `on_change`.

- [ ] **Step 4: Run tests to verify pass**

Run: `cargo test -p agent-desk-core feature::`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/feature/compiler.rs crates/core/src/feature/manager.rs crates/core/src/feature/mod.rs
git commit -m "feat(core): add feature compiler, manager, hook sync, and startup reconcile"
```

---

### Task 5: Server Multi-Agent Bridge, `/api/features*` Routes & State Snapshot

**Files:**
- Modify: `crates/server/src/workflow_bridge.rs`
- Create: `crates/server/src/feature_routes.rs`
- Modify: `crates/server/src/routes.rs`
- Modify: `crates/server/src/runtime.rs`
- Modify: `crates/server/src/lib.rs`

**Interfaces:**
- Consumes: `agent_desk_core::feature::{FeatureManager, FeatureView, FeatureError, ...}`.
- Produces:
  - `EmbeddedServerHandle::feature_manager(&self) -> Arc<FeatureManager>`
  - `AppServerState.feature_manager: Option<Arc<FeatureManager>>`
  - `GET /api/state` includes `features: Vec<FeatureView>`
  - REST routes:
    - `GET/POST /api/features`
    - `GET/PATCH/DELETE /api/features/{id}`
    - `POST /api/features/{id}/plan`
    - `POST /api/features/{id}/confirm`
    - `POST /api/features/{id}/tasks`
    - `PATCH/DELETE /api/features/{id}/tasks/{taskId}`
    - `POST /api/features/{id}/tasks/reorder`
    - `POST /api/features/{id}/run`
    - `POST /api/features/{id}/tasks/{taskId}/run`
    - `POST /api/features/{id}/pause`, `/resume`, `/cancel`, `/checkpoint`
  - Workflow push alert URLs route to `/#/features?feature=<id>` when `run.feature_id` is non-empty.

- [ ] **Step 1: Write failing tests in `crates/server/src/feature_routes.rs` and `workflow_bridge.rs`**

- `feature_crud_plan_confirm_run_endpoints`: test create (`autoPlan: false`), add/reorder/update tasks, confirm, delete blocked while busy, error code mapping (`404`/`400`/`409`).
- `api_state_includes_features_list`: verify `GET /api/state` JSON contains `"features": [...]`.
- `workflow_push_url_targets_feature_when_linked`: alert for run with `feature_id = "feat-1"` uses `/#/features?feature=feat-1`.
- `server_workflow_runner_rejects_disabled_agent_and_routes_enabled_agent`.

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test -p agent-desk-server feature_routes`
Expected: FAIL.

- [ ] **Step 3: Implement multi-agent `workflow_bridge.rs`, `feature_routes.rs`, and wire `FeatureManager` into `routes.rs` / `runtime.rs` / `lib.rs`**

In `runtime.rs`, construct `FeatureManager` after `workflow_engine`, call `workflow_engine.set_task_hook(Arc::clone(&feature_manager))`, call `workflow_engine.reconcile_on_startup()` followed by `feature_manager.reconcile_on_startup(now_epoch_ms())`, and store in `EmbeddedServerHandle` + `AppServerState`.

- [ ] **Step 4: Run server tests**

Run: `cargo test -p agent-desk-server`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/server/src/
git commit -m "feat(server): expose /api/features endpoints and multi-agent workflow bridge"
```

---

### Task 6: Desktop GPUI Pure State, Top Bar Badge & Features Screen

**Files:**
- Create: `crates/app/src/feature_state.rs`
- Create: `crates/app/src/feature_view.rs`
- Modify: `crates/app/src/main.rs`
- Modify: `crates/app/src/state.rs`
- Modify: `crates/app/src/top_bar.rs`
- Modify: `crates/app/src/view.rs`

**Interfaces:**
- Consumes: `agent_desk_core::feature::{FeatureView, FeatureStatus, FeatureTaskStatus, FeatureAdvanceMode, FeatureManager}`, `ThemeTokens`, `ui_kit`.
- Produces:
  - `ChatViewMode::Features`, `ToolMenuId::Features` (Tools dropdown now has 4 items)
  - `FeatureUiState` (filters, selection, active banner projection, new-feature draft, task edit draft, checkpoint note draft)
  - `render_features_view` in `feature_view.rs`
  - Spotlight action & search items for Features

- [ ] **Step 1: Write failing unit tests in `crates/app/src/feature_state.rs` and `crates/app/src/top_bar.rs`**

- `active_banner_surfaces_running_and_waiting_features`: returns active features with running task title, progress `done/total`, and `percent`.
- `filters_by_project_and_status`: `Active`, `Draft`, `Done`, `All` filter accurately.
- `top_bar_includes_features_tool_with_active_count_and_amber_dot`: `items.len() == 4`, `Features` dot is `Amber` when any feature is `WaitingConfirm`, `Positive` when `Running`.
- `draft_reorder_and_validation_helpers`: move up/down swaps order cleanly, blank title rejected.

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test -p agent-desk-app feature_state top_bar`
Expected: FAIL.

- [ ] **Step 3: Implement `feature_state.rs`, `feature_view.rs`, and wire `main.rs`, `state.rs`, `top_bar.rs`, `view.rs`**

Screen layout inside Column 3:
1. **Active Banner** (shown when any feature is `Running`, `WaitingConfirm`, or `Paused`): Feature title • Running Task • `done/total (%)` • quick `Confirm` / `Open Chat` / `Pause`.
2. **Toolbar**: Project filter, Status filter, `+ New Feature`.
3. **Master–Detail 2-column**: Feature list cards (left) + Selected Feature detail (right) with Requirement section, `Auto` / `Confirm` toggle, agent/model selector, `Auto-Approve`, `Confirm Plan` / `Run Feature` / `Pause` / `Resume` / `Cancel`, Task list (inline draft editor before confirm; Run/Open Chat/status menu after confirm), and Inline Confirm Card when a task is in `Review`.
4. Show offline banner if `server_handle` is `None` (same pattern as Workflows).

- [ ] **Step 4: Run all verification gates from `AGENTS.md`**

Run:
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --bin agent-desk
```
Expected: All 4 pass with 0 errors and 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/
git commit -m "feat(app): add Features screen, active progress banner, and top bar entry"
```

---

## Self-Review Check

- **Spec coverage:** Core models & store (Task 1), planning prompt & resilient JSON parser (Task 2), `WorkflowEngine` multi-agent + `task_id`/`feature_id` + `WorkflowTaskHook` (Task 3), compiler + `FeatureManager` + cancel/reconcile (Task 4), server `/api/features*` + `/api/state` + multi-agent bridge + push URLs (Task 5), Desktop GPUI screen + active banner + top bar + Spotlight (Task 6). Nhịp 2 (Mobile PWA) explicitly called out as a follow-up plan.
- **Type consistency:** `FeatureAdvanceMode`, `FeatureTaskStatus`, `FeatureStatus`, `FeatureView`, `FeatureManager`, `WorkflowTaskHook`, `ChatViewMode::Features`, `ToolMenuId::Features` match verbatim across Tasks 1–6.
- **Review Focus:** All 5 failure modes have explicit failing tests assigned to Tasks 2, 3, and 4.
