# Stage 2F-2 — Grok Build (Cursor) & Devin ngang Cline — Design Spec

**Ngày:** 2026-12-18
**Trạng thái:** Hoàn thành (Đã triển khai 2026-12-18)
**Phạm vi:** Nhịp thứ hai của Chặng 2F (Đa Coding Agent): thêm **Grok Build (Cursor)** và
**Devin** vào cùng mức tính năng với Cline trên `agent-desk-core`, `agent-desk-server`,
`agent-desk-app` (GPUI) và `web/` (PWA).

---

## 1. Bối cảnh & Mục tiêu

Chặng 2F-1 đã tách ACP dùng chung (`AcpConfig` đa agent, `AgentRuntime`) và đưa Cline vào
đầu-cuối. Nhịp 2F-2 đưa hai agent ACP nữa vào ở **mức ngang Cline**:

- Người dùng chọn **Grok Build** hoặc **Devin** khi tạo phiên, trên Desktop và PWA.
- Nhận streaming, thẻ duyệt quyền, Stop, gửi tiếp prompt.
- Phiên và tin nhắn lưu trong `~/.agent-desk/state.db`, hiện lại sau khi khởi động lại.
- Không đổi hành vi Antigravity và Cline hiện tại.

Cả hai agent đều nói ACP qua stdio (đối chiếu `../agent-manager/internal/node/cursor` và
`internal/node/devin`):

- **Grok Build (id `cursor`)**: binary `grok` (args `agent stdio`) hoặc `cursor-agent`
  (args `acp`). Phiên có tiền tố `cursor-`. Có ảnh. Đổi model bằng
  `session/set_config_option` (`configId: "model"`), một số bản cần giá trị dạng
  `{ "value": model }`. Lỗi chưa đăng nhập dạng `authRequired` / `not logged in`.
- **Devin (id `devin`)**: binary `devin` (args `acp --process-model in-process`). Phiên có
  tiền tố `devin-`. Có ảnh. Đổi model bằng `session/set_config_option`. Chế độ mặc định
  `accept-edits`; có các chế độ `ask`, `bypass`, `smart` qua `session/set_mode`. Có
  `elicitation/create` (dạng hỏi đáp). Lỗi chưa đăng nhập: mã -32000 hoặc stderr
  `please log in` / `not logged in` / `/login`.

**Thành công của 2F-2:**
- Chọn được 4 agent khi tạo phiên (Antigravity, Cline, Grok Build, Devin).
- Phiên Grok Build và Devin chạy trọn vòng: tạo, streaming, duyệt quyền, Stop, gửi tiếp,
  nạp lại lịch sử sau khi khởi động lại app, trên Desktop và PWA.
- Devin không bao giờ chạy ở chế độ `bypass`/`smart`/`ask` khi gửi prompt thường.
- Toàn bộ test Antigravity/Cline cũ vẫn xanh.

## 2. Phạm vi

### Trong 2F-2

