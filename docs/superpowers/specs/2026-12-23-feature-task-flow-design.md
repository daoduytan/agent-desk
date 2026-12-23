# Thiết kế Luồng Feature → Tasks (Phân tích, Confirm & Điều phối Thực thi)

- **Ngày:** 2026-12-23
- **Repo đích:** `agent-desk-with-rust`
- **Phương án đã chọn:** **Cách 1** — Module `feature` gọn trong `crates/core`, tái sử dụng `WorkflowEngine` làm bộ máy chạy.
- **Quy mô:** Dự án đầy đủ, khuyến nghị triển khai theo **2 nhịp** liên tiếp:
  - **Nhịp 1:** Lõi `crates/core/src/feature/`, nâng cấp `WorkflowEngine` (đa agent + `WorkflowTaskHook`), toàn bộ API/WS/Push ở `crates/server`, và giao diện **Features** hoàn chỉnh trên **Desktop GPUI** (`crates/app`).
  - **Nhịp 2:** Giao diện **Features** đồng bộ trên **Mobile PWA** (`web/` + rebuild `web/dist/`).

---

## 1. Mục tiêu & Lý do (Intent & Why)

Hiện tại `agent-desk` đã điều phối tốt từng phiên coding agent đơn lẻ (6 agent: Antigravity, Cline, Grok Build/Cursor, Devin, OpenCode, Codex) và chạy được **Workflows** theo chuỗi bước định sẵn. Tuy nhiên, khi người dùng có một **yêu cầu mới** cần triển khai trên dự án, họ vẫn phải tự phân tích, tự tách đầu việc, tự mở từng phiên và tự nhớ mình đang làm đến đâu.

Thiết kế này bổ sung luồng làm việc theo mô hình **Kanban kết hợp Spec-Driven (Feature → Tasks, WBS + WIP=1 + Stage-Gate)**:
1. Người dùng đưa **1 yêu cầu** vào project để tạo **Feature**; một coding agent đọc codebase thật và đề xuất danh sách **Task** con (`Draft`).
2. Người dùng xem, chỉnh sửa (nếu cần) và **Confirm** kế hoạch trước khi agent bắt đầu sửa code.
3. Sau khi Confirm, người dùng có thể:
   - **Chạy cả Feature** lần lượt theo thứ tự, chọn 1 trong 2 chế độ chuyển bước:
     - **Tự động (`auto`):** task trước chạy xong không lỗi → tự lên `Done` và chạy tiếp task sau.
     - **Chờ xác nhận (`confirm`):** task trước chạy xong → chuyển `Review` và dừng chờ người dùng xác nhận rồi mới lên `Done` và mở task sau.
   - Hoặc **chọn riêng 1 Task** để chạy độc lập (hoặc chạy lại task lỗi/mở lại).
4. Giao diện tổng quan luôn trả lời ngay 3 câu hỏi chính: **Feature nào đang chạy?**, **Task nào đang chạy?**, và **tiến độ hoàn thành đang ở đâu?** (`done/total`, `%`, trạng thái).

---

## 2. Goals, Non-Goals & Anti-Goals

### Goals
- **0 dependency ngoài mới:** Không thêm hoặc nâng cấp crate Rust trong `Cargo.toml` / `Cargo.lock` hay npm package trong `web/package.json`.
- **Bảo toàn dữ liệu ngoài:** `~/.agent-manager/hub.db` luôn chỉ đọc; toàn bộ dữ liệu `Feature` / `FeatureTask` lưu trong `~/.agent-desk/state.db` (`SettingsStore`).
- **Tái sử dụng `WorkflowEngine` làm bộ máy thực thi duy nhất:** Mọi lượt chạy Feature/Task đều biên dịch sang `WorkflowRun` để tận dụng trọn bộ cơ chế khóa phiên, pause/resume/retry, checkpoint card, auto-approve động theo run, Web Push và reconcile khi khởi động lại.
- **Mở khóa đa coding agent cho `WorkflowEngine`:** Bỏ giới hạn cứng chỉ chạy `Antigravity` trong `WorkflowEngine` và `ServerWorkflowRunner`, nối sang `AgentRuntime::start_session_for_agent` / `send_prompt_for_agent` để Feature/Task chạy được bằng bất kỳ agent nào trong 6 coding agent đang bật trong Settings.
- **Đồng bộ trạng thái hai chiều an toàn:** Nối thật bước `WorkflowStepKind::UpdateTaskStatus` và vòng đời bước/run từ `WorkflowEngine` về `FeatureManager` qua `WorkflowTaskHook` (không giữ khóa `WorkflowEngine::mu` khi gọi hook).
- **Trực quan tiến độ trên Desktop GPUI (Nhịp 1) và Mobile PWA (Nhịp 2):** Thấy ngay Feature đang chạy, Task đang chạy, tiến độ `done/total`, mở thẳng phiên Chat/Diff của từng task, xác nhận/chạy lại ngay trên màn Features.

