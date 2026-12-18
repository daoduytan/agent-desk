# Stage 2E-2 Design Spec: Workflows Attachments & Composer Combo

- **Date:** 2026-12-18
- **Status:** Completed (Implemented 2026-12-18)
- **Branch:** `feat/stage2e2-workflows-attachments`
- **Previous Stage:** [Stage 2E-1: Prompt Attachments & `@` Workspace Mentions](./2026-12-17-stage2e1-prompt-attachments-and-mentions-design.md)
- **Goal:** Deliver full parity for `upload` (`image` / `file`) and `workspace` (`@`) attachments across Workflows (`Core` + `Server` + `Desktop GPUI` + `Mobile PWA`), lift the Stage 2E-1 mutual exclusion between Composer attachments and attached workflows (`WorkflowAttachBar` / `WorkflowAttachDraft`), and preserve `Automation` at `attachmentMode = "none"`.

---

## 1. Scope & Architecture Boundaries

### 1.1 In Scope (Full Stage 2E-2 Parity)

1. **Core (`crates/core`):**
   - Full validation, normalization, persistence binding (`workflow_run_id`), dispatch, message-history recording, and symmetric orphan-free cleanup for `PromptAttachment` across `WorkflowTemplate`, `WorkflowRun`, `WorkflowStepSpec`, `WorkflowStepRun`, and `AcpManager`.
   - Remove the temporary Stage 2E-1 `reject_non_antigravity` restriction that blocked attachment-only `AgentPrompt` steps.
   - Lift `workflow_run_id` cleanup blindness in `metadata::delete_session` and implement `delete_unbound_workflow_attachments` so session deletion and workflow completion/cancellation/deletion are leak-free in either order.
2. **Server (`crates/server`):**
   - Extend `ServerWorkflowRunner` (`workflow_bridge.rs`) to validate/normalize step attachments and pass attachments + `workflow_run_id` through to `AcpBridgeSync` / `AcpManager`.
   - Protect in-flight workflow run `upload` IDs in HTTP handlers (`start_workflow_run_handler`, `update_workflow_run_steps_handler`) against the 6-hour orphan draft sweeper.
   - Align `WorkflowError` HTTP & Automation error mappings for `Forbidden` (`403`) and `TooLarge` (`413`).
3. **Desktop GPUI (`crates/app`):**
   - Lift Composer vs `WorkflowAttachDraft` mutual exclusion (`attachment_state.rs`, `view.rs`, `workflow_state.rs`).
   - Add step-level attachment strip, file/image picker, clipboard paste, drag-and-drop, and `@` workspace mention popup inside `render_workflow_step_editor_section` (`TemplateEditor`, `RunLauncher`, `RunEditor`, `Attach` custom steps).
   - Render `step.attachments` chips and image thumbnails (clickable for existing `open_image_lightbox`) in Run Detail step cards (`workflow_view.rs`).
   - Include unsaved workflow modal/attach draft upload IDs in `sync_protected_attachment_ids` and clean up newly created draft uploads on remove/cancel/close.
4. **Mobile PWA (`web/`):**
   - Lift Composer vs `attachDraft` mutual exclusion in `web/src/lib/workflows.ts` and `SessionDetail.tsx`.
   - Add step-level attachment strip + `@` mention + upload controls across `WorkflowTemplateSheet.tsx`, `WorkflowRunSheet.tsx`, `WorkflowAttachBar.tsx`, and `WorkflowsView.tsx` (Run Detail tail editor + timeline cards with Lightbox).

### 1.2 Explicit Non-Goals (Preserved Boundaries)

- **Automation (`automation`):** `AutomationJobSheet.tsx` and `crates/core/src/automation/*` stay `attachmentMode = "none"` in Stage 2E-2. Only exhaustive error-match updates for new `WorkflowError` variants touch `automation/engine.rs` and `server/automation_bridge.rs`.
- **Reusable Templates never persist uploads:** `WorkflowTemplate` (and `TemplateInput`) ONLY persist `kind == "workspace"` (`@`) attachments. Saving/converting Composer steps to a template strips `upload` items cleanly with a non-blocking notice; Backend rejects any `upload` item sent in template creation/update payloads.
- **No dependency boundary changes:** `crates/core` MUST NOT depend on `gpui` or `axum`/`tokio`; `crates/server` MUST NOT depend on `gpui`. Zero new Cargo crates or npm packages.
- **Reference repo isolation:** `../agent-manager` and `~/.agent-manager/` are strictly read-only reference material.

---

## 2. Core Design (`crates/core`)

### 2.1 Error Model & Mappings

Extend `WorkflowError` in `crates/core/src/workflow/mod.rs` with two variants mirroring `AttachmentError`:

- `Forbidden { code: &'static str, message: String }`
- `TooLarge { code: &'static str, message: String }`

Update `WorkflowError::code()`, `Display`, and all exhaustive match arms across the workspace:

- Helper `pub(crate) fn map_attachment_error_to_workflow(err: AttachmentError) -> WorkflowError`:
  - `AttachmentError::NotFound { code, message }` -> `WorkflowError::NotFound { code, message }`
  - `AttachmentError::Invalid { code, message }` -> `WorkflowError::InvalidInput { code, message }`
  - `AttachmentError::TooLarge { code, message }` -> `WorkflowError::TooLarge { code, message }`
  - `AttachmentError::Forbidden { code, message }` -> `WorkflowError::Forbidden { code, message }`
  - `AttachmentError::Conflict { code, message }` -> `WorkflowError::Conflict { code, message }`
  - `AttachmentError::Storage(err)` -> `WorkflowError::Storage(err)`