- **Core (`crates/core`)**
  - `AcpConfig` thêm `default_cursor(home)` và `default_devin(home)`, thêm
    `extra_env()` để truyền biến môi trường cho tiến trình con theo agent (Cursor cần
    `NO_OPEN_BROWSER=1`).
  - `AcpStarter` có thêm phương thức mặc định `start_with_env(binary, args, env)`;
    `DefaultAcpStarter` dựng `Command` với env này; các starter giả trong test chỉ cần
    cài `start` như cũ.
  - Resolver binary mới trong `acp/client.rs`: `resolve_cursor_binary` (ưu tiên `grok`,
    rồi `cursor-agent`, theo thứ tự `~/.local/bin`, `PATH`, `/opt/homebrew/bin`,
    `/usr/local/bin`) và `resolve_devin_binary` (`devin`, cùng thứ tự).
  - Hồ sơ hành vi theo agent trong `acp/manager.rs`: args, tiền tố phiên, hỗ trợ ảnh,
    kiểu chọn model, ép tắt auto-approve (chỉ Cline), thông báo lỗi thiếu CLI / chưa đăng
    nhập / không tương thích ACP cho từng agent.
  - Devin: đọc `modes.currentModeId` từ `session/new` (và `session/load`); nếu là
    `bypass`, `smart` hoặc `ask` thì gọi `session/set_mode` sang `accept-edits` trước khi
    gửi `session/prompt`; nếu đổi chế độ thất bại thì kết thúc lượt với lỗi rõ ràng, không
    gửi prompt.
  - Devin: khi agent gửi request `elicitation/create`, trả `{ "action": "decline" }` ngay,
    không treo lượt, không tạo thẻ quyền.
  - Cursor: khi `session/set_config_option` model trả lỗi -32602 với giá trị chuỗi, thử
    lại với `{ "value": model }`.
  - `AgentRuntime` giữ tối đa 4 manager (Antigravity, Cline, Cursor, Devin), thêm
    `from_all_configs(...)`, giữ `from_configs(...)` cũ làm vỏ gọi lại; định tuyến
    `cancel_session` / `manager_for_session` theo tiền tố `cline-`, `cursor-`, `devin-`.
  - `agent_store`: tổng quát hóa cho mọi agent do app quản lý (`cline-`, `cursor-`,
    `devin-`), lưu đúng `agent_type`, tiêu đề mặc định theo agent (`Phiên Cline`,
    `Phiên Grok Build`, `Phiên Devin`). Hàm `record_cline_session_created` đổi tên thành
    `record_agent_session_created(store, agent_type, ...)`.
  - `workspace`: nạp tin nhắn từ `agent_store` cho cả 3 agent app-managed; khi ghép phiên
    giữ nguyên `agent_type` đã lưu (chỉ suy ra từ tiền tố nếu trường này còn trống/ là
    Antigravity do dữ liệu cũ).
- **Server (`crates/server`)**
  - `POST /api/sessions` nhận `agentType` = `antigravity | cursor | devin | cline`.
  - Chặn rẽ nhánh / phiên con với Cursor, Devin (như Cline).
  - Ảnh: cho phép với Cursor và Devin; vẫn từ chối với Cline (`cline_image_unsupported`).
  - Ghi phiên mới vào `state.db` cho cả Cursor/Devin qua `on_created`.
  - `POST /api/sessions/:id/prompt`: cho phép 4 agent với phiên đơn; chỉ chặn ảnh với
    Cline.
  - `GET`/xóa phiên: dùng chung luồng `agent_store` hiện có.
- **Desktop GPUI (`crates/app`)**
  - Màn tạo phiên có 4 nút chọn agent: Antigravity, Cline, Grok Build, Devin.
  - Placeholder, tiêu đề, ghi chú agent đổi theo từng agent.
  - Khóa chọn model với Cline/Grok Build/Devin (model chỉ đọc); chặn gửi ảnh chỉ với Cline;
    chặn Rẽ nhánh / Phiên con với cả 3 agent app-managed.
  - Gửi prompt, hàng đợi, Stop, permission card, ghi `state.db` theo agent của phiên.
  - Suy ra `agent_type` từ tiền tố `cline-` / `cursor-` / `devin-` khi phiên chưa có
    trong snapshot.
- **Web PWA (`web/`)**
  - `NewSessionSheet`: 4 nút agent; ẩn/chỉ đọc model với ba agent app-managed; ảnh bị lọc
    chỉ với Cline; hiển thị gợi ý theo agent.
  - `SessionDetail`: gửi prompt cho 4 agent; model chỉ đọc và chặn ảnh chỉ với Cline.
  - `lib/agents.ts`: mở rộng helper thuần (`SelectableAgentType`, `isPromptCapableAgent`,
    `supportsImagesForAgent`, `fileAcceptForAgent`, `buildCreateSessionAgentFields`,
    `permissionToolLabel`).
  - Chặn Rẽ nhánh / Phiên con với Cline, Grok Build, Devin (vẫn chỉ Antigravity).
- **Docs:** cập nhật roadmap và `README.md` sau khi hoàn tất; cập nhật `web/dist` nếu UI
  đổi.

