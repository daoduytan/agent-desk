# Stage 2F-5 — Codex ngang Cline — Design Spec

**Ngày:** 2026-12-18
**Trạng thái:** Hoàn thành (Đã triển khai 2026-12-18)
**Phạm vi:** Nhịp thứ năm của Chặng 2F (Đa Coding Agent): thêm **Codex** (OpenAI Codex CLI)
vào cùng mức tính năng với Cline/Grok Build/Devin/OpenCode trên `agent-desk-core`,
`agent-desk-server`, `agent-desk-app` (GPUI) và `web/` (PWA).

---

## 1. Bối cảnh & Mục tiêu

Chặng 2F đã đưa Cline, Grok Build (Cursor), Devin và OpenCode vào qua ACP dùng chung.
Nhịp 2F-5 đưa **Codex** vào ở **mức ngang Cline**:

- Người dùng chọn **Codex** khi tạo phiên, trên Desktop và PWA.
- Nhận streaming (chữ, suy luận, hoạt động tool), thẻ duyệt quyền, câu hỏi, Stop,
  gửi tiếp prompt.
- Phiên và tin nhắn lưu trong `~/.agent-desk/state.db`, hiện lại sau khi khởi động lại.
- Không đổi hành vi Antigravity, Cline, Grok Build, Devin và OpenCode hiện tại.

**Phát hiện quan trọng:** Codex CLI (`codex-cli 0.177.0`, đã kiểm tra trên máy) **không có
lệnh `acp`**. Nó có `codex app-server --stdio`: JSON-RPC 2.0 qua stdio (mỗi dòng một
message), đã thử `initialize` + `model/list` thành công. Đối chiếu
`../agent-manager/internal/node/codex/` (dự án Go cũng dùng `codex app-server --stdio`).
Các method đã có trong schema `codex app-server generate-json-schema`:

- `initialize` (`clientInfo`, `capabilities.experimentalApi`), notification `initialized`.
- `thread/start { cwd, model?, sandbox, approvalPolicy }` → `{ thread: { id, ... } }`.
- `thread/resume { threadId, cwd?, model?, sandbox, approvalPolicy }` → `{ thread }`.
- `turn/start { threadId, input: [...] }` → `{ turn: { id, ... } }`.
- `turn/interrupt { threadId, turnId }`.
- Notification: `item/agentMessage/delta`, `item/reasoning/summaryTextDelta`,
  `item/reasoning/textDelta`, `item/started`, `item/completed`,
  `item/commandExecution/outputDelta`, `item/fileChange/outputDelta`,
  `turn/started`, `turn/completed`.
- Server request: `item/commandExecution/requestApproval`,
  `item/fileChange/requestApproval`, `item/permissions/requestApproval`,
  `item/tool/requestUserInput`.
- `UserInput` gồm `{ type: "text", text }`, `{ type: "localImage", path }`, `mention`…

**Thành công của 2F-5:**
- Chọn được 6 agent khi tạo phiên (Antigravity, Cline, Grok Build, Devin, OpenCode, Codex).
- Phiên Codex chạy trọn vòng: tạo, streaming, duyệt quyền, câu hỏi, Stop, gửi tiếp, nạp lại
  lịch sử sau khi khởi động lại app, trên Desktop và PWA.
- Toàn bộ test 5 agent cũ vẫn xanh.

## 2. Phạm vi

### Trong 2F-5

- **Core (`crates/core`)**
  - Module mới `crates/core/src/codex/`:
    - `client.rs`: `CodexConfig`, `resolve_codex_binary`, `build_codex_app_server_args`,
      lớp RPC `CodexClient` (spawn `codex app-server --stdio`, ghi/đọc JSON-RPC 2.0
      newline-delimited, ghép response theo `id`, dispatch server request/notification,
      ring buffer stderr, timeout khởi tạo).
    - `manager.rs`: `CodexManager` dùng chung hạ tầng như `AcpManager`: phát cùng
      `AcpEvent`, nhận cùng `StartSessionOptions`/`SendPromptOptions`, `auto_approve`,
      `AcpStarter`/`AcpTransport` (tái dùng từ `acp::client`).
    - `convert.rs`: hàm thuần chuyển notification/item Codex → `AcpUpdateKind` + text,
      chuyển attachment → `UserInput`, chuyển quyết định duyệt → payload response Codex.
  - `AgentRuntime`: thêm `CodexManager` (tùy chọn), `from_all_configs` nhận thêm
    `Option<CodexConfig>`, định tuyến theo tiền tố `codex-` cho start/prompt/cancel/
    permission/auto-approve/invalidate/shutdown.
  - `agent_store`: `CODEX_SESSION_PREFIX = "codex-"`; `agent_type_from_session_id` nhận
    `codex-` → `Codex`; tiêu đề mặc định `Phiên Codex`.
  - `workspace`: nạp tin nhắn từ `agent_store` cho phiên Codex (dùng chung luồng hiện có).
