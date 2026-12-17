# Thiết kế Chặng 4D-1 — Scheduled Automations (Lõi Scheduler, Server API/Push & UI Cốt Lõi)

- **Ngày:** 2026-12-17
- **Repo đích:** `agent-desk-with-rust`
- **Dự án tham chiếu (chỉ đọc):**
  - `../agent-manager/internal/protocol/automation.go`
  - `../agent-manager/internal/automation/{schedule.go,manager.go}`
  - `../agent-manager/internal/store/automation.go`
  - `../agent-manager/internal/hub/automation.go`
  - `../agent-manager/web/src/lib/automations.ts`
  - `../agent-manager/web/src/components/workflows/{AutomationSchedulesTab.tsx,AutomationJobModal.tsx}`
- **Phạm vi:** Nhịp **4D-1** (nửa đầu của **Cách 1**) — Xây dựng toàn bộ lõi lập lịch `AutomationEngine` dùng chung ở `crates/core/src/automation/`, overlay đọc an toàn `hub.db` + lưu ghi `state.db`, toàn bộ REST/WS/Push & session-delete guard ở `crates/server`, cùng tab **Schedules** và form tạo/sửa lịch cốt lõi trên **Desktop GPUI (`crates/app`)** và **Mobile PWA (`web/`)**. Phần UI nâng cao (chọn nhiều khung giờ trong ngày, nhiều mốc `once`, ngày loại trừ `skipWeekdays`/`skipDates`, trình soạn chuỗi follow-up templates/steps trong modal, nút tắt Schedule trên Template, tìm nhanh Spotlight `Cmd+K`) tách sang nhịp **4D-2** ngay sau chặng này.

---

## 1. Mục tiêu & Lý do (Intent & Why)

Sau **Chặng 4C-1 & 4C-2**, `agent-desk` đã có thể chạy chuỗi **Workflows nhiều bước** theo yêu cầu thủ công. Tuy nhiên người dùng vẫn phải mở app để tự bấm chạy các tác vụ lặp lại định kỳ (kiểm tra PR/build buổi sáng, dọn dẹp/tóm tắt cuối ngày, chạy workflow định kỳ theo tuần/tháng hoặc hẹn giờ một lần vào ban đêm).

**Chặng 4D-1** bổ sung bộ lập lịch **Scheduled Automations** chạy nền ngay bên trong tiến trình `agent-desk`:
1. Cho phép định nghĩa các **Automation Jobs** chạy **Session** (tạo phiên mới hoặc gửi prompt vào phiên đang có) hoặc chạy **Workflow Template**, hỗ trợ sẵn ở lõi cả chuỗi **Follow-up Workflows / Steps** nối tiếp sau bước đầu tiên.
2. Dùng **một `AutomationEngine` duy nhất** ở `crates/core` phục vụ chung cả Desktop GPUI lẫn Mobile PWA, tái sử dụng trực tiếp `WorkflowEngine`, `AutoApproveManager`, `KeepAwakeManager` và `PushService` đã có.
3. Bảo toàn dữ liệu lịch cũ từ `~/.agent-manager/hub.db` qua lớp overlay chỉ đọc, nhưng **không bao giờ tự động bắn trùng** với bản Go bằng cơ chế tạm tắt mặc định (`enabled = false`) cho tới khi người dùng chủ động bật lại trên `agent-desk`.

---

## 2. Goals, Non-Goals & Anti-Goals

### Goals (Phạm vi 4D-1)
- **Không kéo thêm crate hay npm package ngoài `Cargo.lock` / `package-lock.json`:**
  - `libc = "0.2"` đã được khóa sẵn tại `0.2.191` trong `Cargo.lock`; chỉ thêm `libc = "0.2"` vào `[workspace.dependencies]` và `libc.workspace = true` vào `crates/core/Cargo.toml` để phân giải lịch giờ địa phương trên macOS (`localtime_r` / `mktime`, hỗ trợ đúng DST). Không thêm bất kỳ crate tải mới hay npm package nào.
- **Bảo toàn dữ liệu ngoài:** `~/.agent-manager/hub.db` luôn mở ở chế độ read-only. Mọi thay đổi, lượt chạy mới và kết quả reconcile đều ghi vào `~/.agent-desk/state.db`.
- **`crates/core/src/automation/` đầy đủ nghiệp vụ lõi:**
  - Models (`AutomationTriggerKind`, `AutomationScheduleKind`, `AutomationActionKind`, `AutomationSessionMode`, `AutomationRunStatus`, `AutomationTriggerSource`, `AutomationSchedule`, `AutomationAction`, `AutomationJob`, `AutomationRun`) tương thích 100% schema JSON với `agent-manager`, giữ nguyên các trường nâng cao (`runAts`, `timesOfDay`, `skipWeekdays`, `skipDates`, `followUpTemplateIds`, `followUpSteps`, `autoApprove`, `titleTimestamp`).
  - Bộ tính lịch `next_occurrence` hỗ trợ đủ 5 loại (`once`, `daily`, `weekly`, `monthly`, `interval`), nhiều khung giờ/ngày, ngày loại trừ (`skipWeekdays`, `skipDates`), trừu tượng hóa múi giờ qua trait `LocalCalendar` (`SystemLocalCalendar` dùng `libc` và `FixedOffsetCalendar` phục vụ unit test xác định).
  - Lớp lưu trữ `state.db` + overlay read-only `hub.db` kèm quy tắc an toàn: job chỉ tồn tại trong `hub.db` (chưa ghi đè trong `state.db`) được ép `enabled = false`, `next_run_at_ms = None`, đánh dấu `imported_from_hub = true`. Tự động cắt tỉa tối đa `200` `AutomationRun` kết thúc trong `state.db` (không xóa run đang `dispatching`).
  - `AutomationEngine` thuần Rust (`std::thread` / `Mutex` / `Condvar`): ticker nền mỗi 15 giây, `reconcile_on_startup`, bỏ qua lịch lỡ quá grace window 2 phút (`skipped` / `"missed"`), phát hiện overlap (`in_flight`, workflow trước còn chạy, session trước/đích còn bận hoặc bị workflow khóa → `skipped` / `"overlap"`), `run_now` (chạy thủ công kể cả khi đang tắt mà không đổi `enabled`/`nextRunAt`), `titleTimestamp` (` · MM/DD HH:MM`), hỗ trợ đầy đủ `AutoApprove` (lưu cứng cho phiên mới, transient theo lượt cho phiên có sẵn, truyền flag vào `WorkflowEngine`), gửi Web Push khi lỗi, và `has_active_automation_for_session`.
- **`crates/server` hoàn chỉnh API / WS / Push / Guards:**
  - Một thực thể `Arc<AutomationEngine>` duy nhất trong `EmbeddedServerHandle` chia sẻ với Desktop GPUI qua `automation_engine()`.
  - Đủ REST API: `GET/POST /api/automations`, `GET/PATCH/DELETE /api/automations/{id}`, `POST /api/automations/{id}/run`, `GET /api/automations/runs?jobId=&limit=`.
  - Đưa `automationJobs` và `automationRuns` (tối đa 40 run mới nhất) vào `GET /api/state`.
  - Bổ sung guard chặn xóa phiên (`DELETE /api/sessions/{id}` và luồng xóa phiên trên Desktop GPUI) khi phiên đang gắn với automation job đang bật hoặc đang `dispatching` (`409 Conflict`, code `session_in_automation`).
  - Mở rộng dynamic auto-approve provider trong `runtime.rs` để hợp nhất session từ `WorkflowEngine` và transient session từ `AutomationEngine`, tự động giải phóng transient auto-approve khi lượt chạy của phiên kết thúc/dừng/lỗi.
