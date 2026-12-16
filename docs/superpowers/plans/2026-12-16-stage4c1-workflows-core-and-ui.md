# Kế hoạch triển khai Chặng 4C-1 — Workflows Nhiều Bước (Lõi Engine, Server API/Push & UI Cốt Lõi)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Triển khai toàn bộ máy chạy **Workflows nhiều bước** dùng chung giữa **Desktop GPUI** và **Mobile PWA** (không phụ thuộc Kanban): CRUD Templates, chạy/điều khiển Runs (`agent_prompt` `continue`/`new`/`new_sub`/`existing` + `checkpoint`), nội suy biến `{{title}}`/`{{description}}`/`{{prev_output}}`/`{{checkpoint_note}}`, gắn phiên đang chạy (`attachSessionId` → `waitingCurrentTurn`), per-run `autoApprove`, Web Push, đọc overlay read-only từ `hub.db` + lưu `state.db`, và giao diện Workflows cốt lõi + thẻ duyệt Checkpoint trên cả Desktop lẫn Mobile.

**Architecture:**
- **`crates/core`:** Mô hình + validate + overlay lưu trữ (`workflow/{mod.rs, models.rs, store.rs}`), engine máy trạng thái + controls (`workflow/{engine.rs, controls.rs}`) trừu tượng qua `WorkflowSessionRunner` và `WorkflowNotifier`; bổ sung `HubData.workflow_{templates,runs}` (`hub_reader.rs`), `AutoApproveManager::effective_config()` (`auto_approve.rs`), `StartSessionOptions::on_create_failed` + `SendPromptOptions` (`acp/manager.rs`), và `prepend_hidden_context` (`branch.rs`).
- **`crates/server`:** `ServerWorkflowRunner` + `ServerWorkflowNotifier` (`workflow_bridge.rs`), cache `ServerLiveState::last_completed_outputs` (`live.rs`), một `Arc<WorkflowEngine>` duy nhất trong `start_inner` (`runtime.rs`) + `EmbeddedServerHandle::workflow_engine()`, `reconcile_on_startup`, định tuyến `TurnCompleted` sau khi nhả khóa `live`, 16 REST endpoints `/api/workflows/*` + `StateResponse.{workflowTemplates, workflowRuns}` + guard `409 session_locked_by_workflow` / `409 session_in_workflow` (`routes.rs`).
- **`crates/app`:** Tách pure state vào `workflow_state.rs` (gắn trong `WorkspaceState` ở `state.rs`: `ChatViewMode::Workflows`, `ActiveModal::Workflow{TemplateEditor,RunLauncher}`, `ComposerEligibility::DisabledWorkflowLocked`, giữ `queued_prompts` khi gắn active workflow); dựng UI GPUI ở `workflow_view.rs` + nối Sidebar badge, reload sync, Status Strip, inline `WorkflowCheckpointCard` và live guard vào `view.rs`.
- **`web/` & `web/dist/`:** Cập nhật `types.ts`, `api.ts`, `App.tsx`, `SessionInbox.tsx`, `SessionDetail.tsx`; tạo `lib/workflows.ts`, `WorkflowCheckpointCard.tsx`, `WorkflowTemplateSheet.tsx`, `WorkflowRunSheet.tsx`, `WorkflowsView.tsx`, `tests/workflows.test.ts`; cập nhật `styles.css` và rebuild `web/dist/`.

**Tech Stack:** Rust `2024`, GPUI `0.2.2`, `rusqlite 0.32`, `tokio 1`, `axum 0.8`, React 19, TypeScript 5, Vite 6 (**0 dependency mới trên toàn workspace**).

**Spec:** [2026-12-16-stage4c1-workflows-core-and-ui-design.md](../specs/2026-12-16-stage4c1-workflows-core-and-ui-design.md)

## Global Constraints
- **0 dependency ngoài mới:** Giữ nguyên hoàn toàn `Cargo.toml`, `Cargo.lock`, `crates/{core,server,app}/Cargo.toml`, `web/package.json`, `web/package-lock.json`.
- **Ranh giới crate (`AGENTS.md`):** `crates/core` chỉ dùng `std`, `rusqlite`, `serde`, `serde_json` (cấm `tokio`, `axum`, `reqwest`, `regex`, `uuid`, `gpui`); `crates/server` cấm `gpui`.
- **Bảo toàn dữ liệu ngoài:** `~/.agent-manager/hub.db`, `~/.gemini/antigravity/conversation_summaries.db`, và `~/.gemini/antigravity/brain/` luôn chỉ đọc (read-only); `reconcile_on_startup` hạ run `running` từ `hub.db` sang `paused` chỉ lưu vào `~/.agent-desk/state.db`.
- **Một `WorkflowEngine` duy nhất:** Khởi tạo đúng 1 `Arc<WorkflowEngine>` bên trong `EmbeddedServerHandle` (`crates/server`); Desktop GPUI dùng chung instance đó và hiển thị trạng thái tạm không khả dụng nếu `server_handle == None` (xung đột cổng).
- **Kỷ luật khóa (Lock Discipline):** Không bao giờ giữ `WorkflowEngine::mu` khi gọi `WorkflowSessionRunner`, `WorkflowNotifier`, hay `AutoApproveManager` sweep; trong `agent-desk-acp-bridge` luôn áp dụng `ServerLiveState::apply_acp_event` + phát `AcpEvent` và **nhả khóa `live`** trước khi gọi `WorkflowEngine::handle_session_*`; `AutoApproveManager` dynamic provider chỉ đọc `Arc<RwLock<HashSet<String>>>` của engine (không bao giờ chạm `WorkflowEngine::mu` hay SQLite).
- **Chuẩn hóa wire JSON:** Mọi timestamp workflow serialize `i64` / `Option<i64>` epoch ms (deserialize chấp nhận cả RFC3339 từ `hub.db`); `POST /api/workflows/runs/{id}/checkpoint` dùng key `action` (`serde(alias = "decision")`); xóa/đổi project phiên trong active run trả `409 session_in_workflow`; prompt vào phiên đang chạy bước workflow trả `409 session_locked_by_workflow`; gắn `attachSessionId`/`existing` vào phiên có queue trả `409 session_has_queue`, còn phiên chạy ngoài IDE trả `409 session_active`.
- **An toàn code & UI:** Không `.unwrap()`/`.expect()` trong code sản phẩm; dùng `saturating_*` và cắt chuỗi UTF-8 theo biên `char`; giữ đủ IME guard + `Escape` + focus restore trên GPUI; không dùng `window.confirm()` / `window.prompt()` trên Mobile PWA.
- **macOS Toolchain & Cổng kiểm tra (`AGENTS.md`):** Luôn dùng `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` với `cargo`/`git`, đặt `NotificationTimeoutSeconds` (60–120s), chạy sandboxed trước và chỉ dùng `BypassSandbox: true` cho lệnh test socket localhost hoặc `.git/index.lock` khi sandbox chặn; mọi test socket dùng bounded accept timeout; vượt qua 7 cổng kiểm tra cuối chặng với 0 error, 0 warning.