- **Server (`crates/server`)**
  - `POST /api/sessions` nhận `agentType` = `antigravity | cline | cursor | devin | opencode
    | codex` (không phân biệt hoa thường); khác trả `400 unsupported_agent` liệt kê 6 agent.
  - Chặn rẽ nhánh / phiên con với Codex (như các agent app-managed khác).
  - Ảnh: cho phép với Codex; vẫn từ chối với Cline (`cline_image_unsupported`).
  - Ghi phiên mới vào `state.db` qua `on_created`; `POST /api/sessions/:id/prompt` cho
    phép Codex với phiên đơn.
- **Desktop GPUI (`crates/app`)**
  - Màn tạo phiên có 6 nút chọn agent, thêm nút `Codex` (id `new-session-agent-codex`).
  - Tiêu đề, placeholder, ghi chú đổi theo từng agent.
  - Khóa chọn model với Codex (model chỉ đọc); ảnh cho phép; chặn Rẽ nhánh / Phiên con.
  - Gửi prompt, hàng đợi, Stop, permission card, question wizard, ghi `state.db`.
  - `main.rs`: dựng runtime với `Some(CodexConfig::default_codex(Some(&home_dir)))`.
- **Web PWA (`web/`)**
  - `NewSessionSheet`: 6 chip agent; ẩn model với Codex; ảnh cho phép; gợi ý theo agent.
  - `SessionDetail`: gửi prompt cho Codex; model chỉ đọc; ảnh cho phép.
  - `lib/agents.ts`: mở rộng helper thuần cho `codex`.
  - Chặn Rẽ nhánh / Phiên con với Codex.
- **Docs:** cập nhật roadmap và `README.md` sau khi hoàn tất; rebuild `web/dist` nếu UI đổi.

### Ngoài 2F-5 (để lại các nhịp sau)

- Import/đồng bộ thread Codex có sẵn từ CLI (`thread/list`, `thread/read`).
- Đổ danh mục model Codex từ `model/list` lên model picker; chuyển model từ UI.
- Quota ChatGPT (`account/rateLimits/read`).
- Đáp án tự nhập cho `requestUserInput` (question wizard đầy đủ nhiều bước cho Codex);
  ở nhịp này chỉ có duyệt/từ chối như ACP.
- Cross-agent handoff, Branching/Sub-session/Workflow/Automation/`@` mention/Skills cho
  agent ngoài Antigravity.
- Throttle ghi assistant `Update` vào `state.db` (việc còn nợ từ 2F-1).

## 3. Ràng buộc

- Ranh giới crate theo `AGENTS.md`: `core` không phụ thuộc `gpui`/`axum`/`tokio`;
  `server` không phụ thuộc `gpui`.
- Không sửa mã/dữ liệu `../agent-manager`.
- Không phá hành vi 5 agent cũ: test hiện có là cổng chặn.
- Không thêm dependency mới.
- Không tự ý đăng nhập, không spawn CLI khi chưa cần.
- Tái dùng `AcpStarter`/`AcpTransport`/`AcpEvent`/`StartSessionOptions`/
  `SendPromptOptions`/`PendingPermissionInfo`/`AskQuestionItem` để server/app/web không
  phải biết Codex khác ACP.
- Thông số an toàn mặc định của Codex: `sandbox: "workspace-write"`,
  `approvalPolicy: "on-request"`.
- Định dạng `state.db` giữ nguyên: dùng bảng `kv_records`, bucket `agent_session` và
  `agent_session_message`.