- **UI cốt lõi trên cả Desktop GPUI (`crates/app`) và Mobile PWA (`web/` + rebuild `web/dist/`):**
  - Thêm tab thứ 3 **Schedules** trong màn **Workflows** (`Runs` | `Templates` | `Schedules`), hiển thị số lượng lịch đang bật.
  - Banner nhắc bật **Keep-Awake** (kèm nút bật 1 chạm) khi có ít nhất 1 lịch đang bật mà Keep-Awake đang tắt.
  - Danh sách job đầy đủ thao tác: công tắc bật/tắt, **Run Now**, **Sửa**, **Xóa** (có hộp thoại xác nhận inline, không dùng `window.confirm()`), và mở rộng **Lịch sử chạy** (có liên kết nhảy thẳng sang Session / Workflow Run tương ứng).
  - Form tạo/sửa job cốt lõi: đủ 5 loại lịch (1 khung giờ/ngày cho `daily`/`weekly`/`monthly`, 1 mốc ngày giờ cho `once`, số phút cho `interval`), preview lần chạy kế tiếp tính trực tiếp từ bộ tính lịch, chọn Action `Session` (`new` / `existing`) hoặc `Workflow`, bật/tắt `Auto-Approve` và `Title Timestamp`. Khi sửa job cũ đã có cấu hình nâng cao (nhiều khung giờ, `skipWeekdays`/`skipDates`, `followUpTemplateIds`/`followUpSteps`), form bảo toàn nguyên vẹn các trường nâng cao đó để tránh mất dữ liệu trước 4D-2.

### Non-Goals *(tách sang nhịp sau — backend & schema đã hỗ trợ sẵn)*
- **Nhịp 4D-2 (UI Automation nâng cao & tiện ích):**
  - UI thêm/xóa nhiều khung giờ trong ngày (`timesOfDay`), nhiều mốc `once` (`runAts`), chọn `skipWeekdays` và khoảng ngày loại trừ `skipDates`.
  - UI trình soạn chuỗi **Follow-up Workflow Templates** và **Follow-up Custom Steps** lồng trong modal tạo/sửa job.
  - Nút tắt **"Lập lịch..."** trực tiếp trên thẻ Workflow Template và tìm nhanh Automation Jobs trong **Spotlight (`Cmd+K`)**.
- **Các chặng khác theo lộ trình:**
  - **Chặng 2E (Đa Coding Agent):** Chạy automation trên `opencode` / `codex` / `cline` / `cursor` / `devin` (ở 4D-1 từ chối rõ với code `unsupported_agent` khi tạo/sửa/chạy job chỉ định agent khác `Antigravity`, trong khi vẫn decode bình thường job cũ từ `hub.db`).
  - **Chặng 5 (Error Logs):** Ghi `errors.jsonl` khi automation thất bại (hiện ghi `eprintln!` và đẩy Web Push + lưu `lastRunMessage` trên run/job).

### Anti-Goals
- **Không kéo `tokio`, `axum`, `reqwest`, `chrono`, `gpui` vào `crates/core`; không kéo `gpui` vào `crates/server`.**
- **Không chạy 2 `AutomationEngine` song song** giữa Desktop GPUI và HTTP Server (khi `server_handle == None`, tab Schedules trên Desktop hiển thị thông báo máy chủ nội bộ chưa khả dụng giống Workflows).
- **Không tự động kích hoạt job `enabled = true` đọc từ `hub.db` cũ** khi chưa có bản ghi ghi đè ở `state.db`.
- **Không giữ khóa `AutomationEngine::mu`** trong lúc gọi `AutomationSessionRunner`, `WorkflowEngine::start_run`, `AutomationNotifier`, hay `AutoApproveManager` sweep.
- **Không ghi transient `autoApprove` của action `session (existing)` vào `AutoApproveConfig.sessions` trên ổ cứng**, tránh khiến phiên tiếp tục tự duyệt các lượt chat thủ công về sau.
- **Không dùng `window.confirm()` / `window.prompt()` ở Web**, không `.unwrap()`/`.expect()` trong code sản phẩm, giữ nguyên chuẩn nhập liệu IME tiếng Việt trên GPUI.

---

## 3. Các hướng tiếp cận đã cân nhắc (Approaches)

| Hướng tiếp cận | Mô tả | Đánh đổi |
| :--- | :--- | :--- |
| **Cách 1 (Đã chọn):** Tách 2 nhịp **4D-1** & **4D-2**, lõi + API đầy đủ và đọc overlay `hub.db` an toàn ngay từ 4D-1 | Dựng trọn bộ `AutomationEngine`, lịch 5 loại, follow-up wiring, REST/WS/Push, và tab `Schedules` + form cốt lõi ở 4D-1; tách UI multi-times/skip-days/follow-up editor/Spotlight sang 4D-2. Job từ `hub.db` mặc định tạm tắt cho tới khi người dùng tự bật lại. | Cuối 4D-1 chưa chỉnh trực tiếp `skipDates`/follow-up trên UI (nhưng backend hỗ trợ và form bảo toàn dữ liệu cũ); đổi lại mỗi nhịp vừa sức, kiểm thử kỹ, không mất dữ liệu cũ và không bắn lịch trùng bản Go. |
| **Cách 2:** Làm trọn bộ 4D trong 1 nhịp duy nhất (Full Parity luôn cả UI nâng cao) | Làm cùng lúc toàn bộ engine, API và tất cả form nâng cao (multi-times, skip-dates range picker, nested follow-up step editor, Spotlight) trên cả GPUI và React PWA. | Khối lượng UI GPUI + React quá lớn trong 1 đợt, khó kiểm soát chất lượng từng phần. |
| **Cách 3:** Chỉ lưu riêng ở `state.db`, bỏ qua dữ liệu `hub.db` cũ | Không đọc overlay `automation_job`/`automation_run` từ `hub.db`. | Đơn giản hơn ở tầng store nhưng buộc người dùng nhập tay lại lịch cũ từ `agent-manager`, kém đồng nhất với cách 4C-1 xử lý Workflows. |

---

## 4. Thiết kế chi tiết `crates/core`

### 4.1. Cấu trúc module mới & ràng buộc crate
Tạo module [crates/core/src/automation/](../../../crates/core/src/automation/) được re-export từ [crates/core/src/lib.rs](../../../crates/core/src/lib.rs):
- `mod.rs`: khai báo công khai & `AutomationError`.
- `models.rs`: các enum/struct protocol, hằng giới hạn, chuẩn hóa & validate (`normalize_automation_schedule`, `normalize_automation_action`), helper `format_automation_run_title`.
- `schedule.rs`: trait `LocalCalendar` (`SystemLocalCalendar` qua `libc::localtime_r`/`libc::mktime`, `FixedOffsetCalendar` cho test), `next_occurrence`.
- `store.rs`: đọc/ghi `automation_job`, `automation_run`, và tombstones trong `SettingsStore` (`state.db`), gộp an toàn với `HubData` (`hub.db`), sort & prune `200` runs.
- `engine.rs`: `AutomationSessionRunner`, `AutomationWorkflowStarter`, `AutomationNotifier`, `AutomationPushAlert`, `AutomationEngine` (CRUD, `reconcile_on_startup`, background ticker loop, `tick`, `run_now`, overlap/missed guards, dispatch async, transient auto-approve tracking, `has_active_automation_for_session`).

