# Thiết kế Luồng Brainstorming Trước Khi Tạo Task cho Feature

- **Ngày:** 2026-12-24
- **Repo đích:** `agent-desk-with-rust`
- **Phương án đã chọn:** **Cách 1** — Tái dùng phiên Chat có sẵn + thanh chuyển pha trên Feature
- **Quy mô:** Dự án (2 nhịp: Nhịp 1 = `core` + `server` + Desktop GPUI; Nhịp 2 = Mobile PWA `web/`)
- **Liên quan:** Mở rộng trực tiếp [2026-12-23-feature-task-flow-design.md](./2026-12-23-feature-task-flow-design.md)

---

## 1. Mục tiêu & Lý do (Intent & Why)

Hiện tại trong `agent-desk`, khi tạo một Feature mới (`create_feature` với `auto_plan` mặc định `true`), `FeatureManager::trigger_plan` lập tức chạy một `WorkflowRun` 1 bước (`AgentPrompt`) với `build_planning_prompt` yêu cầu coding agent đọc repo và xuất thẳng danh sách task JSON (`Draft`). Con người không có cơ hội trao đổi, làm rõ yêu cầu hay duyệt bản thiết kế trước khi AI tự quyết định tách đầu việc.

Thiết kế này đưa quy trình tương tác kiểu `/brainstorming` vào trước bước sinh task của Feature:
1. Người dùng tạo Feature với yêu cầu ban đầu → mở một phiên **Brainstorm** thật sự (mặc định; vẫn giữ tùy chọn **Quick Plan** bỏ qua brainstorm cho task nhỏ, rõ ràng).
2. Người dùng trao đổi qua lại tự nhiên với AI trên codebase thật (chỉ đọc repo, không sửa file).
3. Khi đã đủ thông tin, AI tóm tắt thành một bản thiết kế/spec ngắn (`spec_markdown`) lưu trong dữ liệu Feature (`state.db`).
4. Người dùng đọc, chỉnh sửa nếu cần, và bấm **Approve Spec** (hoặc quay lại chat tiếp để điều chỉnh).
5. Chỉ sau khi spec được duyệt, người dùng mới bấm **Generate Tasks** để `WorkflowEngine` tách spec thành danh sách task `Draft`.
6. Người dùng rà soát, chỉnh sửa tay và bấm **Confirm** → lúc đó các task mới chuyển sang `Todo` để chạy.

---

## 2. Goals, Non-Goals & Anti-Goals

### Goals
- **Con người tham gia thật trước khi tạo task:** Có vòng lặp hỏi đáp qua lại tự nhiên với coding agent trước khi sinh bất kỳ task nào.
- **Có cổng duyệt Spec trung gian:** Bản `spec_markdown` được lưu làm nguồn sự thật duy nhất trong `state.db`, là đầu vào bắt buộc cho bước sinh task khi dùng luồng brainstorm.
- **Tái sử dụng trọn bộ Chat View & `WorkflowEngine`:** Không nhân bản UI chat hay execution engine.
  - Pha **Brainstorm** dùng chính phiên chat agent thông thường (`agent_store` / `AgentRuntime` / `chat_view.rs` / `composer.rs` / Mobile Chat) → giữ nguyên streaming, markdown, bộ gõ tiếng Việt IME, đính kèm ảnh/file, quote/mention và đa coding agent (6 agent).
  - Pha **Draft Spec** / **Generate Tasks** / **Task Execution** vẫn dùng `WorkflowEngine` hiện có.
- **Giữ lối tắt Quick Plan:** Khi yêu cầu nhỏ và đã rõ ràng, người dùng có thể chọn bỏ qua brainstorm để sinh task ngay như hành vi cũ.
- **Giữ brainstorm chỉ đọc repo:** Không làm bẩn `git status` khi ý tưởng còn đang nháp; chỉ ghi file `.md` vào repo khi người dùng chủ động bấm **Export to repo**.
- **0 dependency ngoài mới:** Không thêm crate Rust hay npm package mới.

