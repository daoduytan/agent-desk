# Stage 2F-5 — Codex ngang Cline — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Thêm Codex vào đa agent ở mức ngang Cline: tạo phiên, streaming, thẻ quyền, câu hỏi, Stop, gửi tiếp, lưu lịch sử `state.db` trên Desktop GPUI và PWA.

**Architecture:** Module mới `crates/core/src/codex/` chạy một tiến trình dùng chung `codex app-server --stdio` (JSON-RPC 2.0 newline-delimited, lười khởi động). `CodexManager` tái dùng `AcpStarter`/`AcpTransport`/`AcpEvent`/`StartSessionOptions`/`SendPromptOptions`, nên `AgentRuntime` chỉ thêm routing theo tiền tố `codex-`, còn server/GPUI/PWA chỉ thêm nhánh agent `codex`.

**Tech Stack:** Rust 2024, serde/serde_json, rusqlite (`SettingsStore`), axum, GPUI, React PWA (node:test).

**Spec:** `docs/superpowers/specs/2026-12-18-stage2f5-codex-design.md`

## Global Constraints

- Core không phụ thuộc gpui/axum/tokio; server không phụ thuộc gpui.
- Không sửa `../agent-manager`.
- Không thêm dependency mới.
- Giữ nguyên hành vi Antigravity, Cline, Cursor, Devin, OpenCode (test cũ là cổng chặn).
- Ảnh bị chặn chỉ với Cline (`cline_image_unsupported`); Codex nhận ảnh (`localImage`).
- Codex mặc định `sandbox: "workspace-write"`, `approvalPolicy: "on-request"`.
- Bucket `agent_session`, `agent_session_message` trong `kv_records` giữ nguyên.
- Thông báo lỗi Codex (nguyên văn):
  - `CODEX_MISSING_BINARY_MESSAGE = "Không tìm thấy Codex CLI. Cài \`codex\` rồi chạy \`codex login\`."`
  - `CODEX_AUTH_REQUIRED_MESSAGE = "Codex chưa đăng nhập. Chạy \`codex login\` trong terminal rồi thử lại."`
  - `CODEX_INCOMPATIBLE_PROTOCOL_MESSAGE = "Codex CLI không tương thích app-server"`
- TDD: viết test fail trước, rồi code tối thiểu, rồi commit.
- macOS: thêm `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` trước lệnh `cargo` nếu cần.

## Review Focus

1. Thiếu binary `codex`: lỗi tiếng Việt rõ `CODEX_MISSING_BINARY_MESSAGE`, không treo, không để lại tiến trình.
2. Chưa đăng nhập (initialize lỗi auth): thấy hướng dẫn `codex login`, không phải thông báo "không tương thích"; lỗi initialize khác → `CODEX_INCOMPATIBLE_PROTOCOL_MESSAGE`.
3. Tiến trình Codex chết giữa lượt: `TurnCompleted` có lỗi, permission đang chờ trả decline, lần dùng sau tự spawn lại.
4. Khởi động lại app: phiên `codex-<threadId>` lần gửi tiếp đầu tiên gọi `thread/resume` với đúng `<threadId>` (bỏ tiền tố), không gọi `thread/start` mới.
5. Stop giữa lượt: gọi `turn/interrupt`; `turn/completed` trùng/đến sau cancel chỉ phát đúng một `TurnCompleted { cancelled: true }`; không phá 5 agent cũ.

---

### Task 0: Docs — commit spec + plan

**Files:**
- Add: `docs/superpowers/specs/2026-12-18-stage2f5-codex-design.md`, `docs/superpowers/plans/2026-12-18-stage2f5-codex.md`

- [ ] **Step 1:** Đổi `**Trạng thái:** Chờ duyệt` trong spec thành `**Trạng thái:** Đã duyệt`.
- [ ] **Step 2:** Commit riêng 2 file docs: `docs: add Stage 2F-5 Codex spec and plan`.
- [ ] **Step 3:** Không đụng tới 3 file docs đang sửa dở của nhịp trước (`AGENTS.md`, plan/spec 2E-2).

### Task 1: Core — codex client, config, resolver

**Files:**
- Create: `crates/core/src/codex/mod.rs`, `crates/core/src/codex/client.rs`
- Modify: `crates/core/src/lib.rs` (thêm `pub mod codex;` theo thứ tự alphabet)