## Review Focus
1. **Cache output ACP live ưu tiên trước `transcript.jsonl` & nhả khóa `live` trước `WorkflowEngine`:** Tránh `{{prev_output}}` bị rỗng/lạc hậu khi Turn 2 chưa flush đĩa hoặc ở mock test, và không deadlock khi `ServerWorkflowRunner` đọc `ServerLiveState` → ghim test ở **Task 2 & Task 3**.
2. **Chống race giữa 2 luồng `acp_rx` và xung đột hàng chờ Desktop `queued_prompts`:** Chặn `attachSessionId`/`existing` khi có queue (`409 session_has_queue`), giữ `queued_prompts` tạm dừng suốt vòng đời active run (kể cả `waiting_current_turn`, `waiting_checkpoint`, `paused`), và re-check `workflow_engine.has_active_run_for_session` ngay trước khi `view.rs` bắn queued prompt → ghim test ở **Task 2, Task 3, Task 4 & Task 5**.
3. **Phân biệt `is_local_busy` vs `is_external_busy` (IDE ngoài) & cô lập `hub.db`:** `reconcile_on_startup` 2-pass chỉ giữ `Running` theo `is_local_busy` và ghi `Paused` sang `state.db` không đụng `hub.db`; gắn vào phiên `is_external_busy` bị từ chối `409 session_active` để không treo vĩnh viễn ở `waitingCurrentTurn` → ghim test ở **Task 2 & Task 3**.
4. **Cô lập transient `autoApprove` của Workflow & kế thừa sang Runtime Subagent:** `AutoApproveManager::effective_config()` tự duyệt cả ACP/Hook subagent qua `effective_session_id` và sweep ngay khi bật `POST .../auto-approve`, thu hồi ngay khi finish/cancel/pause-off, trong khi `snapshot()` và `state.db` hoàn toàn không bị ghi thêm phiên tạm → ghim test ở **Task 1, Task 2 & Task 3**.
5. **Ranh giới guard `is_session_locked_by_running_step` vs `has_active_run_for_session`, contract `action`/`session_in_workflow`, offline degrade & Web no-confirm:** Cho phép chat tay khi `Paused`/`WaitingCheckpoint` nhưng khóa khi bước đang `Running` (`409 session_locked_by_workflow`); `CheckpointCard` gửi `action`; Desktop fallback thông báo gọn khi `server_handle == None`; Mobile dùng bottom-sheet confirm riêng → ghim test ở **Task 3, Task 4, Task 5 & Task 6**.

## Tổng quan cấu trúc file & 6 Task

| Task | Crate / Thư mục | Trọng tâm & File chính |
| :--- | :--- | :--- |
| **Task 1** | `crates/core` | `workflow/{mod.rs, models.rs, store.rs}`, `lib.rs`, `models.rs` (`pub(crate)` serde helpers), `hub_reader.rs` (`workflow_{template,run}`), `auto_approve.rs` (`set_dynamic_session_provider`, `effective_config`), `acp/manager.rs` (`StartSessionOptions::on_create_failed`, `SendPromptOptions`, `effective_config()`), `branch.rs` (`prepend_hidden_context`). |
| **Task 2** | `crates/core` | `workflow/{engine.rs, controls.rs, mod.rs}`: `WorkflowSessionRunner`, `WorkflowNotifier`, `WorkflowEngine` đầy đủ state machine (`start_run`, `attachSessionId`, `continue`/`new`/`new_sub`/`existing` FIFO, `in_flight_dispatch`, `checkpoint`, `pause`/`resume`/`decide_checkpoint`/`cancel`/`update_run_steps`/`update_run_project`/`set_run_auto_approve`/`delete_run`, `reconcile_on_startup`, `auto_approve_sessions`, `render_step_prompt`, `extract_latest_assistant_output`). |
| **Task 3** | `crates/server` | Tạo `workflow_bridge.rs`; sửa `lib.rs`, `live.rs` (`last_completed_outputs`), `runtime.rs` (sở hữu 1 `Arc<WorkflowEngine>`, `reconcile_on_startup`, wire `auto_approve`, định tuyến `handle_acp_bridge_event` sau khi nhả `live`, coordinated stop), `routes.rs` (16 routes + `StateResponse` + guards `409` + hook `effective_config`), `tests/http_ws_api.rs`. |
| **Task 4** | `crates/app` *(Pure State)* | Tạo `workflow_state.rs`; sửa `main.rs`, `state.rs` (`ChatViewMode::Workflows`, `ComposerEligibility::DisabledWorkflowLocked`, `ActiveModal::Workflow{TemplateEditor,RunLauncher}`, giữ `queued_prompts`, guard xóa/đổi project), bổ sung nhánh compile tối thiểu & `format_metadata_error` ở `view.rs`. |
| **Task 5** | `crates/app` *(GPUI UI)* | Tạo `workflow_view.rs`; sửa `main.rs` & `view.rs` (Sidebar `"Workflows"` + badge, đồng bộ snapshot templates/runs, màn hình Runs/Templates + Timeline + Modals dùng `ComposerInput` IME/Escape, in-session Workflow Status Strip + inline `WorkflowCheckpointCard` + khóa Composer + anti-race queue check + offline degrade). |
| **Task 6** | `web/` & `web/dist/` | Tạo `web/src/lib/workflows.ts`, `WorkflowCheckpointCard.tsx`, `WorkflowTemplateSheet.tsx`, `WorkflowRunSheet.tsx`, `WorkflowsView.tsx`, `web/tests/workflows.test.ts`; sửa `types.ts`, `api.ts`, `App.tsx`, `SessionInbox.tsx`, `SessionDetail.tsx`, `styles.css`; rebuild `web/dist/` và chạy đủ 7 gates. |

---

### Task 1: `crates/core` — Domain Models, Store Overlay (`hub.db` + `state.db`), AutoApprove Provider & ACP Hooks

**Files:**
- Create: `crates/core/src/workflow/mod.rs`
- Create: `crates/core/src/workflow/models.rs`
- Create: `crates/core/src/workflow/store.rs`
- Modify: `crates/core/src/lib.rs:1-20`
- Modify: `crates/core/src/models.rs:480-551`
- Modify: `crates/core/src/hub_reader.rs:17-85, 290-450`
- Modify: `crates/core/src/auto_approve.rs:208-259`
- Modify: `crates/core/src/branch.rs:50-120`
- Modify: `crates/core/src/acp/manager.rs:188-208, 355-445, 785-850, 1365-1425`