### Non-Goals
- Không dựng khung chat riêng nhúng bên trong màn Features.
- Không tự động đồng bộ hai chiều giữa file `.md` đã export trong repo và `spec_markdown` trong `state.db`.
- Không thay đổi logic thực thi sau bước `Confirm` (chế độ `auto` / `confirm`, checkpoint, retry, pause/resume của `WorkflowEngine`).
- Không ghi dữ liệu vào `~/.agent-manager/hub.db`.

### Anti-Goals
- **Không tự động nhảy sang sinh task** khi người dùng mới tạo Feature ở chế độ Brainstorm.
- **Không nhân bản logic chat / streaming / composer** ở `feature_view.rs` hoặc `web/`.
- **Không tự ý ghi file spec vào git repo** trong lúc brainstorm khi người dùng chưa bấm Export.
- **Không vi phạm ranh giới crate** trong [AGENTS.md](../../../AGENTS.md): `crates/core` không phụ thuộc `gpui`/`axum`/`tokio`; `crates/server` không phụ thuộc `gpui`.

---

## 3. Ràng buộc kỹ thuật (Constraints)

- **Tương thích ngược dữ liệu cũ:** Các bản ghi `Feature` đã lưu trong `state.db` trước bản cập nhật này không có trường brainstorm/spec mới. Nhờ `#[serde(default)]`, chúng phải deserialize sạch và giữ nguyên trạng thái hiện tại (`Draft` / `Ready` / `Done`...).
- **Một nguồn chân lý runtime:** Mọi chuyển đổi trạng thái Feature vẫn đi qua `FeatureManager` nằm trong `EmbeddedServerHandle`, phát `WsServerMessage::Resync` + `ServerUiEvent::WorkspaceMetadataChanged`.
- **An toàn lock:** Không giữ `FeatureManager::mu` hoặc `WorkflowEngine::mu` khi gọi `AgentRuntime` / `WorkflowEngine` / filesystem.
- **Không dùng `.unwrap()` / `.expect()`** trong code sản phẩm; không dùng `window.confirm()` / `window.prompt()` ở Web.
- **Chặn tạo path traversal** khi Export spec ra file `.md` trong workspace (chỉ ghi trong `workspace_path/docs/superpowers/specs/`).

---

## 4. Các hướng tiếp cận đã cân nhắc (Approaches)

| Hướng tiếp cận | Mô tả | Đánh đổi |
| :--- | :--- | :--- |
| **Cách 1 (Đã chọn):** Tái dùng phiên Chat có sẵn + thanh chuyển pha trên Feature | Mở 1 phiên agent bình thường (`brainstorm_session_id`) với prompt mồi kiểu `/brainstorming`; người dùng chat trong Chat View sẵn có; màn Feature (và thanh tiêu đề nhỏ trên phiên chat) điều khiển các pha: **Draft Spec → Approve Spec → Generate Tasks → Confirm**. | Rất gọn, tái dụng 100% UI Chat + streaming + IME + attachments + đa agent trên cả Desktop & Mobile; nhược điểm là lúc hỏi đáp cần nhảy giữa màn Feature và phiên Chat (có nút 1 chạm hai chiều). |
| **Cách 2:** Nhúng khung Chat Brainstorm bên trong màn Features | Dựng UI hội thoại riêng (tin nhắn, streaming, ô nhập, đính kèm) ngay trong `feature_view.rs` và `web/`. | Không cần chuyển màn nhưng phải nhân bản nhiều logic phức tạp từ `chat_view.rs` / `composer.rs`, khó bảo trì. |
| **Cách 3:** Hỏi đáp bằng chuỗi `WorkflowRun` + `Checkpoint` | Mỗi câu hỏi AI là 1 bước `AgentPrompt`, dừng ở `Checkpoint` để nhập câu trả lời vào ô ghi chú rồi chạy tiếp. | Tái dụng `WorkflowEngine` nhưng trải nghiệm cứng nhắc, không tự nhiên như chat nhiều lượt. |

**Lựa chọn của người dùng:** **Cách 1** — giữ đúng trải nghiệm trao đổi tự nhiên như `/brainstorming`, giữ lối tắt Quick Plan cho task nhỏ, và bám sát kiến trúc sẵn có của repo.

