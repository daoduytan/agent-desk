# Stage 2F-4 — OpenCode ngang Cline — Design Spec

**Ngày:** 2026-12-18
**Trạng thái:** Hoàn thành (Đã triển khai 2026-12-18)
**Phạm vi:** Nhịp thứ tư của Chặng 2F (Đa Coding Agent): thêm **OpenCode** vào cùng mức
tính năng với Cline/Grok Build/Devin trên `agent-desk-core`, `agent-desk-server`,
`agent-desk-app` (GPUI) và `web/` (PWA).

---

## 1. Bối cảnh & Mục tiêu

Chặng 2F-1 tách ACP dùng chung và đưa Cline vào đầu-cuối. Nhịp 2F-2 thêm Grok Build
(Cursor) và Devin. Nhịp 2F-4 đưa **OpenCode** vào ở **mức ngang Cline**:

- Người dùng chọn **OpenCode** khi tạo phiên, trên Desktop và PWA.
- Nhận streaming, thẻ duyệt quyền, Stop, gửi tiếp prompt.
- Phiên và tin nhắn lưu trong `~/.agent-desk/state.db`, hiện lại sau khi khởi động lại.
- Không đổi hành vi Antigravity, Cline, Grok Build và Devin hiện tại.

OpenCode v2.6.3 trên máy có lệnh `opencode acp` nói ACP qua stdio. Đã kiểm tra trực tiếp:

- `initialize` trả `protocolVersion: 1`, `agentCapabilities.loadSession: true`,
  `promptCapabilities: { embeddedContext: true, image: true }`,
  `authMethods: [{ id: "opencode-login", description: "Run \`opencode auth login\` in the terminal" }]`,
  `agentInfo: { name: "OpenCode", version: "2.6.3" }`.
- `session/new { cwd, mcpServers: [] }` trả `sessionId` dạng `ses_...` và `configOptions`
  gồm `{ id: "model", type: "select", currentValue: "...", options: [...] }`.
- `session/set_config_option { sessionId, configId: "model", value: "<provider/model>" }`
  trả `configOptions` mới.
- `session/prompt` chạy theo giao thức ACP chuẩn.

**Thành công của 2F-4:**
- Chọn được 5 agent khi tạo phiên (Antigravity, Cline, Grok Build, Devin, OpenCode).
- Phiên OpenCode chạy trọn vòng: tạo, streaming, duyệt quyền, Stop, gửi tiếp, nạp lại
  lịch sử sau khi khởi động lại app, trên Desktop và PWA.
- Toàn bộ test Antigravity/Cline/Cursor/Devin cũ vẫn xanh.

## 2. Phạm vi

### Trong 2F-4

- **Core (`crates/core`)**
  - `acp/client.rs`: `resolve_opencode_binary` (tên `opencode`, thứ tự `~/.local/bin`,
    `PATH`, `/opt/homebrew/bin`, `/usr/local/bin`) và `build_opencode_acp_args()` →
    `["acp"]`.
  - `acp/manager.rs`: hồ sơ OpenCode trong `AcpConfig`/`AcpManager`:
    - `AcpConfig::default_opencode(home)`.
    - Tiền tố phiên `opencode-`; `to_wire_session_id`/`to_app_session_id` dùng chung.
    - Ảnh: có. Ép `auto_approve=false`: không. Đổi model: `session/set_config_option`
      `configId: "model"`, giá trị chuỗi.
    - Thông báo lỗi tiếng Việt cho thiếu CLI / chưa đăng nhập / không tương thích ACP.
    - `owns_session` của Antigravity loại trừ cả `opencode-`.
  - `AgentRuntime`: thêm manager OpenCode, `from_all_configs` nhận thêm cấu hình
    OpenCode, định tuyến theo tiền tố `opencode-`.
  - `agent_store`: `OPENCODE_SESSION_PREFIX`, `agent_type_from_session_id` nhận
    `opencode-` → `OpenCode`; tiêu đề mặc định `Phiên OpenCode`.
  - `workspace`: nạp tin nhắn từ `agent_store` cho phiên OpenCode (dùng chung luồng
    `agent_type_from_session_id`).
- **Server (`crates/server`)**
  - `POST /api/sessions` nhận `agentType` = `antigravity | cline | cursor | devin | opencode`.
  - Chặn rẽ nhánh / phiên con với OpenCode (như các agent app-managed khác).
  - Ảnh: cho phép với OpenCode; vẫn từ chối với Cline (`cline_image_unsupported`).
  - Ghi phiên mới vào `state.db` cho OpenCode qua `on_created`.
  - `POST /api/sessions/:id/prompt`: cho phép OpenCode với phiên đơn; chỉ chặn ảnh với Cline.
