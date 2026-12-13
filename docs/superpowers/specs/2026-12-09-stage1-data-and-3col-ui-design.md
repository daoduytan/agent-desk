# Thiết kế Chặng 1 — Lõi Dữ Liệu Read-Only & Giao Diện 3 Cột GPUI

- **Ngày:** 2026-12-09 *(cập nhật 2026-12-13 theo bản Go `ae1fa7f` — 6 coding agents, attachments, `session_completed_at`)*
- **Repo đích:** `agent-desk-with-rust`
- **Dự án tham chiếu:** `../agent-manager` (`internal/store/sqlite.go`, `internal/protocol/types.go`, `internal/node/antigravity/{summaries,transcript}.go`, `docs/superpowers/specs/2026-12-01-desktop-3col-inbox-design.md`)
- **Phạm vi:** Chặng 1 trong lộ trình 6 chặng — tách rõ 2 nhịp triển khai **1A (`crates/core` đọc dữ liệu thật)** và **1B (`crates/app` dựng khung 3 cột GPUI thuần)**.

---

## 1. Mục tiêu & Lý do (Intent & Why)

Ở Chặng 0, ứng dụng `agent-desk` mới mở được cửa sổ GPUI tối giản với bộ đếm click. Chặng 1 đưa ứng dụng vào **dữ liệu thật trên máy macOS của bạn** nhưng hoàn toàn ở chế độ **chỉ đọc (read-only)**:
- Mở `agent-desk` lên là xem được ngay danh sách **Project**, **Session** (đủ 6 agent của bản Go: Antigravity, OpenCode, Codex, Cline, Grok Build [`"cursor"`], Devin) và **lịch sử tin nhắn chi tiết** từ dữ liệu thực tế đang dùng cùng `agent-manager`, mà không ảnh hưởng hay xung đột ghi với server Go.
- Tiếp tục dùng **`gpui` thuần (`0.2.2`)** để bạn nắm chắc các khái niệm cốt lõi tiếp theo của Rust & GPUI: `serde` + `rusqlite` + `Result` ở `core`, và layout 3 cột, danh sách cuộn độc lập, lọc state thuần, menu/phím tắt macOS ở `app`.

---

## 2. Goals, Non-Goals & Anti-Goals

### Goals
- **Nhịp 1A — Lõi dữ liệu read-only (`crates/core`):**
  - Định nghĩa các domain models tương thích JSON của `agent-manager`: `AgentType` (`Antigravity`, `OpenCode`, `Codex`, `Cline`, `Cursor` [hiển thị `"Grok Build"`], `Devin`, `Other(String)`), `SessionStatus`, `SessionLifecycleState`, `Project`, `SessionLabel`, `SessionGroup`, `Session` (gồm `last_completed_at_ms`), `PromptAttachment`, `ChatMessage` (gồm `attachments`, `is_branch_context`), `WorkspaceSnapshot`.
  - Đọc read-only `~/.agent-manager/hub.db` (bảng `kv_records`), chỉ truy vấn các `bucket` cần thiết (`WHERE bucket IN (...)`, bỏ qua bảng `permission` có >21.000 dòng cũ).
  - Áp dụng đầy đủ lớp overlay người dùng từ `hub.db`: `session_title`, `session_project`, `session_pin`, `session_label_def`, `session_labels`, `session_group_def`, `session_group`, `session_lifecycle`, `session_parent`, `session_completed_at`, `deleted_session`, `hidden_project`, `session_branch` (snapshot messages).
  - Đọc read-only `~/.gemini/antigravity/conversation_summaries.db` (tối đa 300 phiên gần nhất, lọc bỏ subagent có `parent_conversation_id != ''` hoặc `nesting_depth > 0`) để nạp các phiên Antigravity mà `hub.db` không lưu lâu dài.
  - Hợp nhất 2 nguồn thành `WorkspaceSnapshot` duy nhất: ưu tiên metadata/overlay từ `hub.db`, loại phiên nằm trong `deleted_session` và project nằm trong `hidden_project`, khử trùng bản ghi tạm `agy-*` nếu đã có phiên thật trùng `(project, title)`.
  - Tải tin nhắn **lazy theo phiên đang chọn** (`load_session_messages`):
    - Phiên Antigravity: đọc `~/.gemini/antigravity/brain/<session_id>/.system_generated/logs/transcript.jsonl` (tự khôi phục nội dung bị cắt `<truncated N bytes>` hoặc `truncated_fields` chứa `"content"` từ `transcript_full.jsonl` cùng thư mục); nếu không tìm thấy transcript thì fallback sang `message` trong `hub.db`.
    - Phiên OpenCode / Codex / multi-agent: đọc từ bucket `message` trong `hub.db` (ghép trước `snapshotMessages` từ `session_branch` nếu có).