### Ngoài 2F-2 (để lại các nhịp sau)

- Đồng bộ/import phiên Cursor/Devin đã có sẵn từ CLI (`session/list`, file session trên
  đĩa) — chỉ hiển thị phiên do app tạo, giống Cline.
- Gọi `cursor/list_available_models` để đổ danh mục model; model picker đa agent.
- Chuyển Cursor/Devin sang model khác từ UI.
- `elicitation/create` dạng hỏi đáp đầy đủ (Question Wizard) cho Devin.
- Chế độ chỉ đọc (`ask`) hoặc chọn chế độ Devin trong UI; `bypass`/`smart` bị từ chối.
- Cross-agent handoff, Branching/Sub-session/Workflow/Automation/`@` mention/Skills cho
  agent ngoài Antigravity.
- Codex, OpenCode (2F-3, 2F-4).
- Throttle ghi assistant `Update` vào `state.db` (việc còn nợ từ 2F-1).

## 3. Ràng buộc

- Ranh giới crate theo `AGENTS.md`: `core` không phụ thuộc `gpui`/`axum`/`tokio`;
  `server` không phụ thuộc `gpui`.
- Không sửa mã/dữ liệu `../agent-manager`.
- Không phá hành vi Antigravity và Cline: test hiện có là cổng chặn.
- Không thêm dependency mới.
- Không tự ý đăng nhập, không spawn CLI khi chưa cần; không bao giờ chạy Devin ở chế độ
  `bypass`/`smart`.
- Không gửi ảnh cho Cline (giữ mã lỗi `cline_image_unsupported`).
- Định dạng `state.db` giữ nguyên: dùng bảng `kv_records`, bucket `agent_session` và
  `agent_session_message`.
- TDD bắt buộc; cổng kiểm tra: `cargo fmt --all -- --check`,
  `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`,
  `cargo build --bin agent-desk`, web `typecheck`, `build`,
  `node --test web/tests/*.test.ts`.

## 4. Phương án & Lựa chọn

### Phương án 1 — Mở rộng hồ sơ theo agent trong ACP dùng chung *(Chọn)*

Thêm Cursor và Devin vào cùng `AcpConfig`/`AcpManager`/`AgentRuntime` đã có, mỗi agent
khai báo phần khác biệt bằng cờ và thông báo riêng; server/app/web đổi các nhánh
`Cline` thành nhánh theo agent. Hạ tầng JSON-RPC, permission, auto-approve, load session
dùng lại toàn bộ.

- **Ưu:** ít rủi ro, tận dụng ~6.500 dòng `manager.rs` đã có test; đúng hướng spec 2F-1
  đã chốt; dễ thêm Codex/OpenCode sau này.
- **Nhược:** chạm nhiều chỗ đang viết riêng cho Cline ở server/app/web (đổi thành helper
  dùng chung); cần thêm vài lá chắn riêng cho Devin (mode guard, elicitation).

### Phương án 2 — Mỗi agent một manager riêng (giống dự án Go)

- **Ưu:** cô lập Cursor/Devin khỏi Cline.
- **Nhược:** nhân đôi hạ tầng ACP lần nữa; sửa lỗi phải sửa nhiều nơi; ngược mục tiêu
  dùng chung ACP.

Người dùng chọn **Phương án 1**.

## 5. Thiết kế chi tiết

### 5.1. Bảng hồ sơ agent (`acp/manager.rs`, `acp/client.rs`)