- **Desktop GPUI (`crates/app`)**
  - Màn tạo phiên có 5 nút chọn agent: Antigravity, Cline, Grok Build, Devin, OpenCode.
  - Tiêu đề, placeholder, ghi chú agent đổi theo từng agent.
  - Khóa chọn model với OpenCode (model chỉ đọc); chặn gửi ảnh chỉ với Cline;
    chặn Rẽ nhánh / Phiên con với OpenCode.
  - Gửi prompt, hàng đợi, Stop, permission card, ghi `state.db` theo agent của phiên.
- **Web PWA (`web/`)**
  - `NewSessionSheet`: 5 chip agent; ẩn/chỉ đọc model với OpenCode; ảnh bị lọc chỉ với
    Cline; hiển thị gợi ý theo agent.
  - `SessionDetail`: gửi prompt cho OpenCode; model chỉ đọc và chặn ảnh chỉ với Cline.
  - `lib/agents.ts`: mở rộng helper thuần cho `opencode`.
  - Chặn Rẽ nhánh / Phiên con với OpenCode (vẫn chỉ Antigravity).
- **Docs:** cập nhật roadmap và `README.md` sau khi hoàn tất; cập nhật `web/dist` nếu UI đổi.

### Ngoài 2F-4 (để lại các nhịp sau)

- Đồng bộ/import phiên OpenCode đã có sẵn từ CLI (`session/list`, file session trên đĩa).
- Đổ danh mục model OpenCode từ `configOptions` lên model picker; chuyển model từ UI.
- Chọn chế độ/agent con của OpenCode trong UI.
- Cross-agent handoff, Branching/Sub-session/Workflow/Automation/`@` mention/Skills cho
  agent ngoài Antigravity.
- Codex (2F-3).
- Throttle ghi assistant `Update` vào `state.db` (việc còn nợ từ 2F-1).

## 3. Ràng buộc

- Ranh giới crate theo `AGENTS.md`: `core` không phụ thuộc `gpui`/`axum`/`tokio`;
  `server` không phụ thuộc `gpui`.
- Không sửa mã/dữ liệu `../agent-manager`.
- Không phá hành vi Antigravity, Cline, Cursor, Devin: test hiện có là cổng chặn.
- Không thêm dependency mới.
- Không tự ý đăng nhập, không spawn CLI khi chưa cần.
- Không gửi ảnh cho Cline (giữ mã lỗi `cline_image_unsupported`).
- Định dạng `state.db` giữ nguyên: dùng bảng `kv_records`, bucket `agent_session` và
  `agent_session_message`.
- TDD bắt buộc; cổng kiểm tra: `cargo fmt --all -- --check`,
  `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`,
  `cargo build --bin agent-desk`, web `typecheck`, `build`,
  `node --test web/tests/*.test.ts`.

## 4. Phương án & Lựa chọn

### Phương án 1 — Dùng `opencode acp` qua ACP dùng chung *(Chọn)*

Thêm OpenCode vào cùng `AcpConfig`/`AcpManager`/`AgentRuntime` đã có, khai báo phần khác
biệt bằng cờ và thông báo riêng; server/app/web mở rộng các nhánh theo agent. Hạ tầng
JSON-RPC, permission, auto-approve, load session dùng lại toàn bộ.

- **Ưu:** ít rủi ro, tận dụng `manager.rs` đã có test; đúng hướng spec 2F-1; OpenCode
  v2.6.3 hỗ trợ ACP thật (đã kiểm tra).
- **Nhược:** phụ thuộc phiên bản OpenCode có `acp` subcommand; model picker vẫn chỉ đọc.

### Phương án 2 — Adapter CLI/HTTP riêng (`opencode run --format json` / `opencode serve`)

- **Ưu:** đúng chữ roadmap cũ, không phụ thuộc ACP.
- **Nhược:** phải viết runner mới, không có thẻ duyệt quyền/`session/load` sẵn; lớn hơn
  nhiều và lệch mục tiêu dùng chung ACP.

Người dùng chọn **Phương án 1**.

## 5. Thiết kế chi tiết

### 5.1. Bảng hồ sơ agent (bổ sung cột OpenCode)