- TDD bắt buộc; cổng kiểm tra: `cargo fmt --all -- --check`,
  `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`,
  `cargo build --bin agent-desk`, web `typecheck`, `build`,
  `node --test web/tests/*.test.ts`.

## 4. Phương án & Lựa chọn

### Phương án 1 — Manager Codex riêng dùng `codex app-server --stdio` *(Chọn)*

Thêm `crates/core/src/codex/` chạy một tiến trình `codex app-server --stdio` dùng chung,
lười khởi động; phát cùng `AcpEvent` để server/GPUI/PWA không phải viết luồng mới, chỉ
routing theo tiền tố `codex-`. Đủ ngang Cline: streaming, thẻ duyệt quyền, câu hỏi, Stop,
auto-approve, ảnh, lưu `state.db`.

- **Ưu:** đúng giao thức chính thức của Codex, đủ thẻ duyệt/câu hỏi; tái dùng toàn bộ hạ
  tầng `AcpEvent`/permission/state.db; giống dự án Go tham chiếu.
- **Nhược:** phải viết một manager mới (không tái dùng `AcpManager`), nhiều code hơn 2F-4;
  phụ thuộc giao thức `app-server` của Codex.

### Phương án 2 — Chạy `codex exec --json` mỗi lượt

- **Ưu:** đơn giản hơn nhiều, không cần quản lý tiến trình dài hạn.
- **Nhược:** không có thẻ duyệt quyền/câu hỏi giữa lượt, không dừng mềm đúng lúc, stream
  thô hơn — lệch chuẩn các agent khác.

Người dùng chọn **Phương án 1**.

## 5. Thiết kế chi tiết

### 5.1. `crates/core/src/codex/`

**`client.rs`**
- `pub struct CodexConfig { pub binary_path: Option<PathBuf>, pub starter: Arc<dyn AcpStarter> }`.
- `pub fn resolve_codex_binary(home_dir: Option<&Path>, path_env: Option<&OsStr>) -> Option<PathBuf>`:
  tìm `codex` theo thứ tự `~/.local/bin`, `PATH`, `/opt/homebrew/bin`, `/usr/local/bin`.
- `pub fn build_codex_app_server_args() -> Vec<String>` → `["app-server", "--stdio"]`.
- `impl CodexConfig { pub fn default_codex(home_dir: Option<&Path>) -> Self }`.
- `pub fn spawn_codex_transport(cfg, args) -> Result<AcpTransport, CoreError>`: nếu
  `binary_path` là `None` → lỗi thiếu CLI; ngược lại gọi `starter.start(binary, args)`.
- `CodexClient`: bọc `AcpTransport`; mutex ghi stdin; thread đọc stdout từng dòng:
  - Có `id` + `result`/`error` → trả cho request đang chờ (map `id -> Sender`).
  - Có `id` + `method` (server request) → gọi callback xử lý permission; response ghi lại
    stdin với cùng `id`.
  - Chỉ có `method` (notification) → gọi callback notification.
  - EOF/crash: đánh dấu chết, đánh thức mọi request đang chờ bằng lỗi, gọi callback
    `on_exit`.
- `call_with_cancel(method, params, cancel_flag, timeout)`: gửi request, chờ response,
  timeout/cancel trả lỗi rõ ràng.
- Ring buffer stderr (giới hạn vài KB) để ghép vào thông báo lỗi.

**`convert.rs` (hàm thuần, dễ test)**
- `pub fn build_turn_input(prompt: &str, attachments: &[ResolvedPromptAttachment]) -> Result<Vec<Value>, CoreError>`:
  - Ảnh: `{ "type": "localImage", "path": abs_path }`.
  - Tệp văn bản: đọc nội dung theo giới hạn sẵn có (`attachments.rs`), ghép vào khối text
    (cùng quy tắc kích thước/fallback như ACP).
  - Text prompt: `{ "type": "text", "text": ... }`.