### Non-Goals
- Không triển khai các nghi thức **Scrum** (Sprint, Story Points, Velocity, Burndown).
- Không dựng bảng **Kanban kéo-thả nhiều cột** toàn cục ở đợt này (tập trung vào danh sách Feature + Active Running Strip + danh sách Task theo thứ tự trong chi tiết Feature).
- Không chạy **song song nhiều task** trong cùng một Feature bằng `git worktree` (giữ WIP = 1 tuần tự trên mỗi Feature để tránh xung đột Git).
- Không tích hợp đồng bộ issue hai chiều với Jira / Linear / GitHub Issues.

### Anti-Goals
- **Không tạo execution engine thứ hai** song song với `WorkflowEngine`.
- **Không vi phạm ranh giới crate** trong [AGENTS.md](../../../AGENTS.md): `crates/core` không phụ thuộc `gpui`/`axum`/`tokio`; `crates/server` không phụ thuộc `gpui`.
- **Không giữ `WorkflowEngine::mu`** khi gọi `WorkflowTaskHook`, `WorkflowSessionRunner`, hoặc `WorkflowNotifier`.
- **Không ghi vào `~/.agent-manager/hub.db`.**
- **Không dùng `.unwrap()`/`.expect()`** trong mã sản phẩm; bảo toàn nhập liệu IME tiếng Việt trên GPUI và không dùng `window.confirm()`/`window.prompt()` ở Web.

---

## 3. Ràng buộc kỹ thuật (Constraints)

- **Không có API key LLM trực tiếp trong `agent-desk`:** Toàn bộ tác vụ AI (cả pha phân tích chia task lẫn pha thực thi task) đều chạy qua `AgentRuntime` của 6 coding agent đã cài trên máy người dùng.
- **Một nguồn chân lý runtime:** `FeatureManager` nằm trong `EmbeddedServerHandle` cùng `WorkflowEngine` (chia sẻ chung giữa Desktop GPUI và HTTP/WS Server). Nếu embedded server không khởi động được (xung đột cổng), màn Features hiển thị trạng thái offline giống Workflows thay vì khởi chạy manager thứ hai.
- **Tương thích ngược `WorkflowEngine`:** Các `WorkflowRun` độc lập (không gắn `feature_id`/`task_id`) và bước `update_task_status` cũ từ `hub.db` phải tiếp tục hoạt động y hệt trước (tự `Skipped` với `"No linked Task"` khi không tìm thấy task liên kết).

---

## 4. Các hướng tiếp cận đã cân nhắc (Approaches)

| Hướng tiếp cận | Mô tả | Đánh đổi |
| :--- | :--- | :--- |
| **Cách 1 (Đã chọn):** Module `feature` trong `core`, tái dùng `WorkflowEngine` làm bộ máy chạy | Lưu `Feature` + `FeatureTask` trong `state.db`; pha phân tích chạy agent sinh JSON `Draft`; khi chạy Feature/Task thì biên dịch sang `WorkflowRun` dùng `agent_prompt`, `checkpoint` và `update_task_status`. | Cần mở rộng nhẹ `WorkflowEngine` (thêm `feature_id`, `step.task_id`, `WorkflowTaskHook`, mở khóa đa agent), đổi lại tái sử dụng 100% logic điều phối phiên, pause/resume/retry, checkpoint, auto-approve, lock guard và Web Push đã kiểm thử kỹ. |
| **Cách 2:** Dựng hệ thống Kanban & runner độc lập hoàn toàn với Workflows | Xây riêng bảng Kanban đa cột và `TaskRunner` mới tách khỏi `WorkflowEngine`. | Giao diện quản lý dự án đa năng hơn nhưng lặp lại gần toàn bộ phần điều phối phiên, hàng đợi, checkpoint, Push và reconcile; rủi ro lệch hành vi giữa 2 runner. |
| **Cách 3:** Chỉ thêm bước "AI sinh steps" bên trong màn Workflows hiện tại | Không có entity `Feature`/`Task`; AI sinh thẳng `steps[]` của một `WorkflowRun`. | Ít code nhất nhưng không giữ được danh sách Feature, trạng thái từng Task xuyên suốt các lần chạy, không chạy lẻ/chạy lại từng Task một cách tự nhiên. |

**Lựa chọn của bạn:** **Cách 1** — đạt đúng trải nghiệm **Feature → Tasks** rõ ràng, trực quan mà bám chặt vào kiến trúc và phần lõi đã chín của `agent-desk`.

---

## 5. Thiết kế chi tiết `crates/core`