- Exhaustive downstream match updates:
  - `crates/core/src/automation/engine.rs::map_workflow_error`: map `Forbidden` and `TooLarge` cleanly to `AutomationError::InvalidInput { code, message }` (until Automation itself grows those variants).
  - `crates/server/src/automation_bridge.rs::map_workflow_error`: same mapping into `AutomationError::InvalidInput { code, message }`.
  - `crates/server/src/routes.rs::map_workflow_error`: map `WorkflowError::Forbidden` -> `StatusCode::FORBIDDEN` (`403`), `WorkflowError::TooLarge` -> `StatusCode::PAYLOAD_TOO_LARGE` (`413`).
  - `crates/app/src/workflow_view.rs::format_workflow_error` & `should_refresh_workflows_on_error`: format attachment-related error codes cleanly in Vietnamese; `should_refresh_workflows_on_error` stays `false` for `Forbidden` and `TooLarge`.

### 2.2 Step Validation & Normalization (`crates/core/src/workflow/models.rs`)

Update `validate_workflow_step_specs(steps, allow_empty, is_template, reject_non_antigravity)`:

1. **Non-`AgentPrompt` steps (`Checkpoint`, `Wait`, `UpdateTaskStatus`):**
   - Reject non-empty `sp.attachments` with `WorkflowError::InvalidInput { code: "invalid_step", message: "Only agent prompt steps support attachments" }`.
2. **`AgentPrompt` steps:**
   - Remove the `reject_non_antigravity ||` gate around empty prompt validation:
     - Require `!sp.prompt.trim().is_empty() || !sp.attachments.is_empty()` (`invalid_step` when both are empty).
   - Validate `sp.attachments`:
     - Enforce `sp.attachments.len() <= MAX_PROMPT_ATTACHMENTS` (`10`).
     - Normalize and deduplicate entries (preserving order; deduplicating by `(kind, id)` for `upload` and `(kind, normalized_path)` for `workspace`).
     - Reject NUL bytes (`\0`) in `id`, `path`, `name`, `mime_type`.
     - For `AttachmentKind::Upload`:
       - If `is_template == true`: reject with `WorkflowError::InvalidInput { code: "invalid_step", message: "Workflow templates cannot include uploaded attachments; use workspace @ attachments instead" }`.
       - Require non-empty `id`.
     - For `AttachmentKind::Workspace`:
       - Require non-empty relative `path`; reject absolute paths and `..` traversal components at validation time (even for portable templates saved without a bound workspace).

> **Note:** Template-level `@` workspace attachments are structurally validated when saving a template (preserving portability across projects), and resolved against the selected `workspace_path` when `start_run` / `update_run_steps` validates step attachments.

### 2.3 Runner Trait Extension & Dispatch (`crates/core/src/workflow/engine.rs`)

Refactor `WorkflowSessionRunner` to bundle verbose parameters into structs (preventing `clippy::too_many_arguments`) and add step-attachment resolution:

```rust
#[derive(Debug, Clone)]
pub struct WorkflowStartSessionParams {
    pub workspace_path: String,
    pub prompt: String,
    pub attachments: Vec<PromptAttachment>,
    pub hidden_context: String,
    pub parent_session_id: String,
    pub agent_type: Option<AgentType>,
    pub model: String,
    pub subagent_id: String,
    pub title: String,
    pub workflow_run_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct WorkflowSendPromptParams {
    pub session_id: String,
    pub prompt: String,
    pub attachments: Vec<PromptAttachment>,
    pub hidden_context: String,
    pub agent_type: Option<AgentType>,
    pub model: String,
    pub subagent_id: String,
    pub title: String,
    pub workflow_run_id: Option<String>,
}
```

- **Runner-owned resolution & recording (`ServerWorkflowRunner`, NOT `AcpManager`):**
  `StartSessionOptions` and `SendPromptOptions` in `crates/core/src/acp/manager.rs` stay thin and take pre-resolved `Vec<ResolvedPromptAttachment>`; `AcpManager` stays free of `SettingsStore`, `hub_db`, `allowed_roots`, and `home_dir`. All resolution, `baseline_user_count`, `MessageAttachmentBinding` recording, and rollback happen at the dispatch boundary inside `ServerWorkflowRunner` (`crates/server/src/workflow_bridge.rs`).

Add method to `WorkflowSessionRunner`:

- `fn validate_and_normalize_step_attachments(&self, attachments: &[PromptAttachment], workspace_path: &str, allowed_workflow_run_id: Option<&str>) -> Result<Vec<PromptAttachment>, WorkflowError>`
  - Default trait implementation performs structural normalization/dedup via `validate_workflow_step_specs` rules (so minimal in-memory unit-test mocks without filesystem/SQLite stores continue working cleanly unless specifically testing DB/workspace resolution).
  - `ServerWorkflowRunner` overrides it to run full filesystem + `SettingsStore` verification (`resolve_prompt_attachments` with `allowed_workflow_run_id`), populating canonical `name`, `mime_type`, `size_bytes`, `is_image`, and normalized relative workspace `path`.

Update `DispatchJob`, `launch_dispatch`, and `render_step_prompt`:

- Add `pub(crate) attachments: Vec<PromptAttachment>` to `DispatchJob`.
- Populate `attachments: step.attachments.clone()` when building `DispatchJob` in `dispatch_agent_step`.
- Pass `attachments` and `workflow_run_id: Some(run_id.to_string())` in `WorkflowStartSessionParams` and `WorkflowSendPromptParams`.
- In `render_step_prompt`: when `step.prompt.trim().is_empty()` and `!step.attachments.is_empty()`, render variables as `""` without emitting fallback text or failing template substitution.

### 2.4 Ownership, Resolution, Binding & Locking Discipline

#### 2.4.1 `AttachmentRecord` Ownership Semantics (`crates/core/src/attachments.rs` & `workspace_files.rs`)

Extend `resolve_prompt_attachments` in `crates/core/src/workspace_files.rs` (adding `target_workflow_run_id: Option<&str>` or a small `AttachmentResolveOwner` scope struct, keeping existing session callers clean via helper):