| Hạng mục | OpenCode |
|---|---|
| Binary | `opencode` |
| Args | `acp` |
| Env thêm | — |
| Tiền tố phiên | `opencode-` |
| Ảnh | Có |
| Ép `auto_approve=false` | Không |
| Đổi model | `session/set_config_option` `configId: "model"`, giá trị chuỗi |
| Lỗi thiếu CLI | `Không tìm thấy OpenCode CLI. Cài \`opencode\` rồi chạy \`opencode auth login\`.` |
| Lỗi chưa đăng nhập | `OpenCode chưa đăng nhập. Chạy \`opencode auth login\` trong terminal rồi thử lại.` |
| Lỗi ACP không tương thích | `OpenCode CLI không tương thích ACP` |

Ghi chú:
- Nhận diện lỗi chưa đăng nhập cho OpenCode: các mẫu chung (`authRequired`,
  `not logged in`, `please log in`, `/login`) cộng thêm `auth login`,
  `not authenticated`, `unauthorized` (không phân biệt hoa thường). Các agent khác giữ
  nguyên bộ nhận diện cũ.
- Lỗi chưa đăng nhập luôn được ưu tiên hơn thông báo "không tương thích ACP" khi
  `initialize` thất bại.
- `session/set_config_option` với giá trị chuỗi đã được kiểm tra chạy được trên
  OpenCode v2.6.3; không cần nhánh thử lại `{value}` như Cursor.

### 5.2. `AgentRuntime`

- `RuntimeInner` thêm `opencode: Option<Arc<AcpManager>>`.
- `from_all_configs(antigravity, cline, cursor, devin, opencode, auto_approve)`;
  `from_configs(antigravity, cline, auto_approve)` gọi lại với `None` cho 3 agent sau;
  `from_manager` gọi `build` với `None`.
- `manager_for(agent)` trả manager tương ứng nếu được bật, ngược lại `None`.
- `manager_for_session(session_id)` theo tiền tố:
  `cline-` → cline; `cursor-` → cursor; `devin-` → devin; `opencode-` → opencode;
  còn lại → antigravity. Nếu agent đó chưa bật → `None` → lỗi `agent ... is not enabled`.
- `owns_session` của Antigravity manager loại trừ cả `opencode-`.
- App `main.rs` và test server dựng runtime bằng `from_all_configs` với đủ 5 cấu hình.

### 5.3. Lưu phiên & tin nhắn (`agent_store.rs`, `workspace.rs`)

- `OPENCODE_SESSION_PREFIX = "opencode-"`; `agent_type_from_session_id`:
  `opencode-` → `OpenCode`.
- `record_agent_session_created` và `record_agent_acp_event` đã tổng quát hóa; chỉ cần
  nhận tiền tố mới. Tiêu đề mặc định `Phiên OpenCode`.
- `workspace`: `load_session_messages_raw` đọc từ `agent_store` khi
  `agent_type_from_session_id` trả `Some` (đã bao gồm OpenCode). Merge phiên giữ
  `agent_type` đã lưu; nếu đang là Antigravity thì suy lại theo tiền tố.
- Server `create_session`: mọi agent app-managed (Cline, Cursor, Devin, OpenCode) gắn
  `on_created` ghi phiên, rồi gọi callback gốc.

### 5.4. Server (`crates/server`)

- `CreateSessionRequest.agent_type`: chấp nhận `antigravity`, `cline`, `cursor`, `devin`,
  `opencode` (không phân biệt hoa thường); giá trị khác trả `400 unsupported_agent` với
  thông báo liệt kê 5 agent.
- Với `opencode`: chặn `branch_from_session_id` hoặc `parent_session_id` với
  `unsupported_agent` (như Cline/Cursor/Devin); cho phép ảnh.
- `send_session_prompt`: cho phép OpenCode cùng Antigravity/Cline/Cursor/Devin; chỉ Cline
  bị chặn ảnh.

### 5.5. Desktop GPUI (`crates/app`)

- `main.rs`: truyền thêm `Some(AcpConfig::default_opencode(Some(&home_dir)))`.
- `state.rs`: `composer_eligibility` cho phép OpenCode; `session_agent_type` và nhánh suy
  ra trong `SessionCreated` dùng `agent_type_from_session_id` (đã bao gồm OpenCode).
- `view.rs`:
  - `is_app_managed_agent` gồm OpenCode; `agent_model_locked` theo đó; `agent_supports_images`
    vẫn chỉ chặn Cline.
  - Nút chọn agent thứ 5 `OpenCode`, id `new-session-agent-opencode`.
  - Tiêu đề/placeholder/ghi chú màn tạo phiên dùng tên hiển thị của agent.
  - Rẽ nhánh / Phiên con: chỉ bật cho Antigravity.