---

## 5. Thiết kế chi tiết

### 5.1. Vòng đời & Mô hình dữ liệu (`crates/core/src/feature/models.rs`)

Thêm các trường mới vào `Feature` (tất cả `#[serde(default, ...)]` để tương thích ngược):
- `brainstorm_session_id: String` — ID phiên chat tương tác dùng cho pha brainstorm (tách biệt với `planning_session_id` của lượt `WorkflowRun` sinh task JSON).
- `spec_markdown: String` — nội dung bản thiết kế/spec ngắn do AI rút trích hoặc người dùng chỉnh sửa.
- `spec_approved: bool` — đánh dấu bản `spec_markdown` đã được người dùng duyệt để mở khóa bước **Generate Tasks**.
- `spec_approved_at_ms: Option<i64>` — thời điểm duyệt spec gần nhất.
- `spec_exported_path: String` — đường dẫn tương đối trong repo nếu người dùng đã bấm **Export to repo** (rỗng nếu chưa export).
- `spec_draft_run_id: String` — ID `WorkflowRun` (nếu đang chạy bước tự động rút trích spec từ phiên brainstorm).
- `spec_error: String` — lỗi gần nhất của bước rút trích spec (nếu có).

Mở rộng `FeatureStatus` (`snake_case`):
- `Brainstorming` — Feature chưa `confirmed`, chưa `spec_approved`, có `brainstorm_session_id` (và chưa có task `Draft` hoặc đang không ở `SpecReview`).
- `SpecReview` — Feature chưa `confirmed`, chưa `spec_approved`, `spec_markdown` không rỗng (đang chờ người dùng duyệt spec).
- `Planning` — giữ nguyên (đang chạy `planning_run_id` để sinh task JSON).
- `PlanFailed` — giữ nguyên (lỗi khi sinh task JSON và chưa có task).
- `Draft` — đã có task `Draft` hoặc đã `spec_approved` nhưng chưa có task `Draft`, chờ người dùng sinh task / chỉnh / Confirm.

Thứ tự ưu tiên suy diễn `FeatureStatus` trong `Feature::progress()`:
1. `Planning`: `planning_run_id` đang active **hoặc** `spec_draft_run_id` đang active.
2. `PlanFailed`: chưa `confirmed`, `tasks` rỗng, và `plan_error` khác rỗng.
3. `SpecReview`: chưa `confirmed`, `!spec_approved`, `!spec_markdown.trim().is_empty()`, và `tasks` rỗng.
4. `Brainstorming`: chưa `confirmed`, `!spec_approved`, `!brainstorm_session_id.trim().is_empty()`, và `tasks` rỗng.
5. `Draft`: chưa `confirmed` (bao gồm cả trường hợp đã `spec_approved` nhưng chưa bấm Generate Tasks, hoặc đã có task `Draft` chờ Confirm).
6. Các trạng thái sau Confirm (`WaitingConfirm`, `Running`, `Paused`, `Done`, `Ready`): giữ nguyên.

### 5.2. Chế độ tạo Feature (`CreateFeatureInput`)

- Thêm trường `start_mode: Option<FeatureStartMode>` với enum `snake_case`:
  - `Brainstorm` *(mặc định mới)*: tạo Feature, tạo phiên agent mới (`brainstorm_session_id`, gắn chung `group_id` của Feature nếu có), gửi prompt mồi `/brainstorming` vào phiên đó, **không** chạy `trigger_plan`.
  - `QuickPlan`: hành vi cũ (gọi thẳng `trigger_plan` sinh task `Draft`).
  - `Manual`: tạo Feature rỗng, không chạy brainstorm lẫn plan.
- Giữ tương thích ngược field `auto_plan: Option<bool>` khi `start_mode` là `None`:
  - Nếu `auto_plan == Some(false)` → coi như `Manual`.
  - Nếu `auto_plan == Some(true)` → coi như `QuickPlan`.
  - Nếu cả hai đều `None` → mặc định `Brainstorm`.

