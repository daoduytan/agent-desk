# Stage 2F-1 — Nền ACP đa agent & Cline đầu-cuối — Design Spec

**Ngày:** 2026-12-18
**Trạng thái:** Hoàn thành (Đã triển khai 2026-12-18)
**Phạm vi:** Nhịp đầu tiên của Chặng 2F (Đa Coding Agent), chia theo agent:
`agent-desk-core` (ACP dùng chung + runtime đa agent + Cline), `agent-desk-server`,
`agent-desk-app` (GPUI) và `web/` (PWA).

---

## 1. Bối cảnh & Mục tiêu

Chặng 2F đưa các coding agent ngoài Antigravity vào ứng dụng. Theo cách chia đã chốt
(Chặng 2F chia thành 5 nhịp: 2F-1 nền + Cline; 2F-2 Grok Build/Devin; 2F-3 Codex;
2F-4 OpenCode; 2F-5 UX đa agent/handoff/mở khóa workflow-automation-branching), nhịp
này làm hai việc:

1. **Tách ACP dùng chung:** runtime ACP hiện tại trong `crates/core/src/acp/` đang gắn
   với Antigravity (`AcpConfig::default_antigravity`, tham số `agy acp`). Cần cấu hình
   hóa để một implementation ACP phục vụ nhiều agent, kèm một lớp điều phối đa agent
   (chọn manager theo agent, gom sự kiện, tìm manager sở hữu phiên/permission).
2. **Tích hợp Cline đầu-cuối:** người dùng chọn agent **Cline** khi tạo phiên, nhận
   streaming, duyệt/từ chối quyền, dừng lượt, gửi tiếp prompt, và thấy phiên Cline trong
   danh sách cùng lịch sử tin nhắn sau khi khởi động lại — trên cả Desktop GPUI và
   Mobile PWA.

Cline CLI nói ACP qua `cline --acp` (JSON-RPC 2.0 qua stdio), cùng họ giao thức với
Antigravity, nên tận dụng được phần lớn `AcpManager`/`wire` hiện có.

**Thành công của 2F-1:**
- Tạo phiên Cline từ Desktop và PWA, nhận phản hồi streaming, duyệt/từ chối permission,
  Stop, gửi prompt tiếp theo đều chạy thật với `cline --acp`.
- Khởi động lại app: phiên Cline và lịch sử tin nhắn vẫn còn.
- Toàn bộ test Antigravity hiện có tiếp tục xanh, không đổi hành vi.
- Thêm được `Cursor`/`Devin` ở nhịp sau chủ yếu bằng cấu hình + phần riêng nhỏ, không
  phải sửa lại kiến trúc.

## 2. Phạm vi

### Trong 2F-1

- **Core:**
  - `AcpConfig` mang danh tính agent và cấu hình khởi chạy (binary, args, khả năng đặc
    thù) thay vì chỉ Antigravity.
  - `AgentRuntime` điều phối nhiều `AcpManager` (Antigravity + Cline).
  - Hành vi Cline: `cline --acp`, `initialize`, `session/new`, `session/prompt`,
    `session/cancel`, `session/set_config_option` (`configId: "model"`), ép
    `auto_approve=false`, map lỗi `authRequired`.
  - Prompt Cline chỉ nhận **văn bản**; attachment ảnh bị từ chối với lỗi rõ ràng.
  - Phiên Cline dùng ID `cline-<id gốc>`; lưu metadata phiên và tin nhắn vào
    `~/.agent-desk/state.db` để hiển thị lại sau khi khởi động lại.
- **Server:**
  - `POST /api/sessions` nhận `agentType: "cline"`.
  - Prompt, Stop, duyệt permission, đổi/xóa phiên Cline hoạt động qua API/runtime hiện có.
  - `/api/state` và WebSocket trả phiên Cline đã lưu.