| Hạng mục | Antigravity | Cline | Grok Build (Cursor) | Devin |
|---|---|---|---|---|
| Binary | `agy` | `cline` | `grok`, rồi `cursor-agent` | `devin` |
| Args | `acp --app-data-dir ... --stdio` | `--acp` | `grok` → `agent stdio`; còn lại → `acp` | `acp --process-model in-process` |
| Env thêm | — | — | `NO_OPEN_BROWSER=1` | — |
| Tiền tố phiên | — | `cline-` | `cursor-` | `devin-` |
| Ảnh | Có | Không | Có | Có |
| Ép `auto_approve=false` | Không | Có | Không | Không |
| Đổi model | `session/set_model` | `set_config_option "model"` | `set_config_option "model"` (chuỗi, -32602 thì thử `{value}`) | `set_config_option "model"` |
| Khóa chế độ | — | — | — | `bypass`/`smart`/`ask` → `accept-edits` trước prompt |
| Lỗi thiếu CLI | thông báo `agy` như cũ | `Không tìm thấy cline CLI...` | `Không tìm thấy Grok Build/Cursor CLI...` | `Không tìm thấy Devin CLI...` |
| Lỗi chưa đăng nhập | — | `Cline chưa đăng nhập...` | `Grok Build chưa đăng nhập...` | `Devin chưa đăng nhập...` |
| Lỗi ACP không tương thích | — | `Cline CLI không tương thích ACP` | `Grok Build/Cursor CLI không tương thích ACP` | `Devin CLI không tương thích ACP` |

Ghi chú:
- Nhận diện `authRequired` không phân biệt hoa thường trên lỗi RPC; với Devin nhận thêm
  mã -32000 hoặc chuỗi `please log in`, `not logged in`, `/login` trong lời lỗi/stderr nếu
  có. Lỗi chưa đăng nhập luôn được ưu tiên hơn thông báo "không tương thích ACP" khi
  `initialize` thất bại.
- `resolve_cursor_binary` **không** nhận binary tên chung `agent` (tránh nhặt nhầm tool
  khác); chỉ `grok` và `cursor-agent`.
- `session/set_mode` thêm builder thuần vào `acp/wire.rs` (`sessionId`, `modeId`).

### 5.2. `AgentRuntime`

- `RuntimeInner` thêm `cursor: Option<Arc<AcpManager>>`, `devin: Option<Arc<AcpManager>>`.
- `from_all_configs(antigravity, cline, cursor, devin, auto_approve)`;
  `from_configs(antigravity, cline, auto_approve)` gọi lại với `None, None` để test/caller
  cũ không đổi.
- `manager_for(agent)` trả manager tương ứng nếu được bật, ngược lại `None`.
- `manager_for_session(session_id)` theo tiền tố:
  `cline-` → cline; `cursor-` → cursor; `devin-` → devin; còn lại → antigravity.
  Nếu agent đó chưa bật → `None` → lỗi `agent ... is not enabled`.
- `owns_session` của Antigravity manager loại trừ cả `cline-`, `cursor-`, `devin-`.
- App `main.rs` dựng runtime bằng `from_all_configs` với đủ 4 cấu hình mặc định.

### 5.3. Lưu phiên & tin nhắn (`agent_store.rs`, `workspace.rs`)

- `agent_type_from_session_id(id) -> Option<AgentType>`: `cline-` → Cline,
  `cursor-` → Cursor, `devin-` → Devin.
- `record_agent_session_created(store, agent_type, session_id, workspace_path,
  project_name, prompt, now_ms)`:
  - chỉ nhận id có tiền tố của `agent_type` đó (id lạ bị bỏ qua).
  - tiêu đề mặc định: `Phiên {display_name}`; phần còn lại giữ như Cline.
- `record_agent_acp_event` áp dụng cho cả 3 tiền tố; mọi `ChatMessage` ghi
  `agent_type: Some(<agent của phiên>)`; `ModelsDiscovered`, `TurnStarted`,
  `Update`, `TurnCompleted` giữ logic Cline hiện tại.
- `workspace`: `load_session_messages_raw` nạp từ `agent_store` khi `agent_type` là Cline,
  Cursor hoặc Devin. Khi ghép phiên từ `state.db`, giữ nguyên `agent_type` đã lưu; nếu
  đang là Antigravity (dữ liệu cũ) và id có tiền tố hợp lệ thì suy ra lại theo tiền tố.
- Server `create_session`: mọi agent app-managed (Cline, Cursor, Devin) gắn
  `on_created` ghi phiên, rồi gọi callback gốc (bảo toàn bọc bảo vệ attachment).