### 5.3. Prompt mồi Brainstorming & Rút trích Spec (`crates/core/src/feature/planner.rs`)

1. **`build_brainstorm_kickoff_prompt(requirement, existing_title)`:**
   - Yêu cầu agent khảo sát codebase thật (chỉ đọc — tuyệt đối không sửa/tạo/xóa file hay chạy lệnh làm thay đổi repo).
   - Nêu rõ cách làm việc theo nhịp `/brainstorming`:
     - Bắt đầu bằng việc phản chiếu ngắn gọn những gì đã hiểu + phát hiện liên quan trong repo.
     - Hỏi **mỗi lượt đúng 1 câu ngắn gọn** bằng ngôn ngữ của người dùng để làm rõ những điểm quan trọng còn bỏ ngỏ (mục tiêu, phạm vi, ràng buộc, luồng UX, cách xử lý lỗi...).
     - **Chưa** xuất danh sách task JSON ở pha này.
     - Khi đã hiểu đủ, trình bày các hướng tiếp cận chính + khuyến nghị để người dùng chọn; sau khi người dùng đồng ý, sẵn sàng tóm tắt thành bản spec ngắn.

2. **`build_spec_draft_prompt(requirement, existing_title, note)`:**
   - Chạy dưới dạng `WorkflowRun` 1 bước (`session_mode = Existing` trỏ vào `brainstorm_session_id`) yêu cầu agent tóm tắt toàn bộ quyết định đã thống nhất trong cuộc trò chuyện thành **1 bản spec Markdown ngắn gọn, súc tích** (chỉ xuất nội dung Markdown spec, không kèm lời dẫn/kết thừa) gồm:
     - Mục tiêu & lý do
     - Phạm vi (Làm / Không làm)
     - Hướng tiếp cận đã chọn & lý do
     - Thiết kế chính & các quyết định quan trọng
     - Những điểm còn để ngỏ (nếu có)
   - Chỉ đọc repo, không chỉnh sửa file.
   - *(Quyết định của tác giả thiết kế)* Lưu phản hồi đã `trim()` trực tiếp vào `spec_markdown` (nếu toàn bộ output được bọc bởi 1 khối fence `markdown`/`md` duy nhất thì bóc lớp fence đó); output rỗng được xem là lỗi và giữ nguyên `spec_markdown` cũ. Nếu phiên `brainstorm_session_id` không hỗ trợ `WorkflowSessionMode::Existing`, trả lỗi rõ ràng để người dùng mở/bắt đầu lại phiên brainstorm thay vì âm thầm tạo spec thiếu ngữ cảnh hội thoại.

3. **`build_planning_prompt_from_spec(requirement, existing_title, spec_markdown, note)`:**
   - Mở rộng `build_planning_prompt`: khi `feature.spec_approved == true` và `feature.spec_markdown` không rỗng, nhúng toàn bộ bản spec đã duyệt vào prompt và chỉ đạo agent **bám sát bản spec này** để tách thành danh sách task JSON (`Draft`). Khi chạy với `skip_spec_check: true` (Quick Plan), chỉ dùng `requirement` + `note` (không nhúng bản spec chưa duyệt).

### 5.4. Các thao tác mới trong `FeatureManager` (`crates/core/src/feature/manager.rs`)

- **`start_brainstorm(id, now_ms)`:** (dùng khi Feature được tạo ở chế độ `Manual` hoặc muốn mở lại phiên brainstorm mới khi chưa `confirmed`)
  - Chặn nếu Feature đã `confirmed` hoặc đang có run active (`planning_run_id` / `spec_draft_run_id`).
  - Tạo phiên chat agent mới theo `default_agent` / `default_model` trên `workspace_path`, gắn `group_id` của Feature, gửi `build_brainstorm_kickoff_prompt(...)`, lưu `brainstorm_session_id` và xóa `spec_error`. Nếu Feature đã có `spec_markdown`, giữ nguyên nội dung nháp đó nhưng đặt `spec_approved = false`.
  - Khi gọi từ `create_feature(..., start_mode = Brainstorm)` mà bước mở phiên brainstorm lỗi (ví dụ agent chưa bật/lỗi workspace): vẫn lưu Feature vào `state.db`, ghi lỗi vào `spec_error` và trả `Ok(FeatureView)` (đồng nhất với hành vi hiện tại của `QuickPlan` với `plan_error`).