**Interfaces:**
- Produces trong `codex` (re-export từ `mod.rs`):
  - `pub const CODEX_SESSION_PREFIX: &str = "codex-";`
  - `pub const CODEX_MISSING_BINARY_MESSAGE: &str = "Không tìm thấy Codex CLI. Cài \`codex\` rồi chạy \`codex login\`.";`
  - `pub const CODEX_AUTH_REQUIRED_MESSAGE: &str = "Codex chưa đăng nhập. Chạy \`codex login\` trong terminal rồi thử lại.";`
  - `pub const CODEX_INCOMPATIBLE_PROTOCOL_MESSAGE: &str = "Codex CLI không tương thích app-server";`
  - `pub struct CodexConfig { pub binary_path: Option<PathBuf>, pub starter: Arc<dyn AcpStarter>, pub decision_timeout: Duration }` (`Clone`, `Debug` thủ công như `AcpConfig`).
  - `impl CodexConfig { pub fn default_codex(home_dir: Option<&Path>) -> Self }` — `binary_path = resolve_codex_binary(home_dir, var_os("PATH"))`, `starter = Arc::new(DefaultAcpStarter)`, `decision_timeout = Duration::from_secs(580)`.
  - `pub fn resolve_codex_binary(home_dir: Option<&Path>, path_env: Option<&OsStr>) -> Option<PathBuf>` — tìm `codex` theo thứ tự `~/.local/bin/codex`, các thư mục trong `PATH`, `/opt/homebrew/bin/codex`, `/usr/local/bin/codex`.
  - `pub fn build_codex_app_server_args() -> Vec<String>` → `["app-server", "--stdio"]`.
  - `pub enum CodexIncoming { Notification { method: String, params: Value }, ServerRequest { id: Value, method: String, params: Value } }`
  - `pub type CodexIncomingHandler = Arc<dyn Fn(CodexIncoming) + Send + Sync>;`
  - `pub type CodexExitHandler = Arc<dyn Fn() + Send + Sync>;`
  - `pub struct CodexClient`:
    - `pub fn spawn(cfg: &CodexConfig) -> Result<Self, CoreError>` — `binary_path` là `None` → `Err(CoreError::Acp(CODEX_MISSING_BINARY_MESSAGE))`; ngược lại `cfg.starter.start(binary, &build_codex_app_server_args())`; lỗi spawn → `format!("{CODEX_MISSING_BINARY_MESSAGE} ({err})")`.
    - `pub fn set_incoming_handler(&self, handler: CodexIncomingHandler)`
    - `pub fn set_exit_handler(&self, handler: CodexExitHandler)`
    - `pub fn call(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, CoreError>`
    - `pub fn call_with_cancel(&self, method: &str, params: Value, cancel_flag: &AtomicBool, timeout: Duration) -> Result<Value, CoreError>`
    - `pub fn notify(&self, method: &str, params: Value) -> Result<(), CoreError>`
    - `pub fn respond_result(&self, id: Value, result: Value) -> Result<(), CoreError>`
    - `pub fn respond_error(&self, id: Value, code: i64, message: &str) -> Result<(), CoreError>`
    - `pub fn stderr_tail(&self) -> String`, `pub fn is_closed(&self) -> bool`, `pub fn close(&self)`
  - Quy ước message JSON-RPC 2.0: request `{jsonrpc:"2.0", id, method, params}` (id tăng dần); notification không `id`; response `{jsonrpc:"2.0", id, result|error}`. Server request nhận diện khi có cả `method` và `id`; response khi có `id` và (`result` hoặc `error`); notification khi chỉ có `method`.
  - Reader thread ghi lỗi process chết vào pending request: `format!("codex app-server đã dừng{}", stderr_tail)`. Ring buffer stderr tối đa 4096 byte.

- [ ] **Step 1: Viết test fail** trong `mod tests` của `client.rs` (dùng helper `MemPipe`/`ScriptedCodexStarter` theo mẫu `acp/manager.rs` tests — copy `mem_pipe`, `MemPipeReader/Writer/Control`, `write_json_line`, `read_json_line`):
  - `resolve_codex_binary_prefers_local_bin_then_path`: tạo file thực thi giả trong `~/.local/bin/codex` → trả đường dẫn đó; không có local thì thấy trong `PATH`; không có đâu → `None`.
  - `build_codex_app_server_args_returns_app_server_stdio`: `["app-server", "--stdio"]`.
  - `default_codex_config_uses_expected_defaults`: `decision_timeout == 580s`, binary là `codex` tìm thấy trong `~/.local/bin`.
  - `codex_client_matches_responses_and_dispatches_requests_and_notifications`: fake server nhận `initialize` (trả `{"userAgent":"fake/1"}`), gửi 1 notification và 1 server request (`id: 99`), client gọi `call` nhận kết quả đúng và handler nhận `Notification` + `ServerRequest`; `respond_result(99, json!({"ok":true}))` ghi response có `id: 99` mà fake server đọc được.
  - `codex_client_call_times_out_and_reports_closed_process`: server không trả lời → `call(..., Duration::from_millis(150))` lỗi chứa `timeout`; đóng pipe server → `call`/`notify` lỗi chứa `codex app-server đã dừng`.
- [ ] **Step 2: Chạy test** `DEVELOPER_DIR=... cargo test -p agent-desk-core codex::client` → FAIL do thiếu module/hàm.
- [ ] **Step 3: Triển khai** `mod.rs`, `client.rs`, thêm `pub mod codex;` vào `lib.rs`.
- [ ] **Step 4: Chạy lại** `cargo test -p agent-desk-core codex::client` → PASS.
- [ ] **Step 5: Commit** `feat(core): add codex app-server client helpers`.

### Task 2: Core — chuyển đổi input/notification/quyền (`convert.rs`)

**Files:**
- Create: `crates/core/src/codex/convert.rs`
- Modify: `crates/core/src/codex/mod.rs` (thêm `mod convert;` + re-export)