- For `AttachmentKind::Upload`:
  - Load `AttachmentRecord` from `SettingsStore` (`BUCKET_ATTACHMENT`).
  - Preserve Stage 2E-1's existing error variant/code **`AttachmentError::Conflict { code: "attachment_bound", ... }`** (`409 Conflict`) across all bound-ownership mismatches (preserving all existing Stage 2E-1 unit & HTTP API assertions). `AttachmentError::Forbidden` (`403`) remains reserved for workspace/symlink root-boundary rejections.
  - Authorization matrix:
    1. If `target_workflow_run_id == Some(run_id)` where `!run_id.is_empty()`:
       - Allowed if `rec.status == AttachmentStatus::Draft` (and `rec.session_id.is_empty()` and `rec.workflow_run_id.is_empty()`), OR `rec.workflow_run_id == run_id` (enabling both `update_run_steps` pre-validation and multi-session dispatch across steps in run `run_id` using the same rule without a separate mode flag).
       - Otherwise (`Bound` to another workflow run or already `Bound` to a standalone session) -> `AttachmentError::Conflict { code: "attachment_bound", ... }`.
    2. Else (normal Composer/session send without `target_workflow_run_id`):
       - Preserves exact Stage 2E-1 ownership rule (`(rec.session_id.is_empty() || Some(rec.session_id.as_str()) == target_session_id) && rec.workflow_run_id.is_empty()` -> else `Conflict { code: "attachment_bound", ... }`).

Add transactional workflow binding & cleanup helpers in `crates/core/src/attachments.rs`:

- `pub fn collect_upload_attachment_ids(steps: &[WorkflowStepSpec]) -> Vec<String>` (deduped in order).
- `pub fn collect_upload_ids_from_step_runs(steps: &[WorkflowStepRun]) -> HashSet<String>`.
- `pub fn bind_attachments_to_workflow_run_in_tx(tx: &SettingsTx<'_>, workflow_run_id: &str, ids: &[String]) -> Result<(), AttachmentError>`:
  - Deduplicates `ids` in call.
  - Verifies every record exists, disk file still exists if needed, and is either `Draft` (with empty `session_id` & `workflow_run_id`) or already `Bound` to `workflow_run_id` (idempotent when `update_run_steps` keeps existing step uploads).
  - Rejects with `AttachmentError::Conflict { code: "attachment_bound", ... }` if bound to another run or standalone session.
  - Sets `rec.status = AttachmentStatus::Bound`, `rec.workflow_run_id = workflow_run_id.to_string()`, writes back inside the same `SettingsTx<'_>` transaction as `upsert_workflow_run_in_tx` so run creation/step update and attachment binding commit atomically.
- `pub fn attach_workflow_uploads_to_session(store: &SettingsStore, workflow_run_id: &str, session_id: &str, ids: &[String]) -> Result<(), AttachmentError>`:
  - Called after `start_new_session` / `send_prompt` successfully dispatches a step on `session_id`.
  - Within `store.with_transaction`, for each `id` belonging to `workflow_run_id`, sets `rec.session_id = session_id.to_string()` **only when `rec.session_id.trim().is_empty()`**, keeping `rec.workflow_run_id` intact.
- `pub fn delete_unbound_workflow_attachments(store: &SettingsStore, workflow_run_id: &str, keep_ids: &HashSet<String>) -> Result<usize, AttachmentError>`:
  - Inside `store.with_transaction`, builds the set of deleted session IDs from `BUCKET_DELETED_SESSION`, scans `BUCKET_SESSION_MSG_ATTACHMENTS` for attachment IDs referenced by any **live** (non-deleted) session, and iterates `BUCKET_ATTACHMENT`:
    - Matches `rec.workflow_run_id.trim() == workflow_run_id && !keep_ids.contains(&rec.attachment.id)`.
    - Deletes the record **if and only if**:
      - (`rec.session_id.trim().is_empty()` OR `deleted_session_ids.contains(rec.session_id.trim())`) AND no live session in `BUCKET_SESSION_MSG_ATTACHMENTS` references `rec.attachment.id`.
  - After transaction commits, calls `remove_managed_attachment_dir(&store.attachments_dir(), &att_id)` for each removed record (never holding SQLite write locks during filesystem deletion).

#### 2.4.2 Lock Discipline & Cross-Workspace Resolution in `WorkflowEngine` & `controls.rs`

Two strict invariants apply to `WorkflowEngine`:
1. The engine mutex (`self.inner.mu`) MUST NEVER be held across `runner.validate_and_normalize_step_attachments` or disk attachment deletions.
2. `SettingsStore::with_transaction` locks a non-reentrant `Mutex<Connection>`, so `start_run` / `update_run_steps` MUST NOT hold an outer `SettingsStore::with_transaction` while calling `advance_run_locked_with_cache` / `advance_after_event_locked_with_cache` (which internally call `upsert_workflow_run` -> `store.with_transaction`). Refactor `upsert_workflow_run_in_tx(tx: &SettingsTx<'_>, run: &mut WorkflowRun)` in `workflow/store.rs` so `(upsert_workflow_run_in_tx + bind_attachments_to_workflow_run_in_tx)` executes as a short atomic transaction inside `mu` **before** `advance_*`, with a compensating rollback deleting the partial run & unbinding newly added IDs back to `Draft` if `start_run`'s initial `advance_run_locked_with_cache` fails.