- **`confirm_feature(id, now_ms)`:** giữ nguyên điều kiện hiện tại (`!confirmed` và có ít nhất 1 task, không bắt buộc `spec_approved`) để người dùng vẫn Confirm được các task thêm tay hoặc tạo bằng Quick Plan.
- **`draft_spec(id, note, now_ms)`:**
  - Chặn nếu Feature đã `confirmed` hoặc đang có run active (`feature_busy`).
  - Khởi chạy `WorkflowRun` 1 bước (`is_feature_spec_draft = true`) dùng lại `brainstorm_session_id` để sinh bản `spec_markdown` (lưu tạm `spec_draft_run_id`).
  - Khi hoàn tất: lưu `spec_markdown`, đặt `spec_approved = false`, `spec_error = ""`, xóa `spec_draft_run_id` → Feature tự chuyển sang trạng thái `SpecReview`.
- **`update_spec(id, spec_markdown, now_ms)`:**
  - Cho phép người dùng chỉnh tay nội dung `spec_markdown` khi chưa `confirmed`.
  - Nếu nội dung thay đổi sau khi đã duyệt, tự động đặt lại `spec_approved = false` và `spec_approved_at_ms = None` để người dùng duyệt lại trước khi sinh task.
- **`approve_spec(id, now_ms)`:**
  - Yêu cầu `!confirmed`, không đang có run active, và `!spec_markdown.trim().is_empty()`.
  - Đặt `spec_approved = true`, `spec_approved_at_ms = Some(now_ms)`.
- **`export_spec_to_repo(id, now_ms)`:**
  - Yêu cầu `!spec_markdown.trim().is_empty()` và `workspace_path` tồn tại.
  - Tạo slug an toàn từ `feature.title`, ghi ra `docs/superpowers/specs/YYYY-MM-DD-<slug>-design.md` (chống ghi đè nếu muốn hoặc ghi đè đúng file đã lưu ở `spec_exported_path`), kiểm tra đường dẫn đích nằm trong `workspace_path/docs/superpowers/specs/`, lưu đường dẫn tương đối vào `spec_exported_path`.
- **`trigger_plan(id, note, now_ms)`:**
  - Nếu Feature có `brainstorm_session_id` khác rỗng và `!spec_approved` → trả lỗi `InvalidTransition("spec_not_approved")` trừ khi người dùng truyền cờ `skip_spec_check: true` (hoặc dùng nút Quick Plan).
  - Nếu `spec_markdown` khác rỗng, dùng `build_planning_prompt_from_spec(...)`.

### 5.5. Mở rộng nhẹ `WorkflowRun` & `WorkflowTaskHook` (`crates/core/src/workflow/`)

- Thêm trường `#[serde(default, deserialize_with = "deserialize_null_default")] pub is_feature_spec_draft: bool` vào `WorkflowRun` và `StartRunInput`.
- Trong `WorkflowTaskHook` (`on_step_completed`, `on_step_failed`, `on_run_terminal`): nhận biết `is_feature_spec_draft` (hoặc thêm cờ `FeaturePlanKind { None, TaskPlan, SpecDraft }` thay cho `bool` nếu gọn hơn — **đề xuất để builder chọn** giữ tương thích ngược JSON).
- Lưu ý quan trọng: `WorkflowEngine` hiện gọi `start_session_for_agent` / `send_prompt_for_agent` qua `ServerWorkflowRunner`; để `FeatureManager::start_brainstorm` mở phiên chat trực tiếp (không cần tạo `WorkflowRun` chờ hoàn tất), bổ sung một trait nhỏ `FeatureBrainstormLauncher` inject vào `FeatureManager` (cùng pattern với `WorkflowSessionRunner`).

### 5.6. REST API (`crates/server/src/feature_routes.rs`)