**Interfaces:**
- Consumes: `AcpEvent`, `AcpUpdateKind`, `PendingPermissionInfo` (`crate::acp`), `AskQuestionItem`, `AskQuestionAnswer` (`crate::questions`), `ResolvedPromptAttachment` (`crate::attachments`).
- Produces:
  - `pub fn build_turn_input(prompt: &str, attachments: &[ResolvedPromptAttachment]) -> Result<Vec<Value>, CoreError>`
    - Ảnh (`attachment.is_image`) → `{ "type": "localImage", "path": abs_path }`.
    - Tệp văn bản → đọc `abs_path`, kiểm tra giới hạn kích thước như ACP (`MAX_TEXT_ATTACHMENT_BYTES`; quá lớn/lỗi đọc → `CoreError::Acp`), ghép thành khối text vào prompt theo mẫu `build_acp_prompt_blocks` (nhãn tệp + nội dung). Prompt rỗng nhưng có attachment → dùng chuỗi rỗng vẫn tạo item text nếu không còn nội dung khác; nếu tổng text rỗng và không có ảnh → lỗi `prompt must not be empty`.
    - Item text đầu tiên: `{ "type": "text", "text": <text> }` khi text không rỗng; sau đó các item `localImage`.
  - `pub fn map_update_notification(session_id: &str, method: &str, params: &Value) -> Option<AcpEvent>`
    - `item/agentMessage/delta` (`params.delta`) → `AcpEvent::Update { kind: AgentMessageChunk }`.
    - `item/reasoning/summaryTextDelta`, `item/reasoning/textDelta` → `AgentThoughtChunk`.
    - `item/commandExecution/outputDelta`, `item/fileChange/outputDelta` → `ToolActivity` (nếu `delta` không rỗng; cắt dòng cuối/trim).
    - `item/started`: `item.type == "commandExecution"` → `ToolActivity` text `Đang chạy lệnh: <item.command.trim()>`; `"fileChange"` → `Đang sửa tệp: <danh sách path, joined ", ">`; `"mcpToolCall"` → `Đang gọi <server>.<tool>`; `"webSearch"` → `Tìm web: <item.query>`; `"plan"` → `Đang lập kế hoạch`.
    - Các method/khác hoặc text rỗng → `None`.
  - `pub fn thread_id_from_params(params: &Value) -> Option<String>` — `params.threadId` (trim, không rỗng).
  - `pub struct TurnCompletedInfo { pub cancelled: bool, pub error: Option<String> }`; `pub fn parse_turn_completed(params: &Value) -> TurnCompletedInfo` — `turn.status`: `"interrupted"` → `cancelled: true`; `"failed"` → `error = turn.error.message` (fallback `"Codex turn failed"`); còn lại `cancelled: false, error: None`.
  - `pub enum ApprovalKind { Command, FileChange, Permissions, UserInput { question_ids: Vec<String> } }`
  - `pub struct PendingApproval { pub info: PendingPermissionInfo, pub kind: ApprovalKind, pub raw_permissions: Value }`
  - `pub fn parse_approval_request(method: &str, params: &Value, perm_id: &str, app_session_id: &str, now_ms: i64) -> Option<PendingApproval>`:
    - `item/commandExecution/requestApproval` → tool `run_command`, summary `command` (fallback `reason`, fallback `"Cho phép chạy lệnh"`), args `{command, cwd, reason}`.
    - `item/fileChange/requestApproval` → tool `file_change`, summary `reason` (fallback `grantRoot`, fallback `"Cho phép chỉnh sửa tệp"`), args `{grantRoot, reason}`.
    - `item/permissions/requestApproval` → tool `request_permissions`, summary `reason` (fallback `"Cấp quyền bổ sung"`), args `{cwd, reason}`, `raw_permissions = params.permissions`.
    - `item/tool/requestUserInput` → tool `ask_question`, `questions` từ `params.questions` (mỗi câu `options[].label`; `is_multi_select: false`), summary = câu hỏi đầu tiên (fallback `"Câu hỏi Codex"`), args `{questions: [...]}`, `question_ids` = danh sách `id` theo thứ tự; bỏ method lạ hoặc params thiếu `threadId`.
    - `info.id = perm_id`, `info.session_id = app_session_id`, `info.tool_name`, `info.summary`, `info.args_json = serde_json::to_string(&args)`, `info.created_at_ms = now_ms`, `info.questions`.
  - `pub fn build_approval_response(kind: &ApprovalKind, raw_permissions: &Value, questions: &[AskQuestionItem], allow: bool, auto_answers: Option<&[AskQuestionAnswer]>) -> Value`:
    - `Command`/`FileChange`: `allow` → `{"decision":"accept"}`, ngược lại `{"decision":"decline"}`.
    - `Permissions`: `allow` → `{"permissions": raw_permissions, "scope":"turn"}`, ngược lại `{"permissions": {}, "scope":"turn"}`.
    - `UserInput { question_ids }`: `!allow` → `{"answers": {}}`; `allow` → `{"answers": {<qid>: {"answers": [<nhãn>] }}}` với nhãn lấy từ `auto_answers[i].selected_options[0]` (nếu có), fallback `questions[i].options.first()`; không có nhãn → mảng rỗng.
- [ ] **Step 1: Viết test fail** trong `mod tests` của `convert.rs`:
  - `build_turn_input_maps_images_to_local_image_and_embeds_text_files`: prompt `"hello"`, 1 ảnh + 1 tệp `.md` → item đầu `{type:"text"}` chứa `"hello"` và tên tệp; item sau `{type:"localImage", path: <abs>}`.
  - `build_turn_input_errors_on_missing_attachment_file`: tệp không tồn tại → `Err` chứa `attachment`.
  - `map_update_notification_handles_message_reasoning_and_tool_updates`: kiểm tra `AgentMessageChunk`, `AgentThoughtChunk` (cả 2 method reasoning), `ToolActivity` cho `item/started` (commandExecution, fileChange, mcpToolCall, webSearch) và `outputDelta`; method lạ → `None`.
  - `parse_turn_completed_maps_interrupted_and_failed_status`: `"interrupted"` → cancelled; `"failed"` với `error.message` → error; `"completed"` → không cancelled, không error.
  - `parse_approval_request_maps_all_four_server_requests`: đúng `tool_name`, `summary`, `questions` (ask có options), `args_json` parse ra JSON đúng, `session_id` giữ nguyên.
  - `build_approval_response_matches_codex_payloads`: cả 4 loại allow/deny; `UserInput` allow không có `auto_answers` → nhãn option đầu; có `auto_answers` → ưu tiên nhãn đó.