- **Nhịp 1B — Giao diện 3 cột desktop GPUI thuần (`crates/app`):**
  - Dựng khung 3 cột nhất quán (tham chiếu `2026-12-01-desktop-3col-inbox-design.md`), cửa sổ mặc định rộng `1280×820`:
    - **Cột 1 — Project & Filter Sidebar (`240px`, ẩn/hiện được):** nút `Tải lại` (`Cmd+R`), mục `Tất cả phiên`, danh sách **Projects** (kèm tổng số phiên), bộ lọc **Lifecycle** (`active`, `on_hold`, `complete`, `dropped`), bộ lọc **Labels** (chấm màu + tên + số phiên).
    - **Cột 2 — Session Inbox (`320px`, cuộn độc lập):** thanh tiêu đề cột (nút mở lại Sidebar khi đang thu gọn, bộ lọc nhanh `Tất cả` | `Đang chạy`, nút xóa lọc khi đang lọc), danh sách phiên phân 3 nhóm **Đã ghim**, **Đang hoạt động** (`running` / `waiting_permission`), và **Gần đây**; mỗi thẻ phiên hiện tiêu đề, tên project, badge agent, badge trạng thái và label chips; đánh dấu nổi bật phiên đang chọn.
    - **Cột 3 — Chat Stream Viewer (`flex_1`, cuộn độc lập):** thanh tiêu đề phiên (tiêu đề, `project · agent · model`, badge lifecycle, nút ẩn/hiện toàn bộ khối Thinking), luồng tin nhắn phân biệt rõ `user` / `assistant` / `system`, hiển thị chip tên file đính kèm gọn nếu tin nhắn có `attachments`, khối `Thinking` đóng/mở được theo từng tin nhắn, nhóm `Tool calls` gọn (hiển thị tên tool + tóm tắt đối số, bấm mở rộng xem chi tiết JSON), nút `Tải thêm tin nhắn cũ` (mặc định hiển thị 30 tin nhắn gần nhất của phiên).
  - Bổ sung menu macOS cơ bản và phím tắt: `Cmd+Q` (thoát app), `Cmd+W` (đóng cửa sổ), `Cmd+R` (tải lại dữ liệu từ đĩa), `Cmd+B` (ẩn/hiện Sidebar).
  - Tách toàn bộ logic lọc, phân nhóm, sắp xếp, phân trang và chọn phiên ra struct Rust thuần (`WorkspaceState`) có unit test đầy đủ không cần GPU.

### Non-Goals (Chặng 1)
- Chưa hỗ trợ ghi/sửa/xóa dữ liệu vào `hub.db` (chưa gửi prompt, chưa sửa tiêu đề/label/pin/lifecycle, chưa xóa phiên).
- Chưa tích hợp ô nhập text tìm kiếm trong GPUI (do `gpui` thuần `0.2.2` chưa có TextInput/IME có sẵn; lọc ở Chặng 1 dùng click Project / Lifecycle / Label / Trạng thái, còn ô nhập liệu sẽ xây ở Chặng 2 cùng composer). *(Đề xuất của mình)*
- Chưa render Markdown phức tạp (bảng, syntax highlight code); hiển thị text giữ ngắt dòng rõ ràng, tách riêng khối Thinking và Tool call.
- Chưa chạy agent, chưa mở HTTP/WS server, chưa có Kanban Tasks / Workflows / PRs.

### Anti-Goals
- **Tuyệt đối không mở SQLite ở chế độ ghi** và không chạy câu lệnh `DELETE` cleanup trên `~/.agent-manager/hub.db` (đảm bảo an toàn 100% khi `agent-manager` Go chạy song song).
- **Không đọc toàn bộ file `transcript.jsonl` lúc khởi động** (trên máy có >2.000 phiên Antigravity — đọc hàng loạt sẽ làm đơ app); chỉ đọc `transcript.jsonl` đúng lúc người dùng chọn mở phiên.
- **Không kéo thêm `gpui-component`, `tokio`, `axum`** ở Chặng 1.