Bổ sung các endpoint bảo vệ (cùng sub-router `/api/features*`, body limit 1 MiB):
- `POST /api/features/{id}/brainstorm` — khởi tạo phiên brainstorm (nếu chưa có) và trả `FeatureView`.
- `POST /api/features/{id}/spec/draft` — body `{ note?: string }`, kích hoạt bước AI rút trích spec từ phiên brainstorm.
- `PATCH /api/features/{id}/spec` — body `{ specMarkdown: string }`, chỉnh sửa bản spec thủ công.
- `POST /api/features/{id}/spec/approve` — duyệt bản spec (`specApproved = true`).
- `POST /api/features/{id}/spec/export` — ghi `spec_markdown` ra `docs/superpowers/specs/YYYY-MM-DD-<slug>-design.md` trong repo và trả `{ feature, exportedPath }`.
- Cập nhật `POST /api/features` nhận thêm `startMode?: "brainstorm" | "quick_plan" | "manual"`.
- Cập nhật `POST /api/features/{id}/plan` nhận thêm `skipSpecCheck?: bool`.

### 5.7. Giao diện người dùng

**Nhịp 1 — Desktop GPUI (`crates/app/src/feature_state.rs`, `feature_view.rs`, `chat_view.rs`):**
- **Form tạo Feature mới:** Chọn chế độ bắt đầu bằng segmented toggle gọn gàng:
  - **Brainstorm** *(mặc định)*
  - **Quick Plan** (bỏ qua brainstorm, sinh task ngay)
  - **Manual**
- **Khối Brainstorm & Spec trong chi tiết Feature (trước khi `confirmed`):**
  - Hiển thị tiến trình 4 bước nhỏ gọn: `1. Brainstorm` → `2. Spec` → `3. Draft Tasks` → `4. Confirm`.
  - Khi ở pha `Brainstorming`:
    - Nút chính **"Open Brainstorm Chat"** (nhảy thẳng vào `brainstorm_session_id` trong Chat View).
    - Nút **"Draft Spec"** (rút trích spec từ cuộc trao đổi).
    - Nút phụ **"Skip to Quick Plan"** (nếu người dùng muốn bỏ qua brainstorm giữa chừng).
  - Khi ở pha `SpecReview` hoặc sau khi có `spec_markdown`:
    - Khung xem/sửa `spec_markdown` (toggle Preview Markdown / Edit).
    - Nút **"Approve Spec"** (chuyển sang sẵn sàng sinh task).
    - Nút **"Open Brainstorm Chat"** (tiếp tục trao đổi nếu muốn sửa spec).
    - Nút **"Export to repo"** (ghi ra `docs/superpowers/specs/...` và hiển thị đường dẫn đã xuất).
  - Khi đã `spec_approved`:
    - Nút chính **"Generate Tasks"** gọi `trigger_plan`.
    - Badge xanh `Spec Approved`.
- **Thanh context nhỏ trên Chat View:**
  - Khi đang mở phiên có ID khớp `feature.brainstorm_session_id` của một Feature chưa `confirmed`, hiển thị một thanh bar mảnh ở đầu Chat View: tên Feature + trạng thái (`Brainstorming` / `Spec Review`) + nút **"Back to Feature"** + nút **"Draft Spec"** (tiện thao tác mà không cần quay lại màn Features trước).

**Nhịp 2 — Mobile PWA (`web/`):**
- Đồng bộ cùng bộ trạng thái `Brainstorming` / `SpecReview`, nút chọn `Brainstorm` / `Quick Plan` khi tạo Feature, nút mở chat brainstorm, xem/duyệt spec, Generate Tasks và Export to repo.

---

## 6. Xử lý lỗi & Các trường hợp biên