- Xóa phiên vẫn gọi `delete_agent_session` như hiện tại.

### 5.4. Server (`crates/server`)

- `CreateSessionRequest.agent_type`: chấp nhận `antigravity`, `cline`, `cursor`, `devin`
  (không phân biệt hoa thường); giá trị khác trả `400 unsupported_agent` với thông báo
  liệt kê 4 agent.
- Với `cursor`/`devin`: chặn `branch_from_session_id` hoặc `parent_session_id` với
  `unsupported_agent` (giống Cline); cho phép ảnh.
- `send_session_prompt`: cho phép Cline/Cursor/Devin cùng Antigravity; chỉ Cline bị chặn
  ảnh.
- `PermissionCard` (web) dùng nhãn công cụ chung; nhãn tiếng Việt hiện có giữ nguyên
  (tên công cụ Cursor/Devin chưa có nhãn riêng sẽ hiển thị nguyên tên).

### 5.5. Desktop GPUI (`crates/app`)

- `state.rs`: thêm hằng prefix dùng chung; `session_agent_type` và nhánh suy ra trong xử
  lý `SessionCreated` dùng `agent_type_from_session_id` cho cả 3 tiền tố.
- `composer_eligibility`: cho phép Cline, Cursor, Devin như Antigravity.
- `view.rs`:
  - Nút chọn agent trong màn tạo phiên (4 nút, id `new-session-agent-<agent>`); đổi agent
    thì xóa model đã chọn và lọc bỏ chip ảnh nếu agent đích không nhận ảnh.
  - Tiêu đề/placeholder/ghi chú màn tạo phiên dùng tên hiển thị của agent.
  - Khóa model: Cline, Cursor, Devin truyền `model = None` khi tạo phiên/gửi prompt/xếp
    hàng.
  - Chỉ Cline chặn ảnh.
  - Rẽ nhánh / Phiên con: chỉ bật cho Antigravity.
  - Nơi đang so `== AgentType::Cline` để ghi tiêu đề/agent ghi chú: thay bằng helper
    theo agent.
- Các callback ghi `state.db` trong `view.rs` dùng chung `record_agent_acp_event` (đã
  tổng quát hóa).

### 5.6. Web PWA (`web/`)

- `types.ts`: giữ `AgentType` (đã có `cursor`, `devin`).
- `lib/agents.ts`:
  - `SelectableAgentType = "antigravity" | "cline" | "cursor" | "devin"`.
  - `isPromptCapableAgent`: cả 4.
  - `supportsImagesForAgent`: Antigravity, Cursor, Devin; Cline là `false`.
  - `buildCreateSessionAgentFields`: với Cline/Cursor/Devin chỉ trả `{ agentType }`
    (bỏ model).
  - `canBranchOrCreateSubSession`: chỉ Antigravity.
  - Thông báo ảnh chỉ dành cho Cline.
- `NewSessionSheet`: 4 chip agent; chọn Cline lọc bỏ ảnh, chọn agent khác giữ ảnh; gợi ý
  theo agent; ẩn model cho 3 agent app-managed.
- `SessionDetail`: `isClineSession` dùng cho ảnh và model đúng như hiện tại; các agent khác
  gửi model như thường.
- `SessionInbox`: nhãn tên agent đã có sẵn cho `cursor` (Grok Build) và `devin`.
- Test thuần trong `web/tests/agents.test.ts` mở rộng cho Cursor/Devin.

## 6. Kế hoạch kiểm thử (TDD)