- `pub fn map_notification(method: &str, params: &Value, session_id: &str) -> Option<AcpEvent>`
  hoặc trả `(Option<AcpUpdateKind>, String)` cho phần stream:
  - `item/agentMessage/delta` (`delta`) → `AgentMessageChunk`.
  - `item/reasoning/summaryTextDelta`, `item/reasoning/textDelta` (`delta`) →
    `AgentThoughtChunk`.
  - `item/started`/`item/completed` với `item.type` là `commandExecution`, `fileChange`,
    `mcpToolCall`, `webSearch`, `plan` → `ToolActivity` (tóm tắt ngắn: lệnh, tên tệp,
    tên tool…).
  - `item/commandExecution/outputDelta` → `ToolActivity` với dòng output mới (nếu có).
  - Các notification khác bỏ qua.
- `pub fn parse_turn_completed(params) -> TurnCompletedInfo { cancelled, error }`:
  `turn.status == "interrupted"` → `cancelled = true`; `"failed"` → `error` từ
  `turn.error.message`.
- `pub fn approval_response(kind, params, allow, answers) -> Value` (xem 5.3).
- `pub fn map_question_items(params) -> Vec<AskQuestionItem>`: chuyển
  `questions[{ id, header, question, options: [{label, description}] }]` thành
  `AskQuestionItem` (giữ `question`; `options` thành nhãn; `is_multi_select = false`).

**`manager.rs`**
- `CodexManager::with_auto_approve(cfg: CodexConfig, auto_approve: Option<Arc<AutoApproveManager>>) -> (Self, mpsc::Receiver<AcpEvent>)`
  (cùng chữ ký như `AcpManager`), `new(cfg)` gọi lại với `None`.
- API công khai tương đương `AcpManager`: `subscribe()`, `agent_type()` →
  `AgentType::Codex`, `start_session_with_options`, `send_prompt_with_options`,
  `send_prompt`, `send_prompt_with_model`, `cancel_session`, `owns_permission`,
  `owns_session` (prefix `codex-`), `decide_permission`, `invalidate_idle_session`,
  `sweep_auto_approve_pending`, `shutdown`.
- Trạng thái: `proc: Option<SharedProcess>` (một tiến trình duy nhất, khởi động lười trong
  worker), `loaded_threads: HashSet<String>`, `active_turns: HashMap<String, ActiveTurn>`
  (`thread_id`, `turn_id`, `cancel_flag`), `pending_permissions` (như ACP + payload trả
  lời Codex), `session_projects`, `worker_handles`, `shutting_down`.
- **Khởi động:** worker gọi `ensure_started`:
  - thiếu binary → `SessionCreateFailed` với `Không tìm thấy Codex CLI. Cài \`codex\` rồi
    chạy \`codex login\`.`;
  - spawn → gửi `initialize` (`clientInfo: { name: "agent-desk", title: "Agent Desk",
    version: env!("CARGO_PKG_VERSION") }`, `capabilities: { experimentalApi: true }`),
    chờ response (timeout; lỗi auth → `Codex chưa đăng nhập. Chạy \`codex login\` trong
    terminal rồi thử lại.`, lỗi khác → `Codex CLI không tương thích app-server: ...`);
    rồi gửi notification `initialized` `{}`.
- **Tạo phiên:** worker `thread/start { cwd, model?, sandbox: "workspace-write",
  approvalPolicy: "on-request" }` → lấy `thread.id`; app id `codex-<threadId>`; lưu
  `loaded_threads`; gọi `options.on_created(&app_id)`; phát `SessionCreated`; rồi
  `turn/start { threadId, input, model? }` (lấy `turn.id`, lưu `active_turns`).
  Lỗi trước khi tạo thread → `SessionCreateFailed` (gọi `on_create_failed`).
- **Gửi tiếp:** `send_prompt_with_options` kiểm tra giống ACP (session id, prompt,
  manager đã đóng, ảnh — Codex nhận ảnh), đánh dấu `active_turns` để chặn lượt song song,
  phát `TurnStarted` đồng bộ rồi worker: nếu thread chưa nạp trong tiến trình này →
  `thread/resume { threadId, cwd?, model?, sandbox, approvalPolicy }`; sau đó
  `turn/start { threadId, input, model? }`.
- **Stream & hoàn tất:** notification theo `threadId` → session `codex-<threadId>` →
  phát `Update { session_id, kind, text }`; `turn/completed` → nếu session còn
  `active_turns` (khớp turn) thì xóa, hủy permission đang chờ (trả decline), phát
  `TurnCompleted { cancelled, error }`. `turn.status == "interrupted"` hoặc cancel flag
  → `cancelled: true`.
