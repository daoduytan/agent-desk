# Thiết kế Chặng 4C-1 — Workflows Nhiều Bước (Lõi Engine, Server API/Push & UI Cốt Lõi)

- **Ngày:** 2026-12-16
- **Repo đích:** `agent-desk-with-rust`
- **Dự án tham chiếu (chỉ đọc):**
  - `../agent-manager/internal/protocol/workflow.go`
  - `../agent-manager/internal/workflow/{manager.go,controls.go,subagent_step_test.go}`
  - `../agent-manager/internal/store/{sqlite.go,workflow.go}`
  - `../agent-manager/internal/hub/{server.go,workflow.go}`
  - `../agent-manager/internal/node/{agent.go,auto_approve.go}`
  - `../agent-manager/web/src/lib/workflows.ts`
  - `../agent-manager/web/src/screens/WorkflowsScreen.tsx`
  - `../agent-manager/web/src/components/workflows/{WorkflowTemplateModal.tsx,WorkflowRunModal.tsx,WorkflowCheckpointCard.tsx,WorkflowStepListEditor.tsx}`
- **Phạm vi:** Nhịp **4C-1** (nửa đầu của **Cách 1**) — Xây dựng toàn bộ máy chạy workflow dùng chung ở `crates/core/src/workflow/`, toàn bộ REST/WS/Push & session guards ở `crates/server`, cùng giao diện **Workflows** cốt lõi trên **Desktop GPUI (`crates/app`)** và **Mobile PWA (`web/`)**. Phần UI nâng cao gắn thẳng Composer (`+ Chain steps`, sửa bước đang chạy giữa chặng, đổi project run, Spotlight) tách sang nhịp **4C-2** ngay sau chặng này.

---

## 1. Mục tiêu & Lý do (Intent & Why)

Sau Chặng 3 + 4A (`Sessions`, `Session Groups`, `Sub-conversations 1 cấp`, `Branching`, `Runtime Subagents`, `Auto-Approve`, `Web Push`), `agent-desk` đã điều phối trơn tru từng phiên Antigravity đơn lẻ, nhưng người dùng vẫn phải tự canh từng lượt agent xong để gửi tiếp prompt kế tiếp hoặc tách phiên con review bằng tay.

**Stage 4C-1** giải quyết bài toán tự động hóa chuỗi nhiều bước trên cùng nền tảng hiện có — **không phụ thuộc Kanban**:
1. Cho phép tạo/lưu **Workflow Templates** tái sử dụng và khởi chạy **Workflow Runs** gồm các bước `agent_prompt` (`continue` / `new` / `new_sub` / `existing`) xen kẽ `checkpoint` (dừng chờ người duyệt kèm ghi chú), tự nội suy ngữ cảnh (`{{title}}`, `{{description}}`, `{{prev_output}}`, `{{checkpoint_note}}`) giữa các bước.
2. Cho phép **gắn workflow vào phiên đang chạy** (`attachSessionId` → `waitingCurrentTurn`) để sau khi lượt hiện tại kết thúc, engine tự động chạy tiếp chuỗi bước phía sau.
3. Dùng **một `WorkflowEngine` duy nhất** ở `crates/core` phục vụ chung cho cả Desktop GPUI và Mobile PWA, đồng thời trừu tượng hóa thao tác phiên qua trait `WorkflowSessionRunner` để sau này nối **Codex / OpenCode / ACP agents** (Chặng 2F) hoặc **Kanban** (Chặng 4B) mà không phải viết lại máy trạng thái.

---

## 2. Goals, Non-Goals & Anti-Goals

### Goals (Phạm vi 4C-1)
- **0 dependency ngoài mới:** Không thêm hoặc nâng cấp bất kỳ crate hay npm package nào trong `Cargo.toml`, `Cargo.lock`, `crates/{core,server,app}/Cargo.toml`, `web/package.json`, `web/package-lock.json`.
- **Bảo toàn dữ liệu ngoài:** `~/.agent-manager/hub.db`, `~/.gemini/antigravity/conversation_summaries.db` và `~/.gemini/antigravity/brain/` luôn chỉ đọc (read-only).
- **`crates/core/src/workflow/` đầy đủ nghiệp vụ lõi:**
  - Models (`WorkflowStepKind`, `WorkflowSessionMode`, `WorkflowRetrySessionMode`, `WorkflowStepStatus`, `WorkflowRunStatus`, `WorkflowStepSpec`, `WorkflowTemplate`, `WorkflowStepRun`, `WorkflowRun`), rule validate tương thích Go.
  - Đọc read-only `workflow_template` & `workflow_run` cũ từ `~/.agent-manager/hub.db` (`hub_reader.rs`), kết hợp overlay ghi & tombstone trong `~/.agent-desk/state.db` (`SettingsStore`).
  - `WorkflowEngine` thuần Rust (`std::thread` / `Mutex` / `RwLock` / `mpsc`) hỗ trợ đầy đủ: `start_run`, `attach_session_id` (`waitingCurrentTurn`), `continue`/`new`/`new_sub`/`existing` (kèm hàng đợi FIFO `waitingTargetSessionId` theo `(createdAt, id)`), `checkpoint`, `pause_run`, `resume_run` (`retry` `reuse|new` hoặc `skip` + reviewer note), `decide_checkpoint` (`continue`/`retry`/`cancel`), `cancel_run` (`stopActiveSession`), `update_run_steps` (validate & thay phần tail editable sẵn cho API), `update_run_project`, `set_run_auto_approve`, `delete_run`, `reconcile_on_startup`, và nhận diện `handle_session_completed` / `handle_session_error` / `handle_session_stopped`.
  - Hỗ trợ `autoApprove` theo từng run mà **không làm bẩn** `AutoApproveConfig.sessions` lưu cứng của người dùng, kế thừa tới cả runtime subagent qua `AutoApproveManager`.
- **`crates/server` hoàn chỉnh API / WS / Push / Guards:**
  - Một thực thể `Arc<WorkflowEngine>` dùng chung với Desktop app qua `EmbeddedServerHandle::workflow_engine()` (khi `start_embedded_server` thất bại vì xung đột cổng → `server_handle == None`, giao diện Workflows trên Desktop hiển thị thông báo máy chủ nội bộ chưa khả dụng thay vì chạy engine thứ hai).
  - Đầy đủ bộ REST endpoints `/api/workflows/templates*` và `/api/workflows/runs*` (bao gồm `PATCH /steps`, `PATCH /runs/:id`, `POST /auto-approve`), `workflowTemplates` & `workflowRuns` trong `GET /api/state`.
  - Chặn gửi prompt tay khi phiên đang bị lock bởi bước workflow đang chạy (`409 session_locked_by_workflow`), chặn xóa/đổi project phiên khi phiên gắn với active run (`409 session_in_workflow`), chặn gắn `attachSessionId` hoặc target `existing` khi phiên đang có hàng chờ prompt (`409 session_has_queue`) hoặc đang `Running` ngoài Antigravity IDE (`409 session_active`), và giữ hàng chờ `queued_prompts` trên Desktop tạm dừng trong suốt vòng đời active run của phiên đó.
  - Gửi Web Push cho sự kiện workflow (`checkpoint`, `completed`, `failed`, `paused`), ức chế push `"Agent đã hoàn tất"` chung chung khi workflow tiêu thụ sự kiện, và phát đồng bộ realtime qua `WsServerMessage::Resync` + `ServerUiEvent::WorkspaceMetadataChanged`.
- **UI cốt lõi trên cả Desktop GPUI (`crates/app`) và Mobile PWA (`web/` + rebuild `web/dist/`):**
  - Màn hình/chế độ xem **Workflows** (`Runs` + `Templates` CRUD + nút chạy / tạo run từ template hoặc custom, chọn Project / Tên / Title / Description / Auto-Approve / tùy chọn Attach phiên hiện có, xem timeline các bước + `outputSummary` + `renderedPrompt`, nút `Pause` / `Resume` / `Retry (reuse|new)` / `Skip` / `Cancel (+ dừng phiên)` / `Auto-Approve` / `Xóa` run đã kết thúc).
  - Trong màn **Chat** của phiên gắn với active run: **Workflow Status Strip** gọn (tên run, bước hiện tại, nút nhanh Pause/Resume, nhảy sang chi tiết run), **thẻ `WorkflowCheckpointCard` inline** ngay trong vùng thao tác phiên khi đứng ở checkpoint (`Duyệt tiếp` + ghi chú, `Chạy lại bước trước` `reuse|new`, `Hủy workflow`), và khóa composer với thông báo rõ khi `is_session_locked_by_running_step`.

### Non-Goals *(tách sang nhịp sau — vẫn giữ tương thích schema/API)*
- **Nhịp 4C-2 (Workflow Composer & Nâng cao UI):**
  - Nút **`+ Chain steps`** gắn trực tiếp trong Composer của phiên đang chat / New Session draft (`append` vs `template_vars`, lưu thành Template).
  - UI chỉnh sửa các bước chưa chạy trực tiếp ngay trong lúc run đang `running` / `paused` / `waiting_checkpoint` (`PATCH /api/workflows/runs/{id}/steps` vẫn cài sẵn ở server từ 4C-1).
  - UI đổi Project của run giữa chừng (`PATCH /api/workflows/runs/{id}`) và tích hợp tìm nhanh Workflow trong Spotlight `Cmd+K`.