**Cross-workspace `Existing` step resolution:**
Because `Existing`-mode steps can target a session in a different workspace from `run.workspace_path` (and `Continue` steps chaining after an `Existing` step execute in that same target session's workspace), `start_run` and `update_run_steps` resolve each step's effective `dispatch_workspace` **outside `mu`** (via `runner.get_session` / cache hydration before step validation) before calling `runner.validate_and_normalize_step_attachments`:

- **`start_run(input, now_ms)`:**
  1. Validate workspace path & step specs (`is_template = false`).
  2. Outside `mu`: resolve effective workspace per step (target session workspace for `Existing` / chained `Continue`, else `run.workspace_path`) and call `runner.validate_and_normalize_step_attachments(...)` on each `AgentPrompt` step.
  3. Acquire `mu`, check active run session conflicts, construct `WorkflowRun`, commit `(upsert_workflow_run_in_tx + bind_attachments_to_workflow_run_in_tx)` in a single `store.with_transaction` (rolling back run & attachment status to `Draft` inside `mu` if `advance_run_locked_with_cache` returns `Err`), drop `mu`.
  4. Execute `DispatchJob` / notifications outside `mu`.
- **`update_run_steps(run_id, steps, now_ms)`:**
  1. Briefly acquire `mu` to snapshot `(status, workspace_path, editable_start_idx, prior_preserved_steps)` -> drop `mu`. Verify `is_editable_run_status(status)` (`Running | WaitingCheckpoint | Paused | Failed`).
  2. Outside `mu`: validate editable steps (`is_template = false`), resolve each step's effective workspace (accounting for preserved steps' session chain + new `Existing` targets), and call `runner.validate_and_normalize_step_attachments(..., Some(run_id))`.
  3. Re-acquire `mu`, reload `run`, verify `is_editable_run_status(run.status)` AND `editable_start_idx` + `workspace_path` did not change concurrently (returning `WorkflowError::Conflict` if raced). Transition `Running -> Paused` without changing `editable_start_idx` or `workspace_path` remains editable.
  4. Collect `keep_ids` across preserved executed steps (`0..editable_start_idx`) + new editable steps, commit `(upsert_workflow_run_in_tx + bind_attachments_to_workflow_run_in_tx)` atomically, call `advance_after_event_locked_with_cache`, drop `mu`.
  5. Run `delete_unbound_workflow_attachments(store, run_id, &keep_ids)` **outside** `mu`.
- **`AdvanceEffects` (`Completed` / `Cancelled`) & `delete_run`:**
  - Add `pub(crate) cleanup_run_ids: Vec<String>` to `AdvanceEffects`.
  - Push `run_id` when a run transitions to `Completed` or `Cancelled` (in `advance_run_locked_with_cache`, `cancel_run_locked`, or `decide_checkpoint` rejection).
  - Run `delete_unbound_workflow_attachments(store, &rid, &HashSet::new())` inside `execute_effects` **after** `mu` is released, and after `mu` is released in `delete_run` (and expired-run pruning, if any).
  - **`reconcile_on_startup` preserves paused runs:** `reconcile_on_startup` transitions stale `Running` runs to `WorkflowRunStatus::Paused` (`PAUSE_REASON_SERVER_RESTART`) so users can resume them; it MUST NOT delete workflow attachments on startup.
- **`update_run_project`:**
  - Matches `../agent-manager` behavior: updates `workspace_path` without eagerly failing unchanged `workspace` `@` steps upfront; at dispatch time of each subsequent step, `ServerWorkflowRunner` (`resolve_prompt_attachments`) checks the effective `dispatch_workspace` and fails that step cleanly if a referenced `@path` does not exist in the new repo.

#### 2.4.3 Symmetric Cleanup in `metadata::delete_session` (`crates/core/src/metadata.rs`)

Update `delete_session(store, session_id, is_active, now_ms)`:

- Collect `deleted_session_ids` (from `BUCKET_DELETED_SESSION`, including `sid` now being deleted) and message-referenced attachment IDs across non-deleted sessions in `BUCKET_SESSION_MSG_ATTACHMENTS`.
- Inside the transaction, delete `rec` from `BUCKET_ATTACHMENT` when:
  - `(rec.session_id.trim() == sid || deleted_session_ids.contains(rec.session_id.trim()))`, AND
  - `(rec.workflow_run_id.trim().is_empty() || run is absent in BUCKET_WORKFLOW_RUN || run is in BUCKET_DELETED_WORKFLOW_RUN || matches!(run.status, WorkflowRunStatus::Completed | WorkflowRunStatus::Cancelled))`, AND
  - no remaining live (non-deleted) session's `BUCKET_SESSION_MSG_ATTACHMENTS` references `rec.attachment.id`.
- Preserve `rec` whenever its workflow run is still active or editable (`Pending | Running | Paused | WaitingCheckpoint | Failed`) or referenced by another live session's message history. Note: `Failed` runs remain editable/resumable until cancelled or deleted (`delete_run`); once deleted or cancelled, `delete_unbound_workflow_attachments` sees all `deleted_session_ids` and removes the file & DB record cleanly. Similarly, if an attachment was shared across multiple sessions in the same run (`sess-A` deleted first while `sess-B` is alive, then `sess-B` deleted later), checking `deleted_session_ids` guarantees `rec` is cleaned up when the last live session is deleted — zero permanent leaks in any order.
- This symmetry requires no signature change to `metadata::delete_session`.

#### 2.4.4 `AcpManager` Stays Thin (`crates/core/src/acp/manager.rs`)

- `StartSessionOptions` and `SendPromptOptions` in `crates/core/src/acp/manager.rs` stay unchanged (`attachments: Vec<ResolvedPromptAttachment>`, resolved by callers before invoking `AcpManager`). No `SettingsStore`, `hub_db`, or filesystem resolution is added into `AcpManager`.

---

## 3. Server Design (`crates/server`)

### 3.1 `ServerWorkflowRunner` & Runtime Wiring (`crates/server/src/workflow_bridge.rs` & `runtime.rs`)