### 5.1. Cấu trúc module mới `crates/core/src/feature/`
Re-export công khai từ `crates/core/src/lib.rs`:
- `mod.rs`: exports công khai + `FeatureError` (`NotFound`, `InvalidInput`, `Conflict`, `InvalidTransition`, `Workflow(WorkflowError)`, `Storage(CoreError)`).
- `models.rs`: các enum/struct dữ liệu `Feature`, `FeatureTask`, `FeatureProgress`, `FeatureStatus`, `FeatureTaskStatus`, `FeatureAdvanceMode`, hằng giới hạn & chuẩn hóa Unicode/ID (`feat-...`, `ftask-...`).
- `store.rs`: đọc/ghi bucket `"feature"` trong `SettingsStore` (`state.db`), sắp xếp danh sách Feature (đang chạy/chờ xác nhận trước, rồi `updatedAt DESC, id ASC`).
- `planner.rs`: dựng prompt phân tích & chia task (read-only codebase inspection) và bộ parse JSON resilient từ output của coding agent.
- `compiler.rs`: biên dịch Feature (chạy cả Feature theo `auto`/`confirm`) hoặc 1 Task lẻ thành `StartRunInput` cho `WorkflowEngine`, kèm hàm dựng prompt ngữ cảnh cho từng task.
- `manager.rs`: `FeatureManager` điều phối CRUD, confirm plan, trigger planning run, trigger execution run, đồng bộ trạng thái qua `WorkflowTaskHook`, và `reconcile_on_startup`.

### 5.2. Domain Models (`feature/models.rs`)
Toàn bộ struct dùng `#[serde(rename_all = "camelCase", default)]`, mọi timestamp là epoch ms (`i64` / `Option<i64>`).

- **`FeatureAdvanceMode` (`snake_case`):**
  - `Auto` (`"auto"`): task chạy xong tự chuyển `Done` và chạy tiếp task sau.
  - `Confirm` (`"confirm"`): task chạy xong chuyển `Review` và dừng ở checkpoint chờ người dùng xác nhận rồi mới lên `Done` và chạy task sau.
- **`FeatureTaskStatus` (`snake_case`):**
  - `Draft` — mới do AI chia hoặc người dùng soạn trước khi confirm.
  - `Todo` — đã confirm, sẵn sàng chạy.
  - `Reopen` — từng hoàn thành/lỗi và được người dùng mở lại để làm tiếp.
  - `Doing` — agent đang thực thi.
  - `Review` — agent đã chạy xong, đang chờ người dùng kiểm tra/xác nhận.
  - `Done` — đã hoàn thành.
  - `Failed` — chạy gặp lỗi hoặc bị gián đoạn giữa chừng.
- **`FeatureStatus` (`snake_case`, tính động từ trạng thái Feature + tasks + run):**
  1. `Planning`: `planning_run_id` đang trỏ tới run active.
  2. `PlanFailed`: chưa confirm, không đang planning, `tasks` rỗng và `plan_error` khác rỗng.
  3. `Draft`: chưa confirm (`confirmed == false`).
  4. `WaitingConfirm`: `active_run_status == WaitingCheckpoint` hoặc có task ở `Review` khi không có task `Doing`.
  5. `Running`: `active_run_status == Running` (hoặc có task đang `Doing`).
  6. `Paused`: `active_run_status == Paused` hoặc không chạy nhưng có task `Failed` (khi đã có tiến độ/vừa dừng lỗi).
  7. `Done`: đã confirm, `tasks` không rỗng, tất cả task đều `Done`.
  8. `Ready`: đã confirm và còn task chưa `Done`, không có run đang chạy.
- **`FeatureTask`:**
  - `id: String` (`ftask-<ms_hex>-<seq>`)
  - `title: String` *(1..=160 ký tự)*
  - `description: String`
  - `acceptance_criteria: Vec<String>` *(tùy chọn, giúp agent & người dùng kiểm chứng)*
  - `status: FeatureTaskStatus`
  - `order: usize` *(0-based, chuẩn hóa liên tục `0..tasks.len()` mỗi khi thêm/xóa/đổi thứ tự)*
  - `agent_type: Option<AgentType>` *(None = kế thừa `feature.default_agent`)*
  - `model: String` *(rỗng = kế thừa `feature.default_model`)*
  - `session_ids: Vec<String>` *(lịch sử mọi phiên đã chạy cho task này)*
  - `latest_session_id: String`
  - `output_summary: String` *(tail tối đa 4000 ký tự từ lần chạy gần nhất)*
  - `last_error: String`
  - `created_at_ms: i64`, `updated_at_ms: i64`, `started_at_ms: Option<i64>`, `finished_at_ms: Option<i64>`.