- **Các chặng sau theo lộ trình:**
  - **Chặng 4B (Kanban):** `taskId` UI & tạo bước `update_task_status` từ UI (ở 4C-1 vẫn đọc/decode được từ `hub.db`, và khi gặp bước `update_task_status` lúc chạy sẽ tự chuyển `skipped` với `note = "No linked Task"`).
  - **Chặng 2F (Đa Coding Agent):** Chạy bước với `codex` / `opencode` / `cline` / `cursor` / `devin` (ở 4C-1 từ chối rõ nếu tạo/chạy bước đòi agent khác `Antigravity` khi chưa nối runner, trong khi vẫn decode bình thường template cũ từ `hub.db`).
  - **Chặng 2E-2 / 2F / 4D:** `PromptAttachment` trong bước workflow (`attachments`, nhịp 2E-2 của Chặng 2E Prompt Attachments), tra cứu Custom Subagent Role (`subagentId`, liên quan đa Coding Agent Chặng 2F), và `Scheduled Automations` (đã hoàn thành ở 4D).

### Anti-Goals
- **Không kéo `tokio`, `axum`, `reqwest`, `regex`, `uuid`, `gpui` vào `crates/core`; không kéo `gpui` vào `crates/server`.**
- **Không chạy 2 `WorkflowEngine` song song** giữa Desktop GPUI và HTTP Server (dẫn tới race condition & mất đồng bộ `paused`/`waiting_checkpoint`).
- **Không ghi đè hoặc sửa `~/.agent-manager/hub.db`** ngay cả khi `reconcile_on_startup` hạ các run `running` cũ từ `hub.db` sang `paused` — mọi bản ghi sau reconcile phải ghi vào `~/.agent-desk/state.db`.
- **Không ghi transient `autoApprove` của workflow vào `AutoApproveConfig.sessions` trên ổ cứng**, tránh khiến phiên tiếp tục tự duyệt sau khi workflow kết thúc hoặc bị hủy.
- **Không giữ khóa `WorkflowEngine::mu` trong khi gọi `WorkflowSessionRunner`** (`AcpManager`, I/O), `WorkflowNotifier` (`ws_tx`, `ui_event_tx`, `push_tx`), hoặc `AutoApproveManager` sweep.
- **Không dùng `window.confirm()` / `window.prompt()` ở Web**, không `.unwrap()`/`.expect()` trong code sản phẩm, giữ nguyên cơ chế chống nuốt chữ IME tiếng Việt trong GPUI.

---

## 3. Các hướng tiếp cận đã cân nhắc (Approaches)

| Hướng tiếp cận | Mô tả | Đánh đổi |
| :--- | :--- | :--- |
| **Cách 1 (Đã chọn):** 1 `WorkflowEngine` trong `crates/core`, tách UI thành `4C-1` + `4C-2` | Cài đủ 100% engine + storage + REST/WS/Push ở `4C-1`, cùng UI cốt lõi (màn Workflows, Template CRUD, Run controls, in-session status strip & Checkpoint card); tách `+ Chain steps` Composer / sửa step giữa chừng / đổi project / Spotlight sang `4C-2`. | Tính năng `+ Chain steps` trong Composer lùi sang nhịp kế tiếp `4C-2`, đổi lại ranh giới `core`↔`server` sạch, kích thước mỗi nhịp vừa vặn, review & kiểm thử dứt điểm không quá tải `view.rs`. |
| **Cách 2:** Gộp cả `4C-1` và `4C-2` vào một chặng duy nhất | Làm một lần toàn bộ cả màn Workflows lẫn `+ Chain steps` Composer và live tail step editor trên GPUI & Mobile PWA. | Diff UI trên `crates/app/src/view.rs` và `web/src/` rất lớn trong cùng một nhánh, khó review/test kỹ trong một đợt. |
| **Cách 3:** Đặt `WorkflowEngine` trong `crates/server` chạy thẳng trên `tokio` | Dùng trực tiếp runtime async của `tokio` thay cho `std::thread`/`Mutex` ở `core`. | Vi phạm quy tắc ranh giới crate trong [AGENTS.md](../../../AGENTS.md) (domain/engine phải nằm ở `agent-desk-core`) và buộc GPUI phụ thuộc chặt hơn vào chi tiết server. |

---

## 4. Thiết kế chi tiết `crates/core`

### 4.1. Cấu trúc module mới & ràng buộc crate
Tạo module mới [crates/core/src/workflow/](../../../crates/core/src/workflow/) được re-export từ [crates/core/src/lib.rs](../../../crates/core/src/lib.rs):
- `mod.rs`: khai báo công khai & `WorkflowError`.
- `models.rs`: các enum/struct protocol, hằng giới hạn, validate step & template, chuẩn hóa Unicode/ID.
- `store.rs`: đọc/ghi `workflow_template`, `workflow_run`, và tombstone trong `SettingsStore` (`state.db`), gộp với dữ liệu read-only từ `HubData` (`hub.db`), sort & cap 30 finished runs.
- `engine.rs`: `WorkflowSessionRunner`, `WorkflowNotifier`, `WorkflowPushAlert`, `WorkflowEngine`, nội suy template `{{...}}`, logic chuyển bước, gắn phiên đang chạy, FIFO queue `waitingTargetSessionId`, `in_flight_dispatch`, `reconcile_on_startup`, xử lý event phiên.
- `controls.rs`: `pause_run`, `resume_run`, `decide_checkpoint`, `cancel_run`, `update_run_steps`, `update_run_project`, `set_run_auto_approve`, `delete_run`.

**Quy ước lỗi `WorkflowError`:**
```rust
#[derive(Debug)]
pub enum WorkflowError {
    NotFound { code: &'static str, message: String },
    InvalidInput { code: &'static str, message: String },
    Conflict { code: &'static str, message: String },
    InvalidTransition { code: &'static str, message: String },
    RunnerUnavailable(String),
    Storage(CoreError),
}
```
- Cho phép `CoreError` giữ sạch các lỗi nền (`Io`, `Sqlite`, `Acp`, ...), tách `WorkflowError` tương đồng mẫu `MetadataError` ở [metadata.rs](../../../crates/core/src/metadata.rs) để tầng HTTP map chính xác `404` / `400` / `409` / `503` / `500` và GPUI nhận trực tiếp thông điệp tiếng Việt/rõ nghĩa.

### 4.2. Domain Models & Wire Format (`workflow/models.rs`)
Toàn bộ struct dùng `#[serde(rename_all = "camelCase", default)]` giống hệt Go protocol & `models.rs` của `agent-desk`:

- **Enums (`serde(rename_all = "snake_case")`):**
  - `WorkflowStepKind`: `AgentPrompt` (`"agent_prompt"`), `Checkpoint` (`"checkpoint"`), `UpdateTaskStatus` (`"update_task_status"`).
  - `WorkflowSessionMode`: `Continue` (`"continue"`, default), `New` (`"new"`), `NewSub` (`"new_sub"`), `Existing` (`"existing"`). *(Dùng `Option<WorkflowSessionMode>` hoặc empty string trên wire nếu `kind != agent_prompt`; khi đọc string rỗng trên `agent_prompt` mặc định `Continue`.)*
  - `WorkflowRetrySessionMode`: `Reuse` (`"reuse"`, default), `New` (`"new"`).
  - `WorkflowStepStatus`: `Pending` (`"pending"`), `Running` (`"running"`), `Waiting` (`"waiting"`), `Completed` (`"completed"`), `Failed` (`"failed"`), `Skipped` (`"skipped"`).
  - `WorkflowRunStatus`: `Running` (`"running"`), `WaitingCheckpoint` (`"waiting_checkpoint"`), `Paused` (`"paused"`), `Completed` (`"completed"`), `Failed` (`"failed"`), `Cancelled` (`"cancelled"`).
    - `WorkflowRunStatus::is_active(self) -> bool` trả `true` cho `Running | WaitingCheckpoint | Paused`.

- **Quy ước Timestamp trên wire & đọc `hub.db` *(quyết định thiết kế được chọn)*:**
  - Để nhất quán 100% với `Session`, `Project`, `SessionBranchOrigin`, `SubagentInfo` trong [models.rs](../../../crates/core/src/models.rs) và [web/src/types.ts](../../../web/src/types.ts), mọi timestamp trong struct Workflow trên wire của `agent-desk` (`createdAt`, `updatedAt`, `startedAt`, `finishedAt`) được biểu diễn dạng **`i64` / `Option<i64>` epoch milliseconds** (`created_at_ms`, `updated_at_ms`, `started_at_ms`, `finished_at_ms`), với `#[serde(rename = "createdAt", ..., deserialize_with = "deserialize_timestamp_ms")]` (hoặc `deserialize_opt_timestamp_ms`).
  - Khi đọc dữ liệu cũ từ `~/.agent-manager/hub.db` (bản Go lưu RFC3339 string như `"2026-12-10T08:00:00Z"`), `deserialize_timestamp_ms` tự động parse qua `parse_flexible_timestamp_ms` sang epoch ms mà không lỗi.