- [ ] **Step 2: Chạy test** `cargo test -p agent-desk-core codex::convert` → FAIL.
- [ ] **Step 3: Triển khai** `convert.rs` + re-export trong `mod.rs`.
- [ ] **Step 4: Chạy lại** `cargo test -p agent-desk-core codex::convert` → PASS.
- [ ] **Step 5: Commit** `feat(core): add codex input and notification conversion`.

### Task 3: Core — `CodexManager` phiên, lượt, stream, Stop

**Files:**
- Create: `crates/core/src/codex/manager.rs`
- Modify: `crates/core/src/codex/mod.rs` (re-export `CodexManager`)

**Interfaces:**
- Consumes: Task 1 (`CodexConfig`, `CodexClient`, `CodexIncoming`, hằng thông báo), Task 2 (`build_turn_input`, `map_update_notification`, `parse_turn_completed`, `thread_id_from_params`), `AcpEvent`, `StartSessionOptions`, `SendPromptOptions`, `AutoApproveManager`, `AutoApproveConfig`, `AcpStarter`.
- Produces `pub struct CodexManager`:
  - `pub fn new(cfg: CodexConfig) -> (Self, mpsc::Receiver<AcpEvent>)`
  - `pub fn with_auto_approve(cfg: CodexConfig, auto_approve: Option<Arc<AutoApproveManager>>) -> (Self, mpsc::Receiver<AcpEvent>)`
  - `pub fn subscribe(&self) -> mpsc::Receiver<AcpEvent>`
  - `pub fn agent_type(&self) -> AgentType` (luôn `AgentType::Codex`)
  - `pub fn start_session_with_options(&self, workspace_path: String, prompt: String, options: StartSessionOptions) -> Result<(), CoreError>`
  - `pub fn send_prompt(&self, session_id: String, workspace_path: String, prompt: String) -> Result<(), CoreError>`
  - `pub fn send_prompt_with_model(&self, session_id: String, workspace_path: String, prompt: String, model: Option<String>) -> Result<(), CoreError>`
  - `pub fn send_prompt_with_options(&self, session_id: String, workspace_path: String, prompt: String, options: SendPromptOptions) -> Result<(), CoreError>`
  - `pub fn cancel_session(&self, session_id: &str) -> Result<(), CoreError>`
  - `pub fn owns_session(&self, session_id: &str) -> bool` (bắt đầu `codex-`)
  - `pub fn owns_permission(&self, perm_id: &str) -> bool`
  - `pub fn invalidate_idle_session(&self, session_id: &str) -> Result<(), CoreError>`
  - `pub fn shutdown(&self)`
- Hành vi chính:
  - `ensure_started`: nếu chưa có tiến trình sống → `CodexClient::spawn(&cfg)`; gửi `initialize` `{"clientInfo":{"name":"agent-desk","title":"Agent Desk","version":env!("CARGO_PKG_VERSION")},"capabilities":{"experimentalApi":true}}` timeout 20s; lỗi có chữ `auth`, `login`, `401`, `unauthorized`, `not authenticated` (không phân biệt hoa thường) → `CODEX_AUTH_REQUIRED_MESSAGE`; lỗi khác → `format!("{CODEX_INCOMPATIBLE_PROTOCOL_MESSAGE}: {detail}")`; thành công → `notify("initialized", json!({}))`. Bọc trong mutex init để nhiều lượt dùng chung một tiến trình.
  - Handshake `start_session_with_options`: validate như ACP (workspace rỗng, prompt rỗng không có attachment, manager đã đóng); dựng `input` bằng `build_turn_input` đồng bộ (fail sớm); worker: `thread/start` params `{"cwd": workspace, "sandbox":"workspace-write", "approvalPolicy":"on-request"}` + `"model": m` nếu có; lấy `thread.id`; app id `codex-<threadId>`; lưu `loaded_threads`, `session_projects`; gọi `options.on_created(&app_id)`; phát `SessionCreated`; rồi `turn/start` `{"threadId": id, "input": input, "model"?}` → `turn.id`; ghi `active_turns`; stream `Update`; `turn/completed` → `TurnCompleted`. Lỗi trước khi có thread → gọi `on_create_failed` (nếu có) + `SessionCreateFailed { workspace_path, prompt, error }`; lỗi sau `SessionCreated` → `TurnCompleted` lỗi.
  - `send_prompt_with_options`: bắt `session_id` phải bắt đầu `codex-` (lỗi `session id must start with codex-`), lỗi nếu đã có lượt active; emit `TurnStarted` đồng bộ (kèm `attachment_metadata`) trước khi spawn worker; worker: ensure_started; nếu `thread_id` chưa trong `loaded_threads` → `thread/resume` `{"threadId": id, "cwd"?, "sandbox":"workspace-write", "approvalPolicy":"on-request"}` (cwd lấy từ tham số nếu không rỗng) rồi thêm vào `loaded_threads`; `turn/start`; chờ `turn/completed`.
  - `cancel_session`: `sid` rỗng → lỗi; nếu có active turn: đặt `cancel_flag`, nếu `turn_id` đã có → `notify("turn/interrupt", {"threadId","turnId"})`; nếu chưa có `turn_id` (đang khởi động) → kết thúc lượt ngay bằng `TurnCompleted { cancelled: true }` và worker dừng trước `turn/start`; không có active turn → `Ok(())`.
  - `turn/completed` chỉ xử lý nếu session có active turn (và nếu active có `turn_id` thì phải khớp `params.turn.id`); xóa active turn, phát `TurnCompleted` đúng một lần với `cancelled = info.cancelled || cancel_flag`, `error = info.error`. Notification lạ/không khớp → bỏ qua.
  - Exit handler (process chết): đánh dấu process đã chết; mọi active turn (chưa bị hủy) → `TurnCompleted { cancelled: false, error: Some(format!("codex app-server đã dừng{}", stderr_tail)) }`; active turn đang cancel → `cancelled: true`; lần gọi sau spawn lại.
  - `invalidate_idle_session`: xóa `loaded_threads` cho `thread_id`; lỗi nếu đang có active turn hoặc (Task 4) permission đang chờ.
  - `shutdown`: idempotent, đánh dấu đóng, hủy active turn (cancelled), đóng client (kill transport), join worker, xóa subscribers.
