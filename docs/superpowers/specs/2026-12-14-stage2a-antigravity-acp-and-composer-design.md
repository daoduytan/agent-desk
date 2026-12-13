# Thiết kế Nhịp 2A — Chat & Duyệt Lệnh Thật với Antigravity (ACP stdio + GPUI Composer)

- **Ngày:** 2026-12-14
- **Repo đích:** `agent-desk-with-rust`
- **Dự án tham chiếu:** `../agent-manager/internal/node/antigravity/acp.go`
- **Phạm vi:** Nhịp **2A** trong 4 nhịp của Chặng 2 (`2A Antigravity ACP + Composer` → `2B Git Diff` → `2C Đa Agent + Queue + Model/Skill` → `2D Hooks + Question Wizard + Auto-Approve`).

---

## 1. Mục tiêu & Lý do (Intent & Why)

Ở Chặng 1, `agent-desk` đã đọc được dữ liệu thật từ `hub.db` và Antigravity ở chế độ chỉ đọc (read-only) với giao diện 3 cột mượt. Nhịp **2A** biến `agent-desk` thành **trình chat tương tác thật với Antigravity** ngay trên macOS desktop:
- Tạo phiên Antigravity mới theo Project đang chọn hoặc tiếp tục chat trên phiên Antigravity có sẵn thông qua giao thức chuẩn **ACP JSON-RPC 2.0 over stdio** (`agy acp --app-data-dir antigravity --process-per-session --sandbox --stdio`).
- Nhận stream tiến độ / nội dung trả lời realtime, bấm **Dừng** giữa chừng, và **duyệt (`Cho phép` / `Từ chối`)** các yêu cầu `session/request_permission` ngay trên khung chat GPUI.
- Giữ `~/.agent-manager/hub.db` **100% read-only** (an toàn tuyệt đối khi chạy song song với `agent-manager` Go), vì bản thân `agy acp` đã tự ghi phiên và lịch sử vào `~/.gemini/antigravity/conversation_summaries.db` và `transcript.jsonl`.

---

## 2. Goals, Non-Goals & Anti-Goals

### Goals
- **`crates/core` — Lõi ACP JSON-RPC 2.0 over stdio (`std`-only, không cần `tokio`):**
  - Định nghĩa wire schema JSON-RPC 2.0 & parser khớp `acp.go`: `initialize`, `session/new`, `session/load`, `session/prompt`, `session/cancel`, `session/update`, `session/request_permission`.
  - Trừu tượng hoá transport (`AcpTransport` gồm `Read` + `Write` + `shutdown/kill`) để toàn bộ giao thức ACP được unit test bằng fake pipe trong bộ nhớ mà không cần chạy binary `agy`.
  - `AcpManager` quản lý 1 tiến trình `agy acp --app-data-dir antigravity --process-per-session --sandbox --stdio` (tắt `--sandbox` chỉ khi `disable_sandbox = true` trong `AcpConfig`, khớp `acp.go:669-673`) khởi chạy lười (lazy start), tự tìm binary `agy` (`$HOME/.local/bin/agy`, `PATH`, `/opt/homebrew/bin/agy`, `/usr/local/bin/agy`), theo dõi phiên đã `session/load`, turn đang chạy (có cờ hủy `AtomicBool` cho các lệnh RPC đang chờ) và danh sách permission đang chờ duyệt, phát sự kiện `AcpEvent` qua channel (`std::sync::mpsc`).
  - Hỗ trợ đầy đủ 4 thao tác: `start_session(workspace_path, prompt)`, `send_prompt(session_id, workspace_path, prompt)`, `cancel_session(session_id)`, `decide_permission(perm_id, allow)`.
  - Đóng tiến trình con `agy acp` sạch sẽ khi `AcpManager` bị `Drop` (không để zombie process).