---

## 3. Ràng buộc kỹ thuật & Dependencies

- Giữ đúng ranh giới 1 chiều trong `AGENTS.md`: `app -> core` (và `server` chưa đổi ở Chặng 1).
- Dependencies thêm vào `[workspace.dependencies]` trong `Cargo.toml` gốc (chỉ dùng trong `crates/core`):
  - `rusqlite = { version = "0.32", features = ["bundled"] }` *(đóng gói sẵn SQLite để hỗ trợ ổn định read-only + WAL trên mọi máy macOS mà không lệ thuộc bản hệ thống)*. *(Đề xuất của mình)*
  - `serde = { version = "1", features = ["derive"] }`
  - `serde_json = "1"`
- Mở mọi SQLite DB bằng `Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)` kèm `busy_timeout(Duration::from_secs(5))` (khớp `.timeout 5000` của Go, tránh lỗi `database is locked (5)` khi `agent-manager` đang ghi song song).
- Xử lý thiếu file duyên dáng: nếu `~/.agent-manager/hub.db` hoặc `~/.gemini/antigravity/conversation_summaries.db` chưa tồn tại, trả về snapshot rỗng kèm thông báo hướng dẫn gọn trên giao diện, tuyệt đối không panic.
- Xử lý JSON chịu lỗi: các trường mới/lạ từ `agent-manager` không làm hỏng bước deserialize (`#[serde(default)]` trên mọi trường tùy chọn; `AgentType` dùng `#[serde(other)]` / custom deserialize để giữ lại giá trị chuỗi lạ thành `AgentType::Other(String)`).

---

## 4. Các hướng tiếp cận đã cân nhắc (Approaches)

| Hướng tiếp cận | Mô tả | Đánh đổi |
| :--- | :--- | :--- |
| **Cách 1 — `gpui` thuần (`0.2.2`), chia 2 nhịp 1A → 1B (Đã chọn)** | Giữ nguyên `gpui = "0.2.2"`, tự dựng layout 3 cột, scroll container, thẻ phiên, khối chat/thinking/tool. | Học trọn vẹn cơ chế gốc của GPUI (`div`, flex, scroll, `Entity`, `Action`/keybindings), không nâng/đổi bản GPUI; chưa có sẵn ô TextInput ở Chặng 1 (lọc bằng click). |
| **Cách 2 — Thêm `gpui-component` ngay ở Chặng 1** | Kéo thư viện UI ngoài để có sẵn Input, Resizable pane, Scrollbar, Badge. | Giao diện giống bản React nhanh hơn, nhưng phát sinh phụ thuộc bản GPUI mới hơn `0.2.2` và thêm nhiều khái niệm thư viện khi đang mới học GPUI. |

**Lựa chọn của bạn:** **Cách 1** (`gpui` thuần).

---

## 5. Thiết kế chi tiết

### 5.1. Nhịp 1A — `crates/core` (Read-Only Data Layer)

Tổ chức module trong `crates/core/src/`:
- `lib.rs`: Giữ `AppInfo` (Chặng 0) và re-export các module `models`, `hub_reader`, `antigravity`, `workspace`.
- `models.rs`:
  - `AgentType`: `Antigravity`, `OpenCode`, `Codex`, `Cline`, `Cursor` (nhãn hiển thị `"Grok Build"`), `Devin`, `Other(String)` (serialize/deserialize khớp `"antigravity"`, `"opencode"`, `"codex"`, `"cline"`, `"cursor"`, `"devin"`).
  - `SessionStatus`: `Running`, `WaitingPermission`, `Idle`, `Error` (mặc định `Idle` nếu thiếu/lạ).
  - `SessionLifecycleState`: `Active`, `OnHold`, `Complete`, `Dropped`.
  - `Project { id, name, path, node_id, source, created_at_ms }`
  - `SessionLabel { id, name, color }`
  - `SessionGroup { id, project_id, name }`
  - `PromptAttachment { id, kind, name, rel_path, mime_type, size_bytes, is_image }`
  - `Session`: `id`, `node_id`, `agent_type`, `workspace_path`, `project_name`, `title`, `status`, `summary`, `activity`, `parent_session_id`, `label_ids`, `group_id`, `pinned_at_ms`, `lifecycle_state`, `model`, `last_completed_at_ms`, `updated_at_ms` *(timestamp lưu dạng `i64` epoch milliseconds để không cần thêm crate `chrono`/`time` ở Chặng 1 — xem mục 5.3)*. *(Đề xuất của mình)*
  - `ChatMessage`: `id`, `session_id`, `step_index`, `role`, `content`, `attachments`, `thinking`, `tool_name`, `tool_args`, `agent_type`, `model`, `is_branch_context`, `created_at_ms`.
  - `WorkspaceSnapshot`: `projects`, `labels`, `groups`, `sessions`, `warnings` (danh sách cảnh báo non-fatal, ví dụ thiếu DB hoặc dòng JSON hỏng).