- [ ] **Step 1: Viết test fail** trong `mod tests` của `manager.rs` (dùng `ScriptedCodexStarter` theo mẫu `ScriptedAcpStarter`; fake server trả `initialize`, ghi lại các method nhận được, tùy chỉnh handler theo test):
  - `start_session_emits_created_streams_updates_and_completes`: server trả `thread/start` `{"thread":{"id":"th-1"}}`, `turn/start` `{"turn":{"id":"turn-1"}}`, gửi `item/agentMessage/delta` (`delta:"Xin "`), `item/agentMessage/delta` (`delta:"chào"`), `turn/completed` (`turn.status:"completed"`); nhận đúng chuỗi `SessionCreated { session_id: "codex-th-1", .. }` → `Update(AgentMessageChunk "Xin ")` → `Update(AgentMessageChunk "chào")` → `TurnCompleted { session_id:"codex-th-1", cancelled:false, error:None }`; `on_created` nhận `codex-th-1`; `thread/start` params có `sandbox:"workspace-write"`, `approvalPolicy:"on-request"`, `cwd`; ghi đúng binary/args `["app-server","--stdio"]`.
  - `send_prompt_resumes_thread_when_not_loaded`: với phiên `codex-th-9` chưa tạo trong manager → nhận `TurnStarted`, server thấy `thread/resume` với `threadId:"th-9"` rồi `turn/start` với `threadId:"th-9"`; với phiên đã nạp → không gọi lại `thread/resume`.
  - `cancel_session_interrupts_turn_and_completes_cancelled_once`: turn đang chạy → `cancel_session("codex-th-1")` gửi `turn/interrupt {threadId:"th-1", turnId:"turn-1"}`; server gửi `turn/completed` `status:"interrupted"` (và gửi trùng lần 2) → chỉ một `TurnCompleted { cancelled:true, error:None }`.
  - `start_session_maps_missing_binary_auth_and_incompatible_errors`: binary `None` → `SessionCreateFailed` chứa `CODEX_MISSING_BINARY_MESSAGE`, starter không được gọi; `initialize` lỗi message `"Not logged in"` → `SessionCreateFailed` chứa `codex login`; `initialize` lỗi `"boom"` → chứa `CODEX_INCOMPATIBLE_PROTOCOL_MESSAGE`; `thread/start` lỗi → `SessionCreateFailed`.
  - `turn_start_failure_completes_with_error`: `turn/start` trả lỗi → `TurnCompleted { cancelled:false, error:Some(..) }` chứa thông báo lỗi.
  - `invalidate_idle_session_forgets_loaded_thread`: sau `invalidate_idle_session("codex-th-1")`, gửi tiếp gọi `thread/resume`.
  - `process_exit_completes_active_turn_with_error`: đóng pipe server giữa lượt → `TurnCompleted` có lỗi `codex app-server đã dừng`; gửi tiếp sau đó spawn lại tiến trình mới (starter `start_count` tăng).
  - `shutdown_closes_process_and_subscribers`.
- [ ] **Step 2: Chạy test** `cargo test -p agent-desk-core codex::manager` → FAIL.
- [ ] **Step 3: Triển khai** `manager.rs` (chưa xử lý server request permission; Task 4 thêm).
- [ ] **Step 4: Chạy lại** `cargo test -p agent-desk-core codex::manager` → PASS.
- [ ] **Step 5: Commit** `feat(core): add codex manager for sessions and streaming`.

### Task 4: Core — quyền, câu hỏi, auto-approve, timeout cho Codex

**Files:**
- Modify: `crates/core/src/codex/manager.rs`