- **Agent brainstorm đang bận (đang stream câu trả lời)** mà người dùng bấm **Draft Spec**: `WorkflowEngine` / `FeatureManager` trả lỗi rõ ràng (conflict/session busy), giữ nguyên dữ liệu để người dùng đợi xong rồi bấm lại.
- **Lượt Draft Spec lỗi hoặc trả rỗng**: giữ nguyên `spec_markdown` cũ (nếu có) và `brainstorm_session_id`, lưu `spec_error` để người dùng mở xem hoặc bấm **Draft Spec** lại.
- **Người dùng tự sửa `spec_markdown` sau khi đã `Approve`**: tự reset `spec_approved = false` để tránh sinh task từ bản spec chưa được xác nhận lại.
- **Reconcile khi khởi động lại app**: nếu `spec_draft_run_id` trỏ tới run đã terminal hoặc bị gián đoạn khi restart → xóa `spec_draft_run_id` và ghi `spec_error = "Interrupted on app restart"`.
- **Feature đã `confirmed`**: khóa mọi thao tác brainstorm/draft spec/approve spec; giữ nguyên các thao tác task & execution hiện tại.
- **Export spec khi `workspace_path` không phải thư mục hợp lệ hoặc có đường dẫn bất thường**: trả lỗi `InvalidInput` / `Storage`, không ghi ngoài `workspace_path/docs/superpowers/specs/`.
- **Xóa Feature**: chỉ xóa bản ghi trong `state.db`, giữ nguyên `brainstorm_session_id` và `planning_session_id` lịch sử.

---

## 7. Các quyết định mặc định & Phần để người triển khai quyết định

### Quyết định đã chốt mặc định (bạn có thể điều chỉnh khi đọc duyệt)
- **Read-only ở pha Brainstorm:** Dùng chỉ dẫn trong prompt (giống `build_planning_prompt` hiện tại) thay vì ép permission mode riêng cho cả 6 coding agent ở Nhịp 1.
- **Fallback khi `draft_spec` không tiếp nối được phiên brainstorm (`WorkflowSessionMode::Existing`):** Trả lỗi rõ ràng để người dùng mở/bắt đầu lại phiên brainstorm, giữ nguyên `spec_markdown` cũ.
- **Trích xuất `spec_markdown`:** Yêu cầu AI xuất thẳng nội dung Markdown spec; lưu chuỗi đã `trim()` (bóc 1 lớp fence `markdown`/`md` nếu bao trọn toàn bộ output).
- **Khi tạo Feature ở chế độ `Brainstorm` mà lỗi khởi chạy phiên:** Vẫn lưu Feature vào `state.db`, ghi lỗi vào `spec_error` và trả `Ok(FeatureView)` để không mất yêu cầu đã gõ.
- **Mở lại brainstorm (`start_brainstorm`) khi đã có `spec_markdown`:** Giữ nguyên nội dung nháp `spec_markdown`, reset `spec_approved = false`.
- **Tương tác `skip_spec_check` và `confirm_feature`:** `trigger_plan(..., skip_spec_check: true)` chỉ dùng `requirement` + `note` (bỏ qua `spec_markdown` chưa duyệt); `confirm_feature` vẫn chỉ yêu cầu `!confirmed` và có ít nhất 1 task.
- **Tương thích API trong Nhịp 1:** `POST /api/features` giữ nguyên `autoPlan: true` → `QuickPlan`, `autoPlan: false` → `Manual`, và khi không truyền cả `startMode` lẫn `autoPlan` thì mặc định `Brainstorm` (Nhịp 2 cập nhật Mobile PWA ngay sau đó).

### Phần để người triển khai quyết định (Left to the Builder)
- Có giữ hai bool `is_feature_planning` / `is_feature_spec_draft` hay hợp nhất thành enum nội bộ trên `WorkflowRun` (miễn tương thích ngược JSON cho dữ liệu cũ).
- Slugifier cho tên file export (`YYYY-MM-DD-<slug>-design.md`) và xử lý trùng tên file nếu chưa có `spec_exported_path` (ví dụ thêm hậu tố `-2` hoặc dùng `feature.id` ngắn).
- Chi tiết layout/icon/khoảng cách của thanh 4 bước trên `feature_view.rs` và thanh context trên `chat_view.rs` theo design system hiện có của app.
- Tên hàm/struct helper nội bộ trong `crates/core/src/feature/` và `crates/app/src/feature_state.rs`.