**Interfaces:**
- **Produces (`workflow::models` / `workflow`):**
  - `pub enum WorkflowError { NotFound { code: &'static str, message: String }, InvalidInput { code: &'static str, message: String }, Conflict { code: &'static str, message: String }, InvalidTransition { code: &'static str, message: String }, RunnerUnavailable(String), Storage(CoreError) }` + `WorkflowError::code(&self) -> Option<&'static str>`.
  - `pub enum WorkflowStepKind { AgentPrompt, Checkpoint, UpdateTaskStatus }` (`#[serde(rename_all = "snake_case")]`)
  - `pub enum WorkflowSessionMode { Continue, New, NewSub, Existing }`
  - `pub enum WorkflowRetrySessionMode { Reuse, New }`
  - `pub enum WorkflowStepStatus { Pending, Running, Waiting, Completed, Failed, Skipped }`
  - `pub enum WorkflowRunStatus { Running, WaitingCheckpoint, Paused, Completed, Failed, Cancelled }` + `WorkflowRunStatus::is_active(self) -> bool`
  - `pub struct WorkflowStepSpec { pub id: String, pub title: String, pub kind: WorkflowStepKind, pub prompt: String, pub attachments: Vec<PromptAttachment>, pub session_mode: Option<WorkflowSessionMode>, pub target_session_id: String, pub subagent_id: String, pub agent_type: Option<AgentType>, pub model: String, pub hidden_context: String, pub target_status: String }` *(deserialize rỗng `agentType`/`sessionMode` -> `None`)*
  - `pub struct WorkflowTemplate { pub id: String, pub name: String, pub description: String, pub default_project_name: String, pub default_agent: Option<AgentType>, pub auto_approve: bool, pub steps: Vec<WorkflowStepSpec>, pub created_at_ms: i64, pub updated_at_ms: i64 }`
  - `pub struct WorkflowStepRun { #[serde(flatten)] pub spec: WorkflowStepSpec, pub status: WorkflowStepStatus, pub rendered_prompt: String, pub session_id: String, pub output_summary: String, pub note: String, pub pending_retry_note: String, pub pending_retry_mode: Option<WorkflowRetrySessionMode>, pub error_message: String, pub attempts: usize, pub started_at_ms: Option<i64>, pub finished_at_ms: Option<i64> }`
  - `pub struct WorkflowRun { pub id: String, pub template_id: String, pub template_name: String, pub name: String, pub node_id: String, pub project_name: String, pub workspace_path: String, pub task_id: String, pub attached_session_id: String, pub parent_session_id: String, pub group_id: String, pub session_title: String, pub default_agent: AgentType, pub auto_approve: bool, pub input_title: String, pub input_description: String, pub initial_output: String, pub status: WorkflowRunStatus, pub current_step_index: isize, pub waiting_current_turn: bool, pub waiting_target_session_id: String, pub current_session_id: String, pub session_ids: Vec<String>, pub pause_reason: String, pub error_message: String, pub steps: Vec<WorkflowStepRun>, pub created_at_ms: i64, pub updated_at_ms: i64, pub finished_at_ms: Option<i64> }`
  - Constants: `DEFAULT_WORKFLOW_NODE_ID = "mac-mini-local"`, `MAX_WORKFLOW_NAME_CHARS = 120`, `MAX_STEP_TITLE_CHARS = 120`, `MAX_PREV_OUTPUT_CHARS = 4000`, `MAX_WORKFLOW_SESSION_TITLE_CHARS = 200`, `MAX_FINISHED_WORKFLOW_RUNS_IN_STATE = 30`, `VALID_WORKFLOW_TASK_STATUSES`.
  - Functions: `next_template_id(now_ms)`, `next_run_id(now_ms)`, `next_step_id(now_ms)`, `validate_workflow_step_specs(steps: &[WorkflowStepSpec], allow_empty: bool, is_template: bool, reject_non_antigravity: bool) -> Result<Vec<WorkflowStepSpec>, WorkflowError>`, `step_specs_to_runs(specs: &[WorkflowStepSpec]) -> Vec<WorkflowStepRun>`, `truncate_chars(text: &str, max_chars: usize) -> String`, `tail_chars(text: &str, max_chars: usize) -> String`.
- **Produces (`workflow::store`):**
  - Buckets: `BUCKET_WORKFLOW_TEMPLATE`, `BUCKET_WORKFLOW_RUN`, `BUCKET_DELETED_WORKFLOW_TEMPLATE`, `BUCKET_DELETED_WORKFLOW_RUN`.
  - Functions: `list_workflow_templates(paths, store)`, `get_workflow_template(paths, store, id)`, `upsert_workflow_template(store, tpl)`, `delete_workflow_template(paths, store, id, now_ms)`, `list_workflow_runs(paths, store)`, `list_workflow_runs_for_state(paths, store, max_finished)`, `get_workflow_run(paths, store, id)`, `upsert_workflow_run(store, run)`, `delete_workflow_run(paths, store, id, now_ms)`.
- **Produces (`hub_reader`, `auto_approve`, `acp::manager`, `branch`):**
  - `HubData.workflow_templates: HashMap<String, WorkflowTemplate>`, `HubData.workflow_runs: HashMap<String, WorkflowRun>`
  - `AutoApproveManager::set_dynamic_session_provider(&self, provider: Arc<dyn Fn() -> HashSet<String> + Send + Sync>)` and `AutoApproveManager::effective_config(&self) -> AutoApproveConfig`
  - `StartSessionOptions::on_create_failed: Option<Box<dyn FnOnce(String) + Send>>`, `pub struct SendPromptOptions { pub model: Option<String>, pub dispatched_prompt: Option<String> }`, `AcpManager::send_prompt_with_options(...)`
  - `branch::prepend_hidden_context(hidden_context: &str, prompt: &str) -> String`

- [ ] **Step 1: Viết unit tests FAIL cho Task 1 (`workflow::models`, `workflow::store`, `hub_reader`, `auto_approve`, `acp::manager`, `branch`)**
  - `workflow::models::tests`:
    - `workflow_serde_decodes_go_rfc3339_and_legacy_fields_while_emitting_epoch_ms`: deserialize JSON mẫu Go (`createdAt` RFC3339, `agentType: ""`, `sessionMode: ""`, `kind: "update_task_status"`, `attachments`, `subagentId`), kiểm tra serialize lại dùng `i64` epoch ms, `"agent_prompt"`/`"checkpoint"`.
    - `validate_workflow_step_specs_enforces_template_existing_rejection_and_step_ids`: template từ chối `SessionMode::Existing`, run cho phép `Existing` khi có `target_session_id` và xóa `agent_type`/`model`, bước trùng/rỗng ID tự cấp `wfs-...`, từ chối step có `AgentType::Codex` khi `reject_non_antigravity = true`.
  - `workflow::store::tests`:
    - `overlay_merges_readonly_hub_db_with_state_db_tombstones_and_caps_finished_at_30`: chèn 1 template + 35 finished run + 2 active run vào temp `hub.db` (mở check file hash/mtime không đổi!), ghi đè 1 template & 1 finished run vào `state.db`, xóa 1 run khỏi `hub.db` (ghi tombstone) → kiểm tra `list_workflow_runs_for_state(30)` trả **2 active + 30 finished** theo đúng thứ tự active trước rồi `updatedAt DESC, id ASC`, từ chối `delete_workflow_run` khi active (`Conflict`), và `hub.db` nguyên vẹn.
  - `hub_reader::tests`: `read_hub_data_loads_workflow_buckets_and_warns_on_corrupt_json`.
  - `auto_approve::tests`: `dynamic_session_provider_merges_into_effective_config_without_polluting_snapshot`: xác nhận `effective_config().is_scope_active("wf-sess", None) == true` trong khi `snapshot().sessions` vẫn rỗng!
  - `branch::tests`: `prepend_hidden_context_merges_without_nested_sentinels`.
  - `acp::manager::tests`:
    - `start_session_failure_invokes_on_create_failed_callback` và `send_prompt_with_options_dispatches_hidden_context_while_emitting_clean_turn_started`.