- `hub_reader.rs`:
  - `HubData`: đọc từ `hub.db` với `SELECT bucket, id, payload FROM kv_records WHERE bucket IN ('project', 'hidden_project', 'session', 'session_title', 'session_project', 'session_pin', 'session_label_def', 'session_labels', 'session_group_def', 'session_group', 'session_lifecycle', 'session_parent', 'session_completed_at', 'deleted_session', 'session_agent_meta')`.
  - Riêng `message` và `session_branch` **không tải toàn bộ lúc mở app**: cung cấp hàm `load_hub_messages(db_path, session_id)` query trực tiếp `WHERE bucket = 'message' AND id LIKE '<escaped_session_id>:%' ESCAPE '\'` và `WHERE bucket = 'session_branch' AND id = ?1`.
  - Áp dụng đúng logic lọc/overlay của Go:
    - Bỏ qua mọi phiên nằm trong `deleted_session` hoặc là peer của phiên multi-agent (`session_agent_meta.peerSessions`).
    - Áp dụng ghi đè `session_title`, `session_project`, `session_pin`, `session_labels`, `session_group`, `session_lifecycle`, `session_parent`, `session_completed_at`.
    - Bỏ qua phiên có `project_name` hoặc `workspace_path` nằm trong `hidden_project` (so sánh lowercase).
- `antigravity.rs`:
  - `load_conversation_summaries(db_path, limit = 300, now_ms)`: đọc `conversation_summaries.db` (thử câu SQL có `project_id`, fallback câu legacy không có `project_id` giống `summaries.go`), đọc đủ `conversation_id`, `title`, `workspace_uris`, `status`, `project_id`, `parent_conversation_id`, `nesting_depth`, `not_fully_idle`, `killed`, `last_modified_time`; decode `workspace_uris` (mảng JSON `file://...`, URL-unescape) ra `primary_workspace_path` + `primary_project_name`, lọc bỏ subagent (`parent_conversation_id != ""` hoặc `nesting_depth > 0`), chuyển `last_modified_time` (hỗ trợ epoch giây, epoch ms, hoặc chuỗi RFC3339) về epoch ms thống nhất.
  - Quy tắc suy diễn `SessionStatus` từ `conversation_summaries.db` (khớp `internal/node/agent.go` với ngưỡng `staleNotFullyIdleWindow = 10 phút`):
    - `killed == true` → `Idle`
    - `status == "CASCADE_RUN_STATUS_RUNNING"` → `Running`
    - `status == "CASCADE_RUN_STATUS_IDLE" && not_fully_idle && (now_ms - updated_at_ms) < 600_000` → `Running`
    - `status` chứa `"ERROR"` → `Error`
    - Còn lại → `Idle`
  - `parse_transcript(transcript_path, session_id)`: đọc từng dòng JSONL trong `transcript.jsonl`, theo dõi `effective_step` khi `step_index` bị reset giữa phiên (giống `effectiveStepTracker` trong `transcript.go`), khôi phục nội dung bị cắt (`truncated_fields` có `"content"` hoặc khớp `<truncated \d+ bytes>`) từ `transcript_full.jsonl` cùng thư mục, lọc bỏ `GENERIC` / `SYSTEM` nội bộ, tách `<USER_REQUEST>...</USER_REQUEST>` cho tin nhắn `user`, trích `content` / `thinking` / `tool_calls[0]` (`name` + `args` JSON), sắp xếp tăng dần theo `step_index`.