- Add `pub home_dir: Option<PathBuf>` to `ServerWorkflowRunner` and wire `home_dir: config.home_dir.clone()` in `crates/server/src/runtime.rs`.
- Override `validate_and_normalize_step_attachments` on `ServerWorkflowRunner`:
  - Uses `self.settings_store`, `self.paths.hub_db`, `self.allowed_roots`, and `self.home_dir` to call `resolve_prompt_attachments(..., target_session_id = None, target_workflow_run_id = allowed_workflow_run_id)` outside any `WorkflowEngine` mutex, returning normalized `Vec<PromptAttachment>` and mapping errors via `map_attachment_error_to_workflow`.
- Update `start_new_session` and `send_prompt` (calling `self.acp`, while using `self.bridge_sync` for wait coordination):
  - Remove `prompt.trim().is_empty()` rejection when `!params.attachments.is_empty()` (only reject when both `prompt.trim().is_empty()` and `attachments.is_empty()`).
  - **`start_new_session` (`routes.rs::prepare_workflow_launch` / `with_attachment_session_binding` parity):**
    1. Build rendered `dispatched_prompt` (including `hidden_context` wrapper if any).
    2. Resolve `params.attachments` against `dispatch_workspace` with `target_session_id = None` and `target_workflow_run_id = params.workflow_run_id.as_deref()` into `resolved`.
    3. Compute `dispatched_content = build_acp_prompt_text(dispatched_prompt.as_deref().unwrap_or(&params.prompt), &resolved)` so rehydration matches ACP's exact sent text (including when `prompt == ""` and `hidden_context != ""` or workspace files are attached).
    4. Pass `attachments: resolved` and wrap `StartSessionOptions::on_created` so, inside `on_created(new_sid)` **before** `AcpManager` launches `execute_prompt_turn` (and without `sleep`/race windows):
       - records `MessageAttachmentBinding` (`session_id = new_sid`, `baseline_user_count = 0`, `clean_content = params.prompt`, `dispatched_content`, `attachments`), and
       - calls `attach_workflow_uploads_to_session(&self.settings_store, run_id, new_sid, &upload_ids)`.
    5. Rollback rule: if session creation fails *before* `on_created` (`on_create_failed` / spawn error), nothing was bound; if `wait_for_session_created` times out or sees `shutdown_rx` *after* `on_created` already created the session and started its turn, do **NOT** roll back `MessageAttachmentBinding` or `attach_workflow_uploads_to_session`.
  - **`send_prompt` (`routes.rs::send_session_prompt` parity):**
    1. Resolve `params.attachments` against `dispatch_workspace` with `target_session_id = Some(&params.session_id)` and `target_workflow_run_id = params.workflow_run_id.as_deref()` into `resolved`.
    2. Compute `dispatched_prompt` + `dispatched_content` (`build_acp_prompt_text(...)`) and snapshot `baseline_user_count` **before** dispatching.
    3. Record the pending `MessageAttachmentBinding` (`clean_content = params.prompt`, `dispatched_content`, `baseline_user_count`) **before** calling `self.acp.send_prompt_with_options(...)` so fast turns never race rehydration.
    4. Call `self.acp.send_prompt_with_options(...)`: if it returns `Err` (before enqueue/turn dispatch), roll back with `remove_message_attachment_binding`; once `send_prompt_with_options` returns `Ok`, call `attach_workflow_uploads_to_session(&self.settings_store, run_id, &params.session_id, &upload_ids)` and proceed to `wait_for_turn_started` without rolling back on wait timeout/shutdown.

### 3.2 HTTP Handlers & Orphan Protection (`crates/server/src/routes.rs`)

- In `start_workflow_run_handler`: collect upload IDs across `input.steps` and hold `state.protect_attachment_ids(upload_ids)` (`ProtectedAttachmentGuard`) across the `spawn_blocking` call until `engine.start_run` binds them to `Bound`.
- In `update_workflow_run_steps_handler`: collect upload IDs across `req.steps` and hold `state.protect_attachment_ids(upload_ids)` across `spawn_blocking`.
- Verify `GET /api/attachments/:id` and `DELETE /api/attachments/:id` (`crates/server/src/attachments.rs`):
  - `GET /api/attachments/:id` continues serving both `Draft` and `Bound` uploads (whether `session_id` is populated or pending future dispatch with `workflow_run_id` set).
  - `DELETE /api/attachments/:id` rejects `Bound` uploads with `409 Conflict` (`attachment_bound`), protecting workflow-bound files while allowing deletion of unsaved drafts.
- Update `routes::map_workflow_error` for `Forbidden` (`403`) and `TooLarge` (`413`).

---

## 4. Desktop GPUI Design (`crates/app`)

### 4.1 Pure State & Composition (`crates/app/src/attachment_state.rs` & `workflow_state.rs`)

1. **`attachment_state.rs::can_submit_composer`:**
   - Remove the `if has_workflow_attach && !items.is_empty() { return false; }` restriction, while keeping `|| has_workflow_attach` intact: return `!prompt.trim().is_empty() || !items.is_empty() || has_workflow_attach` uniformly (preserving empty-text + empty-attachments attached workflow submits and existing test expectations).