- **`WorkflowStepSpec`:**
  - `id: String`
  - `title: String` *(skip if empty)*
  - `kind: WorkflowStepKind`
  - `prompt: String` *(skip if empty)*
  - `attachments: Vec<PromptAttachment>` *(default rỗng, giữ nguyên để decode từ `hub.db` và sẵn sàng cho Chặng 2E-2)*
  - `session_mode: Option<WorkflowSessionMode>` *(skip if None)*
  - `target_session_id: String` *(skip if empty)*
  - `subagent_id: String` *(skip if empty; giữ field decode từ `hub.db`)*
  - `agent_type: Option<AgentType>` *(deserialize rỗng/null -> `None` để phân biệt "kế thừa defaultAgent" vs chỉ định riêng)*
  - `model: String` *(skip if empty)*
  - `hidden_context: String` *(skip if empty)*
  - `target_status: String` *(skip if empty; lưu `"todo"|"reopen"|"doing"|"review"|"done"` nếu đọc từ `hub.db`)*

- **`WorkflowTemplate`:**
  - `id: String`, `name: String`, `description: String`, `default_project_name: String`, `default_agent: Option<AgentType>`, `auto_approve: bool`, `steps: Vec<WorkflowStepSpec>`, `created_at_ms: i64`, `updated_at_ms: i64`.

- **`WorkflowStepRun`:**
  - Flatten `WorkflowStepSpec` (`#[serde(flatten)] pub spec: WorkflowStepSpec`) — giữ nguyên toàn bộ field trên cùng cấp JSON (`id`, `title`, `kind`, `prompt`, ...) giống struct embedding của Go.
  - Cộng thêm: `status: WorkflowStepStatus`, `rendered_prompt: String`, `session_id: String`, `output_summary: String`, `note: String`, `pending_retry_note: String`, `pending_retry_mode: Option<WorkflowRetrySessionMode>`, `error_message: String`, `attempts: usize`, `started_at_ms: Option<i64>`, `finished_at_ms: Option<i64>`.

- **`WorkflowRun`:**
  - `id: String`, `template_id: String`, `template_name: String`, `name: String`, `node_id: String` *(mặc định `"mac-mini-local"`)*, `project_name: String`, `workspace_path: String`, `task_id: String`, `attached_session_id: String`, `parent_session_id: String`, `group_id: String`, `session_title: String`, `default_agent: AgentType` *(mặc định `Antigravity`)*, `auto_approve: bool`, `input_title: String`, `input_description: String`, `initial_output: String`, `status: WorkflowRunStatus`, `current_step_index: isize` *(`-1` khi đang `waiting_current_turn`)*, `waiting_current_turn: bool`, `waiting_target_session_id: String`, `current_session_id: String`, `session_ids: Vec<String>`, `pause_reason: String`, `error_message: String`, `steps: Vec<WorkflowStepRun>`, `created_at_ms: i64`, `updated_at_ms: i64`, `finished_at_ms: Option<i64>`.

- **Hằng số & Validation:**
  - `MAX_WORKFLOW_NAME_CHARS = 120`, `MAX_STEP_TITLE_CHARS = 120`, `MAX_PREV_OUTPUT_CHARS = 4000`, `MAX_WORKFLOW_SESSION_TITLE_CHARS = 200`, `MAX_FINISHED_WORKFLOW_RUNS_IN_STATE = 30`.
  - Sinh ID không phụ thuộc crate ngoài: `wft-<now_ms_hex>-<seq>`, `wfr-<now_ms_hex>-<seq>`, `wfs-<now_ms_hex>-<seq>` dùng `AtomicU64`.
  - `validate_workflow_step_specs(steps, allow_empty, is_template)`:
    - Khi `!allow_empty`: phải có ít nhất `1` step.
    - Trùng hoặc rỗng `step.id` → tự cấp ID mới `wfs-...` duy nhất.
    - `AgentPrompt`: `prompt.trim()` không rỗng (trong 4C-1 chưa hỗ trợ prompt chỉ có `attachments`, trừ khi giữ từ step cũ đã snapshot), mặc định `session_mode = Some(Continue)`; nếu `Existing`: bắt buộc `target_session_id` khác rỗng, xóa `agent_type`/`model` trên step spec, và **bị từ chối trong reusable `WorkflowTemplate`** (`is_template == true`); nếu `agent_type` khác rỗng và khác `AgentType::Antigravity` khi tạo/sửa từ 4C-1 → trả `InvalidInput("hiện tại Chặng 4C-1 chỉ hỗ trợ agent Antigravity")` *(riêng khi đọc từ `hub.db` vẫn decode an toàn)*.
    - `UpdateTaskStatus`: nếu người dùng tạo mới trong 4C-1 hoặc `target_status` không hợp lệ trong `{"todo","reopen","doing","review","done"}` → kiểm tra hợp lệ khi decode; không lộ nút tạo `update_task_status` ở UI 4C-1.
    - `Checkpoint`: `title` không bắt buộc.

### 4.3. Lưu trữ `state.db` & Đọc Overlay từ `hub.db` (`workflow/store.rs`, `hub_reader.rs`)
- **Mở rộng [hub_reader.rs](../../../crates/core/src/hub_reader.rs):**
  - Thêm `'workflow_template'` và `'workflow_run'` vào `HUB_BUCKETS_SQL`.
  - Thêm vào `HubData`: `workflow_templates: HashMap<String, WorkflowTemplate>` và `workflow_runs: HashMap<String, WorkflowRun>`.
  - Mỗi dòng JSON hỏng trong 2 bucket này bỏ qua an toàn và đẩy cảnh báo vào `HubData.warnings` giống `session`/`label`/`group`.
- **Lưu trữ ghi trong `SettingsStore` (`~/.agent-desk/state.db`):**
  - 4 bucket trong `kv_records`:
    - `"workflow_template"` (payload `WorkflowTemplate`)
    - `"workflow_run"` (payload `WorkflowRun`)
    - `"deleted_workflow_template"` (payload tombstone `{"deletedAt": i64}`)
    - `"deleted_workflow_run"` (payload tombstone `{"deletedAt": i64}`)
  - Gộp (`state.db` + `hub.db`): đọc `state.db` ưu tiên ghi đè theo `id` lên `hub.db`, loại bỏ toàn bộ `id` có trong bucket `deleted_workflow_*`.
  - **Thứ tự sắp xếp chuẩn:**
    - `list_templates()`: `updated_at_ms DESC, id ASC`.
    - `list_runs()`: các run đang active (`is_active() == true`) xếp trước, rồi `updated_at_ms DESC, id ASC`.
    - `list_runs_for_state(max_finished = 30)`: giữ **toàn bộ** run đang active + tối đa `max_finished` run đã kết thúc (`Completed | Failed | Cancelled`).

### 4.4. Nội suy Prompt & Trích Output (`workflow/engine.rs`)
- `render_step_prompt(run, step_index, retry_note)`:
  - Thực hiện quét 1 lượt trên template raw (không dùng `regex`, thay các token bằng con trỏ ký tự để giá trị được thay thế không bao giờ bị nội suy đệ quy):
    - `{{title}}` → `run.input_title.trim()`
    - `{{description}}` → `run.input_description.trim()`
    - `{{prev_output}}` → kết quả từ bước `AgentPrompt` `Completed` gần nhất trước `step_index` (cắt đuôi tối đa `4000` ký tự Unicode theo ranh giới `char`, nếu chuỗi dài hơn vẫn giữ nguyên phần cuối như `tailRunes` bên Go); nếu chưa có, fallback `run.initial_output`.
    - `{{checkpoint_note}}` → ghép theo thứ tự thời gian (`\n\n`) các `note.trim()` không rỗng của mọi bước `Checkpoint` `Completed` nằm giữa bước `AgentPrompt` gần nhất và `step_index`.
  - Nếu `checkpoint_note` khác rỗng và prompt gốc **không** chứa literal `{{checkpoint_note}}`: nối thêm `\n\nAdditional instructions from reviewer:\n<checkpoint_note>`.
  - Nếu `retry_note` (từ `pending_retry_note` hoặc `resume` / `decide_checkpoint` retry) khác rỗng: nối thêm `\n\nAdditional note from reviewer:\n<retry_note>`.
- `extract_latest_assistant_output(live_completed_output, messages, session_summary)` *(quyết định kiến trúc từ kiểm định Builder)*:
  - Trong `agent-desk`, lượt chạy ACP trực tiếp không ghi vào `hub.db` và file `transcript.jsonl` có thể trễ so với `AcpEvent::TurnCompleted`. Vì vậy `ServerLiveState` lưu thêm `last_completed_outputs: HashMap<String, String>` (xóa khi có `TurnStarted` mới; trước khi `TurnCompleted` xóa `streaming_turns[session_id]`, nếu `error.is_none()` và `assistant_text` sau trim không rỗng & không chỉ gồm tool call/marker thì lưu vào cache này).
  - Thứ tự ưu tiên khi trích output của phiên: **(1)** `ServerLiveState::last_completed_outputs[session_id]` nếu có, **(2)** duyệt ngược `load_session_messages_with_store` (`transcript.jsonl` / `hub.db` + `branch_snapshots`) tìm `role == "assistant"` có text thực, **(3)** fallback `session.summary`. Kết quả được cắt đuôi tối đa `4000` ký tự Unicode theo ranh giới `char`.