- **Desktop GPUI:**
  - Chọn agent Antigravity/Cline trong màn tạo phiên mới.
  - Gửi prompt, Stop, permission card, hiển thị tin nhắn cho phiên Cline.
- **Web PWA:**
  - Chọn agent trong `NewSessionSheet`; hiển thị và thao tác phiên Cline tương tự
    Antigravity (composer, permission card, Stop, lịch sử tin nhắn).

### Ngoài 2F-1 (để lại các nhịp sau)

- Đồng bộ/import phiên Cline CLI đã tồn tại sẵn trong `~/.cline` (mục đích thống kê
  history, quota, sửa tiêu đề từ CLI). 2F-1 chỉ hiển thị phiên do ứng dụng tạo.
- Model picker/catalog đa agent: 2F-1 dùng model mặc định của provider Cline; hiển thị
  tên model hiện tại, chưa đổi model trong UI (API vẫn nhận `model` nếu client truyền).
- Cross-agent handoff, chọn nhiều agent trong Composer, `message_order`.
- Branching, Sub-session parent, Workflow, Automation, Runtime Subagents, `@` mention,
  Skills/Extensions cho Cline — các luồng này vẫn từ chối agent khác Antigravity.
- Grok Build (Cursor), Devin, Codex, OpenCode.
- Cline constants như Plan/Act mode picker, OAuth trong app (`cline auth` chạy ở terminal).
- Ảnh/attachment nhị phân cho Cline.

## 3. Ràng buộc

- **Ranh giới crate (AGENTS.md):** `core` không phụ thuộc `gpui`/`axum`/`tokio`;
  `server` không phụ thuộc `gpui`. Mọi thay đổi ACP/runtime nằm ở `crates/core`.
- **Không sửa mã/dữ liệu `../agent-manager`.** Dùng làm tài liệu tham chiếu.
- **Không phá hành vi Antigravity:** `AcpConfig::default_antigravity` và mặc định hiện
  tại giữ nguyên; test hiện có là cổng chặn.
- **Không tự động auto-approve Cline:** luôn ép `auto_approve=false`; không truyền
  `--yolo`/`--auto-approve`.
- **Không spawn `cline` khi chưa cần** (tạo phiên Cline đầu tiên mới spawn); đóng sạch
  tiến trình khi thoát app/tắt manager.
- **Dùng chung cấu hình người dùng `~/.cline`** (không cô lập `--data-dir`), để
  credential `cline auth` và thói quen terminal khớp.
- **Không thêm dependency mới** nếu thư viện hiện có đủ dùng (serde, rusqlite, std
  process/thread/mpsc đã có).
- **Định dạng `state.db`:** dùng lại bảng `kv_records (bucket, id, payload)` có sẵn.
- **TDD bắt buộc** cho hành vi mới; cổng kiểm tra theo AGENTS.md (`fmt`, `clippy -D
  warnings`, `test --workspace`, `build --bin agent-desk`).

## 4. Phương án & Lựa chọn

### Phương án 1 — Cấu hình hóa `AcpManager` + facade `AgentRuntime` *(Chọn)*

Thêm cấu hình agent vào `AcpConfig` (agent type, binary resolver, args, cờ tính năng),
giữ `AcpManager` làm bộ máy ACP. Thêm `AgentRuntime` (core) sở hữu một `AcpManager` cho
mỗi agent ACP đã bật (Antigravity, Cline), gom sự kiện và định tuyến lệnh theo agent/
phiên. Cline chỉ cần thêm phần khác biệt nhỏ: cách set model bằng
`session/set_config_option`, ép `auto_approve=false`, map lỗi `authRequired`, prompt
chỉ văn bản.

- **Ưu:** dùng lại ~6.500 dòng `manager.rs` đã có test kỹ, không nhân đôi JSON-RPC/
  permission/auto-approve; nhịp sau thêm Cursor/Devin gần như chỉ thêm config; vẫn giữ
  lựa chọn "tách ACP dùng chung" đã chốt trong cách chia 1.