2. **`WorkflowAttachDraft::build_start_run_input` & `preview_steps` (`workflow_state.rs`):**
   - Accept `composer_attachments: &[PromptAttachment]`:
     - **`Append` mode:** Composer `prompt` + `composer_attachments` form **Step 0** (`AgentPrompt`, preserving existing `session_mode = target.first_step_session_mode.unwrap_or(WorkflowSessionMode::Continue)`, which yields `New` on `NewSessionDraft` and `Continue` on an attached session, `prompt`, `attachments: composer_attachments.to_vec()`). Allowed with empty `prompt` whenever `!composer_attachments.is_empty()`.
     - **`TemplateVars` mode:** Merge `composer_attachments` into the first `AgentPrompt` step in `steps` (preserving step's existing attachments first, deduplicating Composer attachments by `(kind, id/path)`). Validate pre-submit that merged step attachments `<= MAX_PROMPT_ATTACHMENTS` (`10`), and if `steps` contains no `AgentPrompt` step when `!composer_attachments.is_empty()`, surface a clear error instead of dropping attachments.
   - Update `WorkflowAttachDraft::preview_steps` to accept `has_composer_attachments: bool` so attachment-only `Append` displays Step 0 in Composer & Attach previews even when prompt text is empty.
3. **Explicit 3-Mode Attachment Capability + Step Attachment UI State (`workflow_state.rs`):**
   - Define `WorkflowStepAttachmentMode` (`None`, `WorkspaceOnly`, `Full`):
     - `WorkflowStepEditorTarget::AutomationFollowUp` -> `None` (no `@` mention, no paste/drop, no upload strip/controls).
     - `WorkflowStepEditorTarget::TemplateEditor` -> `WorkspaceOnly` (`@` workspace picker only; no upload controls).
     - `WorkflowStepEditorTarget::RunLauncher`, `RunEditor`, `Attach` -> `Full`.
   - Store step-attachment transient state per editor scope (`WorkflowStepAttachmentUiState`):
     - `mention_popup: AtMentionPopupState`
     - `uploading_count: usize` (or `uploading: bool`)
     - `error: Option<String>`
     - `notice: Option<String>` (e.g. stripped upload count when converting Composer attach to Template)
     - `created_draft_upload_ids: HashSet<String>` (per-editor tracking of newly uploaded `Draft` IDs created in that scope; cleanup MUST use a global `unreferenced_draft_upload_ids`-style filter across ALL live holders so closing `TemplateEditor` or `RunLauncher` never deletes an ID still held in `workflows.attach`, `composer_attachments`, `queued_prompts`, or `run_editor`)
4. **Template Conversion Helper (`WorkflowTemplateEditorDraft::from_steps`):**
   - Filters every step's `attachments` to `AttachmentKind::Workspace` only (`upload` items stripped cleanly), records `stripped_upload_count`, and populates a non-blocking `notice` banner inside `WorkflowTemplateEditorDraft` when `stripped_upload_count > 0`.
5. **Step Kind Change Cleanup:**
   - When changing an active step's `kind` away from `AgentPrompt`, clear `step.attachments` and delete only unreferenced IDs from that step present in `created_draft_upload_ids`.
6. **Sweeper Protection (`sync_protected_attachment_ids` + `workflows.in_flight_upload_ids`):**
   - Aggregate protected upload IDs across:
     - `composer_attachments`
     - queued prompts (`queued_prompts`)
     - `workflows.attach` custom steps
     - `workflows.run_launcher.custom_steps`
     - `workflows.run_editor.steps`
     - `workflows.in_flight_upload_ids` (held across async `background_executor` submission of `start_run` / `update_run_steps` until completion callback returns)
   - Push the combined set to `embedded_server.set_protected_attachment_ids(...)` on every add, remove, modal close/cancel, or workflow submit transition.

### 4.2 Desktop View, Independent Lightbox & Interaction (`crates/app/src/state.rs`, `workflow_view.rs`, `view.rs`)

1. **Extract `ImageLightbox` out of `ActiveModal` (`crates/app/src/state.rs` & `view.rs`):**
   - Move `ActiveModal::ImageLightbox` into an independent top-level field `pub image_lightbox: Option<ImageLightboxState>` (`{ pub path: PathBuf, pub name: String }`) on `WorkspaceState`.
   - Render `image_lightbox` as an overlay above `active_modal` / `run_editor`, and handle `Escape` to dismiss `image_lightbox` FIRST without calling `open_modal` / `close_modal` (preventing thumbnail previews from closing `RunLauncher`, cancelling `WorkflowAttachEditor`, or shutting inline `RunEditor`).
2. **`view.rs::submit_prompt` & Composer `@` Mention:**
   - Remove the attach+attachments block in `submit_prompt`, passing resolved Composer `PromptAttachment`s into `build_start_run_input`. Keep Composer `@` mention enabled regardless of `workflows.attach.is_some()`.
   - Record uploaded draft IDs into `workflows.in_flight_upload_ids` until `execute_start_run_blocking` finishes; on error, restore/keep drafts intact so the user does not lose attachments.
3. **Shared Step Editor Attachments & `@` Mention (`workflow_view.rs::render_workflow_step_editor_section`):**
   - Rendered according to `WorkflowStepAttachmentMode` (`None` hidden for `AutomationFollowUp`, visible only when `step.kind == WorkflowStepKind::AgentPrompt` and mode != `None`):
   - **`WorkspaceOnly` (`TemplateEditor`):**
     - Hides `+ File` / `📷 Ảnh` buttons; shows `@ Tệp` picker whenever a workspace context is available (`template.project` matching a workspace option or active workspace fallback; otherwise disabled with hint `"Chọn project để gợi ý @ tệp"`).
     - Drag/drop or image paste while editing a template step displays a concise inline notice explaining templates only support `@` workspace files (`AutomationFollowUp` ignores paste/drop image callbacks cleanly).
   - **`Full` (`RunLauncher`, `RunEditor`, `Attach` Custom Steps):**
     - Renders compact `+ File`, `📷 Ảnh`, and `@ Tệp` buttons alongside the active step prompt card.
     - Supports clipboard image paste on `wf_step_prompt_input` (`set_on_paste_image`) and drag-and-drop file upload over the step prompt box when editable.
     - Renders `step.attachments` chips/thumbnails using the same visual language as Composer's `AttachmentStrip`: clickable image thumbnails open independent `image_lightbox` via `local_image_path_for`; `✕` removes the item and triggers async `delete_draft_attachment` only if that ID is unreferenced across all live holders and present in that scope's `created_draft_upload_ids`.
     - `@` mention typing inside `wf_step_prompt_input` triggers `AtMentionPopupState` lookup against `workspace_files` using the active step's **effective target workspace** (`resolve_step_effective_workspace`: target session's `workspace_path` for `Existing` or chained `Continue` steps, falling back to modal/run `workspace_path` for `New` / unchained steps). Changing `session_mode` or `target_session_id` dismisses/refreshes the open `@` mention popup so suggestions never come from the wrong repo.
     - **Escape priority (`handle_wf_escape_or_close_modal`):** `image_lightbox` -> `workflows.step_attachment_ui.mention_popup` (dismiss popup ONLY, keep modal open and focus inside `wf_step_prompt_input`) -> `RunEditor` / `ActiveModal`. `ArrowUp`/`ArrowDown`/`Enter`/`Tab` select and insert `@path ` identically to main Composer (preserving Vietnamese Telex/VNI IME behavior).