**Interfaces:**
- Consumes: Task 2 (`parse_approval_request`, `build_approval_response`, `ApprovalKind`, `PendingApproval`), `crate::auto_approve::{evaluate_auto_approve, AutoApproveVerdict, AutoApproveConfig, normalize_project_key?}`.
- Produces: `pub fn decide_permission(&self, perm_id: &str, allow: bool) -> Result<(), CoreError>`, `pub fn sweep_auto_approve_pending(&self, cfg: &AutoApproveConfig, session_projects: &HashMap<String, String>) -> usize`.
- Hành vi:
  - Xử lý `CodexIncoming::ServerRequest`:
    - Method trong 4 loại approval → `parse_approval_request(method, &params, &format!("perm-codex-{}", seq), &session_id, now_ms)`; nếu `threadId` rỗng bỏ qua và trả lỗi RPC `respond_error(id, -32602, "missing threadId")`. Method khác → `respond_error(id, -32601, "unhandled server request method: <method>")`.
    - Auto-approve: lấy `AutoApproveConfig` từ `auto_approve` (nếu có) và project từ `session_projects`/`state.session_projects`; gọi `evaluate_auto_approve(&cfg, &session_id, project, &info.tool_name, &info.questions)`; `ApproveTool` → trả `build_approval_response(kind, raw, questions, true, None)` và KHÔNG phát `PermissionRequested`; `ApproveAskQuestions(answers)` → trả allow với `Some(&answers)`, không phát thẻ; `Manual` → lưu `PendingCodexPermission { client, req_id, session_id, kind, questions, raw_permissions, allow_option_id? không cần }` vào `pending_permissions`, phát `PermissionRequested(info)`, spawn timer thread: sau `cfg.decision_timeout` nếu perm còn trong map thì remove, trả response deny, phát `PermissionResolved`.
  - `decide_permission(perm_id, allow)`: không tìm thấy → lỗi `codex permission \`{perm_id}\` not found or already resolved`; remove khỏi map, `respond_result` với `build_approval_response(..., allow, None)`, phát `PermissionResolved { perm_id, session_id }`.
  - `owns_permission`: map chứa `perm_id`.
  - `sweep_auto_approve_pending`: lặp pending, đánh giá như trên với `session_projects` truyền vào (fallback `state.session_projects`); remove các mục đủ điều kiện, trả allow, phát `PermissionResolved`; trả số lượng đã duyệt.
  - `cancel_session`, `shutdown`, process exit, `invalidate_idle_session`: với permission đang chờ của session (hoặc mọi permission khi shutdown/exit) → remove, `respond_result` deny (`{answers:{}}` nếu là `UserInput`), phát `PermissionResolved`. `invalidate_idle_session` lỗi `session \`{sid}\` has pending permissions` nếu còn permission chờ.
- [ ] **Step 1: Viết test fail** trong `mod tests` của `manager.rs`:
  - `approval_requests_emit_permission_and_decide_sends_mapped_response`: với từng loại (command, fileChange, permissions, requestUserInput) fake server gửi server request; nhận `PermissionRequested` đúng `tool_name`/`summary`/`session_id`/`questions`; `decide_permission(allow)` → fake server đọc response đúng payload (`{"decision":"accept"}`, `{"permissions":...,"scope":"turn"}`, `{"answers":{"q1":{"answers":["SQLite"]}}}`); nhận `PermissionResolved`. Tương tự với deny.
  - `deny_and_timeout_decline_pending_codex_permissions`: `decide_permission(false)` gửi `decline`; với `decision_timeout = 120ms`, không quyết định → sau timeout fake server nhận `decline` và có `PermissionResolved`.
  - `auto_approve_resolves_codex_permission_without_emitting_card`: cấu hình auto-approve bật cho session → incoming request được trả lời ngay (fake server nhận response) và KHÔNG có `PermissionRequested`; với `requestUserInput` có option recommended → trả nhãn recommended; không có recommended → phát thẻ.
  - `sweep_auto_approve_pending_resolves_waiting_codex_permissions`: thẻ đang chờ (auto-approve tắt), rồi bật config và gọi sweep → trả allow + `PermissionResolved`, trả về 1.
  - `cancel_and_shutdown_decline_pending_codex_permissions`.
- [ ] **Step 2: Chạy test** `cargo test -p agent-desk-core codex::manager` → FAIL.
- [ ] **Step 3: Triển khai** trong `manager.rs`.
- [ ] **Step 4: Chạy lại** `cargo test -p agent-desk-core codex` → PASS.
- [ ] **Step 5: Commit** `feat(core): handle codex approvals and auto-approve`.

### Task 5: Core — `AgentRuntime` định tuyến Codex

**Files:**
- Modify: `crates/core/src/agent_runtime.rs`, `crates/core/src/acp/manager.rs` (`owns_session` Antigravity loại trừ `codex-`), `crates/app/src/main.rs`, `crates/server/tests/http_ws_api.rs` (callers `from_all_configs` thêm `None` chỗ chưa dùng), các test trong `agent_runtime.rs`.

