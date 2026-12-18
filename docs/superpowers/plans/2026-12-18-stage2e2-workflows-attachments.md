# Stage 2E-2 — Workflows Attachments Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [x]`) syntax for tracking.

**Goal:** Add full prompt-attachment (`upload` image/file + `workspace` `@` mention) support to workflow templates/runs/attach flows across core, server, Desktop GPUI, and Mobile PWA, while preserving Automation at `attachmentMode="none"`.

**Architecture:** Extend the existing 2E-1 attachment pipeline (`attachments.rs`, `workspace_files.rs`, ACP `ResolvedPromptAttachment`) into workflow validation/dispatch/binding/cleanup. Keep `AcpManager` thin (it still receives resolved attachments); put resolution/binding/rollback in `ServerWorkflowRunner` + core helpers. UI lifts the 2E-1 composer-vs-workflow mutual exclusion by composing composer attachments into workflow start/attach payloads and by adding per-step attachment controls.

**Tech Stack:** Rust 2024 workspace (`agent-desk-core`, `agent-desk-server`, `agent-desk-app`/GPUI), SQLite via `SettingsStore` transactions, Axum server routes, React+TS PWA (`web/`), existing base64/rand deps only.

**Spec:** `docs/superpowers/specs/2026-12-18-stage2e2-workflows-attachments-design.md`

## Global Constraints