- **`Feature`:**
  - `id: String` (`feat-<ms_hex>-<seq>`)
  - `project_name: String`, `workspace_path: String`
  - `title: String` *(tối đa 160 ký tự; có thể tạm lấy dòng đầu của requirement và cập nhật theo tiêu đề AI đề xuất nếu người dùng chưa tự đặt)*
  - `requirement: String` *(yêu cầu gốc của người dùng)*
  - `confirmed: bool`
  - `advance_mode: FeatureAdvanceMode` *(mặc định `Confirm` — an toàn hơn, người dùng chuyển sang `Auto` 1 chạm trước hoặc khi bấm Run)*
  - `default_agent: AgentType` *(mặc định lấy agent mặc định trong CodingAgentSettings hoặc `Antigravity`)*
  - `default_model: String`
  - `auto_approve: bool`
  - `planning_run_id: String`, `planning_session_id: String`, `plan_error: String`
  - `active_run_id: String`
  - `group_id: String` *(tuỳ chọn gom các session của Feature thành 1 `SessionGroup` để Inbox gọn gàng)*
  - `tasks: Vec<FeatureTask>`
  - `created_at_ms: i64`, `updated_at_ms: i64`, `finished_at_ms: Option<i64>`.
- **`FeatureProgress` & `FeatureView` (computed projection khi trả ra API / UI):**
  - `status: FeatureStatus`
  - `total_tasks: usize`, `done_tasks: usize`, `doing_tasks: usize`, `review_tasks: usize`, `failed_tasks: usize`
  - `percent: u8` (`0..=100`, `0` nếu `total_tasks == 0`)
  - `current_task_id: Option<String>`, `current_task_title: Option<String>` *(ưu tiên task `Doing` → task `Review` → task `Failed` đang giữ run)*
  - `active_run_status: Option<WorkflowRunStatus>`.

### 5.3. Pha Phân tích & Chia Task (`feature/planner.rs`)
- Khi tạo Feature (hoặc bấm **Phân tích lại** khi chưa confirm):
  - `FeatureManager` tạo một `WorkflowRun` 1 bước (`AgentPrompt`, `session_mode = New`, `feature_id = feature.id`, `is_planning = true`) gửi prompt phân tích vào `default_agent` trên `workspace_path`.
  - **Quy tắc trong Planning Prompt:**
    - Chỉ đọc và khảo sát mã nguồn hiện tại trong workspace — **tuyệt đối không chỉnh sửa file hay chạy lệnh làm thay đổi repo** ở bước này.
    - Chia yêu cầu thành các task nhỏ, độc lập tương đối, sắp đúng thứ tự phụ thuộc (1–20 task hợp lý, tối đa 30).
    - Kết thúc câu trả lời bằng **đúng 1 khối fenced JSON** (` ```json ... ``` `) theo schema:
      ```json
      {
        "title": "Tên ngắn gọn cho Feature",
        "tasks": [
          {
            "title": "Tên task cụ thể",
            "description": "Mô tả phạm vi, file liên quan và chi tiết kỹ thuật cần làm",
            "acceptanceCriteria": ["Tiêu chí kiểm chứng 1", "Tiêu chí kiểm chứng 2"]
          }
        ]
      }
      ```
  - **Parser resilient thuần Rust (`parse_planned_tasks`):**
    1. Quét tất cả khối ` ```json ... ``` `, ưu tiên parse từ khối **cuối cùng** ngược lên (tránh nhầm ví dụ ở đầu output).
    2. Fallback: thử mọi khối ` ``` ... ``` ` khác.
    3. Fallback 2: trích đoạn JSON object/array hợp lệ cuối cùng trong chuỗi.
    4. Chấp nhận cả `{ "title": ..., "tasks": [...] }` lẫn mảng `[...]` trực tiếp; bỏ qua phần tử thiếu `title`; chuẩn hóa whitespace và giới hạn độ dài.
  - **Xử lý khi xong / lỗi:**
    - Parse thành công: thay danh sách task `Draft` hiện có bằng danh sách mới (chỉ ghi đè khi parse thành công để lần **Phân tích lại** lỗi không làm mất nháp cũ), xóa `plan_error`, lưu `planning_session_id`, xóa `planning_run_id` khi run hoàn tất.
    - Parse thất bại hoặc lượt chạy lỗi: lưu `plan_error` rõ ràng, giữ nguyên `requirement`, danh sách task cũ (nếu có) và `planning_session_id` để người dùng mở xem transcript, bấm **Phân tích lại** (có thể nhập ghi chú sửa hướng) hoặc **Thêm task thủ công**.
- **Bước Confirm (`confirm_feature`):**
  - Yêu cầu Feature có ít nhất 1 task, không đang planning.
  - Đánh dấu `feature.confirmed = true`, chuyển mọi task `Draft` → `Todo`.
  - Sau khi đã Confirm, người dùng vẫn có thể thêm task mới (vào thẳng trạng thái `Todo`), sửa tiêu đề/mô tả của task chưa chạy (`Todo`/`Reopen`/`Failed`), đổi thứ tự các task chưa chạy, hoặc xóa task không đang `Doing`.