- [ ] **Step 2: Chạy test xác nhận FAIL**
  Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-core workflow auto_approve prepend_hidden_context`
  Expected: FAIL (`workflow` module & methods chưa tồn tại).

- [ ] **Step 3: Triển khai các thay đổi ở `crates/core`**
  - Xuất `pub(crate)` `deserialize_timestamp_ms`, `deserialize_opt_timestamp_ms`, `deserialize_null_default` trong `models.rs`.
  - Viết `workflow/models.rs` và `workflow/store.rs` (dùng `SettingsStore` transactional delete/upsert + read-only `read_hub_data` overlay; không viết vào `hub.db`).
  - Mở rộng `hub_reader.rs` (`HUB_BUCKETS_SQL` thêm `'workflow_template'`, `'workflow_run'`).
  - Mở rộng `auto_approve.rs` thêm `DynamicSessionProvider` (`Mutex<Option<...>>` hoặc `RwLock<Option<...>>`, tách lock khỏi `inner` hoặc khóa sau/không giữ `inner` khi gọi `provider()` -> đọc `self.snapshot()` trước, gọi `provider()` ngoài `inner`, rồi hợp nhất vào clone!).
  - Thêm `prepend_hidden_context` vào `branch.rs` (gộp an toàn nếu `prompt` đã bắt đầu bằng `HANDOFF_START_MARKER` để không lồng sentinel).
  - Thêm `on_create_failed` trên `StartSessionOptions` (`acp/manager.rs`), `SendPromptOptions` + `send_prompt_with_options` (worker truyền `dispatched_prompt.unwrap_or(prompt)` cho `session/prompt`), và cập nhật dòng `1371` trong `acp/manager.rs` dùng `mgr.effective_config()`.

- [ ] **Step 4: Chạy kiểm tra Task 1**
  Run:
  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy -p agent-desk-core --all-targets -- -D warnings
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-core -- --test-threads=1
  ```
  *(Lưu ý: với 5 test socket localhost trong `hooks.rs`/`antigravity_ls.rs`, nếu sandbox chặn thì chạy lại với `BypassSandbox: true`.)*
  Expected: Toàn bộ unit tests `agent-desk-core` PASS, 0 warning.