### 4.5. Máy trạng thái Engine, Trait Boundaries & Lock Discipline (`workflow/engine.rs`, `controls.rs`)

#### Trait `WorkflowSessionRunner` & `WorkflowNotifier`
Đặt tại `crates/core/src/workflow/engine.rs` để `core` không phụ thuộc `axum`/`tokio`/`gpui`, và sau này Stage 2F cắm thêm Codex/OpenCode chỉ cần mở rộng adapter:
```rust
pub struct WorkflowSessionRef {
    pub id: String,
    pub workspace_path: String,
    pub project_name: String,
    pub title: String,
    pub summary: String,
    pub agent_type: AgentType,
    pub status: SessionStatus,
    pub is_local_busy: bool,      // true chỉ khi AcpManager / ServerLiveState / HookBridge đang chạy trong tiến trình này
    pub is_external_busy: bool,   // true khi conversation_summaries.db báo Running/WaitingPermission mà không có local turn
    pub has_queued_prompts: bool, // true khi Desktop đang giữ queued_prompts cho phiên
    pub parent_session_id: String,
    pub group_id: String,
}

pub trait WorkflowSessionRunner: Send + Sync {
    fn validate_workspace_path(&self, raw_path: &str) -> Result<(String, String), WorkflowError>;
    fn get_session(&self, session_id: &str) -> Option<WorkflowSessionRef>;
    fn is_session_busy(&self, session_id: &str) -> bool;
    fn extract_session_output(&self, session_id: &str) -> String;
    /// Khởi tạo phiên mới, gắn parent/group trước khi SessionCreated phát ra và gửi prompt.
    fn start_new_session(
        &self,
        agent_type: AgentType,
        workspace_path: &str,
        prompt: String,
        model: Option<String>,
        hidden_context: Option<String>,
        session_title: Option<String>,
        parent_session_id: Option<String>,
        group_id: Option<String>,
    ) -> Result<String, WorkflowError>; // Trả session_id đã tạo ngay khi handshake session/new thành công
    fn send_prompt(
        &self,
        session_id: &str,
        workspace_path: &str,
        prompt: String,
        model: Option<String>,
        hidden_context: Option<String>,
    ) -> Result<(), WorkflowError>;
    fn stop_session(&self, session_id: &str) -> bool;
}
```
- **Hỗ trợ đồng bộ `on_create_failed` trong [acp/manager.rs](../../../crates/core/src/acp/manager.rs):**
  - Thêm `pub on_create_failed: Option<Box<dyn FnOnce(String) + Send>>` vào `StartSessionOptions` (`acp/manager.rs:194-198`, giữ `Default` và `Debug`).
  - Tại `acp/manager.rs:792-805`, gọi `on_create_failed(err.to_string())` trước khi trả về. Nhờ vậy `ServerWorkflowRunner::start_new_session` dùng `std::sync::mpsc::sync_channel(1)` để vừa áp dụng `link_new_session_parent_raw` / `link_new_session_group_raw` / `set_session_title` / `auto_approve` **ngay trong `on_created`** (trước `AcpEvent::SessionCreated`), vừa nhận `Result<session_id, err>` dứt điểm không bị race condition.
  - **Cần thêm hàm helper gọn** cho hidden context trong `StartSessionOptions`: ghép `hidden_context` vào `dispatched_prompt` qua `prepend_hidden_context` (`branch.rs` hoặc chuyển dùng chung trong `workflow/engine.rs` — dùng marker `[AGENT_MANAGER_HANDOFF_START]...[AGENT_MANAGER_HANDOFF_END]` hoặc tương thích `send_prompt_with_options`) nếu step có `hidden_context` không rỗng; ngược lại gửi thẳng `rendered_prompt` để transcript/composer người dùng đọc gọn.
- **`WorkflowNotifier`:**
  ```rust
  pub struct WorkflowPushAlert {
      pub kind: String,       // "warn" | "done" | "error"
      pub tag: String,        // "wf-cp-...", "wf-done-...", "wf-err-...", "wf-pause-..."
      pub title: String,
      pub body: String,
      pub url: String,        // "/#/session/<sid>" hoặc "/#/workflows?tab=runs&run=<id>"
      pub session_id: String,
  }
  pub trait WorkflowNotifier: Send + Sync {
      fn on_state_changed(&self);
      fn on_push(&self, alert: WorkflowPushAlert);
      fn sweep_auto_approve_for_run(&self);
  }
  ```

#### Vòng đời chạy bước & các trường hợp biên
1. **`advance_run_locked` (dưới `engine.mu`, không giữ lock khi dispatch):**
   - Lặp qua từng step từ `run.current_step_index`:
     - Bỏ qua các step đã `Completed | Skipped`.
     - `UpdateTaskStatus`: đặt `StartedAt = FinishedAt = now`, nếu không có task liên kết (mặc định ở 4C-1) → `status = Skipped`, `note = "No linked Task"`, tăng `current_step_index` và lặp tiếp.
     - `Checkpoint`: đặt `status = Waiting`, `StartedAt = now` (nếu chưa có), `run.status = WaitingCheckpoint`, lưu `state.db`, phát `WorkflowPushAlert` (`tag: "wf-cp-<runId>-<stepId>"`, `kind: "warn"`, `title: "⏸️ Workflow chờ duyệt • 📁 <project>"`), dừng vòng lặp.
     - `AgentPrompt`:
       - Kiểm tra `agent_type = step.spec.agent_type.unwrap_or(run.default_agent)`: trong 4C-1 chỉ hỗ trợ `AgentType::Antigravity`; nếu là agent khác → đặt step `Failed("Chặng 4C-1 chưa hỗ trợ chạy trực tiếp agent ...")`, run `Failed`, lưu + push lỗi.
       - Phân giải đích chạy theo `session_mode` (mặc định `Continue`):
         - `Continue`: dùng `run.current_session_id` nếu tồn tại & khớp `workspace_path` (hoặc từng mở từ `Existing` cùng phiên). Nếu chưa có hoặc đổi workspace → fallback sang `New`. Nếu phiên đó đang bận (`is_session_busy` hoặc có run khác đang giữ) → đặt `step.status = Waiting`, `run.waiting_target_session_id = sid`, lưu và dừng.
         - `Existing`: yêu cầu `step.target_session_id` còn tồn tại, ngược lại fail step + run. Nếu đang bận → đặt `step.status = Waiting`, `run.waiting_target_session_id = target_sid` (vào hàng đợi FIFO theo `(run.created_at_ms, run.id)`). Nếu rảnh → dùng `send_prompt` trên workspace của phiên đó.
         - `New` / `NewSub`: chuẩn bị tạo phiên mới trong `run.workspace_path`. Với `NewSub`, xác định `parent_cand` theo thứ tự ưu tiên: `run.parent_session_id` → `session_id` gần nhất trong các bước trước → `run.attached_session_id` → `run.session_ids[0]`, rồi chuẩn hóa qua `resolve_root_session_id` để đảm bảo **tối đa 1 cấp cha-con**; nếu không có bất kỳ phiên trước nào, fallback sạch về phiên gốc mới (cùng `run.group_id`). Tiêu đề phiên mới = `run.session_title` (nếu rỗng dùng `run.name`), nối thêm `" — <step.title>"` nếu `step.title` khác rỗng và tổng `<= 200` ký tự Unicode.
       - Tính `rendered_prompt`, chuyển step sang `Running` (`attempts += 1`, `StartedAt = now`, `FinishedAt = None`, xóa lỗi cũ), cập nhật index `in_flight_dispatch` (`step_index`, `seq`), lưu vào `state.db`, **nhả khóa `engine.mu`**, và gọi `runner.start_new_session` / `runner.send_prompt` trên thread worker hoặc trực tiếp ở luồng nền của engine *(không chạy trên UI thread GPUI)*.
   - Khi đi hết toàn bộ bước không lỗi → `run.status = Completed`, `FinishedAt = now`, cập nhật `auto_approve_sessions`, lưu `state.db`, phát push `tag: "wf-done-<runId>"`, `kind: "done"`.

2. **Xử lý `in_flight_dispatch` chống mất sự kiện hoàn tất nhanh:**
   - Khi một step đang trong giai đoạn gọi `start_new_session` hoặc `send_prompt` (ngoài lock `engine.mu`), nếu `AcpEvent::TurnCompleted` đến *trước* lúc hàm dispatch kịp ghi nhận kết quả trả về:
     - `handle_session_completed` / `handle_session_stopped` / `handle_session_error` ghi cờ `early_completed | early_stopped | early_error` vào `in_flight_dispatch[run_id]` (khớp `seq` và `session_id`).
     - Sau khi dispatch quay lại lấy khóa `engine.mu`, kiểm tra ngay `early_*` để chuyển bước tiếp hoặc dừng/lỗi ngay lập tức mà không bao giờ treo run vĩnh viễn.
   - Với `start_new_session` trả `Ok(new_sid)`: đăng ký `new_sid` vào `run.current_session_id`, `step.session_id`, `run.session_ids` ngay khi nhận được `session_id` từ `on_created` *(để nếu `AutoApprove` bật hoặc sự kiện quay về sớm, `run` đã trỏ đúng `new_sid`)*.