**Interfaces:**
- `pub fn from_all_configs(antigravity_cfg: AcpConfig, cline_cfg: Option<AcpConfig>, cursor_cfg: Option<AcpConfig>, devin_cfg: Option<AcpConfig>, opencode_cfg: Option<AcpConfig>, codex_cfg: Option<CodexConfig>, auto_approve: Option<Arc<AutoApproveManager>>) -> (Self, mpsc::Receiver<AcpEvent>)`.
- `pub fn has_agent(&self, agent: &AgentType) -> bool` — Antigravity luôn `true`; 5 agent kia theo cấu hình.
- `start_session_for_agent(AgentType::Codex, ...)`/`send_prompt_for_agent(AgentType::Codex, ...)` → `CodexManager`, chưa bật → lỗi `agent \`codex\` is not enabled`.
- `cancel_session("codex-…")`/`invalidate_idle_session`/`decide_permission`/`sweep_auto_approve_pending`/`shutdown` bao gồm Codex; `shutdown` join forwarder của Codex.
- `crates/app/src/main.rs` dựng runtime với `Some(CodexConfig::default_codex(Some(&home_dir)))`.
- `acp/manager.rs`: `owns_session` của Antigravity loại trừ `codex-`.
- [ ] **Step 1: Viết test fail** trong `agent_runtime.rs` tests (thêm helper `codex_cfg`) + 1 test `owns_session` trong `acp/manager.rs` tests:
  - `from_all_configs_routes_start_for_codex`: runtime có Codex với fake starter trả lỗi spawn → `start_session_for_agent(AgentType::Codex, ...)` → `SessionCreateFailed`; starter nhận binary `fake-codex`, args `["app-server","--stdio"]`; `has_agent(&AgentType::Codex) == true`.
  - `cancel_routes_for_all_six_agents_and_disabled_errors`: thêm `codex-abc`; runtime cũ (`from_configs`) báo `not enabled` cho `codex-abc` và `start_session_for_agent(Codex)`; `has_agent(&AgentType::Codex) == false`.
  - `antigravity_owns_session_excludes_codex_prefix`: `owns_session("codex-x") == false`.
- [ ] **Step 2: Chạy test** `cargo test -p agent-desk-core agent_runtime` → FAIL (chưa có tham số/Codex).
- [ ] **Step 3: Triển khai** `RuntimeInner.codex`, `from_all_configs` (gọi `CodexManager::with_auto_approve`), routing, update callers.
- [ ] **Step 4: Chạy lại** `cargo test -p agent-desk-core agent_runtime` → PASS và `cargo check --workspace --all-targets` (đảm bảo mọi caller đã cập nhật).
- [ ] **Step 5: Commit** `feat(core): route codex in AgentRuntime`.

### Task 6: Core — `agent_store` + `workspace` cho Codex

**Files:**
- Modify: `crates/core/src/agent_store.rs`, `crates/core/src/workspace.rs`

**Interfaces:**
- `pub const CODEX_SESSION_PREFIX: &str = "codex-";`
- `agent_type_from_session_id`: `codex-` → `Some(AgentType::Codex)`.
- Tiêu đề mặc định do `record_agent_session_created` sinh: `Phiên Codex`.
- [ ] **Step 1: Viết test fail**:
  - `agent_store`: `agent_type_from_session_id("codex-1") == Some(Codex)`; `record_agent_session_created` với `codex-1` tạo title `Phiên Codex`, `agent_type == Codex`; `record_agent_acp_event` lưu tin nhắn có `agent_type == Some(Codex)`; xóa phiên xóa cả message.
  - `workspace`: snapshot chứa phiên `codex-x` đúng `agent_type == Codex`; `load_session_messages_with_store` trả tin nhắn đã lưu cho phiên Codex.
- [ ] **Step 2: Chạy test** `cargo test -p agent-desk-core agent_store` và `workspace` → FAIL.
- [ ] **Step 3: Triển khai** thêm prefix + nhánh map.
- [ ] **Step 4: Chạy lại** toàn bộ `cargo test -p agent-desk-core` → PASS.
- [ ] **Step 5: Commit** `feat(core): persist codex sessions in state.db`.

### Task 7: Server — nhận `codex` qua API

**Files:**
- Modify: `crates/server/src/routes.rs`, `crates/server/tests/http_ws_api.rs`

**Interfaces:**
- `POST /api/sessions` nhận `agentType` = `antigravity | cline | cursor | devin | opencode | codex` (không phân biệt hoa thường); khác → `400 unsupported_agent` với thông báo liệt kê 6 agent (`...; only Antigravity, Cline, Grok Build, Devin, OpenCode and Codex are supported`).
- Codex: chặn `branchFromSessionId`/`parentSessionId` (`unsupported_agent`); cho phép ảnh; ghi `agent_session` qua `on_created` (thêm `AgentType::Codex` vào `matches!` app-managed); `send_session_prompt` cho phép Codex (thêm vào `matches!` prompt-capable, vẫn chỉ chặn ảnh với Cline).
- Test helper: thêm `FakeCodexStarter` trong `http_ws_api.rs` (dùng `std::os::unix::net::UnixStream::pair()` làm stdin/stdout: một thread fake server đọc từng dòng JSON, trả `initialize`, `thread/start` → `{"thread":{"id":"<id>"}}`, `turn/start` → `{"turn":{"id":"turn-1"}}` rồi gửi `item/agentMessage/delta` `delta: "codex reply"` + `turn/completed status: "completed"`; `thread/resume` → `{"thread":{"id":"..."}}`; ghi lại các method nhận được; `shutdown` đóng cả hai đầu).
- [ ] **Step 1: Viết test fail** trong `http_ws_api.rs`:
  - `codex_sessions_create_prompt_persist_and_allow_images`: dựng runtime có `Some(CodexConfig { binary_path: Some(PathBuf::from("fake-codex")), starter: fake_codex_starter, decision_timeout: Duration::from_secs(5) })`; upload PNG; `POST /api/sessions` `{"agentType":"codex","ws":"...","prompt":"hello codex","attachments":[att_id]}` → 202; chờ phiên `codex-*` xuất hiện trong `/api/state` với `agentType == "codex"`, `title == "hello codex"`; chờ tin nhắn assistant `"codex reply"` trong `/api/sessions/{id}/messages`; `POST /api/sessions/{id}/prompt` `{"prompt":"second codex"}` → 202 và có message user `"second codex"`; `POST /api/sessions` với `branchFromSessionId` hoặc `parentSessionId` và `agentType:"codex"` → 400 `unsupported_agent`.
  - `create_session_rejects_unknown_agent_type`: `"bogus"` → 400 `unsupported_agent` (đã có, giữ xanh).