- `workspace.rs`:
  - `WorkspacePaths { hub_db: PathBuf, antigravity_summaries_db: PathBuf, antigravity_brain_dir: PathBuf }` với `WorkspacePaths::from_home(home_dir: &Path)`.
  - `load_workspace_snapshot(paths: &WorkspacePaths) -> Result<WorkspaceSnapshot, CoreError>`:
    1. Đọc `hub.db` (nếu tồn tại).
    2. Đọc `conversation_summaries.db` (nếu tồn tại) và chuyển thành `Session` với `AgentType::Antigravity`.
    3. Quy tắc hợp nhất (khớp `internal/store/sqlite.go:354-364`, tránh trạng thái `"running"` bị đóng băng từ bản ghi cũ trong `hub.db`):
       - **Phiên `OpenCode`, `Codex`, `Other`, và phiên multi-agent** (có `session_agent_meta.peerSessions` không rỗng): lấy bản ghi chính từ `hub.db`.
       - **Phiên `Antigravity` đơn (không phải multi-agent):** lấy nguồn chính từ `conversation_summaries.db` (`title`, `workspace_path`, `project_name`, `status`, `updated_at_ms`), bỏ qua dòng `bucket = 'session'` cũ của nó trong `hub.db` khi `conversation_summaries.db` khả dụng (chỉ fallback sang `hub.db` nếu máy không có `conversation_summaries.db`).
       - **Lớp overlay người dùng từ `hub.db`** (`session_title`, `session_project`, `session_pin`, `session_labels`, `session_group`, `session_lifecycle`, `session_parent`, `deleted_session`, `hidden_project`): luôn phủ lên **mọi** phiên sau khi hợp nhất.
    4. Khử trùng bản ghi `agy-*` khi đã có phiên thật trùng `(project_name.to_lowercase(), title.trim().to_lowercase())`.
    5. Tổng hợp danh sách `projects` (gộp `project` trong `hub.db` với các `project_name` xuất hiện trong `sessions`, trừ `hidden_project`), sắp xếp theo tên; sắp xếp `sessions` giảm dần theo `updated_at_ms`.
  - `load_session_messages(paths: &WorkspacePaths, session: &Session) -> Result<Vec<ChatMessage>, CoreError>`:
    - Nếu `session.agent_type == AgentType::Antigravity`: ưu tiên đọc `<brain_dir>/<session.id>/.system_generated/logs/transcript.jsonl`; nếu file không tồn tại hoặc rỗng thì fallback đọc `load_hub_messages(&paths.hub_db, &session.id)`.
    - Các agent khác (`OpenCode`, `Codex`, `Other`): đọc `load_hub_messages(&paths.hub_db, &session.id)`.

### 5.2. Nhịp 1B — `crates/app` (Giao diện 3 cột GPUI thuần)

Tổ chức module trong `crates/app/src/`:
- `main.rs`:
  - Khởi tạo GPUI `Application::new()`, đăng ký actions (`Quit`, `CloseWindow`, `ReloadWorkspace`, `ToggleSidebar`), gắn menu macOS và keybindings (`cmd-q`, `cmd-w`, `cmd-r`, `cmd-b`).
  - Mở cửa sổ `1280×820` căn giữa, tiêu đề `"Agent Desk"`, gọi `cx.activate(true)` và thoát sạch khi đóng hết cửa sổ.
- `state.rs` *(pure Rust state — unit test đầy đủ không cần GPU)*:
  - `WorkspaceState`:
    - Dữ liệu: `snapshot: WorkspaceSnapshot`, `messages_by_session: HashMap<String, Vec<ChatMessage>>` (cache phiên đã đọc), `load_error: Option<String>`.
    - Trạng thái lọc & UI: `sidebar_collapsed: bool`, `selected_project: Option<String>`, `selected_lifecycle: Option<SessionLifecycleState>`, `selected_label_id: Option<String>`, `only_active: bool`, `selected_session_id: Option<String>`, `visible_message_limit: usize` (mặc định `30`, mỗi lần bấm `Tải thêm` tăng thêm `30`), `expanded_thinking: HashSet<String>` (theo `message.id`), `expanded_tools: HashSet<String>` (theo `message.id`), `show_all_thinking: bool`.
    - Các hàm thuần để test:
      - `project_entries()` → danh sách project kèm số phiên.
      - `lifecycle_counts()` / `label_counts()` → đếm trong phạm vi project đang chọn (giống `DesktopSidebar.tsx`).
      - `filtered_sessions()` và `partitioned_sessions()` → trả về 3 nhóm `(pinned, active, recent)` theo đúng thứ tự: phiên ghim xếp theo `pinned_at` mới nhất; phiên đang hoạt động (`Running`/`WaitingPermission`) và gần đây xếp theo `updated_at` mới nhất.
      - `select_default_session()` → ưu tiên giữ `selected_session_id` nếu còn khớp lọc, ngược lại chọn phiên đầu tiên của `pinned` → `active` → `recent`.
      - `visible_messages()` → trả về `(slice_messages, hidden_older_count)` cho phiên đang chọn.
      - `toggle_thinking(msg_id)`, `toggle_tool(msg_id)`, `clear_filters()`.