3. **Gắn phiên đang chạy (`attachSessionId`) & Event Hooks từ Session:**
   - `start_run` có `attach_session_id` (và step `existing`):
     - Từ chối `Conflict` (`session_in_workflow`) nếu phiên đó đang nằm trong một active run khác.
     - Từ chối `Conflict` (`session_has_queue`) nếu `sess.has_queued_prompts == true`.
     - Từ chối `Conflict` (`session_active`) nếu `sess.is_external_busy == true` (phiên đang chạy trực tiếp trong Antigravity IDE ngoài, tránh treo vĩnh viễn ở `waitingCurrentTurn` hoặc đè prompt vào IDE).
     - Nếu `sess.is_local_busy == true`: đặt `run.waiting_current_turn = true`, `run.current_step_index = -1`, `run.current_session_id = attach_session_id`, thêm vào `run.session_ids`, lưu ở trạng thái `Running` mà chưa dispatch bước `0`.
     - Nếu rảnh hoàn toàn (`!is_local_busy && !is_external_busy`): gọi `runner.extract_session_output(&attach_session_id)` vào `run.initial_output`, đặt `current_step_index = 0`, lưu và chạy ngay bước `0`.
   - `handle_session_completed(session_id) -> bool`:
     - Duyệt run khớp `session_id`:
       - Nếu `waiting_current_turn` và `current_session_id == session_id`: tắt `waiting_current_turn`, lấy `initial_output`, đặt `current_step_index = 0`, gọi `advance_run_locked`, trả `consumed = true`.
       - Nếu step tại `current_step_index` là `Running` và `step.session_id == session_id`: trích `output_summary`, đánh dấu step `Completed` (`FinishedAt = now`), cập nhật index. Nếu run vẫn `Running` → gọi `advance_run_locked`; nếu run đang `Paused` (do người dùng bấm Pause trong lúc step cuối cùng đang chạy dở) → giữ `Paused` ở bước tiếp theo. Trả `consumed = true`.
     - Luôn gọi `wake_waiting_target_run_locked(session_id)` (tìm run cũ nhất đang chờ `waiting_target_session_id == session_id` để đánh thức chạy tiếp).
   - `handle_session_error(session_id, error_msg) -> bool`:
     - Nếu đang `waiting_current_turn` → chuyển run sang `Paused` (`pauseReason = "Current turn failed — review and click Continue"`), giữ `waiting_current_turn = false`, phát push `kind: "warn"`.
     - Nếu step đang `Running` → đánh dấu step `Failed(error_msg)` và run `Failed(error_msg)`, phát push `kind: "error"`.
     - Tạm dừng các run chờ `waiting_target_session_id == session_id` bị gián đoạn với `pauseReason`.
   - `handle_session_stopped(session_id) -> bool`:
     - Nếu `waiting_current_turn` → chuyển run sang `Paused` (`pauseReason = "Active session was stopped manually — click Continue to run step 1"`).
     - Nếu step đang `Running` (kể cả khi run đang `Paused`) → đánh dấu step `Failed("Session stopped manually")`, chuyển run sang `Paused` (`pauseReason = "Session stopped manually — you can edit steps, retry, or skip"`).
     - Đưa các run đang chờ target `session_id` về `Paused`.

4. **Các lệnh điều khiển Runtime (`workflow/controls.rs`):**
   - `pause_run(id)`: chỉ từ `Running` → `Paused` (không tự ý hủy turn agent đang chạy dở; bước tiếp theo sẽ dừng lại không chạy).
   - `resume_run(id, action, retry_mode, note)`: nhận từ `Paused | Failed`.
     - Nếu `waiting_current_turn` hoặc `waiting_target_session_id` đang đợi: đặt lại `Running` và kiểm tra lại xem phiên còn bận không — nếu đã rảnh thì tiến hành luôn.
     - Nếu step hiện tại `Running` nhưng thực tế phiên đã về `Idle` trong lúc paused: hoàn tất step đó rồi chạy tiếp.
     - Nếu step hiện tại `Failed`: `action = "skip"` đánh dấu `Skipped` và sang bước sau; `action = "retry"` (mặc định) ghi `pending_retry_note` và `pending_retry_mode` (`Reuse` cố chạy tiếp trên `step.session_id` nếu khớp workspace, `New` bắt buộc tạo phiên mới ở lần dispatch), chuyển step về `Pending`, rồi gọi `advance_run_locked`.
   - `decide_checkpoint(id, action, target_step_index, retry_mode, note)`: chỉ nhận khi `status == WaitingCheckpoint`:
     - `continue`: ghi `note` vào step checkpoint, đánh dấu `Completed`, gọi `advance_run_locked`.
     - `retry`: chọn `target_step_index` (nếu bỏ trống tìm bước `AgentPrompt` gần nhất trước checkpoint), kiểm tra hợp lệ là `AgentPrompt` trước checkpoint; gắn `pending_retry_note = note` & `pending_retry_mode`, giữ `session_id` nếu `Reuse`, reset toàn bộ bước từ `target_step_index..=checkpoint_index` về `Pending` (xóa lỗi/output cũ), đặt `current_step_index = target_step_index`, `status = Running`, rồi `advance_run_locked`.
     - `cancel`: hủy run (`cancel_run_locked`).
   - `cancel_run(id, stop_active_session)`: nhận với mọi run đang `is_active()`; đánh dấu mọi step `Pending | Waiting | Running` thành `Skipped`, chuyển run sang `Cancelled` (`FinishedAt = now`), lưu `state.db`; nếu `stop_active_session == true` thì **nhả lock rồi** gọi `runner.stop_session(current_session_id)`.
   - `update_run_steps(id, new_steps)`: cho phép khi `Running | WaitingCheckpoint | Paused | Failed`; tính `editable_start = find_editable_step_start_index(run)` (`0` nếu `< 0` hoặc `waiting_current_turn`; `current_step_index` nếu bước hiện tại đang `Pending | Failed` hoặc chờ `waiting_target_session_id`; ngược lại `current_step_index + 1`), validate tail (cho phép `allow_empty = editable_start > 0`), ghép phần locked `[0..editable_start]` + tail mới, nếu đứng đúng sau bước cuối sẽ tiến hành hoàn tất hoặc giữ nguyên trạng thái.
   - `update_run_project(id, workspace_path, project_name)`: cho phép ở run chưa kết thúc (`is_active()` hoặc chưa terminal); xác nhận workspace hợp lệ, nếu `workspace_path` thay đổi thì xóa `waiting_target_session_id`, các bước `Continue` phía sau khi thấy workspace khác `current_session` sẽ tự động mở phiên mới ở project mới.
   - `set_run_auto_approve(id, enabled)`: chỉ trên active run; cập nhật `run.auto_approve`, cập nhật `auto_approve_sessions`, lưu `state.db`, rồi gọi `notifier.sweep_auto_approve_for_run()` (ngoài lock) nếu `enabled == true`.
   - `delete_run(id)`: chỉ cho xóa run đã kết thúc (`Completed | Failed | Cancelled`); nếu đang active trả `Conflict`; xóa khỏi `state.db` + ghi tombstone `deleted_workflow_run`.

5. **Phục hồi sau Restart (`reconcile_on_startup`) & Lock-free Auto-Approve:**
   - **2-pass reconciliation (chỉ dựa trên `is_local_busy`, bỏ qua `hub.db` / `conversation_summaries.db` stale status):** Pass 1 quét các run `Running` trực tiếp (`waiting_target_session_id` rỗng); Pass 2 quét các run đang chờ target (`waiting_target_session_id` khác rỗng). Vì lúc vừa boot tiến trình, các ACP subprocess cũ không còn, `is_local_busy` trả `false` cho mọi run cũ (kể cả run chỉ có ở `hub.db` từ bản Go) → đánh dấu step `Running` (nếu có) là `Failed("Interrupted by server restart")`, hạ run về `Paused` (`pauseReason = "Server restarted while workflow was running — review and click Resume"`), và lưu bản mới vào **`state.db`** (tuyệt đối không ghi vào `hub.db`).
   - **Auto-Approve không giữ chéo lock:**
     - `WorkflowEngine` giữ `auto_approve_sessions: Arc<RwLock<HashSet<String>>>`. Mỗi lần ghi xong tập runs thay đổi (hoặc lúc startup), rebuild tập các `session_id` thuộc tất cả active runs (`Running | WaitingCheckpoint | Paused`) có `auto_approve == true` (gồm `current_session_id` và `session_ids`) và cập nhật vào `auto_approve_sessions`.
     - Trong [crates/core/src/auto_approve.rs](../../../crates/core/src/auto_approve.rs), mở rộng `AutoApproveManager` bằng:
       - `set_dynamic_session_provider(&self, provider: Arc<dyn Fn() -> HashSet<String> + Send + Sync>)` (chỉ đọc `RwLock<HashSet<String>>` của `WorkflowEngine`, không bao giờ chạm `WorkflowEngine::mu` hay SQLite).
       - `effective_config(&self) -> AutoApproveConfig` trả bản sao đã gộp thêm `dynamic_sessions` làm `true` trong `sessions` để truyền cho `AcpManager::with_auto_approve`, `acp.sweep_auto_approve_pending`, `hook_bridge.sweep_auto_approve_pending`, và `hook_pre_tool_use` — trong khi **`AutoApproveManager::snapshot()`** giữ nguyên chỉ cấu hình user đã lưu cứng để `StateResponse.autoApprove` và `state.db` luôn sạch sẽ.
     - Nhờ sẵn cơ chế `effective_session_id` (lần về root parent) trong `AcpManager` và `HookBridge` từ Chặng 4A-2b, mọi quyền từ runtime subagent sinh ra trong bước workflow có `autoApprove == true` đều tự kế thừa quyền duyệt mà không phát thông báo `waiting_permission` thừa.