**Quy ước lỗi `AutomationError`:**
```rust
#[derive(Debug)]
pub enum AutomationError {
    NotFound { code: &'static str, message: String },
    InvalidInput { code: &'static str, message: String },
    Conflict { code: &'static str, message: String },
    RunnerUnavailable(String),
    Storage(CoreError),
}
```
Map trực tiếp sang HTTP status: `NotFound -> 404`, `InvalidInput -> 400`, `Conflict -> 409`, `RunnerUnavailable -> 503`, `Storage -> 500`.

### 4.2. Domain Models & Wire Format (`automation/models.rs`)
Toàn bộ struct dùng `#[serde(rename_all = "camelCase", default)]` tương thích 100% Go protocol và `models.rs` của `agent-desk`:

- **Enums (`#[serde(rename_all = "snake_case")]`):**
  - `AutomationTriggerKind`: `Schedule` (`"schedule"`, default).
  - `AutomationScheduleKind`: `Once`, `Daily`, `Weekly`, `Monthly`, `Interval`.
  - `AutomationActionKind`: `Session`, `Workflow`.
  - `AutomationSessionMode`: `New` (default), `Existing`.
  - `AutomationRunStatus`: `Dispatching`, `Triggered`, `Skipped`, `Failed`.
  - `AutomationTriggerSource`: `Schedule`, `Manual`.

- **Quy ước Timestamp trên wire & đọc `hub.db`:**
  - Nhất quán 100% với `WorkflowRun` / `Session`: mọi timestamp xuất ra JSON dưới dạng epoch milliseconds `i64` (`runAt`, `runAts`, `nextRunAt`, `lastRunAt`, `createdAt`, `updatedAt`, `scheduledFor`, `startedAt`, `finishedAt`).
  - Deserializer tùy chỉnh (`deserialize_timestamp_ms`, `deserialize_opt_timestamp_ms`, `deserialize_vec_timestamp_ms`) chấp nhận **cả** số nguyên/số thực epoch (giây hoặc mili-giây) lẫn chuỗi RFC3339 (khi đọc `hub.db` bản Go hoặc nhận input ISO từ client).

- **`AutomationSchedule`:**
  - `kind: AutomationScheduleKind`
  - `run_at_ms: Option<i64>` (`#[serde(rename = "runAt")]`)
  - `run_ats_ms: Vec<i64>` (`#[serde(rename = "runAts")]`)
  - `time_of_day: String` (`timeOfDay`, định dạng `"HH:MM"`)
  - `times_of_day: Vec<String>` (`timesOfDay`)
  - `weekdays: Vec<u8>` (`0..=6`, với `0 = Chủ nhật`, `1 = Thứ 2`, ..., `6 = Thứ 7` — khớp Go `time.Weekday` và JS `Date.getDay()`)
  - `days_of_month: Vec<u8>` (`1..=31`)
  - `interval_minutes: u32` (`1..=43_200`)
  - `skip_weekdays: Vec<u8>` (`0..=6`, không được loại trừ cả 7 ngày)
  - `skip_dates: Vec<String>` (`"YYYY-MM-DD"`, hợp lệ theo lịch dương, tối đa `365`)

- **`AutomationAction`:**
  - `kind: AutomationActionKind`
  - `workspace_path: String`, `project_name: String`, `node_id: String`
  - `agent_type: Option<AgentType>` *(chuỗi rỗng / `null` → `None`)*
  - `session_mode: Option<AutomationSessionMode>`
  - `session_id: String`, `prompt: String`
  - `template_id: String`, `template_name: String`, `input_title: String`, `input_description: String`
  - `group_id: String`, `group_name: String`
  - `follow_up_template_ids: Vec<String>` *(tối đa 5)*
  - `follow_up_template_names: Vec<String>`
  - `follow_up_steps: Vec<WorkflowStepSpec>` *(tối đa 10; chỉ hỗ trợ `agent_prompt` và `checkpoint`, từ chối `update_task_status` giống Go)*

- **`AutomationJob`:**
  - `id: String`, `name: String`, `enabled: bool`, `auto_approve: bool`, `title_timestamp: Option<bool>` *(method `should_append_title_timestamp()` trả `true` khi `None` hoặc `Some(true)`)*
  - `trigger_kind: AutomationTriggerKind`, `schedule: AutomationSchedule`, `action: AutomationAction`
  - `next_run_at_ms: Option<i64>` (`nextRunAt`), `last_run_at_ms: Option<i64>` (`lastRunAt`)
  - `last_run_id: String`, `last_run_status: Option<AutomationRunStatus>`, `last_run_message: String`
  - `last_session_id: String`, `last_workflow_run_id: String`
  - `created_at_ms: i64` (`createdAt`), `updated_at_ms: i64` (`updatedAt`)
  - `imported_from_hub: bool` *(chỉ đặt `true` khi bản ghi đang đọc trực tiếp từ `hub.db` chưa từng lưu đè trong `state.db`; không serialize khi `false`)*

- **`AutomationRun`:**
  - `id: String`, `job_id: String`, `job_name: String`
  - `trigger_source: AutomationTriggerSource`
  - `scheduled_for_ms: Option<i64>` (`scheduledFor`)
  - `status: AutomationRunStatus`, `skip_reason: String`, `message: String`
  - `action_kind: AutomationActionKind`, `project_name: String`
  - `session_id: String`, `workflow_run_id: String`
  - `started_at_ms: i64` (`startedAt`), `finished_at_ms: Option<i64>` (`finishedAt`)

- **Hằng số & Validation:**
  - `MAX_AUTOMATION_INTERVAL_MINUTES = 43_200`, `MAX_AUTOMATION_TIMES_OF_DAY = 24`, `MAX_AUTOMATION_RUN_ATS = 20`, `MAX_AUTOMATION_SKIP_DATES = 365`, `MAX_AUTOMATION_FOLLOW_UP_TEMPLATES = 5`, `MAX_AUTOMATION_FOLLOW_UP_STEPS = 10`, `MAX_STORED_AUTOMATION_RUNS = 200`, `MAX_AUTOMATION_RUNS_IN_STATE = 40`, `MAX_AUTOMATION_NAME_CHARS = 120`, `MAX_AUTOMATION_RUN_MESSAGE_CHARS = 500`.
  - Sinh ID bằng `AtomicU64`: `aut-<now_ms_hex>-<seq>`, `aur-<now_ms_hex>-<seq>`.
  - `normalize_automation_schedule`: làm sạch mọi field không thuộc `kind` hiện tại, dedupe + sort `timesOfDay` / `runAts` (làm tròn xuống giây nguyên) / `weekdays` / `daysOfMonth` / `skipWeekdays` / `skipDates`, đồng bộ ngược `runAt = Some(runAts[0])` và `timeOfDay = timesOfDay[0]`.
  - `normalize_automation_action`: trim text, ép `session_mode` mặc định `New` cho action `Session`, kiểm tra `prompt` không rỗng (`Session`), `sessionId` không rỗng (`Existing`), `templateId` không rỗng (`Workflow`), loại bỏ `update_task_status` khỏi `followUpSteps`.
  - Ràng buộc agent ở Chặng 4D-1: khi tạo mới hoặc cập nhật job (nếu `action` được sửa hoặc job được bật) mà `agent_type` khác `None`/`Antigravity`, hoặc target session đang dùng agent khác `Antigravity`, hoặc bất kỳ `follow_up_steps[*].agent_type` nào khác `Antigravity` → trả `InvalidInput { code: "unsupported_agent", ... }`. Riêng khi đọc overlay từ `hub.db` vẫn giải mã an toàn không báo lỗi.