- **Stop:** `cancel_session` đánh dấu `cancel_flag`, trả decline/hủy permission đang chờ
  của session, gửi `turn/interrupt { threadId, turnId }` (best-effort). Worker chờ
  `turn/completed` hoặc kết thúc khi có cancel flag; mỗi session chỉ phát đúng một
  `TurnCompleted`.
- **Model:** Codex không có RPC đổi model giữa thread như ACP; `model` được truyền vào
  `thread/start`/`thread/resume` (và `turn/start` nếu có). UI để model chỉ đọc.
- **Khởi động lại app:** manager không giữ `loaded_threads`; lần gửi tiếp đầu tiên gọi
  `thread/resume` với `threadId` bóc từ `codex-`. Nếu resume lỗi → `TurnCompleted` với
  lỗi rõ ràng.
- **Crash tiến trình:** `on_exit` đánh dấu process chết, đánh thức request đang chờ,
  hủy permission đang chờ và kết thúc các `active_turns` bằng `TurnCompleted` lỗi; lần
  gọi sau spawn lại tiến trình.
- **`invalidate_idle_session`:** xóa `loaded_threads` cho session (lỗi nếu đang có lượt
  hoặc permission chờ, giống ACP).

### 5.2. Bảng hồ sơ Codex

| Hạng mục | Codex |
|---|---|
| Binary | `codex` |
| Args | `app-server --stdio` |
| Tiền tố phiên | `codex-` |
| Ảnh | Có (`localImage`) |
| Sandbox / approval | `workspace-write` / `on-request` |
| Lỗi thiếu CLI | `Không tìm thấy Codex CLI. Cài \`codex\` rồi chạy \`codex login\`.` |
| Lỗi chưa đăng nhập | `Codex chưa đăng nhập. Chạy \`codex login\` trong terminal rồi thử lại.` |
| Lỗi không tương thích | `Codex CLI không tương thích app-server` |

### 5.3. Quyền, câu hỏi & Auto-Approve

Server request từ Codex tạo `PendingPermissionInfo` cùng định dạng và mã `perm-codex-<seq>`
(`session_id` = `codex-<threadId>`, `tool_name`, `summary`, `args_json`, `questions`):

| Method | `tool_name` | `summary` | Allow | Deny |
|---|---|---|---|---|
| `item/commandExecution/requestApproval` | `run_command` | `command` hoặc `reason` | `{ "decision": "accept" }` | `{ "decision": "decline" }` |
| `item/fileChange/requestApproval` | `file_change` | `reason` hoặc `grantRoot` hoặc `Cho phép chỉnh sửa tệp` | `{ "decision": "accept" }` | `{ "decision": "decline" }` |
| `item/permissions/requestApproval` | `request_permissions` | `reason` hoặc `Cấp quyền bổ sung` | `{ "permissions": <params.permissions>, "scope": "turn" }` | `{ "permissions": {}, "scope": "turn" }` |
| `item/tool/requestUserInput` | `ask_question` | câu hỏi đầu tiên | chọn đáp án gợi ý/đầu tiên cho từng câu: `{ "answers": { "<id>": { "answers": ["<nhãn>"] } } }` | `{ "answers": {} }` |

- `args_json` là JSON chứa thông tin hiển thị: command/cwd/reason cho command; grantRoot/
  reason cho file; cwd/reason cho permissions; `{ "questions": [...] }` cho ask_question.
- Auto-approve dùng `evaluate_auto_approve` + `select_recommended_ask_answers` sẵn có:
  nếu được duyệt thì trả lời ngay, không phát `PermissionRequested`. Với `ask_question`,
  chỉ auto-approve khi mọi câu có đáp án gợi ý; còn lại chờ người dùng như ACP.
- `sweep_auto_approve_pending` duyệt lại các permission Codex đang chờ khi cấu hình
  auto-approve đổi.
- `decide_permission(perm_id, allow)` trả lời Codex đúng payload trong bảng, phát
  `PermissionResolved`, lỗi nếu không tìm thấy. Timeout chờ duyệt (mặc định 580s) trả
  deny và phát `PermissionResolved`.