- [ ] **Step 2: Chạy test** `cargo test -p agent-desk-server codex` → FAIL.
- [ ] **Step 3: Triển khai** trong `routes.rs` + thêm helper test + cập nhật caller `from_all_configs` hiện có thêm `None` cho codex (nếu Task 5 chưa làm).
- [ ] **Step 4: Chạy lại** `cargo test -p agent-desk-server` → PASS.
- [ ] **Step 5: Commit** `feat(server): accept codex sessions`.

### Task 8: Desktop GPUI — chọn 6 agent

**Files:**
- Modify: `crates/app/src/state.rs`, `crates/app/src/view.rs`

**Interfaces:**
- `state.rs`: `composer_eligibility` cho phép `AgentType::Codex`; `session_agent_type` và nhánh suy agent trong `SessionCreated` dùng `agent_type_from_session_id` (đã gồm Codex).
- `view.rs`: `is_app_managed_agent` gồm `AgentType::Codex` (khóa model); `agent_supports_images` vẫn chỉ chặn Cline; nút agent thứ 6 `Codex`, id `new-session-agent-codex`; Rẽ nhánh/Phiên con chỉ Antigravity.
- [ ] **Step 1: Viết test fail** trong `state.rs` tests (theo mẫu test OpenCode):
  - `session_agent_type_derives_codex_from_prefix`.
  - `composer_eligibility_allows_codex_sessions`.
  - `draft_agent_type_accepts_codex_selection` (seed 1 session trước `begin_new_session_draft()` như test OpenCode).
  - `session_created_for_codex_prefix_creates_matching_synthetic_session`.
- [ ] **Step 2: Chạy test** `cargo test -p agent-desk-app codex` → FAIL.
- [ ] **Step 3: Triển khai** state/view.
- [ ] **Step 4: Chạy lại** `cargo test -p agent-desk-app` → PASS.
- [ ] **Step 5: Commit** `feat(app): add Codex agent selection`.

### Task 9: Web PWA — chọn 6 agent

**Files:**
- Modify: `web/src/lib/agents.ts`, `web/src/components/NewSessionSheet.tsx`, `web/tests/agents.test.ts`
- Rebuild: `web/dist`

**Interfaces:**
- `SelectableAgentType = "antigravity" | "cline" | "cursor" | "devin" | "opencode" | "codex"`.
- `isPromptCapableAgent("codex") === true`; `supportsImagesForAgent("codex") === true`; `fileAcceptForAgent("codex")` giữ ảnh; `isModelReadOnlyAgent("codex") === true`; `buildCreateSessionAgentFields("codex", "model-a")` → `{ agentType: "codex" }`; `canBranchOrCreateSubSession("codex") === false`; `agentDisplayName("codex") === "Codex"`.
- `permissionToolLabel`: thêm `file_change` → `Chỉnh sửa tệp`, `request_permissions` → `Cấp quyền bổ sung`.
- `NewSessionSheet`: chip thứ 6 `["codex", "Codex"]`; ghi chú `Codex dùng model mặc định của Codex.` đã tự có qua `isAppManagedAgent`; ảnh được phép.
- [ ] **Step 1: Viết test fail** trong `web/tests/agents.test.ts`: đổi các assert `codex` hiện là `false` thành `true`/phù hợp; thêm `canBranchOrCreateSubSession("codex") === false`, `buildCreateSessionAgentFields("codex", ...)`, `permissionToolLabel("file_change")`, `permissionToolLabel("request_permissions")`.
- [ ] **Step 2: Chạy test** `node --test web/tests/*.test.ts` → FAIL.
- [ ] **Step 3: Triển khai** helper + chip.
- [ ] **Step 4: Chạy lại** `node --test web/tests/*.test.ts`, `cd web && npm run typecheck && npm run build` → PASS.
- [ ] **Step 5: Commit** `feat(web): add Codex agent selection`.

### Task 10: Cổng kiểm tra, docs, hoàn tất nhánh

- [ ] **Step 1:** Cập nhật roadmap (`docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md`) và `README.md`: đánh dấu 2F-5 xong (Codex) trong Chặng 2; Chặng 2 chỉ còn Language Server permission polling và Cross-agent handoff.
- [ ] **Step 2:** Chạy đủ cổng:
  - `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo test --workspace`
  - `cargo build --bin agent-desk`
  - `node --test web/tests/*.test.ts`
  - `cd web && npm run typecheck && npm run build`
- [ ] **Step 3:** Sửa mọi lỗi/cảnh báo, chạy lại tới khi 0 error, 0 warning.
- [ ] **Step 4:** Commit docs; merge nhánh `feat/stage2f5-codex` vào `main` (fast-forward) khi xanh toàn bộ, rồi chạy lại `cargo test --workspace` sau merge.