- **Nhược:** cần sửa cẩn thận `AcpConfig`/chỗ tạo manager và sửa test cấu trúc đang
  hiện có (không đổi hành vi); Cline khác Antigravity ở vài điểm phải thêm cờ rõ ràng.

### Phương án 2 — Viết `ClineManager` riêng (giống dự án Go)

Sao chép/viết mới một ACP manager riêng cho Cline.

- **Ưu:** cô lập rủi ro cho Antigravity; Cline có thể xử lý riêng mọi thứ.
- **Nhược:** nhân đôi ~6.500 dòng hạ tầng (transport, permission, auto-approve, load
  session, lỗi); nhịp sau Cursor/Devin lại nhân đôi thêm; sửa lỗi phải sửa nhiều nơi.
  Không tận dụng được "tách ACP dùng chung" đã chốt.

### Phương án 3 — Chạy Cline headless `cline --json` mỗi prompt

Không dùng ACP, gọi CLI headless cho từng prompt.

- **Nhược:** không có permission card tương tác (headless mặc định tự duyệt), không có
  resume session/load, không có model config. Không đạt mục tiêu "đầu-cuối tương tự
  Antigravity".

**Vì sao chọn 1:** giữ một bộ máy ACP duy nhất đã được kiểm chứng, thêm agent mới bằng
cấu hình, đúng với hướng chia nhịp đã chốt, và tránh nợ nhân đôi mã ở các nhịp 2F-2.

## 5. Kiến trúc

```text
crates/core
  acp/wire.rs      (mở rộng: set_config_option, parse configOptions/models)
  acp/client.rs    (giữ; thêm resolver binary dùng chung)
  acp/manager.rs   (AcpManager cấu hình theo AcpConfig; cờ hành vi agent)
  agent_runtime.rs (MỚI: AgentRuntime — nhiều AcpManager, gom event, định tuyến)
  agent_store.rs   (MỚI: đọc/ghi phiên + tin nhắn agent vào state.db)
crates/server
  routes/runtime   (dùng Arc<AgentRuntime>; nhận & lưu phiên Cline; API)
crates/app
  view/state       (dùng Arc<AgentRuntime>; chọn agent khi tạo phiên; composer Cline)
web/src
  NewSessionSheet  (chọn agent; ẩn ảnh với Cline)
  SessionDetail    (composer/permission/model label cho Cline)
```

Một tiến trình ACP dùng chung cho tất cả phiên của cùng một agent (`agy acp` cho
Antigravity, `cline --acp` cho Cline), giống hiện tại.

## 6. Thiết kế chi tiết

### 6.1 Tổng quát hóa ACP (`crates/core/src/acp/`)

- **`AcpConfig`** thêm:
  - `agent_type: AgentType` (mặc định `Antigravity` trong constructor cũ).
  - `agent_profile` (hoặc các cờ tương đương) mô tả khác biệt giữa agent thay vì rẽ
    nhánh theo `agent_type` rải rác:
    - cách tạo args từ binary/config hiện tại (`agy acp --app-data-dir ...` so với
      `cline --acp`);
    - cách đặt model: `session/set_model` (Antigravity) hay
      `session/set_config_option` với `configId: "model"` (Cline);
    - có hỗ trợ ảnh trong prompt hay không (Antigravity có, Cline không);
    - có ép `auto_approve=false` sau `session/new` hay không (Cline có).
  - `default_antigravity(home_dir)` giữ nguyên chữ ký/hành vi;
  - `default_cline(home_dir)` mới: resolve binary `cline` (thứ tự: `binary_path` cấu
    hình → `$HOME/.local/bin/cline` → `PATH` → `/opt/homebrew/bin/cline`,
    `/usr/local/bin/cline`); args `["--acp"]`; `app_data_dir` không dùng.