- [ ] **Step 5: Commit Task 1**
  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git add crates/core/src
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git commit -m "feat(core): add workflow models, overlay storage, dynamic auto-approve, and ACP hooks"
  ```

---

### Task 2: `crates/core` — `WorkflowEngine` State Machine, Prompt Interpolation, Controls & Startup Reconcile

**Files:**
- Create: `crates/core/src/workflow/engine.rs`
- Create: `crates/core/src/workflow/controls.rs`
- Modify: `crates/core/src/workflow/mod.rs`

**Interfaces:**
- **Consumes:** `workflow::{models, store}`, `metadata::resolve_root_session_id`, `models::{AgentType, ChatMessage, SessionStatus}`, `workspace::WorkspacePaths`, `settings_store::SettingsStore`, `branch::prepend_hidden_context`.
- **Produces (`workflow`):**
  - `pub struct WorkflowSessionRef { pub id: String, pub workspace_path: String, pub project_name: String, pub title: String, pub summary: String, pub agent_type: AgentType, pub status: SessionStatus, pub is_local_busy: bool, pub is_external_busy: bool, pub has_queued_prompts: bool, pub parent_session_id: String, pub group_id: String }`
  - `pub struct WorkflowPushAlert { pub kind: String, pub tag: String, pub title: String, pub body: String, pub url: String, pub session_id: String }`
  - `pub trait WorkflowSessionRunner: Send + Sync { ... }` & `pub trait WorkflowNotifier: Send + Sync { fn on_state_changed(&self); fn on_push(&self, alert: WorkflowPushAlert); fn sweep_auto_approve_for_run(&self); }`
  - Payloads: `TemplateInput`, `StartRunInput`, `ResumeRunAction` (`Retry` | `Skip`), `ResumeRunInput`, `CheckpointDecisionAction` (`Continue` | `Retry` | `Cancel`), `CheckpointDecisionInput`, `CancelRunInput`, `UpdateRunProjectInput`.
  - `pub struct WorkflowEngineConfig { pub paths: WorkspacePaths, pub settings_store: Option<Arc<SettingsStore>>, pub runner: Option<Arc<dyn WorkflowSessionRunner>>, pub notifier: Option<Arc<dyn WorkflowNotifier>>, pub node_id: String }`
  - `pub struct WorkflowEngine` methods:
    - `new(cfg: WorkflowEngineConfig) -> Self`
    - `auto_approve_session_snapshot(&self) -> HashSet<String>`
    - `reconcile_on_startup(&self)`
    - `list_templates(&self) -> Result<Vec<WorkflowTemplate>, WorkflowError>`
    - `get_template(&self, id: &str) -> Result<WorkflowTemplate, WorkflowError>`
    - `create_template(&self, input: TemplateInput, now_ms: i64) -> Result<WorkflowTemplate, WorkflowError>`
    - `update_template(&self, id: &str, input: TemplateInput, now_ms: i64) -> Result<WorkflowTemplate, WorkflowError>`
    - `delete_template(&self, id: &str, now_ms: i64) -> Result<(), WorkflowError>`
    - `list_runs(&self, status: Option<&str>, project: Option<&str>, session_id: Option<&str>) -> Result<Vec<WorkflowRun>, WorkflowError>`
    - `list_runs_for_state(&self, max_finished: usize) -> Result<Vec<WorkflowRun>, WorkflowError>`
    - `get_run(&self, id: &str) -> Result<WorkflowRun, WorkflowError>`
    - `start_run(&self, input: StartRunInput, now_ms: i64) -> Result<WorkflowRun, WorkflowError>`
    - `pause_run(&self, id: &str, now_ms: i64) -> Result<WorkflowRun, WorkflowError>`
    - `resume_run(&self, id: &str, input: ResumeRunInput, now_ms: i64) -> Result<WorkflowRun, WorkflowError>`
    - `decide_checkpoint(&self, id: &str, input: CheckpointDecisionInput, now_ms: i64) -> Result<WorkflowRun, WorkflowError>`
    - `cancel_run(&self, id: &str, input: CancelRunInput, now_ms: i64) -> Result<WorkflowRun, WorkflowError>`
    - `update_run_steps(&self, id: &str, steps: Vec<WorkflowStepSpec>, now_ms: i64) -> Result<WorkflowRun, WorkflowError>`
    - `update_run_project(&self, id: &str, input: UpdateRunProjectInput, now_ms: i64) -> Result<WorkflowRun, WorkflowError>`
    - `set_run_auto_approve(&self, id: &str, enabled: bool, now_ms: i64) -> Result<WorkflowRun, WorkflowError>`
    - `delete_run(&self, id: &str, now_ms: i64) -> Result<(), WorkflowError>`
    - `handle_session_completed(&self, session_id: &str, now_ms: i64) -> bool`
    - `handle_session_error(&self, session_id: &str, error_msg: &str, now_ms: i64) -> bool`
    - `handle_session_stopped(&self, session_id: &str, now_ms: i64) -> bool`
    - `is_session_locked_by_running_step(&self, session_id: &str) -> bool`
    - `has_active_run_for_session(&self, session_id: &str) -> bool`
    - `find_editable_step_start_index(run: &WorkflowRun) -> usize`
    - `wait_dispatches_for_test(&self)` / `shutdown(&self)`
  - Helpers: `render_step_prompt(run, step_index, retry_note)`, `extract_latest_assistant_output(live_output, messages, summary)`, `is_tool_only_message_content(content)`.

- [ ] **Step 1: Viết unit tests FAIL cho `workflow::engine` và `workflow::controls` (với `FakeRunner` & `FakeNotifier`)**
  - `render_step_prompt_interpolates_single_pass_tail_4000_and_notes`: thay `{{title}}`, `{{description}}`, `{{prev_output}}` (>4000 ký tự tiếng Việt chỉ giữ đuôi 4000 `char`), `{{checkpoint_note}}`, không nội suy lại giá trị chứa `{{title}}`, tự append reviewer/retry note khi thiếu `{{checkpoint_note}}`.
  - `engine_runs_multi_step_continue_new_sub_1_level_and_checkpoint`: Step 0 (`new`) → Step 1 (`new_sub`, kiểm tra `parent_session_id` luôn làm phẳng tối đa 1 cấp và title `Base — Step` ≤ 200 char) → Step 2 (`update_task_status` tự `Skipped("No linked Task")`) → Step 3 (`checkpoint` dừng `WaitingCheckpoint` + phát push `"wf-cp-..."`) → `decide_checkpoint(Continue, note)` → Step 4 (`continue` nhận `checkpoint_note` & `prev_output`) → `Completed` + push `"wf-done-..."`.
  - `checkpoint_retry_rewinds_steps_with_reuse_or_new_session_and_cancel_stops`: test `decide_checkpoint(Retry, target_step_index, Reuse|New, note)` xóa `output_summary`/`error` các bước giữa, gắn `pending_retry_note`, và `cancel_run(stop_active_session: true)` gọi `runner.stop_session`.
  - `attach_session_id_and_existing_enforce_local_busy_queue_and_external_ide_guards`:
    - `is_local_busy = true` → `waiting_current_turn = true`, `current_step_index = -1`; sau `handle_session_completed` trả `true`, trích `initial_output` và chạy Step 0;
    - `has_queued_prompts = true` → `Err(Conflict("session_has_queue", ...))`;
    - `is_external_busy = true` → `Err(Conflict("session_active", ...))`;
    - 2 run cùng target `existing` đang bận → xếp hàng đợi FIFO `(created_at_ms, id)` và đánh thức tuần tự qua `wake_waiting_target_run_locked`.
  - `in_flight_dispatch_early_completion_does_not_hang_run`: `FakeRunner` phát `handle_session_completed` ngay bên trong `start_new_session` trước khi hàm trả về → run vẫn chuyển sang bước tiếp theo sạch sẽ.
  - `reconcile_on_startup_pauses_stale_runs_by_local_busy_only_and_keeps_hub_db_readonly`: run `Running` trong `hub.db` & `state.db` có `is_local_busy = false` đều hạ về `Paused("Interrupted by server restart")` lưu sang `state.db` (`hub.db` giữ nguyên), dù `status` trên snapshot vẫn là `Running`; Pass 1 xử lý trực tiếp trước Pass 2 waiters.
  - `auto_approve_sessions_tracks_active_runs_and_clears_on_completion_or_cancel`: bật `set_run_auto_approve(true)` cập nhật `auto_approve_session_snapshot()` + gọi `notifier.sweep_auto_approve_for_run()`, và tự gỡ khỏi snapshot khi `Completed` / `Cancelled` / `set_run_auto_approve(false)`.
  - `pause_resume_retry_skip_update_steps_and_project_controls`: test đầy đủ `Pause`, `Resume(Retry New/Reuse)`, `Resume(Skip)`, `UpdateRunSteps` giữ locked prefix & validate tail rỗng khi `editable_start > 0`, `UpdateRunProject`, và `DeleteRun` từ chối active (`409`).

- [ ] **Step 2: Chạy test xác nhận FAIL**
  Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-core workflow`
  Expected: FAIL (`WorkflowEngine` chưa tồn tại).

- [ ] **Step 3: Triển khai `workflow/engine.rs` & `workflow/controls.rs`**
  - Viết `WorkflowEngine` sử dụng `Arc<WorkflowEngineInner>` chứa `mu: Mutex<EngineState>` (theo dõi `in_flight_dispatch`, danh sách `JoinHandle` dispatch nền), `auto_approve_sessions: Arc<RwLock<HashSet<String>>>`.
  - Đảm bảo mọi hàm luôn cập nhật `state.db` trước khi cập nhật `auto_approve_sessions`, **nhả khóa `mu`** trước khi gọi `runner`, `notifier` hoặc spawn dispatch worker `std::thread::Builder::new().name("workflow-dispatch")`.
  - Hỗ trợ `reconcile_on_startup`, `update_run_steps`, `update_run_project`, `pause_run`, `resume_run`, `decide_checkpoint`, `cancel_run`, `set_run_auto_approve`, `delete_run`.

- [ ] **Step 4: Chạy kiểm tra Task 2**
  Run:
  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy -p agent-desk-core --all-targets -- -D warnings
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-core -- --test-threads=1
  ```
  Expected: Toàn bộ `agent-desk-core` tests PASS, 0 warning.

- [ ] **Step 5: Commit Task 2**
  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git add crates/core/src/workflow
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git commit -m "feat(core): implement WorkflowEngine state machine, controls, and startup reconcile"
  ```

---

### Task 3: `crates/server` — `workflow_bridge.rs`, Live Output Cache, REST API, WS/Push & Session Guards