### 5.4. Biên dịch Feature / Task → `WorkflowRun` (`feature/compiler.rs`)
- **Giới hạn WIP = 1 theo Feature:** Không cho khởi chạy nếu `planning_run_id` hoặc `active_run_id` đang trỏ tới một run active (`FeatureError::Conflict("feature_busy")`).
- **Ngữ cảnh prompt cho từng Task (`build_task_prompt`):**
  - Chứa: tên & yêu cầu gốc của Feature, danh sách ngắn gọn các task đã `Done` (kèm 1–2 dòng tóm tắt nếu có), chi tiết Task hiện tại (`title`, `description`, `acceptanceCriteria`), chỉ dẫn dùng `{{prev_output}}` khi chạy liền chuỗi, và yêu cầu báo tóm tắt ngắn các file đã sửa + kết quả kiểm chứng khi hoàn tất.
  - Mỗi Task chạy trong **1 phiên agent riêng (`WorkflowSessionMode::New`)** để ngữ cảnh gọn, dễ xem Chat & Git Diff riêng từng task, dễ chọn agent/model riêng theo task, và dễ retry mà không làm bẩn phiên của task khác.
  - Toàn bộ session do Feature tạo ra có thể gắn cùng `group_id` của Feature (tự gọi `metadata::create_group` theo tên Feature nếu chưa có — *quyết định đề xuất để Inbox dễ gom nhóm*).
  - **Hủy / Lỗi run (`on_step_failed`, `on_run_terminal`):**
    - Khi bước lỗi (`on_step_failed`): task tương ứng chuyển `Failed` kèm `last_error`, `WorkflowEngine` dừng run.
    - Khi người dùng bấm **Cancel** (`on_run_terminal` với `Cancelled`): mọi task đang kẹt `Doing` trả về `Todo` (không gắn cờ `Failed` nhầm), và xóa `active_run_id`.
    - Khi xóa Feature (`DELETE /api/features/{id}`): chỉ xóa bản ghi `Feature` trong `state.db`, **giữ nguyên** các session/transcript lịch sử để không mất ngữ cảnh làm việc của người dùng.
- **Chạy cả Feature (`run_feature(feature_id, advance_mode_override, start_from_task_id)`):**
  - Yêu cầu `feature.confirmed == true`.
  - Chọn danh sách task cần chạy theo `order` tăng dần: các task ở trạng thái `Todo`, `Reopen`, hoặc `Failed` (nếu có `start_from_task_id` thì bắt đầu từ task đó trở đi). Bỏ qua task đã `Done`. Nếu có task đang ở `Review` trước hàng đợi, từ chối và nhắc người dùng xác nhận/đóng task đang `Review` trước (tránh bỏ quên kết quả chưa duyệt).
  - Với mỗi task `T` trong danh sách, sinh cụm bước nối tiếp:
    1. `UpdateTaskStatus` (`task_id = T.id`, `target_status = "doing"`)
    2. `AgentPrompt` (`task_id = T.id`, `session_mode = New`, `agent_type = T.agent_type`, `model = T.model || feature.default_model`, `prompt = build_task_prompt(...)`, `title = T.title`)
    3. Tùy theo `advance_mode` hiệu lực:
       - **`Auto`:** `UpdateTaskStatus` (`task_id = T.id`, `target_status = "done"`).
       - **`Confirm`:**
         - `UpdateTaskStatus` (`task_id = T.id`, `target_status = "review"`)
         - `Checkpoint` (`task_id = T.id`, `title = format!("Confirm task: {}", T.title)`)
         - `UpdateTaskStatus` (`task_id = T.id`, `target_status = "done"`)
  - Khi người dùng bấm **Confirm & Continue** tại Checkpoint của task `T`, bước `UpdateTaskStatus(done)` chạy ngay sau đó để chốt `T = Done`, rồi sang `UpdateTaskStatus(doing)` của task `T+1`!
  - Nếu người dùng bấm **Retry** tại Checkpoint (kèm ghi chú sửa), `WorkflowEngine` rewind về bước `AgentPrompt` của `T`; hook `on_step_started` tự đưa `T` trở lại `Doing`!
- **Chạy riêng 1 Task (`run_task(feature_id, task_id, advance_mode_override)`):**
  - Yêu cầu `feature.confirmed == true`, Feature không đang có run active, và `T.status` thuộc `Todo | Reopen | Failed | Review` (nếu `Done` phải `Reopen` hoặc xác nhận chạy lại).
  - Sinh `WorkflowRun` gồm đúng cụm bước của 1 task `T`:
    - `UpdateTaskStatus(doing)` → `AgentPrompt(T)` → `UpdateTaskStatus(done)` nếu `Auto`, hoặc `UpdateTaskStatus(review)` → `Checkpoint` → `UpdateTaskStatus(done)` nếu `Confirm`.