- **`crates/app` — Composer thuần GPUI + Stream realtime + Permission Card:**
  - `ComposerState` thuần Rust (unit test không cần GPU): buffer UTF-8, con trỏ byte offset an toàn ký tự, vùng chọn (`selection`), vùng tổ hợp IME (`marked_range` cho bộ gõ tiếng Việt Telex/VNI trên macOS), chỉnh sửa text, di chuyển con trỏ, lấy & xoá prompt.
  - `ComposerView` (`Entity<ComposerView>` implement `Render` + `EntityInputHandler`): gắn `ElementInputHandler` khi paint để gõ tiếng Việt native, hỗ trợ `Cmd+V` dán / `Cmd+C` copy / `Cmd+X` cắt / `Cmd+A` chọn hết, `Enter` gửi prompt, `Shift+Enter` xuống dòng, và thanh nút **`Gửi`** / **`Dừng`**.
  - Nút **`+ Phiên mới`** ở đầu Cột 2 (Session Inbox) mở chế độ soạn phiên mới cho Project đang chọn (hoặc Project đầu tiên có đường dẫn hợp lệ).
  - Hiển thị **bong bóng streaming realtime** ở đáy Cột 3 khi turn đang chạy (tin nhắn user optimistic + văn bản/thinking/trạng thái hoạt động đang stream); khi nhận `TurnCompleted`, tự tải lại `WorkspaceSnapshot` và `transcript.jsonl` để đồng bộ dữ liệu thật từ đĩa.
  - Hiển thị **Permission Card** ngay phía trên Composer khi phiên đang mở có yêu cầu `session/request_permission` đang chờ (hiển thị tên tool, tóm tắt, chi tiết `args_json` đóng/mở được, nút **`Cho phép`** và **`Từ chối`**), đồng thời đổi trạng thái thẻ phiên ở Cột 2 thành **`Cần duyệt`**.

### Non-Goals (Nhịp 2A)
- Không mở ghi `~/.agent-manager/hub.db` (giữ read-only 100%).
- Không kéo thêm `tokio` hay `gpui-component` vào workspace.
- Chưa gửi prompt tới OpenCode / Codex / Cline / Grok Build / Devin **và** chưa gửi prompt vào phiên **đa agent** (`session.is_multi_agent == true`, vì phiên đa agent đọc lịch sử từ `hub.db` đang read-only ở 2A): các phiên này khóa nút gửi và hiển thị gợi ý ngắn (`"Chặng 2A hỗ trợ chat trực tiếp với Antigravity"` hoặc `"Phiên đa agent sẽ được hỗ trợ chat ở Nhịp 2C"`).
- Chưa có Message Queue (khi phiên đang chạy turn, ô Composer hiển thị trạng thái đang chạy + nút `Dừng`, chưa xếp hàng tin nhắn kế tiếp — để sang 2C), chưa chọn Model/Skill (2C), chưa có Git Diff Viewer (2B), chưa có Hooks CLI / Question Wizard / Auto-Approve (2D).
- Chưa có fallback chạy CLI `agy --conversation` khi `session/load` lỗi (hiển thị lỗi rõ trên banner để giữ 2A gọn). *(Đề xuất của mình)*

### Anti-Goals
- **Không block UI thread của GPUI:** mọi thao tác spawn process, `initialize`, `session/new`, `session/load`, `session/prompt` đều chạy trên worker thread nền và báo về UI qua `AcpEvent`.
- **Không để rò rỉ tiến trình `agy acp`:** khi người dùng bấm `Cmd+Q` hoặc đóng cửa sổ cuối cùng, phải hủy pending permissions, đóng stdin và terminate tiến trình con sạch sẽ.
- **Không nuốt phím tắt toàn cục:** khi focus nằm trong `ComposerView`, `Cmd+Q`, `Cmd+W`, `Cmd+R`, `Cmd+B` vẫn hoạt động bình thường.

---

## 3. Ràng buộc kỹ thuật & Dependencies