---

## 5. Thiết kế chi tiết `crates/server`

### 5.1. Sở hữu 1 `WorkflowEngine` dùng chung & Bridge
- **Khởi tạo & Sở hữu duy nhất (`crates/server/src/runtime.rs`):** Dựng **một** `Arc<WorkflowEngine>` ngay trong `start_embedded_server(...)` (với `WorkflowEngineConfig` dùng `ServerWorkflowRunner`, `ServerWorkflowNotifier`, `paths`, `settings_store`) và expose qua `EmbeddedServerHandle::workflow_engine(&self) -> Arc<WorkflowEngine>`. Desktop GPUI (`AgentDeskView`) dùng chung instance này thông qua `server_handle`; trường hợp hiếm `start_embedded_server` lỗi (ví dụ xung đột cổng → `server_handle == None`), tab `Workflows` trên Desktop hiển thị thông báo máy chủ nội bộ chưa khởi động và vô hiệu hóa thao tác tạo/chạy workflow an toàn.
- **Đăng ký `auto_approve.set_dynamic_session_provider`:** nối thẳng tới `workflow_engine.auto_approve_session_snapshot()` ngay lúc khởi động trước khi bật HTTP/ACP bridge.
- **Gọi `workflow_engine.reconcile_on_startup()`** ngay khi khởi tạo server trước khi phục vụ request.
- **Thứ tự khóa & Định tuyến sự kiện trong `agent-desk-acp-bridge` (`crates/server/src/runtime.rs`):**
  - Khi nhận `AcpEvent::TurnCompleted { session_id, cancelled, error }` (hoặc mọi `AcpEvent` khác):
    1. Cập nhật `ServerLiveState::apply_acp_event` (ghi `last_completed_outputs` nếu hoàn tất sạch trước khi xóa `streaming_turns`), phát `WsServerMessage::AcpEvent`, xử lý subagent perm resync, rồi **NHẢ HOÀN TOÀN khóa `live`** trước bước tiếp theo.
    2. Sau khi đã nhả khóa `live`, nếu là `TurnCompleted`, gọi `workflow_engine`:
       - Nếu `cancelled == true` → `workflow_engine.handle_session_stopped(&session_id)`.
       - Else if `error.is_some()` → `workflow_engine.handle_session_error(&session_id, err)`.
       - Else (`error.is_none()`) → `workflow_engine.handle_session_completed(&session_id)`.
    3. Nếu `workflow_engine` báo `consumed == true`: **không gửi** generic `PushPayload` (`"✅ Agent đã hoàn tất"` / `"❌ Agent gặp lỗi"`), vì `is_session_busy` đã sạch và workflow tự quản lý chuyển bước + Web Push riêng (trừ push `PermissionRequested` khi run không `autoApprove`).
    4. Trên Desktop (`crates/app/src/state.rs` & `view.rs`): để tránh race hai `acp_rx` giữa `runtime.rs` và GPUI (ví dụ `runtime.rs` vừa chuyển step sang `WaitingCheckpoint`/`Paused` ngay trước khi Desktop xử lý `TurnCompleted`), `WorkspaceState::apply_acp_event` không tự pop/dispatch `queued_prompts` khi phiên có active workflow (`has_active_workflow_for_session`), và `AgentDeskView` kiểm tra lại live `workflow_engine.has_active_run_for_session(&session_id)` ngay trước lúc gọi `acp.send_prompt` cho `effect.dispatch_next_queued`. Hàng chờ của phiên (nếu có) được giữ tạm dừng an toàn cho tới khi workflow kết thúc.
  - **`ServerWorkflowNotifier`:**
    - `on_state_changed()` → gọi `emit_metadata_resync_parts(&ws_tx, &ui_event_tx)` phát `WsServerMessage::Resync` tới tất cả Mobile PWA client và `ServerUiEvent::WorkspaceMetadataChanged` tới Desktop GPUI.
    - `on_push(alert)` → đẩy `PushPayload` sang `push_tx` (`PushService::send_all`) với URL trỏ tới `/#/session/<sid>` hoặc `/#/workflows?tab=runs&run=<id>`.
  - **`ServerWorkflowRunner::stop_session`:** Dùng chung logic dừng phối hợp (`stop_session_coordinated` hủy hook permissions + hủy ACP session/subagents) nhưng chạy an toàn cả trong ngữ cảnh sync bằng handle runtime hoặc helper dùng chung ở `routes.rs`.

### 5.2. Hợp đồng REST API & `StateResponse`
Tất cả endpoint đều đi qua PIN auth middleware hiện tại, giới hạn body **1 MiB**, trả `503 Service Unavailable` nếu thiếu `workflow_engine` / `settings_store`, và map `WorkflowError`:
- `NotFound` → `404`
- `InvalidInput` → `400`
- `Conflict` / `InvalidTransition` → `409`
- `RunnerUnavailable` → `503`

| Method & Path | Query / Body | Response | Ghi chú |
| :--- | :--- | :--- | :--- |
| `GET /api/workflows/templates` | — | `200 { templates: WorkflowTemplate[] }` | Sắp `updatedAt DESC, id ASC` |
| `POST /api/workflows/templates` | `{ name, description?, defaultProjectName?, defaultAgent?, autoApprove?, steps }` | `201 WorkflowTemplate` | Từ chối `existing` step |
| `GET /api/workflows/templates/{id}` | — | `200 WorkflowTemplate` | `404` nếu không có / tombstone |
| `PATCH /api/workflows/templates/{id}` | `TemplateInput` | `200 WorkflowTemplate` | Cho phép cập nhật & sort |
| `DELETE /api/workflows/templates/{id}` | — | `200 { ok: true }` | Ghi tombstone nếu có ở `hub.db` |
| `GET /api/workflows/runs` | `?status=&project=&sessionId=` | `200 { runs: WorkflowRun[] }` | `status=active` lọc các active run |
| `POST /api/workflows/runs` | `StartRunInput` (`name`, `templateId?`, `workspacePath`, `projectName?`, `attachSessionId?`, `parentSessionId?`, `groupId?`, `sessionTitle?`, `defaultAgent?`, `autoApprove?`, `inputTitle?`, `inputDescription?`, `steps?`) | `201 WorkflowRun` | Nếu không truyền `steps`, nạp từ `templateId` |
| `GET /api/workflows/runs/{id}` | — | `200 WorkflowRun` | `404` nếu không tồn tại |
| `PATCH /api/workflows/runs/{id}` | `{ workspacePath, projectName? }` | `200 WorkflowRun` | Cho `4C-2` đổi project |
| `DELETE /api/workflows/runs/{id}` | — | `200 { ok: true }` | `409` nếu run đang active |
| `PATCH /api/workflows/runs/{id}/steps` | `{ steps: WorkflowStepSpec[] }` | `200 WorkflowRun` | Chỉ sửa tail từ `editableStartIndex` |
| `POST /api/workflows/runs/{id}/pause` | — | `200 WorkflowRun` | `Running -> Paused` |
| `POST /api/workflows/runs/{id}/resume` | `{ action?: "retry"\|"skip", retrySessionMode?: "reuse"\|"new", note? }` *(body rỗng được chấp nhận)* | `200 WorkflowRun` | `Paused\|Failed -> Running` |
| `POST /api/workflows/runs/{id}/checkpoint` | `{ action: "continue"\|"retry"\|"cancel", targetStepIndex?, retrySessionMode?, note? }` *(server nhận thêm `alias = "decision"`)* | `200 WorkflowRun` | Chỉ khi `WaitingCheckpoint` |
| `POST /api/workflows/runs/{id}/cancel` | `{ stopActiveSession?: bool }` *(body rỗng được chấp nhận)* | `200 WorkflowRun` | Active → `Cancelled` |
| `POST /api/workflows/runs/{id}/auto-approve` | `{ enabled: bool }` | `200 WorkflowRun` | Khi `true` gọi ngay `sweep_pending_permissions_for_auto_approve` với `effective_config()` |

- **`GET /api/state` (`StateResponse`):** bổ sung 2 trường `workflowTemplates: Vec<WorkflowTemplate>` và `workflowRuns: Vec<WorkflowRun>` (chứa toàn bộ active runs + tối đa `30` finished runs).