### 4.3. Bộ tính lịch theo giờ địa phương (`automation/schedule.rs`)
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalDateTime {
    pub year: i32,
    pub month: u8,   // 1..=12
    pub day: u8,     // 1..=31
    pub hour: u8,    // 0..=23
    pub minute: u8,  // 0..=59
    pub second: u8,  // 0..=59
    pub weekday: u8, // 0=Sun..=6=Sat
}

pub trait LocalCalendar: Send + Sync {
    /// Converts UTC epoch milliseconds into local wall-clock date/time components.
    fn utc_ms_to_local(&self, utc_ms: i64) -> LocalDateTime;
    /// Converts local wall-clock date/time (with `day` possibly overflowing month bounds via civil addition)
    /// into UTC epoch milliseconds.
    fn local_to_utc_ms(&self, year: i32, month: u8, day: u8, hour: u8, minute: u8, second: u8) -> Option<i64>;
}
```
- **`SystemLocalCalendar`:** dùng `libc::localtime_r` và `libc::mktime` (`tm_isdst = -1` để macOS tự phân giải DST), kết hợp phép cộng ngày civil (`add_civil_days(year, month, day, offset)` tái sử dụng hàm lịch civil trong `time_parse.rs`) trước khi gọi `local_to_utc_ms`.
- **`FixedOffsetCalendar { offset_secs: i32 }`:** dùng hoàn toàn toán học civil thuần Rust (không phụ thuộc OS hay biến môi trường `TZ`), giúp mọi unit test `daily` / `weekly` / `monthly` / `interval` / `skipWeekdays` / `skipDates` chạy hoàn toàn xác định và song song an toàn.
- **Quy tắc `next_occurrence(schedule, after_ms, calendar) -> Result<Option<i64>, AutomationError>`:**
  - `Once`: trả mốc đầu tiên trong `run_ats_ms` thỏa `ts > after_ms`; nếu không còn mốc nào trả `Ok(None)`.
  - `Daily`: duyệt `offset = 0..=731` ngày kể từ ngày local của `after_ms`, bỏ qua ngày trùng `skip_weekdays` hoặc `skip_dates` (`YYYY-MM-DD`), duyệt các slot `times_of_day` đã sort, trả mốc đầu tiên `candidate_ms > after_ms`.
  - `Weekly`: tương tự `Daily`, chỉ xét ngày có `weekday` nằm trong `weekdays` và không nằm trong `skip_dates`.
  - `Monthly`: tương tự `Daily`, chỉ xét ngày có `day` nằm trong `days_of_month` (tháng không có ngày 31 tự bỏ qua sang tháng hợp lệ tiếp theo), kiểm tra `skip_weekdays` & `skip_dates`.
  - `Interval`: cắt `after_ms` xuống đầu giây (`after_ms.div_euclid(1000) * 1000`) rồi cộng `interval_minutes * 60_000`; nếu `<= after_ms` cộng thêm `1_000`. Nếu ngày local của mốc đó không bị skip thì trả về ngay; ngược lại quét `offset = 1..=731` tìm `00:00:00` local đầu tiên của ngày không bị skip thỏa `> after_ms`.
  - Quá 731 ngày không tìm thấy mốc tương lai → trả `InvalidInput { code: "schedule_no_future_occurrence", ... }`.

### 4.4. Lưu trữ `state.db` & Đọc Overlay an toàn từ `hub.db` (`automation/store.rs`, `hub_reader.rs`)
- **Mở rộng [hub_reader.rs](../../../crates/core/src/hub_reader.rs):**
  - Thêm `'automation_job'` và `'automation_run'` vào `HUB_BUCKETS_SQL`, cùng truy vấn riêng `HUB_AUTOMATION_BUCKETS_SQL` và hàm `read_hub_automation_data(hub_db_path: &Path)`.
  - Thêm `automation_jobs: HashMap<String, AutomationJob>` và `automation_runs: HashMap<String, AutomationRun>` vào `HubData`. Dòng JSON lỗi bỏ qua an toàn và đẩy vào `HubData.warnings`.
- **4 bucket trong `SettingsStore` (`~/.agent-desk/state.db`):**
  - `"automation_job"` (payload `AutomationJob`)
  - `"automation_run"` (payload `AutomationRun`)
  - `"deleted_automation_job"` (tombstone `{"deletedAt": i64}`)
  - `"deleted_automation_run"` (tombstone `{"deletedAt": i64}`)
- **Quy tắc gộp an toàn (`state.db` đè lên `hub.db`):**
  - Mọi `id` có trong `deleted_automation_job` / `deleted_automation_run` bị loại bỏ.
  - Job có trong `state.db` được dùng nguyên vẹn (`imported_from_hub = false`).
  - Job **chỉ có trong `hub.db`** (chưa tồn tại trong `state.db` và chưa bị tombstone) được nạp với:
    - `enabled = false`
    - `next_run_at_ms = None`
    - `imported_from_hub = true`
    - Nếu `last_run_status == Some(Dispatching)` trên bản ghi `hub.db` cũ → hạ trong bộ nhớ khi đọc thành `Some(Failed)` (kèm `last_run_message` giữ nguyên hoặc `"Interrupted in legacy hub.db"` nếu rỗng) mà không ghi đè sớm vào `state.db` để giữ nguyên cờ `imported_from_hub = true` *(quyết định kỹ thuật)*.
  - Run **chỉ có trong `hub.db`** nếu còn kẹt trạng thái `Dispatching` (do bản Go tắt đột ngột trước đó) cũng được hạ trong bộ nhớ khi đọc thành `Failed` (`message = "Interrupted in legacy hub.db"`) mà không sửa `hub.db` hay tạo bản ghi dư trong `state.db` *(quyết định kỹ thuật)* — tránh khóa vĩnh viễn thao tác xóa phiên (`session_in_automation`) do run cũ không có cách hủy.
  - Nhờ đó: lịch cũ của `agent-manager` vẫn hiển thị đầy đủ để người dùng xem/chỉnh/bật lại hoặc bấm **Run Now**, nhưng **tuyệt đối không tự chạy nền** khi chưa được xác nhận trên `agent-desk`.
- **Sắp xếp & cắt tỉa:**
  - `list_automation_jobs`: `enabled == true` trước (`next_run_at_ms ASC`, `None` xếp sau, rồi `id ASC`); tiếp theo `enabled == false` (`updated_at_ms DESC`, rồi `id ASC`).
  - `list_automation_runs(job_id: Option<&str>, limit: Option<usize>)`: `started_at_ms DESC, id DESC`.
  - `upsert_automation_run`: thực hiện trong 1 SQLite transaction — lưu run mới và nếu tổng số run trong `state.db` vượt `MAX_STORED_AUTOMATION_RUNS (200)`, xóa các run cũ nhất có `status != Dispatching` (ưu tiên `started_at_ms ASC, id ASC`).
  - `delete_automation_job`: thực hiện trong 1 SQLite transaction — xóa job khỏi `automation_job`, ghi tombstone vào `deleted_automation_job`, xóa tất cả `automation_run` của job đó trong `state.db` và ghi tombstone vào `deleted_automation_run` cho các run của job đó đang có trong `hub.db`.

### 4.5. Engine điều phối & Lập lịch (`automation/engine.rs`)
- **Các trait tích hợp:**
  - `AutomationSessionRunner`:
    - `validate_workspace_path(&self, raw_path: &str) -> Result<(String, String), AutomationError>`
    - `get_session(&self, session_id: &str) -> Option<WorkflowSessionRef>`
    - `resolve_group_for_workspace(&self, group_id: &str, workspace_path: &str, project_name: &str) -> Result<Option<String>, AutomationError>` *(trả `Ok(Some(group_name))` nếu group tồn tại và khớp project; `Ok(None)` nếu không tìm thấy; `Err(InvalidInput)` nếu group thuộc project khác)*
    - `start_new_session(&self, agent_type: AgentType, workspace_path: &str, prompt: String, session_title: Option<String>, group_id: Option<String>) -> Result<String, AutomationError>`
    - `send_prompt(&self, session_id: &str, workspace_path: &str, prompt: String) -> Result<(), AutomationError>`
  - `AutomationWorkflowStarter`:
    - `get_template(&self, template_id: &str) -> Option<WorkflowTemplate>`
    - `get_run(&self, run_id: &str) -> Option<WorkflowRun>`
    - `is_session_locked_by_running_step(&self, session_id: &str) -> bool`
    - `start_run(&self, input: StartRunInput) -> Result<WorkflowRun, AutomationError>`
    *(Implement mặc định ngay cho `WorkflowEngine`, giúp `crates/server` nối thẳng và unit test mock cực gọn.)*
  - `AutomationNotifier`:
    - `on_state_changed(&self)`
    - `on_push(&self, alert: AutomationPushAlert)`
    - `on_session_auto_approve(&self, session_id: &str, enabled: bool, persist: bool)`
- **Cấu hình `AutomationEngineConfig`:**
  - `paths: WorkspacePaths`, `settings_store: Option<Arc<SettingsStore>>`
  - `runner: Option<Arc<dyn AutomationSessionRunner>>`
  - `workflow: Option<Arc<dyn AutomationWorkflowStarter>>`
  - `notifier: Option<Arc<dyn AutomationNotifier>>`
  - `node_id: String` (mặc định `DEFAULT_WORKFLOW_NODE_ID = "mac-mini-local"`)
  - `tick_interval: Duration` (mặc định `15s`)
  - `missed_grace_window: Duration` (mặc định `120s`)
  - `now_fn: Option<Arc<dyn Fn() -> i64 + Send + Sync>>` (mặc định `SystemTime` epoch ms)
  - `calendar: Option<Arc<dyn LocalCalendar>>` (mặc định `SystemLocalCalendar`)
- **Trạng thái nội bộ trong `Mutex<EngineInner>`:**
  - `in_flight: HashMap<String, String>` (`job_id -> run_id`)
  - `transient_auto_approve_sessions: HashMap<String, usize>` (refcount session đang được cấp transient auto-approve cho action `session (existing)` có `autoApprove = true`)
  - `started: bool`, `closed: bool`, `active_dispatches: usize`
  - Kèm `Condvar` dùng vừa để đánh thức ticker khi `close()`, vừa để chờ `active_dispatches == 0` khi shutdown sạch.
- **Vòng đời & các thao tác chính:**
  - **`reconcile_on_startup()`:**
    1. Quét các `automation_run` trong `state.db` (không đụng `hub.db`): mọi run còn `Dispatching` mà không nằm trong `in_flight` được hạ sang `Failed` với `message = "Server restarted while triggering"`, `finished_at_ms = Some(now_ms)`, đồng bộ cập nhật `job.last_run_status`/`last_run_message` nếu `job.last_run_id == run.id`.
    2. Quét các `automation_job` đang `enabled == true` (chỉ job đã có ở `state.db` vì job chỉ có ở `hub.db` luôn `enabled == false`):
       - Nếu `next_run_at_ms == None`: tính lại qua `next_occurrence`; nếu `None` (lịch `once` đã hết hạn) thì đặt `enabled = false`, ngược lại cập nhật `next_run_at_ms`.
       - Nếu `now_ms - next_run_at_ms > missed_grace_window_ms`: ghi 1 `AutomationRun` trạng thái `Skipped` (`skip_reason = "missed"`, message `"Skipped run at HH:MM because the system was offline at the scheduled time"`) và tịnh tiến `next_run_at_ms` tới mốc tương lai kế tiếp (hoặc tắt nếu `once` hết mốc).
  - **`start()` / `close()`:**
    - `start()` sinh đúng 1 thread nền `"agent-desk-automation-ticker"`: chạy `tick(now_ms)` ngay lập tức, sau đó lặp `cv.wait_timeout(guard, tick_interval)` và gọi `tick(now_ms)` cho tới khi `closed == true`.
    - `close()` đặt `closed = true`, `cv.notify_all()`, join thread ticker và đợi `active_dispatches == 0`.
  - **`tick(now_ms)`:**
    - Lọc mọi job `enabled == true` có `next_run_at_ms <= Some(now_ms)`.
    - Nếu `now_ms - next_run_at_ms > missed_grace_window_ms` → `record_skipped_run("missed", ...)` và tịnh tiến lịch.
    - Ngược lại kiểm tra `detect_overlap`:
      1. `in_flight.contains_key(&job.id)` → `"Skipped because the previous run is still initializing"`.
      2. Nếu `job.last_workflow_run_id` khác rỗng và `workflow.get_run(wf_id)` có `status.is_active()` → `"Skipped because the previous Workflow is still running"`.
      3. Nếu `action.kind == Session`: xác định `target_sid = if Existing { action.session_id } else { job.last_session_id }`. Nếu `Existing` và `workflow.is_session_locked_by_running_step(target_sid)` → `"Skipped because the session is currently running a Workflow step"`. Nếu `runner.get_session(target_sid)` báo `is_local_busy || is_external_busy || matches!(status, Running | WaitingPermission)` → `"Skipped because the previous session is still active"`.
      - Nếu có overlap → `record_skipped_run("overlap", reason)` và tịnh tiến lịch.
    - Nếu hợp lệ → `prepare_dispatch(Schedule, Some(scheduled_for), advance_schedule = true)` (ghi `job` trước rồi mới ghi `run`, đánh dấu `in_flight`, tăng `active_dispatches`), nhả khóa `mu`, gọi `on_state_changed()`, và sinh thread worker chạy `execute_dispatch`.
  - **`create_job(input)` / `update_job(id, patch)` / `delete_job(id)`:**
    - `create_job`: validate `name`, `schedule`, `action`, kiểm tra `once` phải có ít nhất 1 mốc tương lai khi `enabled == true`, kiểm tra workspace/session/template/group/follow-up templates, tính `next_run_at_ms` khi `enabled == true`, lưu vào `state.db`, gọi `on_state_changed()`.
    - `update_job`: hỗ trợ partial patch (`name`, `enabled`, `auto_approve`, `title_timestamp`, `schedule`, `action`). Khi sửa job nhập từ `hub.db` (chỉ bật `enabled = true` hoặc sửa tên), giữ nguyên các field chưa patch, ghi bản đầy đủ vào `state.db` (`imported_from_hub = false`). Nếu sửa `action` làm đổi đích (đổi kind/session/template/workspace/follow-ups), reset `last_session_id` / `last_workflow_run_id` tương ứng (giống Go) để không bị overlap sai từ cấu hình cũ. Bảo toàn `next_run_at_ms` đang đếm ngược khi chỉ sửa trường không phải lịch (trừ trường hợp vừa bật lại, vừa sửa lịch, hoặc mốc đã quá hạn).
    - `delete_job`: xóa job + runs (kèm tombstones), xóa khỏi `in_flight` để dispatch đang chạy (nếu có) không hồi sinh job khi kết thúc.
  - **`run_now(id)`:**
    - Cho phép chạy ngay cả khi job đang `enabled == false` (kể cả job từ `hub.db` mà không tự động bật `enabled`).
    - Không thay đổi `enabled` hay `next_run_at_ms`.
    - **Kiểm tra agent đồng bộ trước `prepare_dispatch`** *(quyết định kỹ thuật)*: bên ngoài khóa `mu`, kiểm tra `job.action.agent_type`, agent của `existing` session (nếu có), `default_agent` / step của template và `follow_up_steps`; nếu có bất kỳ thành phần nào đòi agent khác `Antigravity` thì từ chối ngay `InvalidInput { code: "unsupported_agent", ... }` (HTTP `400`), không sinh `AutomationRun`, không đẩy Push lỗi và không ghi đè job `hub.db` vào `state.db`.
    - Từ chối `Conflict` nếu job đang `in_flight` hoặc `existing` session đang bị khóa bởi bước workflow.
    - Ghi `job.last_run_*` + `AutomationRun` (`Manual`, `Dispatching`), phát `on_state_changed()`, chạy `execute_dispatch` bất đồng bộ và trả về `AutomationRun` ngay.
  - **Tiêu đề tự động (`format_automation_run_title(job, started_at_ms, calendar, max_chars)`):** *(quyết định kỹ thuật)*
    - Nếu `job.should_append_title_timestamp()` là `true`: ghép `"<job.name> · MM/DD HH:MM"` theo giờ địa phương của `started_at_ms`, cắt phần tên gốc sao cho tổng độ dài (gồm cả hậu tố) không vượt `max_chars` ký tự Unicode.
    - Khi truyền cho `session_title` (phiên mới): dùng `max_chars = MAX_WORKFLOW_SESSION_TITLE_CHARS` (`200`).
    - Khi truyền cho `StartRunInput.name` (Workflow Run): dùng `max_chars = MAX_WORKFLOW_NAME_CHARS` (`120`) để khớp bất biến hiện có của `WorkflowEngine::start_run` mà không sửa hợp đồng validation của `crates/core/src/workflow/`.
    - Không ghi đè tiêu đề của phiên cũ trong chế độ `Session (Existing)`.
  - **Auto-Approve trong `execute_dispatch`:**
    - `Workflow` action: truyền `auto_approve: Some(job.auto_approve || tpl.auto_approve)` vào `StartRunInput`.
    - `Session` action có `followUpTemplateIds` / `followUpSteps`: đóng gói bước đầu + follow-up steps thành `StartRunInput` (truyền `attach_session_id` nếu `Existing`, truyền `group_id` + `session_title` nếu `New`) và `auto_approve: Some(job.auto_approve)`.
    - `Session (New)` không có follow-up: sau khi `start_new_session` trả `sid`, nếu `job.auto_approve`, gọi `notifier.on_session_auto_approve(&sid, true, true)` (lưu cứng cho phiên mới vừa sinh).
    - `Session (Existing)` không có follow-up: trước khi gọi `send_prompt`, nếu `job.auto_approve`, tăng refcount trong `transient_auto_approve_sessions[sid]` và gọi `notifier.on_session_auto_approve(&sid, true, false)` (chỉ sweep pending permissions, không ghi xuống `state.db`). Nếu `send_prompt` lỗi, giảm refcount ngay; nếu thành công, sẽ được giải phóng khi ACP báo lượt chạy của phiên kết thúc/dừng (`handle_session_turn_finished(sid)`).
  - **`has_active_automation_for_session(session_id) -> (bool, Vec<String>)`:**
    - Trả `(true, job_names)` nếu có bất kỳ job đang `enabled` nào trỏ tới `session_id` (ở `action.session_id` chế độ `Existing` hoặc ở `follow_up_steps[*].target_session_id` chế độ `Existing`), HOẶC có bất kỳ `AutomationRun` đang `Dispatching` gắn với `session_id` / job trùng khớp.

---

## 5. Thiết kế chi tiết `crates/server`

### 5.1. Module cầu nối [crates/server/src/automation_bridge.rs](../../../crates/server/src/automation_bridge.rs)
- **`ServerAutomationRunner` (implement `AutomationSessionRunner`):**
  - Tái sử dụng trực tiếp các hàm và hạ tầng của `ServerWorkflowRunner`: `validate_workspace_dir`, `load_merged_snapshot_blocking`, `AcpManager::start_session_with_options`, `AcpManager::send_prompt_with_options`, `AcpBridgeSync`, `link_new_session_group_raw`, `set_session_title`.
  - `resolve_group_for_workspace`: kiểm tra `group_id` qua snapshot merged (`state.db` + `hub.db`), đối chiếu `group.project_id` với `workspace_path`/`project_name` qua `canonical_workspace_matches_project`.
- **`ServerAutomationNotifier` (implement `AutomationNotifier`):**
  - `on_state_changed()` → `emit_metadata_resync_parts(&self.ws_tx, &self.ui_event_tx)`.
  - `on_push(alert)` → đẩy `PushPayload` vào `push_tx` (tag `aut-err-<run_id>`, url `"/#/workflows?tab=schedules"`, kind `"error"`, title `"❌ Automation failed • 📁 <project>"`).
  - `on_session_auto_approve(sid, enabled, persist)`:
    - Khi `persist == true`: cập nhật `auto_approve.set_scope_persisted(AutoApproveScope::Session, sid, enabled, store)` + phát `WsServerMessage::AutoApproveChanged` + `ServerUiEvent::AutoApproveChanged`.
    - Luôn gọi `sweep_pending_permissions_for_auto_approve` với `auto_approve.effective_config()` khi `enabled == true` để duyệt ngay mọi permission đang chờ.

### 5.2. Khởi chạy & Dọn dẹp trong [crates/server/src/runtime.rs](../../../crates/server/src/runtime.rs)
- Khởi tạo `automation_engine = Arc::new(AutomationEngine::new(...))` ngay sau `workflow_engine`, truyền `workflow: Some(Arc::clone(&workflow_engine))`.
- Cập nhật `auto_approve.set_dynamic_session_provider(...)` để hợp nhất cả 2 nguồn:
  ```rust
  let mut sessions = wf_engine.auto_approve_session_snapshot();
  sessions.extend(aut_engine.transient_auto_approve_sessions());
  sessions
  ```
- Chạy `automation_engine.reconcile_on_startup()` rồi `automation_engine.start()`.
- Trong `acp_bridge` (khi nhận `AcpEvent::TurnCompleted` hoặc `SessionStopped` cho `sid`), gọi `automation_engine.handle_session_turn_finished(&sid)` để tự thu hồi transient auto-approve của phiên `existing` sau khi lượt chạy kết thúc.
- Khi shutdown (`EmbeddedServerHandle::shutdown`), gọi `automation_engine.close()` trước khi đóng `workflow_engine` / `acp`.
- Bổ sung `pub fn automation_engine(&self) -> Arc<AutomationEngine>` trên `EmbeddedServerHandle` để `crates/app` dùng chung cùng 1 thực thể.

### 5.3. REST API & Snapshot trong [crates/server/src/routes.rs](../../../crates/server/src/routes.rs)
- Thêm `pub automation_engine: Option<Arc<AutomationEngine>>` vào `AppServerState`.
- **Mở rộng `GET /api/state`:** thêm `automationJobs: Vec<AutomationJob>` và `automationRuns: Vec<AutomationRun>` (tối đa `40` run mới nhất).
- **Routes mới (đều qua lớp xác thực PIN token hiện có):**
  - `GET /api/automations` — query tùy chọn `?enabled=true|false&project=<name>` → `200 { "jobs": [...] }`.
  - `POST /api/automations` — body `AutomationJobInput` → `201 AutomationJob`.
  - `GET /api/automations/runs` — query tùy chọn `?jobId=<id>&limit=<1..200>` → `200 { "runs": [...] }`.
  - `GET /api/automations/{id}` → `200 { "job": ..., "runs": [...] }` (tối đa 40 run của job).
  - `PATCH /api/automations/{id}` — body `AutomationJobPatch` → `200 AutomationJob`.
  - `DELETE /api/automations/{id}` → `200 { "ok": true }`.
  - `POST /api/automations/{id}/run` → `202 AutomationRun`.
- **Guard xóa phiên (`DELETE /api/sessions/{id}`):**
  - Gọi `ensure_session_not_in_automation(&state, &session.id)` ngay sau `ensure_session_not_in_workflow`: nếu `has_active_automation_for_session` trả `true`, trả về `409 Conflict` với `code = "session_in_automation"` và thông điệp liệt kê tên các automation job đang gắn với phiên đó.

---

## 6. Thiết kế chi tiết Desktop GPUI (`crates/app`) & Mobile PWA (`web/`)

### 6.1. Desktop GPUI (`crates/app`)
- **Mở rộng `WorkflowTab`** trong [crates/app/src/workflow_state.rs](../../../crates/app/src/workflow_state.rs):
  - Thêm variant `WorkflowTab::Schedules` (`Runs` | `Templates` | `Schedules`), hiển thị badge số job đang bật trên tab `Schedules`.
- **Tách State thuần mới:** tạo [crates/app/src/automation_state.rs](../../../crates/app/src/automation_state.rs) và [crates/app/src/automation_view.rs](../../../crates/app/src/automation_view.rs) (giữ `view.rs` gọn gàng, unit test 100% logic form/preview/preserve-fields không cần GPU):
  - `AutomationUiState`:
    - `jobs: Vec<AutomationJob>`, `runs: Vec<AutomationRun>`, `engine_available: bool`, `loading: bool`, `error: Option<String>`
    - `expanded_history_ids: HashSet<String>` (mở/đóng danh sách lịch sử chạy từng job)
    - `toggling_job_id: Option<String>`, `running_job_id: Option<String>`
    - `editor: Option<AutomationJobEditorState>` (modal tạo/sửa job)
    - `confirm_delete_job: Option<(String, String)>` (`(job_id, job_name)` — modal xác nhận xóa inline)
  - `AutomationJobEditorState` (hỗ trợ đầy đủ IME tiếng Việt & focus field giống `WorkflowTemplateEditorState`):
    - Các trường cốt lõi 4D-1: `editing_job_id`, `name`, `enabled`, `auto_approve`, `title_timestamp`, `schedule_kind` (`Once`/`Daily`/`Weekly`/`Monthly`/`Interval`), `once_datetime_input` (`"YYYY-MM-DD HH:MM"` theo giờ địa phương), `time_of_day_input` (`"HH:MM"`), `weekdays: Vec<u8>` (chip toggle CN/T2..T7), `days_of_month_input` (chuỗi phân tách phẩy VD `"1, 15"`), `interval_minutes_input` (VD `"60"`).
    - Chọn Action: `action_kind` (`Session` / `Workflow`), `session_mode` (`New` / `Existing`), `workspace_path` / `project_name` (chọn từ danh sách project), `group_id` (tùy chọn theo project đã chọn), `session_id` (chọn từ danh sách phiên khi `Existing`), `prompt`, `template_id` (chọn từ `workflow_templates`), `input_title`, `input_description`.
    - **Bảo toàn trường nâng cao khi sửa job có sẵn:** lưu `preserved_extra_times: Vec<String>`, `preserved_extra_run_ats: Vec<i64>`, `preserved_skip_weekdays: Vec<u8>`, `preserved_skip_dates: Vec<String>`, `preserved_follow_up_template_ids: Vec<String>`, `preserved_follow_up_template_names: Vec<String>`, `preserved_follow_up_steps: Vec<WorkflowStepSpec>`. Khi lưu, nếu loại lịch không đổi sẽ tự gộp lại các khung giờ phụ & quy tắc skip; luôn giữ nguyên follow-up đã có và hiển thị 1 dòng ghi chú read-only trong modal cho người dùng thấy rõ (cho tới khi 4D-2 mở trình soạn nâng cao).
    - **Live Next-Run Preview:** hàm thuần `preview_next_run_label(&self, now_ms, calendar)` gọi trực tiếp `agent_desk_core::automation::next_occurrence` để hiển thị ngay mốc chạy kế tiếp hoặc lỗi cú pháp ngay khi đang nhập!
- **Đồng bộ dữ liệu & guard xóa phiên trên Desktop (`view.rs`):**
  - Trong `refresh_workspace_data` / khi nhận `ServerUiEvent::WorkspaceMetadataChanged`, đọc `jobs` & `runs` (cap 40) từ `server_handle.automation_engine()`.
  - Banner **Keep-Awake** trên đầu tab `Schedules`: hiển thị khi `jobs.iter().any(|j| j.enabled) && !self.keep_awake_enabled`, kèm nút **"Bật Keep-Awake"** gọi trực tiếp `self.toggle_keep_awake(cx)`.
  - Trong luồng xóa phiên trên Desktop GPUI, kiểm tra `automation_engine.has_active_automation_for_session(&sid)` song song với `workflow_engine`, chặn xóa và hiện thông báo lỗi rõ ràng nếu phiên đang gắn lịch.
  - Trong lịch sử chạy của từng job: nút mở nhanh nhảy sang phiên (`select_session(sid)` và chuyển về `ChatViewMode::Chat`) hoặc mở `WorkflowRun` (`WorkflowTab::Runs`, `selected_run_id = Some(wf_id)`).

### 6.2. Mobile PWA (`web/`)
- **Kiểu & API (`web/src/types.ts`, `web/src/api.ts`):**
  - Thêm types `AutomationJob`, `AutomationRun`, `AutomationSchedule`, `AutomationAction`, `AutomationJobInput`, `AutomationJobPatch`, và mở rộng `ServerStateResponse` với `automationJobs?: AutomationJob[]`, `automationRuns?: AutomationRun[]`.
  - Thêm client API: `listAutomations`, `createAutomation`, `updateAutomation`, `deleteAutomation`, `runAutomationNow`, `listAutomationRuns`.
- **Helper thuần (`web/src/lib/automations.ts`):**
  - `formatAutomationSchedule(schedule)`: mô tả ngắn gọn tiếng Việt dễ hiểu (VD `"Hàng ngày · 09:00"`, `"T2, T4, T6 · 08:30"`, `"Mỗi 60 phút"`, `"Một lần · 18/12 14:00"` + chú thích `(+N khung giờ)` / `(bỏ qua N ngày)` nếu có dữ liệu nâng cao).
  - `computeNextAutomationPreview(schedule, now)`: tính xem trước lần chạy kế tiếp ngay trên trình duyệt theo local timezone để phản hồi tức thì trên form.
  - `automationRunStatusLabel(status)` và `hasEnabledAutomation(jobs)`.
- **Giao diện (`web/src/components/AutomationSchedulesTab.tsx`, `web/src/components/AutomationJobSheet.tsx`, `web/src/components/WorkflowsView.tsx`, `web/src/App.tsx`):**
  - Mở rộng `WorkflowTab = "runs" | "templates" | "schedules"` trên `WorkflowsView` (hỗ trợ cả URL hash `#/workflows?tab=schedules` khi bấm vào Web Push notification lỗi!).
  - `AutomationSchedulesTab`:
    - Banner nhắc bật Keep-Awake (khi có job đang bật mà `!keepAwake`) với nút gọi `setKeepAwake(true)`.
    - Thẻ job: công tắc bật/tắt, nút **Chạy ngay**, **Sửa**, **Xóa** (dùng modal xác nhận inline giống `WorkflowsView`), badge `Từ hub.db` nếu `importedFromHub`, badge `Auto-Approve`, tóm tắt lịch + lần chạy tới + kết quả gần nhất, và mục mở rộng **Lịch sử chạy** bấm mở Session hoặc chuyển sang tab `Runs` chọn đúng `workflowRunId`.
  - `AutomationJobSheet`:
    - Bottom-sheet / modal mobile-friendly cho phép tạo/sửa đủ 5 loại lịch (`datetime-local` cho `once`, `time` cho `daily`/`weekly`/`monthly`, chip chọn thứ, nhập danh sách ngày trong tháng, số phút cho `interval`), chọn Action `Session` (`new` / `existing`) hoặc `Workflow`, chọn Project / Group / Session / Template, toggle `Auto-Approve` và `Gắn thời gian vào tiêu đề`, preview lần chạy kế tiếp, và bảo toàn nguyên vẹn mọi trường nâng cao khi chỉnh sửa job cũ.
  - Rebuild `web/dist/` bằng `npm run build` để `crates/server` nhúng bản mới nhất qua `rust-embed`.