**Files:**
- Create: `crates/server/src/workflow_bridge.rs`
- Modify: `crates/server/src/lib.rs`
- Modify: `crates/server/src/live.rs:58-180`
- Modify: `crates/server/src/runtime.rs:38-140, 405-740`
- Modify: `crates/server/src/routes.rs:88-200, 765-890, 1340-1415, 1930-1967, 2140-2220, 2465-2520`
- Test: `crates/server/tests/http_ws_api.rs`

**Interfaces:**
- **Consumes:** `agent_desk_core::workflow::*`, `agent_desk_core::acp::{AcpManager, SendPromptOptions, StartSessionOptions}`, `agent_desk_core::auto_approve::AutoApproveManager`, `agent_desk_core::metadata::{link_new_session_group_raw, link_new_session_parent_raw, set_session_title_raw}`.
- **Produces (`crates/server`):**
  - `EmbeddedServerHandle::workflow_engine(&self) -> Arc<WorkflowEngine>`
  - `AppServerState.workflow_engine: Option<Arc<WorkflowEngine>>`
  - `ServerLiveState.last_completed_outputs: HashMap<String, String>`
  - `ServerWorkflowRunner` (triển khai `WorkflowSessionRunner`, dùng `ServerLiveState::last_completed_outputs` → `load_session_messages_with_store` → `session.summary`; kiểm tra `is_local_busy` qua `AcpManager` + `live` + `hook_bridge`, `is_external_busy` qua snapshot không có local turn, `has_queued_prompts` qua `queued_sessions`; `start_new_session` chờ kết quả handshake qua `mpsc::sync_channel(1)` và gắn `parent`/`group`/`title` ngay trong `on_created` + broadcast `Resync`).
  - `ServerWorkflowNotifier` (bắn `emit_metadata_resync_parts`, `push_tx`, và sweep auto-approve pending ACP + Hook permissions với `auto_approve.effective_config()`).
  - 16 HTTP routes `/api/workflows/templates*` & `/api/workflows/runs*`, `StateResponse.{workflow_templates, workflow_runs}`, `409 session_locked_by_workflow` ở `send_session_prompt`, `409 session_in_workflow` ở `delete_session_handler` & `set_session_project_handler`.

- [ ] **Step 1: Viết unit & integration tests FAIL (`live.rs`, `runtime.rs`, `tests/http_ws_api.rs`)**
  - `live::tests::turn_completed_caches_non_tool_assistant_output_and_turn_started_clears_it`.
  - `tests/http_ws_api.rs`:
    - `workflow_templates_and_runs_crud_enforce_auth_limits_and_state_response`: kiểm tra `401` khi thiếu PIN, Template CRUD (`existing` trả `400`), `POST /api/workflows/runs` & `GET /api/state` trả đủ `workflowTemplates` + `workflowRuns`, body > 1 MiB trả `413`.
    - `workflow_multi_step_advances_on_acp_turn_completed_uses_live_output_and_pushes_checkpoint`: giả lập `agy acp` chạy Step 0 (`new`) → `TurnCompleted` (không tạo `transcript.jsonl`, kiểm tra Step 1 nhận `{{prev_output}}` từ `last_completed_outputs`, đồng thời **không** bắn push `"Agent đã hoàn tất"`) → Step 1 (`checkpoint` bắn Web Push `"wf-cp-..."` tới mock gateway) → `POST .../checkpoint` với `{ "action": "continue", "note": "check edge" }` (cũng test alias `"decision"`) → Step 2 hoàn tất & bắn push `"wf-done-..."`.
    - `workflow_session_guards_block_manual_prompt_delete_project_and_queue_attach`:
      - khi bước đang `Running`: `POST /api/sessions/{id}/prompt` trả `409 session_locked_by_workflow`;
      - khi `Paused` hoặc `WaitingCheckpoint`: `POST .../prompt` chạy bình thường, nhưng `DELETE /api/sessions/{id}` & `PUT /api/sessions/{id}/project` vẫn trả `409 session_in_workflow`;
      - khi `queued_sessions` có `sid`: `POST /api/workflows/runs` với `attachSessionId = sid` trả `409 session_has_queue`.
    - `workflow_auto_approve_sweeps_pending_and_inherits_subagent_without_mutating_snapshot`: bật `POST /api/workflows/runs/{id}/auto-approve { "enabled": true }` → sweep cả quyền Hook/ACP đang chờ (bao gồm subagent của phiên workflow), trong khi `GET /api/state` vẫn trả `autoApprove.sessions` rỗng!