### 5.5. Mở rộng nhẹ `WorkflowEngine` & Lock Discipline (`crates/core/src/workflow/`)
1. **Mở rộng model (`workflow/models.rs`):**
   - `VALID_WORKFLOW_TASK_STATUSES`: mở rộng thành `["todo", "reopen", "doing", "review", "done", "failed"]`.
   - `WorkflowStepSpec`: thêm `#[serde(default, skip_serializing_if = "String::is_empty", deserialize_with = "deserialize_null_default")] pub task_id: String`.
   - `WorkflowRun`: thêm `#[serde(default, skip_serializing_if = "String::is_empty", deserialize_with = "deserialize_null_default")] pub feature_id: String` và `#[serde(default, deserialize_with = "deserialize_null_default")] pub is_feature_planning: bool`.
   - `StartRunInput`: thêm `feature_id: String` và `is_feature_planning: bool`.
2. **Mở khóa đa agent (`workflow/engine.rs`, `workflow/models.rs`, `server/workflow_bridge.rs`):**
   - Bỏ guard `if effective_agent != AgentType::Antigravity` ở `validate_workflow_step_specs`, `advance_run_locked_with_cache`, và `ServerWorkflowRunner::{start_new_session, send_prompt}`.
   - Trong `ServerWorkflowRunner`: kiểm tra `coding_agent_settings.is_enabled(&agent_type)` và `self.acp.has_agent(&agent_type)`, lấy default model theo đúng `agent_type`, rồi gọi `self.acp.start_session_for_agent(agent_type, ...)` / `self.acp.send_prompt_for_agent(agent_type, ...)`.
   - Lưu ý: nếu `agent_type != Antigravity`, giữ tương thích `session_agent_meta` / `multi_agent_message` giống luồng chat đa agent hiện có trong `routes.rs`.
3. **Trait `WorkflowTaskHook` (`workflow/engine.rs`):**
   ```rust
   pub trait WorkflowTaskHook: Send + Sync {
       /// Applies an explicit `update_task_status` step. Returns `Ok(true)` if a linked task was
       /// updated, or `Ok(false)` when no matching task exists (preserving legacy Skipped behavior).
       fn on_update_task_status(
           &self,
           feature_id: &str,
           task_id: &str,
           target_status: &str,
           run_id: &str,
           now_ms: i64,
       ) -> Result<bool, WorkflowError>;

       fn on_step_started(&self, feature_id: &str, task_id: &str, run_id: &str, now_ms: i64);
       fn on_step_session_linked(
           &self,
           feature_id: &str,
           task_id: &str,
           run_id: &str,
           is_planning: bool,
           session_id: &str,
           now_ms: i64,
       );
       fn on_step_completed(
           &self,
           feature_id: &str,
           task_id: &str,
           run_id: &str,
           is_planning: bool,
           output_summary: &str,
           now_ms: i64,
       );
       fn on_step_failed(
           &self,
           feature_id: &str,
           task_id: &str,
           run_id: &str,
           is_planning: bool,
           error_message: &str,
           now_ms: i64,
       );
       fn on_run_terminal(
           &self,
           feature_id: &str,
           run_id: &str,
           is_planning: bool,
           status: WorkflowRunStatus,
           now_ms: i64,
       );
   }
   ```
   - **Bất biến chống deadlock (Lock Discipline):**
     - Mọi method trên `WorkflowTaskHook` **chỉ được gọi sau khi đã nhả `WorkflowEngine::mu`**.
     - Với `WorkflowStepKind::UpdateTaskStatus` trong `advance_run_locked_with_cache`: bổ sung nhánh `AdvanceOutcome::ApplyTaskStatus { run_id, step_index, feature_id, task_id, target_status }` (tương tự `AdvanceOutcome::NeedSessionInfo` đã có sẵn). Vòng ngoài nhả `mu`, gọi `hook.on_update_task_status(...)`, rồi lấy lại `mu` để đánh dấu step `Completed` (nếu `Ok(true)`) hoặc `Skipped(NOTE_NO_LINKED_TASK)` (nếu `Ok(false)` / không có hook) và tiếp tục advance.
     - Các callback `on_step_started`, `on_step_session_linked`, `on_step_completed`, `on_step_failed`, `on_run_terminal` được gom vào `AdvanceEffects` / `DispatchEffects` và phát ra ngoài lock cùng chỗ với `WorkflowNotifier`.