- **Core**
  - `acp/client.rs`: resolver `grok`/`cursor-agent`/`devin` theo thứ tự; hằng args Cursor
    (`grok` → `agent stdio`, còn lại `acp`) và Devin (`acp --process-model in-process`);
    env `NO_OPEN_BROWSER=1` truyền vào starter.
  - `acp/manager.rs`: `default_cursor`/`default_devin` flags; tiền tố phiên
    `cursor-`/`devin-` (vào-ra 2 chiều); lỗi thiếu CLI/chưa đăng nhập/không tương thích;
    ảnh cho Cursor/Devin thành công, Cline vẫn bị chặn; Cursor thử lại `{value}` khi
    -32602; Devin đổi `smart`/`bypass`/`ask` → `accept-edits` trước prompt, thất bại thì
    không gửi prompt; `elicitation/create` nhận `{action:"decline"}` và lượt vẫn xong.
  - `agent_runtime.rs`: `from_all_configs` định tuyến start/cancel/permission/shutdown
    cho 4 agent; `from_configs` giữ tương thích; agent chưa bật trả lỗi `not enabled`.
  - `agent_store.rs`: ghi/nạp/xóa cho `cursor-` và `devin-`; bỏ qua id Antigravity; tiêu
    đề mặc định đúng agent.
  - `workspace.rs`: nạp tin nhắn cho phiên Cursor/Devin; ghép phiên giữ `agent_type`.
- **Server** (`http_ws_api.rs`): tạo phiên `cursor`/`devin` được chấp nhận; rẽ nhánh/phiên
  con bị chặn; ảnh cho Cursor/Devin được chấp nhận, Cline vẫn `cline_image_unsupported`;
  gửi prompt cho phiên Cursor/Devin; giá trị `agentType` lạ trả `unsupported_agent`.
- **Desktop** (`app` state/view test): chọn 4 agent; suy ra agent theo tiền tố; model khóa
  với 3 agent app-managed; ảnh chỉ chặn Cline; rẽ nhánh/phiên con chỉ Antigravity.
- **Web**: `node --test web/tests/*.test.ts` cho helper agent; `typecheck` và `build`.

## 7. Việc để lại nhịp sau

Như mục 2 (Ngoài 2F-2). Đặc biệt: `cursor/list_available_models`, form `elicitation`
đầy đủ của Devin, chọn chế độ/read-only Devin, import phiên CLI, model picker đa agent,
throttle ghi `Update` (nợ 2F-1).

## 8. Builder check — các quyết định tôi tự chốt

Tôi đã đọc lại spec như một builder mới; các điểm dưới đây là quyết định của tôi, bạn
kiểm tra khi duyệt:

1. **Không nhận binary tên chung `agent`** cho Cursor (dự án Go có dò `--version`/`--help`
   rồi mới nhận). Lý do: tránh spawn nhầm binary tên `agent` của tool khác; người dùng có
   `grok` hoặc `cursor-agent` vẫn chạy.
2. **Model chỉ đọc** cho Cursor/Devin (như Cline), không gọi
   `cursor/list_available_models` ở nhịp này. API vẫn nhận `model` nếu client truyền, và
   Cursor thử lại dạng `{value}` khi gặp -32602.
3. **Devin: không mở chế độ `bypass`/`smart`**; nếu agent trả về các chế độ đó (hoặc
   `ask`) thì tự chuyển về `accept-edits` trước khi gửi prompt; chuyển không được thì dừng
   lượt với lỗi. Chưa có chế độ read-only trong UI.
4. **`elicitation/create` của Devin**: trả `{ "action": "decline" }` ngay, không tạo thẻ
   quyền, không treo lượt. Form hỏi đáp đầy đủ để nhịp UX sau.
5. **Thêm `AcpConfig::extra_env()`** và phương thức mặc định `start_with_env` trên
   `AcpStarter` để truyền `NO_OPEN_BROWSER=1` cho Cursor mà không phá các starter giả
   trong test (không thêm trường vào `AcpConfig`).
6. **Tên hàm `agent_store`**: đổi `record_cline_session_created` →
   `record_agent_session_created(store, agent_type, ...)`; giữ bucket/khoá như cũ.
   Dữ liệu Cline đã lưu vẫn đọc được vì payload đã có `agent_type`.
7. **Không chặn ảnh cho Cursor/Devin**; giữ nguyên mã lỗi `cline_image_unsupported` chỉ
   cho Cline.

Không có câu hỏi nào cần bạn trả lời thêm ngoài việc duyệt spec này.