4. **Run Detail Timeline & Lightbox (`workflow_view.rs`):**
   - In `render_run_detail` / step cards inside `render_workflows_view`: render `step.attachments` chips and image thumbnails on each `WorkflowStepRun` card. Clicking an image thumbnail opens the independent `image_lightbox` overlay without closing an open inline `RunEditor`.

---

## 5. Mobile PWA Design (`web/`)

### 5.1 Data Helpers & Validation (`web/src/lib/workflows.ts` & `web/src/types.ts`)

1. **`canSubmitComposer(text, items, _attachDraft)`:**
   - Remove `if (attachDraft !== null && items.length > 0) return false;` — allow Composer text and/or attachments to submit alongside any attached workflow.
2. **`buildAttachedWorkflowRunInput(attachDraft, prompt, targetSessionId, workspacePath, attachments?)` & `formatAttachedWorkflowPreviewSteps`:**
   - **`append` mode:** Step 0 receives `prompt` + `attachments`, keeping existing `sessionMode: target.firstStepSessionMode ?? "continue"` (allowed when `prompt.trim()` is empty and `attachments.length > 0`). Update `formatAttachedWorkflowPreviewSteps` to accept `hasComposerAttachments?: boolean` so attachment-only `append` shows Step 0 in preview UI.
   - **`template_vars` mode:** Merges `attachments` into the first `agent_prompt` step (preserving existing step attachments, deduplicating Composer attachments by `kind` + `id`/`path`, enforcing `<= MAX_PROMPT_ATTACHMENTS` (10), throwing a clear validation error if exceeded or if no `agent_prompt` step exists).
3. **`validateWorkflowSteps(steps, opts)`:**
   - On `agent_prompt` steps: allow empty `prompt` when `(step.attachments?.length ?? 0) > 0`; enforce `attachments.length <= MAX_PROMPT_ATTACHMENTS` (`10`); reject `upload` attachments when `opts.isTemplate === true`; reject non-empty `attachments` on non-`agent_prompt` steps.
4. **`sanitizeStepsForTemplate(steps)`:**
   - Strip `upload` attachments cleanly (retaining only `kind === "workspace"`), returning `{ steps, strippedUploadCount }` (plus preserving existing return shape or helper `stripUploadAttachmentsFromSteps`) so converting Composer steps to a template surfaces a non-blocking banner notice.

### 5.2 Shared Step Attachment UI & Sheets (`web/src/components/`)

- Reuse `AttachmentStrip.tsx`, `useComposerAttachments.ts`, `useFileMentionPicker.ts`, and existing `Lightbox` components:
  1. **Shared step attachment editor component (or `attachmentMode: "none" | "workspace_only" | "full"` on step editor):**
     - `AutomationJobSheet.tsx`: passes `attachmentMode = "none"` (explicitly disabled in 2E-2).
     - `WorkflowTemplateSheet.tsx`: passes `attachmentMode = "workspace_only"` (`@` mention picker using workspace from selected session/project; paste/drop uploads show non-blocking notice).
     - `WorkflowRunSheet.tsx`, `WorkflowAttachBar.tsx`, and `WorkflowsView.tsx` (Run Detail editable tail steps): pass `attachmentMode = "full"` (`+ File` / image picker, paste/drop upload, `@` mention popup, `AttachmentStrip`, Lightbox preview).
     - **Effective `@` mention workspace per step:** `useFileMentionPicker` in step editors resolves the active step's effective workspace identically to Desktop & Core (`Existing` target session's `workspacePath` or chained `Continue` target session's `workspacePath`, falling back to modal/run `workspacePath`), refreshing/closing open mention results if step targeting changes.
  2. **Transient Draft Upload Cleanup (`createdUploadIdsRef` + Cross-Holder Protection):**
     - Track fresh `Draft` upload IDs created inside a modal or `WorkflowAttachBar` edit session so deleting a chip/step or closing/canceling the sheet without submitting performs best-effort `DELETE /api/attachments/:id` ONLY for unreferenced IDs (never deleting previously saved bound uploads, Composer uploads, or IDs still referenced by `attachDraft` when switching sessions in `SessionDetail.tsx`).
     - Note on session switch in `SessionDetail.tsx`: when `SessionDetail.tsx` retains `attachDraft` across session switches (existing UX), preserved `attachDraft` upload IDs are NOT wiped; if a user clicks `×` / detaches `WorkflowAttachBar`, any transient unsaved draft IDs originating from `WorkflowAttachBar` (not referenced by Composer) are best-effort cleaned up.
  3. **`SessionDetail.tsx` & `WorkflowAttachBar.tsx`:**
     - Enable `composerMention` whenever `canSendPrompt` (remove `attachDraft === null`).
     - In `WorkflowAttachBar`, display an unobtrusive attachment composition summary when Composer has attachments (`append`: `"N tệp từ Composer sẽ gửi ở Bước 0"`; `template_vars`: `"N tệp từ Composer sẽ gộp vào bước AI đầu tiên"`).
  4. **`WorkflowsView.tsx` Run Detail Timeline:**
     - Render `step.attachments` on each step card in Run Detail with file chips, `@path` badges, and clickable image thumbnails opening the existing image `Lightbox`.

---

## 6. Concurrency, Limits, & Security Boundaries