- **Không thêm dependency ngoài mới** ở Nhịp 2A! (`crates/core` dùng `std::process`, `std::thread`, `std::sync::{Arc, Mutex, Condvar, mpsc}`, `serde`, `serde_json` đã có; `crates/app` dùng `gpui = "0.2.2"` sẵn có gồm `EntityInputHandler`, `ElementInputHandler`, `cx.spawn`, `cx.background_executor()`, `cx.read_from_clipboard()`, `cx.write_to_clipboard()`).
- Giữ đúng chiều phụ thuộc `AGENTS.md`: `app -> core` (`crates/core` tuyệt đối không phụ thuộc `gpui`; `crates/server` chưa đổi).
- Toàn bộ giao thức ACP phải được kiểm thử bằng unit test trên transport giả lập trong bộ nhớ (không phụ thuộc binary `agy` thật trong `cargo test`).
- Đạt đủ 4 cổng kiểm tra `AGENTS.md`: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk`.

---

## 4. Các hướng tiếp cận đã cân nhắc (Approaches)

| Hướng tiếp cận | Mô tả | Đánh đổi |
| :--- | :--- | :--- |
| **Cách 1 — Lõi ACP `std`-only + giữ `hub.db` read-only + Composer `EntityInputHandler` (Đã chọn)** | Viết ACP JSON-RPC over stdio bằng `std::process`/`std::thread`/`mpsc`, để `agy acp` tự ghi `conversation_summaries.db`/`transcript.jsonl`, và xây `ComposerView` bằng `gpui` thuần (`EntityInputHandler`). | Gọn nhẹ, không thêm `tokio`, 0 rủi ro xung đột ghi SQLite với bản Go, gõ được tiếng Việt IME; chưa ghi overlay metadata vào `hub.db` ở 2A. |
| **Cách 2 — Kéo `tokio` & mở ghi trực tiếp `hub.db` ngay ở 2A** | Dùng `tokio::process` và ghi đồng thời session/message/permission vào `hub.db`. | Giống hệt Go ngay lập tức nhưng tăng rủi ro tranh chấp WAL lock với bản Go đang chạy song song và làm Nhịp 2A phình quá lớn. |

**Lựa chọn của bạn:** **Cách 1**.

---

## 5. Thiết kế chi tiết

### 5.1. `crates/core/src/acp/` — Lõi Antigravity ACP

Tổ chức 3 file gọn dưới `crates/core/src/acp/`:
- `mod.rs`: re-export `wire`, `client`, `manager` và các kiểu công khai (`AcpConfig`, `AcpEvent`, `AcpManager`, `AcpUpdateKind`, `PendingPermissionInfo`, `resolve_agy_binary`).
- `wire.rs`:
  - Kiểu JSON-RPC 2.0: `RpcRequest`, `RpcNotification`, `RpcOutgoingResponse`, `RpcIncoming`, `RpcError`.
  - Struct & parser cho:
    - `initialize`: `{"protocolVersion": 1, "clientCapabilities": {}}`
    - `session/new`: `{"cwd": workspace_path, "mcpServers": []}` → trả về `sessionId`
    - `session/load`: `{"sessionId": session_id, "cwd": workspace_path, "mcpServers": []}`
    - `session/prompt`: `{"sessionId": session_id, "prompt": [{"type": "text", "text": prompt}]}`
    - `session/cancel`: notification không có `id`, `{"sessionId": session_id}`
    - `session/request_permission`: trích `sessionId`, `toolCall` (`kind`/`title`/`rawInput`), `options`, chạy `select_permission_options` theo đúng thứ tự ưu tiên của Go (`allow_once` → `allow_always` → tên chứa allow/approve/accept/yes → option đầu; `reject_once` → `reject_always` → tên chứa reject/deny/cancel/no → option cuối nếu khác allow).
    - `session/update`: phân loại `sessionUpdate` thành `AcpUpdateKind`:
      - `AgentMessageChunk` (khớp `"agent_message_chunk"` hoặc chứa `"message"`) → nối delta text vào nội dung assistant đang stream.
      - `AgentThoughtChunk` (khớp `"agent_thought_chunk"` hoặc chứa `"thought"` / `"thinking"`) → nối delta vào khối thinking đang stream.
      - `ToolActivity` (khớp `"tool_call"` / `"tool_call_update"` hoặc chỉ có `title`) → cập nhật dòng hoạt động (`activity`) đang chạy.
      - `OtherSummary` → fallback trích text/title (khớp `extractSessionUpdateSummary`).
- `client.rs`:
  - Trait `AcpStarter: Send + Sync`: `fn start(&self, binary: &str, args: &[String]) -> Result<AcpTransport, CoreError>` để dễ mock bằng `std::io::pipe` / channel-backed `Read`+`Write` trong unit test.
  - `DefaultAcpStarter`: chạy `Command::new(binary).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())` (hoặc thu stderr ngắn để báo lỗi khởi động rõ).
  - `resolve_agy_binary(home_dir: Option<&Path>, path_env: Option<&OsStr>) -> Option<PathBuf>`: kiểm tra theo thứ tự `$HOME/.local/bin/agy` → các thư mục trong `PATH` → `/opt/homebrew/bin/agy` → `/usr/local/bin/agy`.
  - `AcpProcess`: giữ writer bọc `Mutex<Box<dyn Write + Send>>`, map `pending_calls: Mutex<HashMap<u64, mpsc::Sender<Result<Value, String>>>>`, và 1 reader thread đọc từng dòng JSON từ stdout:
    - Nếu message có `id` và **không có** `method` → ghép trả lời vào `pending_calls`.
    - Nếu message có `id` và **có** `method` → server-initiated request (`session/request_permission`), đẩy callback vào handler của manager (trả `-32601` nếu method lạ).
    - Nếu message **không có** `id` và **có** `method` → server notification (`session/update`), đẩy callback vào handler của manager.
    - Khi stdout EOF / lỗi đọc → đánh thức mọi `pending_calls` bằng lỗi kết nối đóng và phát sự kiện `ProcessExited`.
- `manager.rs`:
  - `AcpManager`:
    - Khởi tạo nhận `AcpConfig { binary_path: Option<PathBuf>, app_data_dir: String /* "antigravity" */, disable_sandbox: bool /* false */, starter: Arc<dyn AcpStarter> }` và trả về `(AcpManager, mpsc::Receiver<AcpEvent>)`.
    - `ensure_process()`: lazy-start `agy acp --app-data-dir <app_data_dir> --process-per-session [--sandbox] --stdio` và gửi `initialize` 1 lần; nếu tiến trình cũ đã thoát thì tự khởi tạo lại ở lần gọi kế tiếp.
    - RPC call có hỗ trợ hủy (`call_with_cancel(method, params, cancel_flag: &AtomicBool, timeout)`): chờ response bằng `recv_timeout(50ms)` kết hợp kiểm tra `cancel_flag`, giúp `cancel_session` thoát ngay cả khi worker đang chờ `initialize` hoặc `session/load`.
    - `start_session(workspace_path, prompt) -> Result<(), CoreError>`: chạy trên worker thread: `ensure_process()` → gọi `session/new` lấy `session_id`; nếu thất bại trước khi có `session_id` (thiếu `agy`, `initialize` lỗi, `session/new` lỗi) thì phát `AcpEvent::SessionCreateFailed { workspace_path, prompt, error }`; nếu thành công thì phát `AcpEvent::SessionCreated { session_id, workspace_path, project_name, prompt }` → đánh dấu `loaded_sessions.insert(session_id)` → chạy `session/prompt` → phát `AcpEvent::TurnCompleted { session_id, cancelled, error }`.
    - `send_prompt(session_id, workspace_path, prompt) -> Result<(), CoreError>`: kiểm tra phiên chưa có turn đang chạy (nếu đang chạy trả `Err("Phiên này đang xử lý yêu cầu khác")`), tạo `Arc<AtomicBool>` cancel flag, đánh dấu active turn và phát `TurnStarted`, trên worker thread: `ensure_process()` → nếu chưa có trong `loaded_sessions` thì gọi `session/load` trước → gọi `session/prompt` → khi xong xoá active turn và phát `AcpEvent::TurnCompleted { session_id, cancelled, error }`.
    - `cancel_session(session_id) -> Result<(), CoreError>`: bật `cancel_flag` của active turn, gửi notification `session/cancel` cho `session_id`, đồng thời gửi JSON-RPC response `outcome: cancelled` cho mọi pending permission thuộc `session_id` đó.
    - `decide_permission(perm_id, allow) -> Result<(), CoreError>`: lấy `PendingPermission` từ map, gửi JSON-RPC response `outcome: selected { optionId }` (hoặc `cancelled` nếu thiếu optionId tương ứng) qua stdin, phát `AcpEvent::PermissionResolved`.
    - `shutdown()` & `impl Drop`: hủy mọi pending permission, đóng stdin và kết thúc tiến trình con sạch sẽ.

### 5.2. `crates/app` — Composer, Live Stream & Permission Card

- `crates/app/src/composer.rs`:
  - `ComposerState` *(pure Rust, không phụ thuộc GPUI, unit test đầy đủ)*:
    - Fields: `content: String`, `selected_range: Range<usize>` (UTF-8 byte offsets), `marked_range: Option<Range<usize>>` (vùng IME đang gõ dở).
    - Helper chuyển đổi `utf16_offset <-> utf8_byte_offset` chính xác cho tiếng Việt nhiều byte và emoji (macOS `NSTextInputClient` giao tiếp với `EntityInputHandler` bằng UTF-16 code units!).
    - Các thao tác thuần: `replace_text_in_range_utf16`, `replace_and_mark_text_in_range_utf16`, `unmark_text`, `backspace`, `delete_forward`, `move_left`, `move_right`, `move_home`, `move_end`, `select_all`, `selected_text`, `insert_newline`, `take_trimmed_prompt`, `is_empty`.
  - `ComposerView` (`Entity<ComposerView>`):
    - Giữ `state: ComposerState`, `focus_handle: FocusHandle`, `placeholder: SharedString`, `disabled: bool`, `on_submit: Box<dyn Fn(String, &mut Window, &mut App)>`.
    - Implement `EntityInputHandler` (trả về `UTF16Selection`, `marked_text_range`, `text_for_range`, `replace_text_in_range`, `replace_and_mark_text_in_range`, `unmark_text`, `bounds_for_range`, `character_index_for_point`).
    - Dùng 1 custom `Element` nhỏ (`ComposerInputElement`) chỉ để lấy `bounds` lúc paint, gọi `window.handle_input(&self.focus_handle, ElementInputHandler::new(bounds, entity), cx)`, và vẽ text + vạch con trỏ (`caret`) / gạch chân vùng IME `marked_range` (hoặc vẽ từng dòng qua `window.text_system().shape_line` / đơn giản hóa vẽ text kèm caret). *(Đề xuất của mình — xem mục 5.3)*
    - Xử lý `on_key_down`:
      - `Enter` (không giữ `Shift`, và `marked_range.is_none()` để không gửi nhầm lúc đang xác nhận IME) → gọi `on_submit`.
      - `Shift+Enter` → `insert_newline()`.
      - `Backspace` / `Delete` / `Left` / `Right` / `Home` / `End` / `Cmd+A` / `Cmd+C` / `Cmd+V` / `Cmd+X` → thao tác trực tiếp trên `ComposerState` + `cx.read_from_clipboard()` / `cx.write_to_clipboard()`, gọi `cx.stop_propagation()` chỉ với phím đã xử lý (để `Cmd+Q/W/R/B` luôn nổi lên `AgentDeskView`!).
- `crates/app/src/state.rs`:
  - Thêm `StreamingTurn { user_prompt: String, assistant_text: String, thinking_text: String, activity: String, started_at_ms: i64 }`.
  - Thêm `NewSessionDraft { project_name: String, workspace_path: String, submitting: bool }`.
  - Thêm `ComposerEligibility`: `Enabled`, `DisabledNonAntigravity`, `DisabledMultiAgent`, `DisabledBusyLocalTurn`, `DisabledNoWorkspacePath`, `DisabledCreatingSession`.
  - Mở rộng `WorkspaceState`:
    - `streaming_turns: HashMap<String, StreamingTurn>` (chỉ đại diện cho turn do chính `AcpManager` của `agent-desk` đang chạy)
    - `pending_permissions: HashMap<String, PendingPermissionInfo>`
    - `synthetic_sessions: HashMap<String, Session>` (lưu phiên vừa tạo từ `SessionCreated` cho đến khi `conversation_summaries.db` đã xuất hiện phiên đó, để `replace_snapshot()` không làm mất phiên mới tạo hay đẩy `selected_session_id` sang phiên khác)
    - `session_errors: HashMap<String, String>` (lỗi turn theo từng phiên — giữ nguyên qua `replace_snapshot()`, chỉ xóa khi phiên gửi turn mới hoặc người dùng reload thủ công)
    - `new_session_draft: Option<NewSessionDraft>`
    - `is_local_turn_active(&self, session_id: &str) -> bool`: `self.streaming_turns.contains_key(session_id)` — **chỉ** cờ này bật nút **`Dừng`** và khóa gửi trùng trên cùng phiên.
    - `has_external_running_status(&self, session: &Session) -> bool`: `!self.is_local_turn_active(&session.id) && session.status == SessionStatus::Running` — khi đúng, **không khóa** Composer (tránh khóa nhầm phiên vừa xong còn trong cửa sổ 10 phút `not_fully_idle`), chỉ hiện dải nhắc nhẹ phía trên Composer: `"Phiên này đang có trạng thái hoạt động từ ứng dụng khác — bạn vẫn có thể gửi nếu phiên đã xong."`
    - `composer_eligibility(&self) -> ComposerEligibility`: kiểm tra draft đang `submitting`, phiên không phải `Antigravity`, `session.is_multi_agent`, `is_local_turn_active`, hoặc thiếu `workspace_path`.
    - `effective_session_status(&self, session: &Session) -> SessionStatus`: trả `WaitingPermission` nếu có pending permission cho `session.id`, else `Running` nếu có `streaming_turns`, else `Error` nếu có `session_errors`, else `session.status`.
    - `apply_acp_event(&mut self, event: AcpEvent, now_ms: i64) -> AcpUiEffect` (pure function, unit-tested!):
      - `SessionCreated`: thêm vào `synthetic_sessions`, tạo `StreamingTurn` ban đầu; nếu người dùng vẫn đang đứng ở `new_session_draft` thì tắt draft và chọn `session_id` mới (nếu người dùng đã chuyển sang xem phiên khác lúc đang tạo thì giữ nguyên lựa chọn hiện tại và tắt draft).
      - `SessionCreateFailed { prompt, error, .. }`: đặt `draft.submitting = false`, trả `restore_prompt: Some(prompt)` để `ComposerView` khôi phục lại nội dung người dùng vừa gõ (không mất chữ!) và hiển thị `load_error`.
      - `TurnCompleted { session_id, cancelled, error }`: xóa `streaming_turns[session_id]` và mọi pending permission còn sót của `session_id`; nếu `error.is_some()` thì ghi `session_errors.insert(session_id, err)`; trả cờ yêu cầu UI nạp lại `WorkspaceSnapshot` + `transcript.jsonl` (nếu `cancelled` hoặc `error` khiến đĩa chưa có tin nhắn mới, vẫn giữ lịch sử cũ + hiển thị lỗi rõ trên banner).
    - Thêm variant `ChatRow::StreamingTurn` ở cuối `build_chat_rows()` khi phiên đang chọn có `StreamingTurn` đang chạy!
- `crates/app/src/view.rs` & `crates/app/src/main.rs`:
  - `AgentDeskView` giữ `acp: Arc<AcpManager>` và `composer: Entity<ComposerView>`.
  - Khởi động 1 task nền bằng `cx.spawn` đọc `AcpEvent` từ receiver (chuyển nhận blocking `mpsc::Receiver` sang worker thread đẩy vào `async_channel` hoặc poll nhẹ qua `background_executor` — ưu tiên dùng `cx.background_executor().spawn(...)` chặn đọc `mpsc::recv()` trên background thread rồi nhảy về UI thread update `AgentDeskView` ngay lập tức, **0ms polling lag & 0% CPU lúc nhàn rỗi!**).
  - Bố cục Cột 2: thêm nút **`+ Mới`** ngay cạnh nút lọc ở header Inbox.
  - Bố cục Cột 3: `Header (52px)` → `Status Banners` → `Chat List (flex_1, gpui::list)` → `Permission Card(s)` (chỉ hiện khi phiên đang mở có pending permission) → `Composer Bar` (cố định đáy cột, hiển thị `ComposerView` + nút `Gửi` / `Dừng`).
  - Trong `main.rs`: đăng ký `cx.on_app_quit` gọi `acp.shutdown()` để đảm bảo `agy acp` luôn tắt sạch cùng app.

### 5.3. Các lựa chọn mặc định (đề xuất của mình để bạn kiểm tra)

- **Cách vẽ `ComposerInputElement` trong `gpui 0.2.2`:** dùng `window.text_system().shape_line(...)` trên từng dòng văn bản (tách theo `'\n'`) để đo chính xác vị trí con trỏ (`caret`), highlight vùng chọn (`selection`) và gạch chân vùng gõ tiếng Việt IME (`marked_range`), đồng thời hỗ trợ click chuột đặt con trỏ cơ bản — gọn trong ~250 dòng và không cần kéo bất kỳ thư viện ngoài nào.
- **Nhận `AcpEvent` không tốn CPU polling:** dùng 1 vòng lặp `cx.spawn` gọi `cx.background_executor().spawn(move || rx.recv()).await` (nhận ngay lập tức khi `AcpManager` gửi sự kiện, không sleep loop, không thêm crate async nào).
- **Tạo phiên mới (`+ Mới`) chọn project nào:** nếu người dùng đang lọc 1 Project ở Cột 1 thì dùng thẳng `workspace_path` của Project đó; nếu đang ở `Tất cả phiên` thì lấy `workspace_path` của phiên đang mở (hoặc Project đầu tiên có `path` hợp lệ trong `snapshot.projects`), và hiển thị rõ tên Project + đường dẫn ngay trên header phiên nháp để người dùng biết chắc đang tạo ở repo nào.

---

## 6. Phần để ngỏ cho người triển khai (Left to the Builder)

- Styling cụ thể cho `ComposerView` (viền focus xanh `#3b82f6`, chiều cao tối thiểu 2 dòng ~56px, tối đa ~140px có cuộn dọc khi prompt dài) và `PermissionCard` (tông vàng hổ phách `#f59e0b` nhất quán với badge `Cần duyệt`, nút `Cho phép` xanh `#16a34a`, nút `Từ chối` đỏ `#dc2626`).
- Cấu trúc chi tiết test fake stdio pipe cho `AcpClient` và `AcpManager` (dùng `std::io::pipe` hoặc channel-backed `Read`/`Write` tùy gọn nhất trên Rust 1.95).
- Chi tiết xử lý `session/new` / `session/prompt` khi người dùng chuyển sang xem phiên khác lúc turn đang chạy (turn vẫn chạy nền, `AcpEvent` vẫn cập nhật vào `streaming_turns[session_id]` và `pending_permissions`, chuyển lại phiên đó thấy ngay tiến độ mới nhất).