4. **Startup Reconcile:**
   - Sau `WorkflowEngine::reconcile_on_startup()`, `FeatureManager::reconcile_on_startup()` quét các Feature trong `state.db`:
     - Nếu `planning_run_id` trỏ tới run đã terminal hoặc không tồn tại → xóa `planning_run_id`; nếu run bị `Paused` khi restart → hủy hoặc đánh dấu `plan_error = "Interrupted on app restart"` và dọn `planning_run_id` để người dùng bấm phân tích lại sạch sẽ.
     - Nếu `active_run_id` trỏ tới run đã terminal hoặc không tồn tại → dọn `active_run_id` và hạ task còn kẹt `Doing` về `Failed("Interrupted on app restart")`.
     - Nếu `active_run_id` đang `Paused` (do `WorkflowEngine` hạ từ `Running` khi restart) → giữ `active_run_id` để người dùng bấm **Resume** chạy tiếp.

---

## 6. Thiết kế `crates/server` (API, State Snapshot, WS & Web Push)

- **Shared Ownership:** `EmbeddedServerHandle` khởi tạo `Arc<FeatureManager>` dùng chung `SettingsStore`, `WorkflowEngine` (gắn `Arc<FeatureManager>` làm `WorkflowTaskHook`), và `ServerWorkflowNotifier`, đồng thời expose `pub fn feature_manager(&self) -> Arc<FeatureManager>` cho Desktop GPUI.
- **State Snapshot (`GET /api/state`):** Bổ sung trường `features: Vec<FeatureView>` (gồm `Feature` + `progress` đã tính sẵn). Mọi thay đổi trong `FeatureManager` phát `WsServerMessage::Resync` + `ServerUiEvent::WorkspaceMetadataChanged`.
- **REST Endpoints (`/api/features*`):**
  - `GET /api/features` — danh sách Feature kèm tiến độ (hỗ trợ query `?project=...`).
  - `POST /api/features` — tạo Feature mới (`workspacePath`, `title?`, `requirement`, `defaultAgent?`, `defaultModel?`, `advanceMode?`, `autoApprove?`, `autoPlan?: bool` mặc định `true`).
  - `GET /api/features/{id}` — chi tiết 1 Feature + tiến độ.
  - `PATCH /api/features/{id}` — sửa metadata Feature (`title`, `requirement`, `advanceMode`, `defaultAgent`, `defaultModel`, `autoApprove`).
  - `DELETE /api/features/{id}` — xóa Feature (chặn `409 feature_busy` nếu đang có run active).
  - `POST /api/features/{id}/plan` — chạy hoặc chạy lại AI phân tích chia task (`note?: String`, chỉ cho phép khi chưa chạy execution run; nếu đã confirm cần cờ rõ ràng hoặc chỉ cho phép khi chưa confirm).
  - `POST /api/features/{id}/confirm` — chốt kế hoạch (`confirmed = true`, `Draft → Todo`).
  - `POST /api/features/{id}/tasks` — thêm task thủ công.
  - `PATCH /api/features/{id}/tasks/{taskId}` — sửa nội dung task, đổi agent/model riêng, hoặc đổi trạng thái thủ công (`todo`/`reopen`/`done` — chặn nếu task đang `doing`).
  - `DELETE /api/features/{id}/tasks/{taskId}` — xóa task (chặn nếu đang `doing`).
  - `POST /api/features/{id}/tasks/reorder` — đổi thứ tự danh sách task (`taskIds: Vec<String>`).
  - `POST /api/features/{id}/run` — chạy cả Feature (`advanceMode?: "auto" | "confirm"`, `startFromTaskId?: String`).
  - `POST /api/features/{id}/tasks/{taskId}/run` — chạy riêng 1 Task (`advanceMode?: "auto" | "confirm"`).
  - `POST /api/features/{id}/pause`, `/resume`, `/cancel`, `/checkpoint` — ủy quyền trực tiếp sang `WorkflowEngine` theo `feature.active_run_id` để client không phải tự dò ID run.
- **Web Push:** Tận dụng thông báo từ `WorkflowEngine` cho checkpoint (chờ xác nhận task), hoàn thành Feature/Task, và lỗi/tạm dừng; liên kết URL mở thẳng `/#/features?feature=<id>` (trên Mobile PWA) khi `run.feature_id` khác rỗng.

---

## 7. Thiết kế Giao diện

### 7.1. Desktop GPUI (`crates/app`, Nhịp 1)
Tuân thủ quy tắc tách state thuần khỏi GPUI `Render` trong [AGENTS.md](../../../AGENTS.md):
- **`crates/app/src/feature_state.rs`:** `FeatureUiState`, bộ lọc project/status, selection, draft tạo Feature, draft sửa/thêm task, tính toán danh sách Active Features & Running Tasks (unit test thuần không cần GPU).
- **`crates/app/src/feature_view.rs`:** Dựng giao diện bằng `ThemeTokens` & `ui_kit` hiện có.
- **Điểm vào & Trạng thái toàn cục:**
  - Thêm `ChatViewMode::Features` và `ToolMenuId::Features` vào Top Bar Tools dropdown ([top_bar.rs](../../../crates/app/src/top_bar.rs), mở rộng `items` từ 3 lên 4 mục), kèm badge số Feature đang chạy và chấm trạng thái (xanh khi `Running`, hổ phách khi `WaitingConfirm`).
  - Bổ sung lệnh và tìm kiếm Feature vào **Spotlight (`Cmd+K`)**.