- **`AcpManager`:**
  - `ensure_process` dùng binary + args theo cấu hình thay vì gọi cứng
    `build_acp_args`.
  - `session/new`:
    - parse `models` và (với Cline) `configOptions` nếu có; model lấy từ
      `models.currentModelId`.
    - nếu agent yêu cầu, gọi `session/set_config_option` `{sessionId, configId:
      "auto_approve", value: false}` sau khi tạo/load phiên; lỗi bước này là lỗi tạo
      phiên (không chạy tiếp khi không xác nhận được auto-approve tắt).
  - Đặt model: nhánh theo cấu hình (Antigravity giữ `session/set_model`; Cline dùng
    `session/set_config_option` `configId: "model"`). `wire.rs` thêm
    `build_session_set_config_option_params(session_id, config_id, value)`.
  - Prompt blocks: nếu agent không nhận ảnh và `options.attachments` có ảnh, trả lỗi
    rõ ràng trước khi spawn (fail-fast như hiện tại); attachment văn bản/workspace vẫn
    đi qua `build_acp_prompt_blocks` (Cline nhận text block; resource block bị hạ xuống
    text note nếu cần — xem 6.2).
  - `owns_session(session_id)` / `owns_permission(perm_id)` (nếu chưa có) để facade
    định tuyến; `shutdown` giữ nguyên.
  - **Session ID Cline:** dùng `cline-<uuid>` ở phía ứng dụng (map sang id gốc khi gọi
    ACP). Antigravity giữ nguyên id hiện tại. Prefix này giúp nhận diện phiên Cline sau
    khi khởi động lại mà không cần sửa payload `Session`/DB.
- **`AgentRuntime` (mới, `crates/core/src/agent_runtime.rs`):**
  - Sở hữu `HashMap<AgentType, Arc<AcpManager>>` (Antigravity + Cline).
  - Phát một luồng sự kiện chung: một thread/worker đọc receiver của từng manager và
    chuyển tiếp sự kiện ra receiver chung; không đổi cấu trúc `AcpEvent` (giữ tương
    thích WS/UI). Bên tiêu thụ xác định agent từ session id (prefix `cline-`) hoặc
    lookup store khi cần.
  - API:
    - `start_session_for_agent(agent: AgentType, workspace, prompt, options)` — chọn
      manager theo `agent`; `start_session_with_options` cũ chuyển tiếp sang
      Antigravity.
    - `send_prompt_for_agent(agent, session_id, ...)`, `cancel_session(session_id)`
      (tìm manager sở hữu theo registry/prefix), `decide_permission(perm_id, allow)`
      (thử manager sở hữu permission), `invalidate_idle_session(session_id)`,
      `sweep_auto_approve_pending(...)` (gom cả hai manager), `set_subagent_resolver`
      (chỉ Antigravity dùng), `subscribe()`, `shutdown()`.
    - Cung cấp constructor `from_configs(antigravity: AcpConfig, cline: Option<AcpConfig>,
      auto_approve)`; app/server tạo runtime thay vì tạo `AcpManager` trực tiếp.
  - Không đổi các method Antigravity đang được gọi ở UI/server: facade có cùng tên với
    hành vi cũ (mặc định Antigravity) để giảm churn.
- **Cline tool/permission:** dùng `parse_permission_request`/`select_permission_options`
  hiện có; thêm map nhãn công cụ Cline ở UI (nếu tên suy ra khác Antigravity).

### 6.2 Hành vi Cline ACP cụ thể

- **Khởi chạy:** `cline --acp`, kế thừa môi trường; một tiến trình dùng chung; spawn
  lười ở phiên Cline đầu tiên. Lỗi thiếu binary → thông báo cài đặt:
  "Không tìm thấy cline CLI. Cài bằng `npm install -g cline` rồi chạy `cline auth`."