### 5.3. Session Guards (Server + HookBridge + Auto-Approve)
- **`POST /api/sessions/{id}/prompt` & `POST /api/sessions/{id}/messages`:** Kiểm tra `workflow_engine.is_session_locked_by_running_step(&session.id)` trước khi dispatch ACP prompt; nếu `true` trả `409 Conflict` (`code: "session_locked_by_workflow"`, message `"Workflow đang chạy bước trên phiên này — hãy Tạm dừng workflow trước khi gửi tin nhắn tay"`). *(Khi workflow ở trạng thái `Paused` hoặc `WaitingCheckpoint`, người dùng vẫn chat tay được bình thường.)*
- **`DELETE /api/sessions/{id}` & `PUT /api/sessions/{id}/project`:** Kiểm tra `workflow_engine.has_active_run_for_session(&sid)`; nếu `true` trả `409 Conflict` (`code: "session_in_workflow"`). Đồng thời bổ sung thông điệp riêng cho `"session_in_workflow"` và `"session_locked_by_workflow"` trong `ERROR_CODE_MESSAGES` (`web/src/api.ts`) và `format_metadata_error` (`crates/app/src/view.rs`) để phân biệt rõ với `session_active` khi workflow đang ở trạng thái `Paused` hoặc `WaitingCheckpoint`.
- **`hook_pre_tool_use` ([routes.rs](../../../crates/server/src/routes.rs)):** Đổi `state.auto_approve.snapshot()` thành `state.auto_approve.effective_config()` để HookBridge tự duyệt cả tool call trong phiên hoặc subagent của workflow đang bật `autoApprove`.

---

## 6. Thiết kế chi tiết Desktop GPUI (`crates/app`) & Mobile PWA (`web/`)

### 6.1. Desktop GPUI (`crates/app`)
Để không nhồi thêm hàng nghìn dòng logic thuần vào `state.rs` và giữ unit test không cần GPU chạy dưới 1 giây:
- **State thuần (`crates/app/src/workflow_state.rs` + nối trong `state.rs`):**
  - Thêm `ChatViewMode::Workflows` vào [state.rs](../../../crates/app/src/state.rs) bên cạnh `Chat`, `Diff`, `Subagent`.
  - Thêm vào `WorkspaceState`: `workflow_templates: Vec<WorkflowTemplate>`, `workflow_runs: Vec<WorkflowRun>`, `workflow_tab: WorkflowTab` (`Runs` | `Templates`), `workflow_run_filter: WorkflowRunFilter` (`Active` | `All`), `selected_workflow_run_id: Option<String>`, `selected_workflow_template_id: Option<String>`, và các hàm thuần:
    - `active_workflow_runs_count(&self) -> usize`
    - `active_workflow_for_session(&self, session_id: &str) -> Option<&WorkflowRun>`
    - `is_session_locked_by_workflow(&self, session_id: &str) -> bool`
    - `filtered_workflow_runs(&self) -> Vec<&WorkflowRun>`
    - `checkpoint_retry_targets(run: &WorkflowRun) -> Vec<(usize, String)>` (liệt kê các bước `AgentPrompt` hợp lệ trước checkpoint hiện tại).
- **Thao tác async qua `WorkflowEngine` trên Background Executor (`view.rs`):**
  - Trong `AgentDeskView::reload` / `ServerUiEvent::WorkspaceMetadataChanged` / khởi tạo view: đọc `workflow_templates` và `workflow_runs` từ `workflow_engine` trên background executor (không chạm `hub.db`/`state.db` trên GPUI main thread) và cập nhật vào `state`.
  - Mọi nút thao tác (`Lưu Template`, `Xóa Template`, `Chạy Workflow`, `Pause`, `Resume`, `Retry`, `Skip`, `Checkpoint`, `Cancel`, `Auto-Approve`, `Xóa Run`) gọi phương thức tương ứng của `Arc<WorkflowEngine>` trên background executor (Engine tự trigger `notifier.on_state_changed()` → bắn `ServerUiEvent::WorkspaceMetadataChanged` & `WsServerMessage::Resync`, giúp Desktop lẫn Mobile cập nhật cùng lúc).
  - Bổ sung kiểm tra `state.is_session_locked_by_workflow` vào điều kiện composer GPUI (`composer_eligibility`) và chặn `send_session_prompt` / `delete_session` / `move_project` tương đương phía server.
- **Bố cục UI GPUI (`view.rs` & modal mới):**
  1. **Sidebar (Cột 1):** Thêm mục **"Workflows"** dưới phần điều hướng trên cùng kèm badge số lượng run đang active (`active_workflow_runs_count()`), nhấp để chuyển `ChatViewMode::Workflows`.
  2. **Màn Workflows (Cột 3 khi ở `ChatViewMode::Workflows`):**
     - Thanh tab **Runs** (`Đang chạy` / `Tất cả`) và **Templates**, nút **`+ Tạo Template`** và **`▶ Chạy Workflow`**.
     - **Tab Runs (chia 2 cột gọn trong Cột 3):** danh sách Runs bên trái (tên run, badge trạng thái màu phân biệt `Chờ duyệt` / `Đang chạy` / `Tạm dừng` / `Hoàn tất` / `Lỗi` / `Đã hủy`, tên Project, bước `X/Y`, tên template nếu có); chi tiết Run bên phải (header thông tin + nút `Auto-Approve`, `Tạm dừng` / `Tiếp tục` / `Thử lại (Dùng lại phiên | Phiên mới)` / `Bỏ qua bước` / `Hủy (+ Dừng phiên đang chạy)` / `Xóa` nếu đã kết thúc; danh sách từng bước theo thứ tự với trạng thái, badge `continue|new|new_sub|existing`, link nhấp mở phiên tương ứng, nút ẩn/hiện `renderedPrompt` và `outputSummary`, cùng thẻ duyệt **Checkpoint** nổi bật khi ở `WaitingCheckpoint`).
     - **Tab Templates:** danh sách Templates (tên, mô tả, Project mặc định, số bước, badge `Auto-Approve`), các nút `Chạy ngay`, `Sửa`, `Xóa`.
     - **Modal Template Editor (`ActiveModal::WorkflowTemplateEditor`):** form dùng `ComposerInput` (giữ đầy đủ IME & `Escape` + focus restore): Tên, Mô tả, Project mặc định, toggle `Auto-Approve mặc định`, trình chỉnh danh sách bước (thêm bước `Agent Prompt` / `Checkpoint`, đổi thứ tự lên/xuống, xóa bước, chọn `continue|new|new_sub`, nhập `prompt` có chip gợi ý bấm chèn nhanh `{{title}}`, `{{description}}`, `{{prev_output}}`, `{{checkpoint_note}}`, chọn `model` tùy chọn).
     - **Modal Start Run (`ActiveModal::WorkflowRunLauncher`):** chọn chạy từ Template hoặc tạo nhanh các bước, chọn **Project** (`workspace_path`), tên Run, tùy chọn **Gắn vào phiên hiện có** (chọn phiên từ snapshot, tự động đợi nếu phiên đang chạy), nhập `inputTitle` & `inputDescription` (chỉ hiện rõ khi template dùng biến `{{title}}`/`{{description}}` hoặc cho phép nhập tùy chọn), toggle `Auto-Approve`.
  3. **Trong màn Chat phiên (`ChatViewMode::Chat`):**
     - Khi `active_workflow_for_session(sid)` tồn tại: hiển thị **Workflow Status Strip** mỏng phía trên danh sách tin nhắn / composer (tên Run, bước `X/Y`, trạng thái, nút nhanh `Pause` / `Resume`, nút `Mở Workflow`).
     - Khi run gắn với phiên đang ở `WaitingCheckpoint`: hiển thị inline **`WorkflowCheckpointCard`** ngay trên Composer (tiêu đề bước checkpoint, ô nhập ghi chú phản hồi cho reviewer, chọn step quay lại + chế độ `Dùng lại phiên` / `Phiên mới` khi bấm `Chạy lại`, nút `Duyệt tiếp`, nút `Hủy Workflow`).
     - Khi `is_session_locked_by_workflow(sid)` là `true`: khóa Composer và hiển thị banner giải thích `"Workflow đang chạy bước trên phiên này — bấm Tạm dừng ở thanh Workflow phía trên nếu muốn nhắn tay"`.

### 6.2. Mobile PWA (`web/` + rebuild `web/dist/`)
- **Types & API (`web/src/types.ts`, `web/src/api.ts`):**
  - Bổ sung kiểu `WorkflowStepKind`, `WorkflowSessionMode`, `WorkflowRetrySessionMode`, `WorkflowStepStatus`, `WorkflowRunStatus`, `WorkflowStepSpec`, `WorkflowStepRun`, `WorkflowTemplate`, `WorkflowRun`, mở rộng `StateResponse` với `workflowTemplates` và `workflowRuns`.
  - Bổ sung đầy đủ hàm API: `listWorkflowTemplates`, `createWorkflowTemplate`, `updateWorkflowTemplate`, `deleteWorkflowTemplate`, `listWorkflowRuns`, `startWorkflowRun`, `pauseWorkflowRun`, `resumeWorkflowRun`, `decideWorkflowCheckpoint`, `cancelWorkflowRun`, `setWorkflowRunAutoApprove`, `deleteWorkflowRun` (cùng `updateWorkflowRunSteps`, `updateWorkflowRunProject` dùng chung helper chuẩn).