### 5.6. Web PWA (`web/`)

- `lib/agents.ts`:
  - `SelectableAgentType` thêm `"opencode"`.
  - `isPromptCapableAgent`: cả 5 agent.
  - `isModelReadOnlyAgent`: thêm `"opencode"`.
  - `supportsImagesForAgent`: thêm `"opencode"`.
  - `buildCreateSessionAgentFields`: OpenCode chỉ trả `{ agentType }`.
  - `canBranchOrCreateSubSession`: chỉ Antigravity.
- `NewSessionSheet`: 5 chip agent; chọn OpenCode lọc ảnh? Không — OpenCode nhận ảnh, chỉ
  Cline lọc ảnh; ẩn model cho OpenCode; gợi ý model mặc định.
- `SessionDetail`: dùng helper chung; OpenCode gửi prompt được, model chỉ đọc, ảnh được
  phép.
- `SessionInbox`: đã có nhãn `opencode` → `OpenCode`.
- Test thuần trong `web/tests/agents.test.ts` mở rộng cho OpenCode.

## 6. Kế hoạch kiểm thử (TDD)

- **Core**
  - `acp/client.rs`: resolver `opencode` theo thứ tự; `build_opencode_acp_args()` = `["acp"]`.
  - `acp/manager.rs`: `default_opencode` flags; tiền tố `opencode-` (vào-ra 2 chiều);
    lỗi thiếu CLI/chưa đăng nhập/không tương thích; ảnh thành công; model đổi qua
    `set_config_option` chuỗi.
  - `agent_runtime.rs`: `from_all_configs` định tuyến start/cancel/permission/shutdown
    cho 5 agent; `from_configs` giữ tương thích; OpenCode chưa bật trả lỗi `not enabled`.
  - `agent_store.rs`: ghi/nạp/xóa cho `opencode-`; tiêu đề mặc định `Phiên OpenCode`.
  - `workspace.rs`: nạp tin nhắn cho phiên OpenCode; ghép phiên giữ `agent_type`.
- **Server** (`http_ws_api.rs`): tạo phiên `opencode` được chấp nhận; rẽ nhánh/phiên con
  bị chặn; ảnh cho OpenCode được chấp nhận, Cline vẫn `cline_image_unsupported`; gửi
  prompt cho phiên OpenCode; giá trị `agentType` lạ trả `unsupported_agent`.
- **Desktop** (`app` state/view test): chọn 5 agent; suy ra agent theo tiền tố; model khóa
  với OpenCode; ảnh chỉ chặn Cline; rẽ nhánh/phiên con chỉ Antigravity.
- **Web**: `node --test web/tests/*.test.ts` cho helper agent; `typecheck` và `build`.

## 7. Việc để lại nhịp sau

Như mục 2 (Ngoài 2F-4). Đặc biệt: model picker đa agent từ `configOptions`, import phiên
CLI, chế độ/agent con OpenCode, Codex (2F-3), throttle ghi `Update` (nợ 2F-1).

## 8. Builder check — các quyết định tôi tự chốt

1. **Dùng `opencode acp`** thay vì adapter CLI/HTTP riêng: OpenCode v2.6.3 hỗ trợ ACP thật
   (đã probe `initialize`, `session/new`, `session/set_config_option`, `session/prompt`).
2. **Model chỉ đọc** cho OpenCode ở UI (như Cline/Cursor/Devin); API vẫn nhận `model` và
   manager áp dụng qua `session/set_config_option` `configId: "model"`.
3. **Không ép `auto_approve=false`** cho OpenCode; dùng thẻ quyền ACP chuẩn.
4. **Ảnh được phép** cho OpenCode (probe trả `promptCapabilities.image: true`); chỉ Cline
   bị chặn ảnh.
5. **`from_all_configs` nhận thêm tham số cấu hình OpenCode** (6 tham số); cập nhật mọi
   caller (`app/main.rs`, test server, test runtime). `from_configs` giữ nguyên chữ ký.
6. **Không thêm nhánh thử lại `{value}`** cho OpenCode; chỉ Cursor cần nhánh đó.
7. **Không đổi hành vi nhận diện lỗi auth của Cline/Cursor/Devin**; mẫu mở rộng
   (`auth login`, `not authenticated`, `unauthorized`) chỉ áp dụng cho OpenCode.

Không có câu hỏi nào cần bạn trả lời thêm ngoài việc duyệt spec này.