- **Handshake:** `initialize` (`protocolVersion: 1`, `clientCapabilities: {}`).
  Lỗi trước handshake → `Cline CLI không tương thích ACP`. Lỗi sau handshake có
  `authRequired`/thông điệp xác thực → thông báo: "Cline chưa đăng nhập. Chạy `cline
  auth` trong terminal rồi thử lại." Các lỗi khác giữ thông điệp gốc.
- **Phiên mới:** `session/new {cwd, mcpServers: []}`; lưu `sessionId` gốc, model hiện
  tại (`models.currentModelId`), workspace; map sang ID `cline-<id gốc>`; ép
  `auto_approve=false`.
- **Streaming:** dùng parser `parse_session_update` hiện có cho `agent_message_chunk`,
  `agent_thought_chunk`, `tool_call`/`tool_call_update`; phát `AcpEvent` như Antigravity.
- **Permission:** `session/request_permission` → card duyệt/từ chối hiện có; chọn option
  allow/reject theo kind; auto-approve dùng `AutoApproveManager` chung; Stop hủy
  permission đang chờ.
- **Stop/Hủy:** `session/cancel` (notification) như hiện tại; dọn pending permission.
- **Prompt tiếp theo:** nếu tiến trình mới khởi động lại, gọi `session/load` (Cline
  replay lịch sử) rồi `session/prompt`; không đổi hành vi `loaded_sessions` của
  `AcpManager`. Khi chỉ đổi model (nếu client truyền), dùng
  `session/set_config_option` `configId: "model"`; nếu model không có trong danh sách
  Cline trả về thì giữ model mặc định thay vì gửi id lạ.
- **Attachment:** Cline chỉ nhận text. Với attachment `upload` văn bản và `workspace`,
  đưa nội dung/đường dẫn vào text block (hoặc resource block nếu Cline chấp nhận; chốt
  theo test thực tế, mặc định inline text). Nếu có ảnh → từ chối tạo/gửi với lỗi
  "Cline chỉ hỗ trợ tệp văn bản, không hỗ trợ ảnh." (mã lỗi ổn định để UI/test dựa vào).
- **Crash/EOF:** giữ cơ chế hiện có của `AcpManager`: pending RPC lỗi, permission hết
  hạn, active turn `TurnCompleted` kèm lỗi, tiến trình khởi động lại được ở lần sau.

### 6.3 Lưu trữ & hiển thị phiên Cline (`crates/core/src/agent_store.rs`)

- **Bucket trong `state.db`** (dùng `SettingsStore` KV sẵn có):
  - `agent_session`, id = session id (`cline-...`), payload = JSON `Session` (id,
    `agentType: "cline"`, workspacePath, projectName, title, model, status,
    lifecycleState, updatedAt).
  - `agent_session_message`, id = `<session_id>:<step_index>` (zero-padded để sort),
    payload = JSON `ChatMessage` (id, sessionId, stepIndex, role, content, thinking,
    toolName, toolArgs, agentType, model, createdAt).
- **Ghi:**
  - Khi tạo phiên Cline thành công: ghi `agent_session` với status `running`, title lấy
    từ prompt đầu (cắt ngắn như quy ước hiện có), projectName = basename workspace.
  - `TurnStarted`: ghi ChatMessage user (nội dung prompt sạch, kèm attachments gốc để
    rehydrate như luồng hiện tại).
  - `Update`: cập nhật ChatMessage assistant đang chạy (gộp text/thinking/tool; ghi
    throttle để tránh ghi SQLite quá dày — khoảng debounce là builder call).
  - `TurnCompleted`: chốt ChatMessage assistant, cập nhật status `idle`/`error`,
    updatedAt; cập nhật title nếu còn trống.
  - Lỗi ghi state.db không làm sập luồng chat; log cảnh báo.
- **Đọc:**
  - `load_workspace_snapshot_with_meta` (workspace.rs) sau khi merge hub + summary
    Antigravity: đọc bucket `agent_session` và chèn phiên Cline chưa có vào snapshot
    (không đè phiên hub/Antigravity trùng id), sau đó áp dụng overlay metadata hiện có
    (title, pin, label, group, lifecycle, project...) để các thao tác sẵn có hoạt động.
  - `load_session_messages_with_store` (workspace.rs): nếu
    `session.agent_type == Cline`, đọc danh sách `agent_session_message` của phiên,
    sort theo stepIndex, rồi chạy rehydrate attachment như cũ. Không đọc `hub.db` cho
    phiên Cline do app tạo.
- **Live state:** WS event vẫn cập nhật trạng thái/stream như Antigravity; khi reload
  snapshot, phiên Cline lấy từ state.db.

### 6.4 Server (`crates/server`)

- `AppServerState`/`EmbeddedServerHandle` đổi từ `Arc<AcpManager>` sang
  `Arc<AgentRuntime>`; mọi lời gọi cũ chuyển sang method tương ứng của facade.
- `POST /api/sessions`:
  - Parse `agentType` (mặc định `antigravity`; chấp nhận `antigravity` và `cline`).
  - Agent khác hai giá trị trên vẫn `400 unsupported_agent` (các agent còn lại cho
    nhịp sau).
  - Với `cline`: từ chối `branchFromSessionId` và `parentSessionId` (chưa hỗ trợ trong
    2F-1) với lỗi `400 unsupported_agent` kèm lý do rõ; từ chối ảnh trong attachments
    (`400`, mã `cline_image_unsupported`); vẫn cho workspace/upload văn bản.
  - Tạo phiên qua `start_session_for_agent(AgentType::Cline, ...)`; callback
    `on_created` ghi metadata phiên Cline (`agent_session`) trước khi phát
    `SessionCreated`.
- `POST /api/sessions/{id}/prompt`: cho phép phiên `cline` (bỏ điều kiện chỉ
  Antigravity), vẫn từ chối multi-agent; chọn manager Cline theo `session.agent_type`;
  attachment ảnh bị từ chối như trên.
- `POST /api/sessions/{id}/stop`: hoạt động cho cả hai agent (facade tìm manager theo
  phiên).
- `POST /api/permissions/{id}/decide`: facade định tuyến theo permission sở hữu.
- Các route khác (title, pin, labels, group, lifecycle, delete, messages, diff) dùng
  chung nhờ phiên Cline xuất hiện trong snapshot và tin nhắn đọc từ state.db; diff hoạt
  động theo workspace như bình thường.
- WS event/push giữ nguyên định dạng; không thêm trường bắt buộc mới.

### 6.5 Desktop GPUI (`crates/app`)

- `main.rs` tạo `AgentRuntime` từ `AcpConfig::default_antigravity` và
  `AcpConfig::default_cline` (nếu có cấu hình; vẫn tạo manager lười, không spawn).
- `NewSessionDraft` thêm `agent_type: AgentType` (mặc định Antigravity). Header màn tạo
  phiên có bộ chọn hai nút **Antigravity | Cline** khi không phải phiên con/nhánh.
  - Nhãn/placeholder dùng tên agent tương ứng ("Tạo phiên Cline mới...", v.v.).
  - Khi chọn Cline: từ chối gửi nếu có ảnh đính kèm (hiện lỗi rõ); ẩn/khóa chọn model
    (dùng model mặc định; hiển thị tên model hiện tại của phiên sau khi tạo).
  - Khi submit: gọi `start_session_for_agent(agent_type, ...)`; callback lưu phiên Cline
    vào state.db giống server.
- `WorkspaceState`/composer: mở khóa gửi prompt cho phiên `cline` (bỏ nhánh
  `DisabledNonAntigravity` cho Cline; vẫn khóa Codex/OpenCode/Cursor/Devin chưa hỗ trợ).
  Stop, queue, permission card, hiển thị tin nhắn dùng lại đúng luồng hiện có.
- Lưu/đọc tin nhắn Cline: nghe sự kiện runtime để ghi state.db (dùng chung hàm với
  server/core), và tải lịch sử phiên Cline bằng `load_session_messages_with_store`.
- Xử lý lỗi Cline khi tạo phiên (thiếu CLI, chưa auth, có ảnh) hiển thị trong khu vực
  lỗi tạo phiên hiện có.

### 6.6 Web PWA (`web/`)

- `NewSessionSheet`:
  - Thêm bộ chọn agent (radio/select) Antigravity/Cline cho phiên mới (ẩn với phiên
    con). Mặc định Antigravity.
  - Chọn Cline: ẩn nút/nhãn đính kèm ảnh hoặc từ chối ảnh với thông báo; ẩn model
    picker (gửi không kèm model, hiển thị "Model mặc định của Cline" khi tạo).
  - Gửi `agentType` trong `createSession`; hiển thị tiêu đề sheet theo agent.
- `SessionDetail`:
  - Cho phép composer gửi prompt cho phiên `cline` (cập nhật điều kiện
    `session.agentType === "antigravity"` ở nơi chặn hiện tại); hiển thị thông báo phù
    hợp thay gì đó như "chỉ Antigravity" cũ.
  - PermissionCard: thêm nhãn tiếng Việt cho tên công cụ Cline thường gặp (chạy lệnh,
    sửa tệp, đọc tệp, tìm kiếm, tải web, công cụ Cline) nếu tên suy ra khác bảng hiện
    có.
  - Model: hiển thị model hiện tại của phiên Cline (nếu có) dạng chỉ đọc; không hiện
    model Antigravity.
- `SessionInbox`: đã có `agentDisplayName("cline") = "Cline"`; giữ nguyên. Các badge
  Antigravity-specific (nếu có) không hiện cho phiên Cline.
- Types/API: `AgentType` đã có `"cline"`; `createSession` đã nhận `agentType`; chỉ cần
  nối UI và trạng thái model/agent.

## 7. Quyết định & Builder calls

**Người dùng/quy trình đã quyết:**
- Chặng 2F chia 5 nhịp theo agent; 2F-1 = nền ACP dùng chung + Cline đầu-cuối.
- Chọn phương án 1 (cấu hình hóa ACP + facade, không viết manager riêng).

**Builder tự quyết trong 2F-1 (có thể điều chỉnh khi code nếu test/live yêu cầu):**
- Tên/sắp xếp file: `crates/core/src/agent_runtime.rs`, `agent_store.rs`; tên
  bucket `agent_session`, `agent_session_message`.
- Cách gom sự kiện từ nhiều manager: một thread fan-in; sự kiện giữ nguyên enum
  `AcpEvent`; nhận diện Cline bằng prefix `cline-`/registry.
- Ghi tin nhắn assistant throttle ~120–250ms hoặc theo từng update nếu đủ nhanh; chốt
  khi đo thực tế.
- Cline attachment văn bản: inline vào text block hay resource block — chọn theo thử
  nghiệm với `cline --acp` thật; mặc định inline text để an toàn.
- Tiêu đề phiên Cline lấy từ prompt đầu (cắt giống quy ước hiện có); không lấy
  `session_info_update.title` trong 2F-1 nếu phức tạp (có thể dùng nếu dễ).
- Cách hiển thị bộ chọn agent ở Desktop: hai nút segmented trong header tạo phiên mới;
  ở Web: select trong form.
- Không lưu model catalog Cline vào `/api/state` trong 2F-1.

## 8. Ca biên & xử lý lỗi

- **Không có `cline` CLI:** tạo phiên Cline trả lỗi rõ, không treo, không để lại tiến
  trình; Antigravity không bị ảnh hưởng.
- **Cline chưa đăng nhập:** lỗi hướng dẫn `cline auth`; phiên không được lưu là thành
  công (nếu lỗi ở `session/new`).
- **Cline chết giữa lượt:** `TurnCompleted` kèm lỗi; phiên chuyển trạng thái lỗi/idle
  trong state.db; lần gửi sau khởi động lại tiến trình và `session/load` nếu cần.
- **Người dùng bấm Stop khi đang chờ permission:** hủy turn + hủy permission, không
  treo.
- **Đóng app khi Cline đang chạy:** `shutdown()` cả hai manager; đóng stdin/kill tiến
  trình Cline sạch như Antigravity.
- **Xóa phiên Cline:** dùng tombstone/xóa hiện có; xóa thêm bản ghi `agent_session` và
  các `agent_session_message` của phiên để không hiện lại sau reload.
- **Dữ liệu state.db hỏng/thiếu bucket:** bỏ qua an toàn, log cảnh báo, không làm hỏng
  snapshot của agent khác.
- **Ảnh gửi cho Cline:** chặn ở cả UI (nếu chọn được) và server/core để không mất dữ
  liệu âm thầm.

## 9. Kiểm thử & Xác minh

- **TDD:** viết test đỏ trước cho từng hành vi (cấu hình ACP đa agent, set
  config option, ép `auto_approve=false`, chặn ảnh Cline, map lỗi auth, lưu/đọc
  `agent_session`/`agent_session_message`, merge snapshot, route API).
- **Core tests:**
  - `AcpConfig::default_cline` resolve binary đúng thứ tự; args `["--acp"]`.
  - Fake ACP server (stdio pipe như test hiện có): `cline` initialize →
    `session/new` → `set_config_option auto_approve=false` → `session/prompt`, kiểm tra
    chuỗi request, streaming, permission, cancel.
  - Set model bằng `session/set_config_option` thay vì `session/set_model`.
  - Lỗi `authRequired` map đúng thông điệp; thiếu binary map đúng thông điệp.
  - Từ chối attachment ảnh cho Cline trước khi spawn; attachment text vẫn gửi.
  - `AgentRuntime`: fan-in sự kiện, định tuyến start/send/cancel/permission theo agent;
    `shutdown` đóng cả hai.
  - `agent_store`: ghi/đọc session + message, sort step, xóa, chịu lỗi dữ liệu hỏng.
  - Snapshot: phiên Cline từ state.db xuất hiện, overlay metadata hoạt động; tin nhắn
    phiên Cline đọc từ state.db; Antigravity không đổi.
- **Server tests:** `POST /api/sessions` với `agentType: "cline"` chấp nhận; agent khác
  vẫn `unsupported_agent`; branch/parent/image bị từ chối đúng mã; prompt/stop/decide
  permission cho phiên Cline định tuyến đúng manager (dùng fake ACP).
- **Frontend tests:** `NewSessionSheet` gửi `agentType`, ẩn ảnh/model với Cline;
  `SessionDetail` cho phép gửi prompt phiên Cline; render nhãn/trạng thái.
- **Cổng kiểm tra (AGENTS.md):**
  - `cargo fmt --all -- --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo test --workspace`
  - `cargo build --bin agent-desk`
  - Web: `npm test` / `npm run build` (dùng đúng script hiện có trong `web/package.json`).
- **Smoke thủ công (cần máy có `cline` + đã `cline auth`):** tạo phiên Cline từ
  Desktop/PWA, xem streaming, duyệt/từ chối lệnh, Stop, gửi tiếp, khởi động lại app và
  mở lại phiên; xác nhận phiên Antigravity cũ vẫn chạy như trước.

## 10. Việc để lại cho các nhịp sau

- 2F-2: Grok Build (Cursor) + Devin dùng lại `AgentRuntime` + ACP config; thêm phần
  riêng của từng agent.
- 2F-3: Codex (giao thức riêng).
- 2F-4: OpenCode (adapter CLI/HTTP riêng).
- 2F-5: model picker/catalog đa agent, cross-agent handoff, chọn nhiều agent,
  `message_order`, mở khóa Workflow/Automation/Branching/Subagents cho agent mới,
  đồng bộ lịch sử Cline CLI hiện có.