---

## 7. Những điểm để ngỏ cho Builder (Left to Builder)

- Bố cục chi tiết CSS/spacing và màu sắc badge trạng thái (`dispatching`/`triggered`/`skipped`/`failed`) tuân theo hệ màu hiện có của `workflow_view.rs` và `web/src/styles.css`.
- Cấu trúc tách hàm nội bộ và cách tổ chức file test unit/integration trong từng crate.
- Chi tiết khóa phím (keyboard focus order) giữa các ô nhập trong `AutomationJobEditorState` miễn đảm bảo gõ tiếng Việt IME và đóng modal bằng `Escape` hoạt động nhất quán với `WorkflowTemplateEditorState`.

---

## 8. Kế hoạch kiểm chứng (Verification)

1. **Unit tests `crates/core`:**
   - Validation & normalization cho cả 5 loại lịch, 2 loại action, follow-up templates/steps, và từ chối agent không phải `Antigravity`.
   - `next_occurrence` trên `FixedOffsetCalendar` (cả âm/dương UTC) và `SystemLocalCalendar`: `once` (nhiều mốc, quá hạn), `daily` / `weekly` / `monthly` (ngày 31 qua tháng 2/4, nhiều `timesOfDay`, `skipWeekdays`, `skipDates`), `interval` (cắt giây, nhảy qua ngày skip về `00:00`).
   - `store.rs`: overlay đọc `hub.db` luôn ép `enabled = false` + `imported_from_hub = true` và hạ các run/last_run `Dispatching` cũ từ `hub.db` sang `Failed` trong bộ nhớ (không khóa xóa phiên); ghi đè vào `state.db` bật lại thành công; cascade delete kèm tombstone không sửa `hub.db`; pruning giới hạn `200` runs bỏ qua run `dispatching`.
   - `engine.rs`: `reconcile_on_startup` (fail `dispatching` cũ ở `state.db`, đánh dấu `missed` quá 2 phút), `tick` (bắn đúng giờ, bỏ qua `missed`, bỏ qua `overlap` từ in-flight / workflow active / session busy / session locked), `run_now` trên job tắt không đổi `enabled`/`nextRunAt` và từ chối đồng bộ `unsupported_agent` đối với job `hub.db` không phải Antigravity, `Session + followUp` bọc qua `WorkflowStarter`, `titleTimestamp` cắt đúng `120` ký tự cho `StartRunInput.name` và `200` ký tự cho `session_title`, transient auto-approve thêm & thu hồi sau lượt chạy, `has_active_automation_for_session`, và `delete_job` giữa lúc đang dispatch không hồi sinh job.
2. **Integration tests `crates/server`:**
   - Đủ CRUD `/api/automations*`, `/api/automations/{id}/run` (`202`), `/api/automations/runs`, lọc `?enabled=&project=`, `automationJobs`/`automationRuns` trong `/api/state`, `409 session_in_automation` khi xóa phiên gắn lịch, và kiểm chứng dynamic auto-approve hợp nhất từ `WorkflowEngine` + `AutomationEngine`.
3. **Unit tests `crates/app` & `web/`:**
   - Pure state tests cho `automation_state.rs` (form validation, preview, bảo toàn trường nâng cao khi edit, chuyển tab `Schedules`, banner Keep-Awake).
   - `npm test` (hoặc `vitest` / `tsc --noEmit`) + `npm run build` cho `web/`.
4. **Cổng kiểm tra bắt buộc (0 error, 0 warning):**
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test --workspace`
   - `cargo build --bin agent-desk`