- **Bố cục màn Features (trong Column 3):**
  1. **Active Banner (hiện ngay trên cùng khi có Feature đang chạy / chờ xác nhận):**
     - Liệt kê gọn từng Feature đang active: **Tên Feature** • **Task đang chạy** • **Tiến độ `done/total` (`%`)** • badge trạng thái (`Running` / `Waiting Confirm` / `Paused`) • nút nhanh **Confirm** (khi đang chờ duyệt) / **Open Chat** / **Pause**.
  2. **Thanh công cụ:** Filter Project (`Current Project` / `All Projects`), filter Status (`All` / `Active` / `Draft` / `Done`), nút **`+ New Feature`**.
  3. **Khung Master–Detail 2 cột:**
     - **Cột trái (Danh sách Features):** mỗi thẻ hiển thị tên Feature, tên Project, badge trạng thái, thanh tiến độ `x/y`, và dòng phụ chỉ rõ **Task hiện tại** nếu đang chạy hoặc chờ xác nhận.
     - **Cột phải (Chi tiết Feature đang chọn):**
       - Đầu trang: tiêu đề, Project, tiến độ tổng (`x/y tasks · %`), chọn nhanh `Auto` / `Confirm`, agent/model mặc định, toggle `Auto-Approve`, và nhóm nút điều khiển (**Confirm Plan** khi `Draft`, **Run Feature** khi đã Confirm, **Pause / Resume / Cancel** khi đang chạy).
       - Khối **Requirement** (thu gọn được) + liên kết mở phiên **AI Analysis** (và nút **Re-analyze** nếu chưa confirm hoặc phân tích lỗi).
       - **Danh sách Tasks:**
         - Khi `Draft`: sửa inline title/description, nút lên/xuống đổi thứ tự, thêm/xóa task.
         - Khi đã Confirm: mỗi dòng Task hiện số thứ tự, badge trạng thái (`Todo`/`Doing`/`Review`/`Done`/`Failed`), agent/model override (nếu có), nút **Run** riêng cho từng task, nút **Open Chat / Diff** nhảy thẳng sang phiên làm việc của task, và menu nhanh đánh dấu trạng thái (`Done`/`Reopen`/`Todo`).
         - Khi có task đang `Review` (đứng ở Checkpoint): hiện **Inline Confirm Card** ngay dưới task đó với ô ghi chú tùy chọn, nút **Confirm & Next** (chốt `Done` và chạy task kế), nút **Retry Task** (`reuse`/`new`), và nút **Cancel Run**.

### 7.2. Mobile PWA (`web/`, Nhịp 2)
- Thêm mục **Features** trên thanh điều hướng Mobile PWA (`web/src/components/FeaturesView.tsx` + `web/src/api.ts` + `web/src/types.ts`).
- Hỗ trợ đầy đủ trên điện thoại: xem nhanh Feature nào đang chạy + Task đang chạy + tiến độ, tạo Feature mới & chạy AI chia task, sửa/Confirm task, chạy cả Feature (`Auto`/`Confirm`) hoặc chạy riêng 1 task, và bấm **Confirm & Next / Retry** ngay khi nhận Web Push.

---

## 8. Những phần để mở cho người triển khai (Left to the Builder)

- Tinh chỉnh chính xác nội dung hệ thống của planning prompt & task prompt trong `feature/planner.rs` và `feature/compiler.rs` (miễn giữ đúng hợp đồng JSON và quy tắc không sửa code ở pha phân tích).
- Chi tiết bố cục pixel, khoảng cách, màu sắc theo `ThemeTokens` và các component sẵn có trong `ui_kit.rs` / `styles.css`.
- Cách chia nhỏ file/helper bên trong `feature_view.rs` và `FeaturesView.tsx` cũng như danh sách chi tiết các unit test TDD (yêu cầu bao phủ đủ: parser JSON nhiều biến thể, compiler `Auto` vs `Confirm` & single task, lock-free `WorkflowTaskHook`, multi-agent workflow dispatch, startup reconcile, REST handlers, và pure `FeatureUiState`).

---

## 9. Kiểm thử & Cổng xác minh

Toàn bộ triển khai phải đi theo TDD (RED → GREEN → REFACTOR) và vượt qua 4 cổng bắt buộc trong [AGENTS.md](../../../AGENTS.md) (0 error, 0 warning):
- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`
- `cargo build --bin agent-desk`
- *(Nhịp 2)* `npm run build` trong `web/` để cập nhật `web/dist/` nhúng vào binary.