- `cancel_session`/`shutdown` trả deny (hoặc `{ "answers": {} }`) cho mọi permission đang
  chờ của session trước khi đóng.

### 5.4. `AgentRuntime`

- `RuntimeInner` thêm `codex: Option<Arc<CodexManager>>`.
- `from_all_configs(antigravity, cline, cursor, devin, opencode, codex, auto_approve)`;
  cập nhật mọi caller (`app/main.rs`, test runtime, test server).
- `from_configs` giữ chữ ký (truyền `None` cho Codex).
- `has_agent(&AgentType) -> bool` cho biết agent đã bật (dùng cho test/UI nếu cần);
  `manager_for` giữ cho 5 agent ACP.
- Routing: `start_session_for_agent`/`send_prompt_for_agent` với `AgentType::Codex` →
  `CodexManager` (chưa bật → lỗi `agent \`codex\` is not enabled`).
  `cancel_session`/`invalidate_idle_session`/`decide_permission`/
  `sweep_auto_approve_pending`/`shutdown` bao gồm cả Codex.
- `owns_session` của Antigravity manager loại trừ thêm `codex-`.
- `shutdown` đóng cả Codex manager và forwarder của nó.

### 5.5. Lưu phiên & tin nhắn (`agent_store.rs`, `workspace.rs`)

- `CODEX_SESSION_PREFIX = "codex-"`; `agent_type_from_session_id`: `codex-` → `Codex`.
- `record_agent_session_created` nhận Codex, tiêu đề mặc định `Phiên Codex`.
- `record_agent_acp_event` ghi `agent_type: Some(Codex)` cho sự kiện phiên `codex-`;
  `workspace` nạp tin nhắn cho phiên Codex như 4 agent app-managed kia.

### 5.6. Server (`crates/server`)

- Như 2F-4 nhưng thêm `codex`: `agentType` chấp nhận 6 giá trị; báo lỗi liệt kê đủ 6.
- Chặn `branch_from_session_id`/`parent_session_id` với Codex (`unsupported_agent`);
  cho phép ảnh; ghi `agent_session` qua `on_created`; `send_session_prompt` cho phép.

### 5.7. Desktop GPUI (`crates/app`)

- `main.rs`: truyền `Some(CodexConfig::default_codex(Some(&home_dir)))`.
- `state.rs`: `composer_eligibility` cho phép Codex; suy agent theo tiền tố đã dùng
  `agent_type_from_session_id` (gồm Codex).
- `view.rs`: `is_app_managed_agent` gồm Codex (khóa model); `agent_supports_images` vẫn chỉ
  chặn Cline; nút thứ 6 `Codex`, id `new-session-agent-codex`; tiêu đề/placeholder/ghi chú
  theo tên `Codex`; Rẽ nhánh/Phiên con chỉ Antigravity.

### 5.8. Web PWA (`web/`)

- `lib/agents.ts`: `SelectableAgentType` thêm `"codex"`; `isPromptCapableAgent`,
  `supportsImagesForAgent` cho `codex`; `isModelReadOnlyAgent` thêm `"codex"`;
  `buildCreateSessionAgentFields("codex", …)` → `{ agentType: "codex" }`;
  `canBranchOrCreateSubSession("codex") === false`.
- `NewSessionSheet`: 6 chip agent (nhãn `Codex`), ẩn model cho Codex, ảnh được phép, ghi chú
  theo agent.
- `SessionDetail`: dùng helper chung; Codex gửi prompt được, model chỉ đọc.
- `web/tests/agents.test.ts` mở rộng; rebuild `web/dist`.

## 6. Kế hoạch kiểm thử (TDD)

- **Core — client/resolver:** `resolve_codex_binary` đúng thứ tự; args
  `["app-server","--stdio"]`; `CodexClient` ghép response theo id, nhận server request và
  notification, EOF/crash đánh thức request đang chờ.