- No new Cargo crates / npm packages. Do not touch `Cargo.lock` / `web/package-lock.json` / manifests unless strictly required (expected: none).
- `crates/core` MUST NOT depend on `gpui`/`axum`/`tokio`/`reqwest`. `crates/server` MUST NOT depend on `gpui`.
- `~/.agent-manager/hub.db` and `~/.agent-manager/attachments/` are strictly read-only.
- No `.unwrap()`/`.expect()` in product code; no `window.confirm()`/`window.alert()` in `web/`.
- Keep GPUI IME-safe behavior in composer/workflow prompt inputs; do not break Vietnamese input.
- Never hold `WorkflowEngine` `mu` across runner attachment validation/resolution or filesystem deletion.
- `SettingsStore::with_transaction` is non-reentrant (`Mutex<Connection>`): do not nest/hold outer tx around calls that open their own tx (`upsert_workflow_run`).
- Bound attachment ownership mismatch keeps Stage 2E-1 code `attachment_bound` / `AttachmentError::Conflict` (403 `Forbidden` reserved for workspace/symlink containment).
- Templates persist only `kind == "workspace"` attachments; reject `upload` in template validation/input.
- Automation stays `attachmentMode = "none"` (only exhaustive error-match updates).
- Quality gates before finish: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk`, `npm --prefix web run typecheck`, `npm --prefix web run build`, `node --test web/tests/*.test.ts` (macOS xcode-select caveat per AGENTS.md).

## Review Focus

- Attachment-only `agent_prompt` step (empty prompt, has image/upload/workspace attachment) starts/dispatches successfully and renders fallback prompt text via `build_acp_prompt_text`/ACP blocks.
- Cross-workspace `Existing`/chained `Continue` step resolves `@workspace` against the target session workspace (not the run workspace) and fails cleanly when missing after project move.
- Ownership/conflict: upload already bound to another run/session returns `409 attachment_bound`; sweeper/protect IDs prevent draft deletion between upload and run start/update_steps binding.
- Cleanup symmetry/leaks: delete session before run terminal/delete and vice versa (including multi-session shared upload, failed run kept resumable) leaves zero orphan DB rows/dirs and preserves live chat history.
- UI composition: Composer + attached workflow (`append`/`template_vars`) merges attachments correctly (dedupe, max 10), keeps empty prompt allowed when attachments exist, and Automation/Template modes never accept/persist uploads.

---
## Task 1: Core attachment helpers for workflow ownership

**Files:**
- Modify: `crates/core/src/attachments.rs`
- Test: `crates/core/src/attachments.rs` (unit tests module)

**Interfaces:**
- Produces: `pub fn collect_upload_attachment_ids(steps: &[agent_desk_core::workflow::WorkflowStepSpec]) -> Vec<String>`
- Produces: `pub fn collect_upload_ids_from_step_runs(steps: &[agent_desk_core::workflow::WorkflowStepRun]) -> std::collections::HashSet<String>`
- Produces: `pub fn bind_attachments_to_workflow_run_in_tx(tx: &crate::settings_store::SettingsTx<'_>, workflow_run_id: &str, ids: &[String]) -> Result<(), AttachmentError>`
- Produces: `pub fn attach_workflow_uploads_to_session(store: &SettingsStore, workflow_run_id: &str, session_id: &str, ids: &[String]) -> Result<(), AttachmentError>`
- Produces: `pub fn delete_unbound_workflow_attachments(store: &SettingsStore, workflow_run_id: &str, keep_ids: &std::collections::HashSet<String>) -> Result<usize, AttachmentError>`

- [x] **Step 1: Write failing tests**
Add tests: `bind_upload_to_workflow_run_allows_same_run_and_rejects_other_owner`, `attach_workflow_uploads_to_session_sets_session_only_when_empty`, `delete_unbound_workflow_attachments_keeps_live_session_refs_and_deletes_orphans`.

- [x] **Step 2: Run tests to verify fail**
Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-core attachments::tests::bind_upload_to_workflow_run -- --nocapture`
Expected: FAIL (missing functions).

- [x] **Step 3: Implement minimal helpers**
Implement ID collectors, tx binding (dedupe ids; allow Draft unowned or already Bound to same workflow_run_id; reject bound-to-other-session/run with `Conflict { code: "attachment_bound" }`; set status Bound + workflow_run_id), session attach (tx; only set session_id when empty; require record belongs to workflow_run_id), and delete_unbound_workflow_attachments (tx scans deleted_session bucket + session_msg_attachments refs; delete only matching workflow_run_id not in keep_ids and no live session reference; remove dirs after commit).

- [x] **Step 4: Run tests**
Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-core attachments::tests -- --nocapture`
Expected: PASS.

- [x] **Step 5: Commit**
`git add crates/core/src/attachments.rs && git commit -m "feat(core): add workflow attachment binding and cleanup helpers"`

## Task 2: Resolve workflow-owned uploads + workspace validation plumbing

**Files:**
- Modify: `crates/core/src/workspace_files.rs`
- Modify: `crates/core/src/attachments.rs` (re-export/use as needed)
- Test: `crates/core/src/workspace_files.rs` / `crates/core/src/attachments.rs`

**Interfaces:**
- Changes: `pub fn resolve_prompt_attachments(store_opt: Option<&SettingsStore>, hub_db: Option<&Path>, workspace_path: Option<&str>, attachments: &[PromptAttachment], allowed_roots: Option<&[PathBuf]>, home_dir: Option<&Path>, target_session_id: Option<&str>) -> Result<Vec<ResolvedPromptAttachment>, AttachmentError>` gains `target_workflow_run_id: Option<&str>` parameter (update all callers).
- Produces: helper `resolve_prompt_attachments_for_workflow(...)` wrapper optional; prefer explicit arg.

- [x] **Step 1: Write failing tests**
Tests: workflow-owned upload resolves when `target_workflow_run_id` matches (even if session_id empty) and when binding to same run again; rejects upload bound to other run/session with `attachment_bound`; workspace attachment resolves against provided workspace.

- [x] **Step 2: Run tests to verify fail**
Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-core workspace_files::tests -- --nocapture`

- [x] **Step 3: Implement**
Add `target_workflow_run_id` arg; for upload: when target_workflow_run_id Some => allow Draft unowned OR Bound with same workflow_run_id; else keep existing session rule. Keep conflict code `attachment_bound`. Update all call sites (`acp/manager.rs` tests/callers none internal except manager uses ResolvedPromptAttachment already; server routes/workflow_bridge; app view; tests).

- [x] **Step 4: Run tests**
Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-core workspace_files::tests attachments::tests -- --nocapture`

- [x] **Step 5: Commit**
`git add crates/core/src/workspace_files.rs crates/core/src/attachments.rs crates/core/src/acp/manager.rs crates/server/src/routes.rs crates/server/src/workflow_bridge.rs crates/app/src/view.rs && git commit -m "feat(core): scope attachment resolution to workflow run ownership"`

## Task 3: Workflow model validation + WorkflowError mapping

**Files:**
- Modify: `crates/core/src/workflow/models.rs`
- Modify: `crates/core/src/workflow/mod.rs`
- Modify: `crates/core/src/automation/engine.rs`
- Modify: `crates/server/src/automation_bridge.rs`
- Modify: `crates/server/src/routes.rs`
- Modify: `crates/app/src/workflow_view.rs`
- Test: `crates/core/src/workflow/models.rs` tests

**Interfaces:**
- `WorkflowError` gains `Forbidden { code: &'static str, message: String }`, `TooLarge { code: &'static str, message: String }`.
- `validate_workflow_step_specs` allows attachment-only agent_prompt (empty prompt ok when attachments non-empty) regardless of `reject_non_antigravity`; rejects attachments on non-agent_prompt; rejects upload attachments when `is_template`; enforces max 10, dedupe by (kind,id/rel_path), rejects NUL/invalid workspace path traversal/absolute.

- [x] **Step 1: Write failing tests**
Cases: attachment-only agent_prompt passes; >10 fails; template rejects upload but accepts workspace; checkpoint/wait/update_task_status rejects attachments; dedupe preserves order.

- [x] **Step 2: Run tests to verify fail**
Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-core workflow::models::tests -- --nocapture`

- [x] **Step 3: Implement validation + error variants/mappings**
Add variants + `code()`/Display/matches; map_attachment_error_to_workflow helper (in workflow module or attachments) used by server. Update automation/server/app exhaustive matches.

- [x] **Step 4: Run tests**
Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-core workflow::models::tests -- --nocapture`

- [x] **Step 5: Commit**
`git add crates/core/src/workflow crates/core/src/automation/engine.rs crates/server/src/automation_bridge.rs crates/server/src/routes.rs crates/app/src/workflow_view.rs && git commit -m "feat(core): validate workflow step attachments and map attachment errors"`

## Task 4: Workflow engine dispatch + atomic binding/cleanup

**Files:**
- Modify: `crates/core/src/workflow/engine.rs`
- Modify: `crates/core/src/workflow/controls.rs`
- Modify: `crates/core/src/workflow/store.rs`
- Modify: `crates/core/src/metadata.rs`
- Test: `crates/core/src/workflow/engine.rs` / `controls.rs` tests

**Interfaces:**
- Extend `WorkflowSessionRunner` with `validate_and_normalize_step_attachments(&self, attachments: &[PromptAttachment], workspace_path: &str, allowed_workflow_run_id: Option<&str>) -> Result<Vec<PromptAttachment>, WorkflowError>` (default structural normalization) and change start/send to params structs:
  `fn start_new_session(&self, params: WorkflowStartSessionParams) -> Result<String, WorkflowError>`
  `fn send_prompt(&self, params: WorkflowSendPromptParams) -> Result<(), WorkflowError>`
- Add `WorkflowStartSessionParams`/`WorkflowSendPromptParams` in `workflow::engine` (or mod.rs re-export) including attachments + workflow_run_id.
- `AdvanceEffects` gets `cleanup_run_ids: Vec<String>`; completed/cancelled/delete paths schedule unbound cleanup outside mu.

- [x] **Step 1: Write failing tests**
Engine tests: attachment-only step dispatches with attachments in params; start_run binds workflow uploads atomically and rolls back on advance failure; update_run_steps rejects when status/editable_start changed; cleanup on delete/cancel removes unbound workflow uploads but keeps live-session-referenced ones; reconcile_on_startup does not delete attachments.

- [x] **Step 2: Run targeted tests to verify fail**
Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-core workflow::engine::tests -- --nocapture`

- [x] **Step 3: Implement**
Add params structs + trait changes (update all impls/tests). In dispatch build `DispatchJob.attachments` and pass through. In start_run/update_run_steps: resolve effective workspace per step outside mu (Existing/chained Continue uses target session workspace via cache/runner), call runner.validate_and_normalize_step_attachments, then under mu recheck invariants and atomically upsert run + bind uploads via SettingsTx helpers (`upsert_workflow_run_in_tx` + `bind_attachments_to_workflow_run_in_tx`), rollback on failure. Add cleanup_run_ids to effects and run delete_unbound_workflow_attachments after mu release. Update metadata::delete_session to preserve attachments referenced by active/non-deleted workflow or live message bindings as spec.

- [x] **Step 4: Run tests**
Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-core workflow:: -- --nocapture`

- [x] **Step 5: Commit**
`git add crates/core/src/workflow crates/core/src/metadata.rs && git commit -m "feat(core): dispatch and bind workflow step attachments safely"`
## Task 5: Server workflow runner + routes/bridge wiring

**Files:**
- Modify: `crates/server/src/workflow_bridge.rs`
- Modify: `crates/server/src/runtime.rs`
- Modify: `crates/server/src/routes.rs`
- Test: `crates/server/tests/http_ws_api.rs` (or existing server tests)

**Interfaces:**
- `ServerWorkflowRunner` adds `home_dir: Option<PathBuf>` and overrides `validate_and_normalize_step_attachments` (calls `agent_desk_core::workspace_files::resolve_prompt_attachments(..., target_workflow_run_id=allowed_workflow_run_id, target_session_id=None)`).
- start_new_session/send_prompt accept attachments+workflow_run_id (new params structs), resolve to `ResolvedPromptAttachment`, compute `dispatched_content = build_acp_prompt_text(...)`, record `MessageAttachmentBinding` with clean/dispatched content and rollback on pre-dispatch failure only, call `attach_workflow_uploads_to_session` on success.
- `start_workflow_run_handler`/`update_workflow_run_steps_handler` protect upload IDs via `state.protect_attachment_ids(...)` during blocking engine call.
- `routes::map_workflow_error` maps Forbidden->403, TooLarge->413.

- [x] **Step 1: Write failing tests**
Server tests: POST workflow run with attachment-only step succeeds (mock ACP/runner path as existing tests do); update_run_steps protects/binds uploads; bound workflow upload DELETE returns 409; GET content serves workflow-bound pending upload.

- [x] **Step 2: Run to verify fail**
Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-server --test http_ws_api -- --nocapture`

- [x] **Step 3: Implement**
Wire home_dir in runtime, update runner trait impl to new signatures, add attachment resolve/binding/rollback logic, add RAII protect guards in handlers, add error mappings.

- [x] **Step 4: Run tests**
Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-server -- --nocapture`

- [x] **Step 5: Commit**
`git add crates/server/src/workflow_bridge.rs crates/server/src/runtime.rs crates/server/src/routes.rs crates/server/src/attachments.rs crates/server/tests && git commit -m "feat(server): resolve and bind workflow attachments in runner/routes"`

## Task 6: Desktop app state + submit composition

**Files:**
- Modify: `crates/app/src/attachment_state.rs`
- Modify: `crates/app/src/workflow_state.rs`
- Modify: `crates/app/src/state.rs`
- Modify: `crates/app/src/view.rs`
- Test: `crates/app/src/attachment_state.rs`, `crates/app/src/workflow_state.rs`, `crates/app/src/state.rs`

**Interfaces:**
- `can_submit_composer` allows workflow attach when items non-empty (and still allows empty prompt? per spec: returns `!prompt.trim().is_empty() || !items.is_empty() || has_workflow_attach`).
- `WorkflowAttachDraft::build_start_run_input(&self, prompt, target, composer_attachments: &[PromptAttachment])` merges per spec (Append step 0 gets prompt+attachments, TemplateVars merges into first agent_prompt with dedupe/max 10).
- `WorkflowAttachDraft::preview_steps` takes `has_composer_attachments: bool`.
- `WorkspaceState` gains independent `image_lightbox` (not ActiveModal) and workflow step attachment UI state / in_flight upload ids / protected-id aggregation.

- [x] **Step 1: Write failing unit tests**
Tests for can_submit_composer combos, append/template_vars merge and max-10, preview includes attachment-only append, template conversion strips uploads.

- [x] **Step 2: Run tests to verify fail**
Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app attachment_state::tests workflow_state::tests -- --nocapture`

- [x] **Step 3: Implement state changes**
Update can_submit_composer; update build_start_run_input signature+logic; add step attachment mode/state helpers; add image_lightbox field and helpers; update submit_prompt to pass composer attachments and keep drafts on error; sync protected IDs incl in_flight.

- [x] **Step 4: Run tests**
Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app -- --nocapture`

- [x] **Step 5: Commit**
`git add crates/app/src/attachment_state.rs crates/app/src/workflow_state.rs crates/app/src/state.rs crates/app/src/view.rs && git commit -m "feat(app): compose workflow runs with composer attachments"`

## Task 7: Desktop workflow step attachment UI + lightbox

**Files:**
- Modify: `crates/app/src/workflow_view.rs`
- Modify: `crates/app/src/view.rs` (lightbox render/escape priority wiring)

**Interfaces:**
- Step editor renders attachment controls per mode (None/WorkspaceOnly/Full), @ mention uses effective workspace for Existing/chained Continue.
- Run detail renders step attachment chips/thumbnails; click opens independent lightbox.

- [x] **Step 1: Add/adjust focused tests where pure**
Add tests for step attachment mode decisions / effective workspace resolver in workflow_state if extracted.

- [x] **Step 2: Implement UI**
Add attachment strip/buttons/mention/paste/drop handling in step editor; render attachments in run detail; wire image_lightbox overlay and Escape priority.

- [x] **Step 3: Run tests/build**
Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app -- --nocapture`

- [x] **Step 4: Commit**
`git add crates/app/src/workflow_view.rs crates/app/src/view.rs crates/app/src/state.rs && git commit -m "feat(app): add workflow step attachment UI and independent lightbox"`

## Task 8: Web PWA workflow attachments

**Files:**
- Modify: `web/src/lib/workflows.ts`
- Modify: `web/src/lib/attachments.ts` (only if needed)
- Modify: `web/src/components/SessionDetail.tsx`
- Modify: `web/src/components/WorkflowAttachBar.tsx`
- Modify: `web/src/components/WorkflowStepEditor.tsx`
- Modify: `web/src/components/WorkflowTemplateSheet.tsx`
- Modify: `web/src/components/WorkflowRunSheet.tsx`
- Modify: `web/src/components/WorkflowsView.tsx`
- Modify: `web/src/components/AutomationJobSheet.tsx` (prop pass-through only, mode none)
- Test: `web/tests/workflows.test.ts` (and attachments tests if needed)

**Interfaces:**
- `canSubmitComposer` no longer blocks when attachDraft exists with items.
- `buildAttachedWorkflowRunInput` accepts composer attachments; append adds step 0 with attachments; template_vars merges into first agent_prompt; preview supports attachment-only.
- `validateWorkflowSteps`/`sanitizeStepsForTemplate` enforce template upload stripping and attachment rules.
- Step editor gains `attachmentMode` none|workspace_only|full.

- [x] **Step 1: Write failing node tests**
Update/add tests in `web/tests/workflows.test.ts` for canSubmitComposer with attach+attachments, append/template_vars merge, template sanitize strips uploads.

- [x] **Step 2: Run tests to verify fail**
Run: `node --test web/tests/workflows.test.ts`

- [x] **Step 3: Implement TS helpers/components**
Update helpers; wire attachmentMode through step editor/sheets; enable composer mention with attachDraft; add attachment strip/rendering in workflow views; keep AutomationJobSheet attachmentMode none.

- [x] **Step 4: Run checks**
Run: `npm --prefix web run typecheck && node --test web/tests/*.test.ts && npm --prefix web run build`

- [x] **Step 5: Commit**
`git add web/src web/tests web/dist && git commit -m "feat(web): support workflow attachments and composer workflow merge"`

## Task 9: Docs + full verification

**Files:**
- Modify: `docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md`
- Modify: `README.md` (only if status mentions 2E-2 stale)

- [x] **Step 1: Update roadmap/docs**
Mark 2E-2 done when implemented; keep labels consistent.

- [x] **Step 2: Run full gates (capture output)**
Run:
- `npm --prefix web run typecheck`
- `npm --prefix web run build`
- `node --test web/tests/*.test.ts`
- `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check`
- `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings`
- `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace`
- `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo build --bin agent-desk`

- [x] **Step 3: Commit docs**
`git add docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md README.md && git commit -m "docs: mark Stage 2E-2 workflows attachments complete"`