- **Limits:** `MAX_PROMPT_ATTACHMENTS = 10` per step (after Composer+step merge in `template_vars` mode), `MAX_ATTACHMENT_BYTES = 10 MiB` per upload, existing MIME/extension & symlink-containment rules in `workspace_files::resolve_prompt_attachments`.
- **Containment & Sandbox:** `@` workspace mentions on workflow steps ALWAYS validate relative containment inside the run's `workspace_path` (matching Stage 2E-1 `allowed_roots` + canonicalization checks, preventing symlink escape or NUL bytes).
- **Atomicity & Sweeper Safety:**
  - `start_run` and `update_run_steps` bind `upload` records to `workflow_run_id` inside the same SQLite transaction as saving `WorkflowRun`.
  - Both Desktop (`sync_protected_attachment_ids` + `in_flight_upload_ids`) and Server HTTP (`protect_attachment_ids` RAII guard) prevent the 6-hour orphan draft sweeper from deleting uploads between upload and run creation/step edit.
  - Lock ordering strictly prohibits calling `validate_and_normalize_step_attachments` or filesystem attachment removal while holding `WorkflowEngine` `mu`.
- **Zero Leaks in Any Order:** Both (`session delete` before `run finish/delete`) and (`run finish/delete` before `session delete`) delete unreferenced upload records and managed disk directories cleanly while preserving live session chat history or active run steps.

---

## 7. Verification Plan

1. **Core unit & integration tests (`cargo test -p agent-desk-core`):**
   - `workflow/models.rs`: attachment-only `AgentPrompt` steps pass regardless of `reject_non_antigravity`; `> 10` attachments fail; `is_template == true` rejects `upload` and allows `workspace`; non-`AgentPrompt` rejects attachments; dedup + path validation.
   - `workflow/engine.rs` & `controls.rs`: `start_run` commits `run` + attachment bindings atomically without deadlocking `SettingsStore::conn`, rolls back if initial `advance` fails, and never holds `mu` during runner validation; cross-workspace `Existing` / chained `Continue` steps validate `@` paths against target session workspaces; `DispatchJob` carries `attachments` to `WorkflowStartSessionParams` / `WorkflowSendPromptParams`; `update_run_steps` validates outside `mu`, re-checks `is_editable_run_status` (`Running | WaitingCheckpoint | Paused | Failed`) + unchanged `editable_start_idx`/`workspace_path`, binds new uploads, and deletes dropped unbound uploads; `Completed` / `Cancelled` / `delete_run` cleanup respects live vs deleted sessions while `reconcile_on_startup` pausing preserves attachments.
   - `metadata.rs` & `attachments.rs`: both deletion orders (`delete_session` before `delete_run`/`Completed`, and vice versa), multi-session shared workflow uploads (`sess-A` deleted then `sess-B` deleted), and `Failed` runs leave zero orphan DB rows or disk directories once deleted/terminal while keeping live sessions' chat uploads intact.
2. **Server tests (`cargo test -p agent-desk-server`):**
   - `workflow_bridge.rs`: `ServerWorkflowRunner` rejects cross-run/cross-session uploads (`attachment_bound`), validates `@` paths in effective dispatch workspace, resolves into `ResolvedPromptAttachment`s for `self.acp`, allows attachment-only step dispatch, binds inside `on_created` for `start_new_session` and pre-dispatch for `send_prompt` (with `clean_content` + `dispatched_content` via `build_acp_prompt_text`, proper rollback boundaries, and `attach_workflow_uploads_to_session`).
   - `routes.rs` & `attachments.rs` & `runtime.rs`: HTTP 400/403/409/413 mappings; `GET /api/attachments/:id` serves pending workflow-bound uploads; `DELETE /api/attachments/:id` rejects workflow-bound uploads with `409 Conflict` (`attachment_bound`); sweeper respects protected IDs; `home_dir` wired cleanly into `ServerWorkflowRunner`.
3. **Desktop GPUI unit tests (`cargo test -p agent-desk-app`):**
   - `attachment_state.rs` & `workflow_state.rs` & `state.rs`: `can_submit_composer` returns `true` for `(has_workflow_attach == true, items: [])` and `(has_workflow_attach == true, items: non-empty)` (`!prompt.trim().is_empty() || !items.is_empty() || has_workflow_attach`); `Append` Step 0 keeps `target.first_step_session_mode.unwrap_or(Continue)` + attachments (including empty text) and `preview_steps` renders Step 0 when attachment-only; `TemplateVars` merges + deduplicates into first `AgentPrompt` step and rejects `> 10` merged attachments; `WorkflowTemplateEditorDraft::from_steps` strips `upload` items and populates notice; `WorkflowStepAttachmentMode::None` hides/suppresses attachments for `AutomationFollowUp`; `ImageLightbox` overlay opens/closes independently without closing `RunLauncher`/`WorkflowAttachEditor`/`RunEditor`; `resolve_step_effective_workspace` selects target session repo for `Existing` / chained `Continue`; `collect_all_protected_upload_ids` covers `attach`, `run_launcher`, `run_editor`, and `in_flight_upload_ids`; cross-holder `unreferenced_draft_upload_ids` protects shared drafts; `Escape` priority unwinds lightbox -> `@` popup -> modal.
4. **Web PWA checks (`npm --prefix web run typecheck && npm --prefix web run build`):**
   - Typecheck and production Vite bundle pass with zero warnings/errors, verifying strict TypeScript types across `workflows.ts`, `WorkflowTemplateSheet.tsx`, `WorkflowRunSheet.tsx`, `WorkflowAttachBar.tsx`, `WorkflowsView.tsx`, `SessionDetail.tsx`, and `AutomationJobSheet.tsx` (`attachmentMode = "none"`).
5. **Full workspace gate before final PR/merge:**
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test --workspace`
   - `cargo build --bin agent-desk`