- [ ] **Step 2: Chạy test xác nhận FAIL**
  Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-server --test http_ws_api workflow`
  Expected: FAIL (chưa có route `/api/workflows/*`).

- [ ] **Step 3: Triển khai `workflow_bridge.rs`, `live.rs`, `runtime.rs`, `routes.rs`**
  - Cập nhật `live.rs` lưu `last_completed_outputs`.
  - Viết `workflow_bridge.rs`: `ServerWorkflowRunner` & `ServerWorkflowNotifier`. Lưu ý: ở `start_new_session` / `send_prompt` dùng `validate_workspace_dir` (tôn trọng `allowed_roots`); gắn `on_created` cập nhật title/parent/group vào `SettingsStore` và `broadcast_resync`; ở `stop_session` dùng helper đồng bộ `stop_session_coordinated` (hủy hook permissions + `acp.cancel_session` + LS-cancel active subagents nếu có).
  - Trong `runtime.rs`: dựng `Arc<WorkflowEngine>` trong `start_inner`, gắn `auto_approve.set_dynamic_session_provider`, chạy `workflow_engine.reconcile_on_startup()`, cập nhật `EmbeddedServerHandle::shutdown` gọi `workflow_engine.shutdown()`, và sửa `handle_acp_bridge_event` nhả khóa `live` trước khi gọi `workflow_engine.handle_session_{stopped,error,completed}`.
  - Trong `routes.rs`: thêm 16 endpoints workflow + map `WorkflowError`, mở rộng `StateResponse`, thêm guards `409` ở `send_session_prompt`, `delete_session_handler`, `set_session_project_handler`, cập nhật `set_auto_approve` sweep và `hook_pre_tool_use` dùng `state.auto_approve.effective_config()`, và cập nhật `stop_session_coordinated` gọi `workflow_engine.handle_session_stopped`.

- [ ] **Step 4: Chạy kiểm tra Task 3**
  Run:
  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy -p agent-desk-core -p agent-desk-server --all-targets -- -D warnings
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-server -- --test-threads=1
  ```
  *(Thử sandboxed trước; nếu test socket TCP bị chặn thì chạy lại với `BypassSandbox: true`.)*
  Expected: 100% `agent-desk-server` unit + integration tests PASS, 0 warning.

- [ ] **Step 5: Commit Task 3**
  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git add crates/server
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git commit -m "feat(server): add WorkflowEngine bridge, REST/WS/Push endpoints, and session guards"
  ```

---

### Task 4: `crates/app` — Pure State `workflow_state.rs` & Workspace Guard Integration

**Files:**
- Create: `crates/app/src/workflow_state.rs`
- Modify: `crates/app/src/main.rs:1-30` (khai báo `mod workflow_state;`)
- Modify: `crates/app/src/state.rs:70-85, 222-255, 515-560, 2127-2155, 2545-2565`
- Modify (chỉ đủ để `--workspace` compile sạch + `format_metadata_error`): `crates/app/src/view.rs`

**Interfaces:**
- **Consumes:** `agent_desk_core::workflow::{WorkflowRun, WorkflowRunStatus, WorkflowStepKind, WorkflowStepStatus, WorkflowTemplate}`
- **Produces (`workflow_state.rs` & `state.rs`):**
  - `ChatViewMode::Workflows`
  - `ActiveModal::WorkflowTemplateEditor { template_id: Option<String> }` và `ActiveModal::WorkflowRunLauncher { template_id: Option<String>, attach_session_id: Option<String> }`
  - `ComposerEligibility::DisabledWorkflowLocked`
  - `pub enum WorkflowTab { Runs, Templates }`, `pub enum WorkflowRunFilter { Active, All }`
  - `pub struct WorkflowUiState { pub templates: Vec<WorkflowTemplate>, pub runs: Vec<WorkflowRun>, pub tab: WorkflowTab, pub filter: WorkflowRunFilter, pub selected_run_id: Option<String>, pub selected_template_id: Option<String>, pub expanded_rendered_steps: HashSet<String>, pub offline_unavailable: bool, ... }`
  - `WorkspaceState` methods:
    - `replace_workflows(&mut self, templates: Vec<WorkflowTemplate>, runs: Vec<WorkflowRun>)`
    - `active_workflow_runs_count(&self) -> usize`
    - `active_workflow_for_session(&self, session_id: &str) -> Option<&WorkflowRun>`
    - `has_active_workflow_for_session(&self, session_id: &str) -> bool`
    - `is_session_locked_by_workflow(&self, session_id: &str) -> bool`
    - `filtered_workflow_runs(&self) -> Vec<&WorkflowRun>`
    - `checkpoint_retry_targets(run: &WorkflowRun) -> Vec<(usize, String)>`
    - `open_workflows(&mut self, tab: WorkflowTab, run_id: Option<String>)`

- [ ] **Step 1: Viết unit tests FAIL trong `workflow_state.rs` & `state.rs`**
  - `workflow_ui_state_counts_active_filters_runs_and_lists_checkpoint_retry_targets`.
  - `active_workflow_locks_composer_only_while_step_running_and_holds_desktop_queue_across_active_run`:
    - `Running` (không `waiting_current_turn`, bước `Running` khớp `sid`) → `composer_eligibility() == DisabledWorkflowLocked`, `apply_acp_event(TurnCompleted)` **không** pop `queued_prompts`;
    - `Paused` / `WaitingCheckpoint` → `composer_eligibility() == Enabled` (nhắn tay bình thường), `has_active_workflow_for_session(sid) == true` → vẫn **giữ** `queued_prompts` không tự bắn và `is_session_active_for_mutation(sid) == true`.

- [ ] **Step 2: Chạy test xác nhận FAIL**
  Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app workflow`
  Expected: FAIL (`workflow_state` chưa tồn tại).

- [ ] **Step 3: Triển khai `workflow_state.rs`, mở rộng `state.rs` & nhánh tối thiểu ở `view.rs`**
  - Viết các pure state helpers, form draft cho Template Editor (thêm/xóa/di chuyển step, chèn chip biến `{{...}}`) và Run Launcher trong `workflow_state.rs`.
  - Cập nhật `state.rs` (`ChatViewMode::Workflows`, `ComposerEligibility::DisabledWorkflowLocked`, `has_active_workflow_for_session`, chặn `pop_next_queued_prompt` trong `apply_acp_event` khi phiên gắn active workflow, đưa `has_active_workflow_for_session` vào `is_session_active_for_mutation`).
  - Cập nhật tối thiểu `match` arms của `ChatViewMode`, `ActiveModal`, `ComposerEligibility` và `format_metadata_error` (`"session_in_workflow"`, `"session_locked_by_workflow"`) trong `view.rs` để `--workspace` compile không warning.

- [ ] **Step 4: Chạy kiểm tra Task 4**
  Run:
  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app
  ```
  Expected: Toàn bộ `agent-desk-app` tests PASS, 0 warning.

- [ ] **Step 5: Commit Task 4**
  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git add crates/app/src
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git commit -m "feat(app): add pure WorkflowUiState, composer lock, and Desktop queue workflow guard"
  ```

---

### Task 5: `crates/app` — Giao diện GPUI Workflows (`workflow_view.rs`), Sidebar Badge, Status Strip & Inline Checkpoint Card

**Files:**
- Create: `crates/app/src/workflow_view.rs`
- Modify: `crates/app/src/main.rs` (khai báo `mod workflow_view;`)
- Modify: `crates/app/src/view.rs` (Sidebar button `"Workflows"` + badge, đồng bộ templates/runs trong `reload` & startup, render `ChatViewMode::Workflows` & modals, `ChatViewMode::Chat` Workflow Status Strip + inline `WorkflowCheckpointCard` + composer lock banner, anti-race check `workflow_engine.has_active_run_for_session` trước `dispatch_next_queued`, kiểm tra guard trước delete/move project)

**Interfaces:**
- **Consumes:** `state.rs` / `workflow_state.rs`, `EmbeddedServerHandle::workflow_engine()`, `ComposerInput`, modal focus restore pattern (`save_modal_return_focus` / `restore_modal_focus`).
- **Produces:** Hoàn chỉnh UI Workflows desktop GPUI:
  - Sidebar `"Workflows"` + badge số active runs;
  - Màn `ChatViewMode::Workflows` với 2 tab **Runs** (`Đang chạy` | `Tất cả` + timeline từng bước, link mở phiên, toggle xem `renderedPrompt` & `outputSummary`, `Pause`/`Resume`/`Retry (Reuse|New)`/`Skip`/`Cancel (+ Dừng phiên)`/`Auto-Approve`/`Xóa`, + nút `"Mở phiên"` / `"Chạy Workflow"` / `"+ Tạo Template"`) & **Templates** (Chạy ngay, Sửa, Xóa kèm hộp thoại xác nhận GPUI không dùng native alert);
  - Hiển thị banner rõ `"Máy chủ nội bộ chưa khởi động — Workflows tạm thời không khả dụng"` khi `server_handle == None`;
  - Modals `WorkflowTemplateEditor` & `WorkflowRunLauncher` dùng `ComposerInput` (giữ trọn IME tiếng Việt & `Escape`);
  - Trong `ChatViewMode::Chat`: Workflow Status Strip + inline `WorkflowCheckpointCard` (note reviewer, chọn bước retry + `Dùng lại phiên` / `Phiên mới`, `Duyệt tiếp`, `Hủy`) + Composer lock notice.

- [ ] **Step 1: Viết unit tests FAIL cho helper chuẩn bị dữ liệu hiển thị & action dispatch trong `workflow_view.rs` / `workflow_state.rs`**
  - `workflow_template_editor_draft_validates_and_builds_template_input_with_variable_insertion`
  - `workflow_run_launcher_draft_selects_workspace_and_attach_session_cleanly`
  - `offline_server_handle_none_marks_workflows_unavailable_without_panic`

- [ ] **Step 2: Chạy test xác nhận FAIL**
  Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app workflow`
  Expected: FAIL (draft builders chưa tồn tại).

- [ ] **Step 3: Triển khai `workflow_view.rs` & nối vào `view.rs`**
  - Tách phần lớn hàm `render_workflows_view`, `render_workflow_template_modal`, `render_workflow_run_modal`, `render_chat_workflow_strip`, `render_workflow_checkpoint_card`, và action handlers async (chạy trên `cx.background_executor().spawn(...)` gọi `Arc<WorkflowEngine>`) vào `crates/app/src/workflow_view.rs`.
  - Trong `view.rs`:
    - Khi `reload` / `ServerUiEvent::WorkspaceMetadataChanged` / init: đọc `list_templates()` + `list_runs_for_state(30)` từ `workflow_engine` trên background executor (không chạm SQLite trên UI thread!) và gọi `view.state.replace_workflows(templates, runs)`.
    - Tại gửi prompt tay (`send_prompt`), xóa phiên (`delete_session`), và đổi dự án (`move_project`) trên Desktop: kiểm tra thêm `workflow_engine.is_session_locked_by_running_step` / `has_active_run_for_session` và hiển thị thông báo tương ứng khi bị chặn; tại xử lý `effect.dispatch_next_queued`: nếu `server_handle.workflow_engine().has_active_run_for_session(&sid)` là `true`, **giữ lại** prompt trong `queued_prompts` thay vì bắn `acp.send_prompt` (tránh race giữa 2 `acp_rx`).
    - Đảm bảo IME & focus restore trên mọi input mới.

- [ ] **Step 4: Chạy kiểm tra Task 5**
  Run:
  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app
  ```
  Expected: Toàn bộ `agent-desk-app` tests PASS, 0 warning.

- [ ] **Step 5: Commit Task 5**
  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git add crates/app/src
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git commit -m "feat(app): wire Desktop GPUI Workflows view, modals, status strip, and checkpoint card"
  ```

---

### Task 6: `web/` & `web/dist/` — Mobile PWA Workflows UI, Tests, Rebuild Dist & Full 7-Gate Verification

**Files:**
- Create: `web/src/lib/workflows.ts`
- Create: `web/src/components/WorkflowCheckpointCard.tsx`
- Create: `web/src/components/WorkflowTemplateSheet.tsx`
- Create: `web/src/components/WorkflowRunSheet.tsx`
- Create: `web/src/components/WorkflowsView.tsx`
- Create: `web/tests/workflows.test.ts`
- Modify: `web/src/types.ts`
- Modify: `web/src/api.ts`
- Modify: `web/src/App.tsx`
- Modify: `web/src/components/SessionInbox.tsx`
- Modify: `web/src/components/SessionDetail.tsx`
- Modify: `web/src/styles.css`
- Rebuild: `web/dist/`

**Interfaces:**
- **Consumes:** `GET /api/state` (`workflowTemplates`, `workflowRuns`), tất cả endpoints `/api/workflows/{templates,runs}*`, WS `resync` trigger.
- **Produces (`web/`):**
  - Routes `#/workflows` (`?tab=runs|templates&run=<id>`) trong `App.tsx` + `lib/workflows.ts`
  - Error codes `session_in_workflow`, `session_locked_by_workflow`, `session_has_queue` trong `api.ts` `ERROR_CODE_MESSAGES`
  - `WorkflowCheckpointCard` dùng `action` payload trên `POST .../checkpoint`
  - Header button + active badge trên `SessionInbox.tsx`; `.chat-workflow-bar` + `WorkflowCheckpointCard` inline + Composer lock notice trên `SessionDetail.tsx`; xác nhận xóa/hủy bằng UI sheet (không dùng `window.confirm()`/`window.prompt()`).

- [ ] **Step 1: Viết unit tests FAIL ở `web/tests/workflows.test.ts`**
  - `parseWorkflowRouteFromHash` & `hashForWorkflows`: xử lý `#/workflows`, `#/workflows?tab=templates`, `#/workflows?tab=runs&run=wfr-1`, không xung đột `#/session/:id`.
  - `getActiveWorkflowForSession`, `isSessionLockedByWorkflow`, `getCheckpointRetryTargets`: kiểm tra khóa composer chỉ bật khi `status === "running" && !waitingCurrentTurn && step[currentStepIndex].status === "running"`, trong khi `waiting_checkpoint` / `paused` vẫn mở chat tay.

- [ ] **Step 2: Chạy test xác nhận FAIL**
  Run: `node --test web/tests/workflows.test.ts`
  Expected: FAIL (`web/src/lib/workflows.ts` chưa tồn tại).

- [ ] **Step 3: Triển khai `web/src/` & Rebuild `web/dist/`**
  - Cập nhật `types.ts`, `api.ts`, `lib/workflows.ts`, `WorkflowCheckpointCard.tsx`, `WorkflowTemplateSheet.tsx`, `WorkflowRunSheet.tsx`, `WorkflowsView.tsx`, `SessionInbox.tsx`, `SessionDetail.tsx`, `App.tsx`, `styles.css`.
  - Chạy `npm --prefix web run typecheck`, `npm --prefix web run build`, `node --test web/tests/*.test.ts`.

- [ ] **Step 4: Chạy đủ 7 cổng kiểm tra toàn repo (kể cả xác nhận 0 dependency mới)**
  Run:
  ```bash
  npm --prefix web run typecheck
  npm --prefix web run build
  node --test web/tests/*.test.ts
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo build --bin agent-desk
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git diff --stat main..HEAD -- Cargo.toml Cargo.lock crates/core/Cargo.toml crates/server/Cargo.toml crates/app/Cargo.toml web/package.json web/package-lock.json
  ```
  *(Thử `cargo test --workspace` sandboxed trước; nếu sandbox chặn socket localhost thì chạy lại với `BypassSandbox: true`, `NotificationTimeoutSeconds: 120`. Diff ở 7 file manifest/lock phải rỗng.)*
  Expected: Tất cả 7 gates PASS (0 lỗi, 0 warning), `web/dist/` khớp nguồn, 0 dependency mới.

- [ ] **Step 5: Commit Task 6**
  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git add web
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git commit -m "feat(web): add Mobile PWA Workflows UI, checkpoint card, session lock, and rebuild dist"
  ```