- `view.rs` *(chỉ dựng layout GPUI, gắn `cx.listener(...)` và gọi `cx.notify()`)*:
  - Dựng khung ngang 3 cột (`flex_row().size_full()`):
    - Cột 1 (`render_sidebar`): cố định `w(px(240.0))` khi mở, ẩn hoàn toàn khi `sidebar_collapsed == true`; danh sách cuộn dọc `overflow_y_scroll()`.
    - Cột 2 (`render_inbox`): cố định `w(px(320.0))`, viền phải `1px`, header cao `52px`, danh sách thẻ phiên cuộn dọc độc lập.
    - Cột 3 (`render_chat`): `flex_1()`, header cao `52px`, vùng tin nhắn cuộn dọc độc lập; hiển thị trạng thái trống rõ ràng khi chưa có phiên hoặc phiên chưa có tin nhắn; hiển thị banner cảnh báo gọn nếu `load_error` hoặc `snapshot.warnings` không rỗng.
  - Khi người dùng chọn một phiên mới (hoặc lúc khởi động tự chọn phiên mặc định): gọi `load_session_messages` nếu chưa có trong `messages_by_session`, lưu cache và `cx.notify()`. Khi bấm `Tải lại` (`Cmd+R`): tải lại `WorkspaceSnapshot`, xóa cache tin nhắn và nạp lại phiên đang chọn.

### 5.3. Các lựa chọn mặc định (đề xuất của mình để bạn kiểm tra)

- **Không thêm crate `chrono` hay `time` ở Chặng 1:** chuẩn hóa timestamp về `i64` epoch milliseconds (tự viết 1 helper parse ISO-8601/RFC3339 gọn + unit test, hỗ trợ cả epoch giây/ms từ `conversation_summaries.db`), giúp giữ dependency cực gọn (`rusqlite`, `serde`, `serde_json`).
- **Tải tin nhắn đồng bộ theo phiên đang chọn (lazy per-session):** mở 1 file `transcript.jsonl` hoặc query `hub.db` cho 1 phiên chỉ tốn vài ms, đủ mượt ở Chặng 1 mà chưa cần kéo thêm `tokio`; khi sang Chặng 2 (streaming agent) sẽ chuyển sang async background task.
- **Nhóm Tool calls liền kề trên Chat Stream:** hiển thị mỗi tin nhắn tool dạng thẻ gọn 1 dòng (`[Tool] <tool_name> — <tóm tắt ngắn>`, bấm để bung `tool_args`) để dễ đọc như bản web mà giữ code GPUI đơn giản, dễ học.
- **`parent_session_id` và `group_id` (`SessionGroup`) trong Chặng 1:** nạp sẵn đầy đủ vào model ở `crates/core` (1A) để không thiếu dữ liệu khi đọc `hub.db`, nhưng **Cột 1 và Cột 2 ở Chặng 1 (1B) giữ dạng danh sách phẳng (flat)** — phần lồng nhóm theo project ở Sidebar và cây hội thoại cha–con 1 cấp để sang Chặng 4 đúng lộ trình tổng thể.

---

## 6. Phần để ngỏ cho người triển khai (Left to the Builder)

- Bảng màu Dark theme cụ thể (nhất quán với nền `#18181b` / `#27272a` của Chặng 0, đường kẻ mảnh `#27272a`/`#3f3f46`, màu badge trạng thái và 8 màu label khớp `ValidLabelColors`: `blue`, `red`, `purple`, `amber`, `green`, `teal`, `pink`, `slate`).
- Chiến lược định dạng thời gian tương đối ngắn gọn cho thẻ phiên (ví dụ `Vừa xong`, `5p`, `2g`, `3 ngày`) dựa trên `updated_at_ms`.
- Chia nhỏ các task trong kế hoạch triển khai thành 2 cụm rõ ràng (Nhịp 1A: `crates/core` → Nhịp 1B: `crates/app`), mỗi task kèm đủ unit test TDD.