- **Helpers & Routing (`web/src/lib/workflows.ts`):**
  - Parse/build route hash `#/workflows` (kèm query `?tab=runs|templates&run=<id>`), tách sạch khỏi route `#/session/:id` và `#/session/:id/subagent/:subId` (tương tự `web/src/lib/subagents.ts`).
  - Helper `getActiveWorkflowForSession(runs, sessionId)`, `isSessionLockedByWorkflow(runs, sessionId)`, `getCheckpointRetryTargets(run)`, `workflowStatusLabel(status)`, `sessionModeLabel(mode)`.
- **Components & Screens (`web/src/components/`):**
  - `SessionInbox.tsx`: nút icon/pill **Workflows** trên header cạnh `+` và `⚙` có badge số active runs; và trên thẻ phiên đang gắn active run có badge trạng thái workflow gọn.
  - `WorkflowsView.tsx`: giao diện mobile tối ưu 1 cột (tab `Runs` / `Templates`, bộ lọc `Đang chạy` / `Tất cả`, danh sách card gọn; bấm vào run mở chi tiết ngay hoặc back về danh sách bằng nút `←`, nút điều khiển cảm ứng đủ lớn + bottom-sheet confirm riêng thay cho `window.confirm()`).
  - `WorkflowTemplateSheet.tsx` & `WorkflowRunSheet.tsx`: bottom-sheet (`max-height: 92dvh`, safe-area padding) để CRUD Template (chọn step `Agent Prompt` `continue|new|new_sub` / `Checkpoint`, chip chèn biến `{{...}}`) và khởi chạy Workflow (chọn Project, Template hoặc custom, tùy chọn Attach vào phiên, Title/Description, Auto-Approve).
  - `WorkflowCheckpointCard.tsx`: dùng chung trong cả `WorkflowsView.tsx` lẫn `SessionDetail.tsx` (`Duyệt & Tiếp tục` kèm ghi chú, chọn bước chạy lại `reuse|new`, `Hủy Workflow`).
  - `SessionDetail.tsx`: thêm `.chat-workflow-bar` + `WorkflowCheckpointCard` inline + khóa Composer với banner rõ khi `isSessionLockedByWorkflow` (khi `paused` hoặc `waiting_checkpoint` vẫn mở khóa cho chat tay); ngoài ra nếu bước chạy ở phiên phụ (`new_sub`) vẫn cập nhật liên kết nhảy nhanh sang phiên bước đó.
- **Build & Đóng gói:** sau khi hoàn tất TypeScript & test Web, chạy `npm --prefix web run build` cập nhật `web/dist/` trước khi build/test Rust để `rust-embed` nhúng bản UI mới nhất.

---

## 7. Những quyết định mặc định tự chốt (Builder Reference)

Phần dưới đây là các quyết định kỹ thuật mặc định đã chốt để builder thực thi nhất quán mà không cần đoán lại:
1. **Format Timestamp:** Tất cả field thời gian của Workflow trên wire (`createdAt`, `updatedAt`, `startedAt`, `finishedAt`) serialize dạng **`i64` / `Option<i64>` epoch ms** giống `Session` / `SubagentInfo` trong `models.rs` và `web/src/types.ts`, đồng thời `Deserialize` chấp nhận cả RFC3339 string từ `~/.agent-manager/hub.db`.
2. **Đặt tên state UI tách riêng:** Tách toàn bộ pure state/filter/validation phía Desktop app vào `crates/app/src/workflow_state.rs` (nhúng trong `WorkspaceState`) để `state.rs` không phình thêm ~500+ dòng.
3. **Không ô nhiễm `AutoApproveConfig` lưu cứng:** Dùng `AutoApproveManager::effective_config()` ghép động tập session đang bật workflow `autoApprove` (đọc qua `RwLock<HashSet<String>>`) trong runtime/evaluation, giữ `AutoApproveManager::snapshot()` chỉ chứa cấu hình user lưu vào `state.db`.
4. **Sẵn sàng API cho 4C-2 ngay ở 4C-1:** Cài sẵn `PATCH /api/workflows/runs/{id}/steps` và `PATCH /api/workflows/runs/{id}` + `update_run_steps` / `update_run_project` trên `WorkflowEngine` từ 4C-1 để 4C-2 thuần túy là nâng cấp UI.
5. **Trích output phiên ACP live (`ServerLiveState::last_completed_outputs`):** Cache output text thực của lượt ACP vừa xong ngay trong `ServerLiveState` trước khi `TurnCompleted` xóa `streaming_turns`, và ưu tiên nguồn này trước khi đọc `transcript.jsonl`/`hub.db`/`summary` để tránh trễ đĩa hoặc đọc nhầm lượt cũ.
6. **Ràng buộc an toàn hàng chờ & IDE ngoài (`is_local_busy` vs `is_external_busy` / `session_has_queue`):** `reconcile_on_startup` chỉ tin trạng thái tiến trình cục bộ (`is_local_busy`); từ chối gắn `attachSessionId` hoặc target `existing` bằng `409 session_has_queue` khi phiên còn hàng chờ prompt và `409 session_active` khi phiên đang chạy trực tiếp ngoài Antigravity IDE; giữ hàng chờ Desktop tạm dừng cho mọi phiên đang gắn active workflow để loại bỏ race giữa 2 `acp_rx`.
7. **Chuẩn hóa wire contract với Go (`session_in_workflow` & `action`):** Thống nhất trả mã lỗi `409 session_in_workflow` khi xóa/đổi project phiên gắn workflow, và dùng khóa JSON `action` cho `POST .../checkpoint` (chấp nhận thêm `serde(alias = "decision")`).
8. **Phạm vi sở hữu `WorkflowEngine` trong `EmbeddedServerHandle`:** Chỉ khởi tạo `WorkflowEngine` bên trong `crates/server` (`EmbeddedServerHandle::workflow_engine()`); nếu máy chủ nội bộ không khởi động được (xung đột cổng), tab Workflows trên Desktop hiển thị thông báo tạm không khả dụng thay vì nhân đôi bridge ngoài `crates/server`.
9. **Những gì để mở cho builder tự quyết định chi tiết:** Thứ tự màu badge cụ thể trên GPUI/CSS, kích thước phân chia cột list/detail trong `ChatViewMode::Workflows`, cách tách các hàm `render_workflow_*` con trong `crates/app/src/`, và thông điệp chi tiết tiếng Việt trên từng tooltip/placeholder.

---

## 8. Ma trận kiểm thử & Cổng xác minh (Verification Strategy)

- **TDD bắt buộc** qua từng chặng nhỏ (RED → GREEN → REFACTOR):
  - **`crates/core`:** Test model serde (đọc JSON Go có `createdAt` RFC3339, `update_task_status`, `attachments`, `subagentId`), validation template/run (từ chối `existing` trong template, tự cấp ID step), overlay `hub.db` + `state.db` + tombstone + cap 30 finished runs, nội suy 1 lượt `{{title}}/{{description}}/{{prev_output}} (4000 char tail)/{{checkpoint_note}}` + auto-append reviewer note, state machine đầy đủ (`attachSessionId` đang chạy vs rảnh, `continue`/`new`/`new_sub` 1 cấp + fallback/`existing` FIFO `waitingTargetSessionId`, `in_flight_dispatch` chống mất event hoàn tất sớm, `Pause`/`Resume` retry `reuse|new` & `skip`, `DecideCheckpoint` continue & rewind retry & cancel, `CancelRun` có/không `stopActiveSession`, `UpdateRunSteps` tail, `reconcile_on_startup` hạ `running` cũ cả từ `hub.db` về `Paused` không ghi vào `hub.db`, `autoApprove` qua `AutoApproveManager::effective_config()` kể cả subagent mà `snapshot()` không đổi).
  - **`crates/server`:** Test integration HTTP/WS/Push trong `tests/http_ws_api.rs` (auth PIN, Template & Run CRUD, `409` prompt lock khi step đang chạy và mở khóa khi `Paused`/`WaitingCheckpoint`, `409` xóa/đổi project phiên khi gắn active run, `StateResponse` có `workflowTemplates`/`workflowRuns`, ACP bridge chuyển bước tự động khi `TurnCompleted` & không bắn generic completion push, Web Push checkpoint/completed/failed qua mock gateway, auto-approve sweep khi `POST /api/workflows/runs/{id}/auto-approve`).
  - **`crates/app`:** Unit test pure state trong `workflow_state.rs` / `state.rs` (đếm active badge, tìm run theo phiên, `is_session_locked_by_workflow`, lọc `Active|All`, danh sách step đích khi retry từ checkpoint, composer eligibility bị khóa khi bước đang chạy).
  - **`web/`:** `npm --prefix web run typecheck`, `npm --prefix web run build` (cập nhật `web/dist/`), `node --test web/tests/workflows.test.ts` & `web/tests/subagents.test.ts` (route hash `#/workflows`, filter & helper `getActiveWorkflowForSession`, `isSessionLockedByWorkflow`, `getCheckpointRetryTargets`).
- **Cổng chất lượng bắt buộc cuối chặng (0 error, 0 warning, 0 dependency ngoài mới):**
  - `npm --prefix web run typecheck`
  - `npm --prefix web run build`
  - `node --test web/tests/*.test.ts`
  - `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check`
  - `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings`
  - `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace` *(đặt `NotificationTimeoutSeconds: 120`, chạy sandboxed trước, chạy lại với `BypassSandbox: true` nếu sandbox chặn socket localhost)*
  - `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo build --bin agent-desk`