- **Core — manager (fake `AcpStarter` bằng pipe trong bộ nhớ):**
  - `initialize` + `initialized` rồi `thread/start` → `SessionCreated` có id `codex-<id>`,
    `on_created` được gọi.
  - `turn/start` → `Update` cho `agentMessage/delta` (`AgentMessageChunk`), reasoning
    (`AgentThoughtChunk`), tool (`ToolActivity`); `turn/completed` → `TurnCompleted`.
  - Gửi tiếp: phiên đã nạp → `turn/start` không gọi lại `thread/start`; phiên chưa nạp
    (giả lập restart) → `thread/resume` rồi `turn/start`.
  - Stop: `cancel_session` gửi `turn/interrupt`, trả deny permission đang chờ, phát
    `TurnCompleted { cancelled: true }` đúng một lần.
  - Quyền: 4 loại server request → `PermissionRequested` đúng `tool_name`/`summary`/
    `args_json`/`questions`; `decide_permission(allow/deny)` gửi response đúng payload và
    phát `PermissionResolved`; timeout → decline; auto-approve trả lời ngay không phát thẻ;
    `sweep_auto_approve_pending` hoạt động.
  - Lỗi: thiếu binary, chưa đăng nhập (initialize trả lỗi auth), không tương thích
    (initialize lỗi khác), `thread/start`/`turn/start` lỗi → `SessionCreateFailed`/
    `TurnCompleted` có thông báo tiếng Việt đúng.
  - Ảnh: `build_turn_input` tạo `localImage`; tệp văn bản ghép vào text; lỗi tệp thiếu
    fail sớm trước khi phát `TurnStarted`.
- **Core — runtime/store/workspace:** định tuyến Codex qua `from_all_configs`; Codex chưa
  bật → `not enabled`; `owns_session` Antigravity loại trừ `codex-`; `agent_store` ghi/
  nạp/xóa `codex-`, tiêu đề `Phiên Codex`; `workspace` nạp tin nhắn Codex.
- **Server (`http_ws_api.rs`):** tạo phiên `codex` trả 202 và vào `/api/state` với
  `agentType == "codex"`; rẽ nhánh/phiên con bị chặn; ảnh được chấp nhận; gửi prompt được;
  `agentType` lạ trả `unsupported_agent`; Cline vẫn `cline_image_unsupported`.
- **Desktop:** suy agent `codex` theo tiền tố; eligibility cho Codex; chọn agent `codex`
  trong draft; model khóa; ảnh cho phép; rẽ nhánh/phiên con chỉ Antigravity.
- **Web:** `node --test web/tests/*.test.ts`, `npm run typecheck`, `npm run build`.

## 7. Việc để lại nhịp sau

Như mục 2 (Ngoài 2F-5). Đặc biệt: import thread CLI, model picker đa agent, quota Codex,
question wizard đầy đủ cho Codex, cross-agent handoff, throttle ghi `Update` (nợ 2F-1).

## 8. Builder check — các quyết định tôi tự chốt

1. **Một tiến trình `codex app-server --stdio` dùng chung** cho mọi phiên Codex (giống dự
   án Go); spawn lười ở lần dùng đầu, tự spawn lại sau crash.
2. **Phát cùng `AcpEvent`** thay vì thêm loại event mới, để server/GPUI/PWA không đổi luồng;
   chỉ thêm routing `codex-` và nút chọn agent.
3. **`requestUserInput` chỉ có duyệt/từ chối** như ACP hiện tại: duyệt chọn đáp án gợi ý
   hoặc đầu tiên cho mỗi câu; chưa nhận đáp án tự nhập (cần đổi `decide_permission` và UI
   của cả 5 agent, để nhịp sau).
4. **Model chỉ đọc ở UI**; `model` truyền vào `thread/start`/`thread/resume`/`turn/start`
   nếu có.
5. **Ảnh dùng `localImage`**, tệp văn bản ghép vào text; fail sớm như ACP nếu tệp thiếu/lỗi.
6. **Không import thread CLI có sẵn** (`thread/list`/`thread/read`), chỉ hiển thị phiên do
   app tạo — giống Cline/OpenCode.
7. **Không kiểm tra quota/tài khoản** ở nhịp này ngoài nhận diện lỗi chưa đăng nhập.
8. **`from_all_configs` thêm tham số `codex` (7 tham số)**; `from_configs` giữ nguyên.

Không có câu hỏi nào cần bạn trả lời thêm ngoài việc duyệt spec này.
