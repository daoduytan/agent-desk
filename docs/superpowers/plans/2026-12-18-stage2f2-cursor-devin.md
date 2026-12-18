# Stage 2F-2 — Grok Build (Cursor) & Devin ngang Cline — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [x]`) syntax for tracking.

**Goal:** Thêm Grok Build (Cursor) và Devin vào ACP đa agent ở mức ngang Cline: tạo phiên, streaming, thẻ quyền, Stop, gửi tiếp, lưu lịch sử `state.db` trên Desktop GPUI và PWA.

**Architecture:** `AcpConfig`/`AcpManager` nhận thêm hai hồ sơ agent (binary, args, tiền tố phiên, ảnh, đổi model, thông báo lỗi) và hai lá chắn riêng cho Devin (khóa chế độ `accept-edits`, từ chối `elicitation/create`). `AgentRuntime` giữ thêm manager Cursor/Devin và định tuyến theo tiền tố `cursor-`/`devin-`. `agent_store` và `workspace` tổng quát hóa cho mọi agent app-managed. Server, GPUI, PWA đổi các nhánh riêng Cline thành helper theo agent.

**Tech Stack:** Rust 2024, serde/serde_json, rusqlite (`SettingsStore`), axum, GPUI, React PWA (node:test).

**Spec:** `docs/superpowers/specs/2026-12-18-stage2f2-cursor-devin-design.md`

## Global Constraints

- Core không phụ thuộc gpui/axum/tokio; server không phụ thuộc gpui.
- Không sửa `../agent-manager`.
- Không thêm dependency mới.
- Giữ nguyên hành vi Antigravity và Cline (test cũ là cổng chặn).
- Không bao giờ chạy Devin ở chế độ `bypass`/`smart`/`ask` khi gửi prompt thường.
- Ảnh bị chặn chỉ với Cline (`cline_image_unsupported`); Cursor/Devin nhận ảnh.
- Bucket `agent_session`, `agent_session_message` trong `kv_records` giữ nguyên.
- TDD: viết test fail trước, rồi code tối thiểu, rồi commit.
- macOS: thêm `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` trước lệnh `cargo` nếu cần.

## Review Focus

1. Thiếu binary `grok`/`cursor-agent` hoặc `devin`: lỗi tiếng Việt rõ, không treo, không để lại tiến trình.
2. Devin trả `modes.currentModeId` là `smart`/`bypass`/`ask`, hoặc `session/set_mode` thất bại: không gửi `session/prompt`, kết thúc lượt với lỗi rõ.
3. Devin gửi `elicitation/create` giữa lượt: nhận `{ "action": "decline" }`, lượt không treo, không tạo thẻ quyền.
4. Lỗi chưa đăng nhập (`authRequired`, `-32000`, `please log in`): thấy hướng dẫn `grok login` / `devin auth login`, không phải thông báo "không tương thích ACP".
5. Khởi động lại app: phiên Cursor/Devin còn nguyên phiên + tin nhắn + `agent_type` + model; bản ghi `state.db` hỏng bị bỏ qua an toàn.

---

### Task 1: Core — wire, client resolver/args/env

**Files:**
- Modify: `crates/core/src/acp/wire.rs`, `crates/core/src/acp/client.rs`, `crates/core/src/acp/mod.rs`

**Interfaces:**
- Produces:
  - `pub fn build_session_set_mode_params(session_id: &str, mode_id: &str) -> Value` → `{ "sessionId": ..., "modeId": ... }`.
  - `pub fn resolve_cursor_binary(home_dir: Option<&Path>, path_env: Option<&OsStr>) -> Option<PathBuf>`: ưu tiên `grok` rồi `cursor-agent`; thứ tự từng tên: `~/.local/bin`, `PATH`, `/opt/homebrew/bin`, `/usr/local/bin`. Không nhận binary tên `agent`.
  - `pub fn resolve_devin_binary(home_dir: Option<&Path>, path_env: Option<&OsStr>) -> Option<PathBuf>`: tên `devin`, cùng thứ tự.
  - `pub fn build_cursor_acp_args(binary_path: &Path) -> Vec<String>`: tên file (lowercase) là `grok`/`grok.exe`/`grok.cmd`/`grok.bat` → `["agent","stdio"]`; còn lại → `["acp"]`.
  - `pub fn build_devin_acp_args() -> Vec<String>` → `["acp","--process-model","in-process"]`.
  - `AcpStarter::start_with_env(&self, binary: &str, args: &[String], env: &[(String, String)]) -> Result<AcpTransport, CoreError>` có thân mặc định gọi `self.start(binary, args)`; `DefaultAcpStarter` ghi đè để thêm `.envs(...)`.
- Export thêm các hàm trên trong `crates/core/src/acp/mod.rs`.

- [ ] **Step 1: Viết test fail** trong `mod tests` của `wire.rs` và `client.rs`:
  - `build_session_set_mode_params` ra đúng JSON `{sessionId, modeId}`.
  - `resolve_cursor_binary` chọn `grok` trước `cursor-agent`; nếu chỉ có `cursor-agent` thì chọn nó; bỏ qua file không executable.
  - `resolve_devin_binary` thấy `devin` trong `~/.local/bin` hoặc `PATH`.
  - `build_cursor_acp_args(Path::new("/x/grok")) == ["agent","stdio"]`, `.../cursor-agent` → `["acp"]`; `build_devin_acp_args()` đúng hằng.
  - Starter giả chỉ cài `start` vẫn gọi được `start_with_env`.
- [ ] **Step 2: Chạy test** `DEVELOPER_DIR=... cargo test -p agent-desk-core acp::` → FAIL do thiếu hàm.
- [ ] **Step 3: Triển khai** các hàm/builder và phương thức starter.
- [ ] **Step 4: Chạy lại** `cargo test -p agent-desk-core acp::` → PASS.
- [ ] **Step 5: Commit** `feat(core): add cursor and devin acp client helpers`.

### Task 2: Core — hồ sơ hành vi Cursor/Devin trong `AcpManager`

**Files:**
- Modify: `crates/core/src/acp/manager.rs`

**Interfaces:**
- Consumes: các hàm Task 1.
- Produces:
  - `AcpConfig::default_cursor(home_dir: Option<&Path>) -> Self` (binary `resolve_cursor_binary`, `disable_sandbox: true`, `agent_type: Cursor`, `app_data_dir: ""`, starter mặc định).
  - `AcpConfig::default_devin(home_dir: Option<&Path>) -> Self` (binary `resolve_devin_binary`, `agent_type: Devin`, cùng mặc định còn lại).
  - `AcpConfig::extra_env(&self) -> Vec<(String, String)>`: Cursor → `[("NO_OPEN_BROWSER","1")]`, còn lại rỗng.
  - `acp_args()`: Cline `["--acp"]`, Cursor `build_cursor_acp_args(binary)`, Devin `build_devin_acp_args()`, Antigravity giữ `build_acp_args(...)`.
  - `uses_config_option_model()`: `matches!(agent_type, Cline | Cursor | Devin)`.
  - `session_id_prefix()`: Cline → `"cline-"`, Cursor → `"cursor-"`, Devin → `"devin-"`; Antigravity `None`. `to_wire_session_id`/`to_app_session_id` dùng prefix này.
  - `owns_session` cho Antigravity loại trừ cả `cline-`, `cursor-`, `devin-`.
  - Hằng thông báo lỗi tiếng Việt:
    - CURSOR: thiếu CLI "Không tìm thấy Grok Build/Cursor CLI. Cài `grok` (hoặc `cursor-agent`) rồi chạy `grok login`."; không tương thích "Grok Build/Cursor CLI không tương thích ACP"; chưa đăng nhập "Grok Build chưa đăng nhập. Chạy `grok login` (hoặc `cursor-agent login`) trong terminal rồi thử lại."
    - DEVIN: thiếu CLI "Không tìm thấy Devin CLI. Cài `devin` rồi chạy `devin auth login`."; không tương thích "Devin CLI không tương thích ACP"; chưa đăng nhập "Devin chưa đăng nhập. Chạy `devin auth login` trong terminal rồi thử lại."
  - `map_agent_error_text`: nhận diện `authrequired`, `not logged in`, `please log in`, `/login` (không phân biệt hoa thường); `-32000` cho Devin.
  - `resolve_binary_str`: dùng thông báo thiếu CLI theo từng agent.
  - Lỗi `initialize`: nếu lỗi là auth → thông báo chưa đăng nhập; ngược lại với Cline/Cursor/Devin → thông báo không tương thích; Antigravity giữ `acp initialize: ...`.
  - `ensure_session_model`: Cursor thử `Value::String(target)`; nếu lỗi có `-32602` hoặc `invalid params` thì thử lại `json!({"value": target})`.
  - Devin mode guard: hàm `enforce_devin_safe_mode(...)` đọc `modes.currentModeId` trong response `session/new`/`session/load`; nếu là `bypass`/`smart`/`ask` (không phân biệt hoa thường) thì gọi `session/set_mode` với `accept-edits`; lỗi → `CoreError::Acp("Devin safe mode switch failed: ...")`, lượt dừng trước khi gửi prompt.
  - `handle_server_request`: `method == "elicitation/create"` → `respond_result(id, json!({"action":"decline"}))` và trả về (không tạo permission).
  - Nơi spawn tiến trình gọi `starter.start_with_env(binary, args, &cfg.extra_env())`.

- [ ] **Step 1: Viết test fail** trong `mod tests` của `manager.rs` (theo kiểu fake ACP server của test Cline hiện có):
  - `default_cursor_config_resolves_binary_and_args`: `default_cursor` → prefix `cursor-`, args theo tên binary, `supports_images() == true`, `forces_auto_approve_off() == false`, `uses_config_option_model() == true`, `extra_env()` chứa `NO_OPEN_BROWSER=1`.
  - `default_devin_config_uses_in_process_args`: args `["acp","--process-model","in-process"]`, prefix `devin-`, `supports_images() == true`.
  - `cursor_session_ids_roundtrip_with_prefix`: `session/new` trả `"abc"` → event `cursor-abc`; RPC gửi đi dùng `"abc"`.
  - `auth_and_missing_binary_errors_are_mapped_for_cursor_and_devin`: thiếu binary → thông báo tương ứng; initialize trả lỗi auth → thông báo chưa đăng nhập; initialize lỗi thường → không tương thích.
  - `cursor_and_devin_accept_image_blocks_but_cline_rejects`: prompt kèm ảnh thành công với Cursor/Devin; Cline vẫn lỗi `cline_image_unsupported`.
  - `cursor_model_option_retries_object_value_on_invalid_params`: fake server trả -32602 cho chuỗi, chấp nhận `{ "value": "m" }`.
  - `devin_switches_unsafe_mode_before_prompt`: `session/new` trả `modes.currentModeId = "smart"` → manager gửi `session/set_mode` `accept-edits` trước `session/prompt` với thứ tự đúng.
  - `devin_aborts_turn_when_mode_switch_fails`: `session/set_mode` lỗi → `TurnCompleted { error: Some(...) }`, không có `session/prompt`.
  - `devin_declines_elicitation_without_stalling_turn`: fake server gửi request `elicitation/create` giữa lượt → nhận đúng `{"action":"decline"}`, lượt vẫn kết thúc bình thường.
- [ ] **Step 2: Chạy test** `cargo test -p agent-desk-core acp::manager` → FAIL.
- [ ] **Step 3: Triển khai** các thay đổi trên.
- [ ] **Step 4: Chạy lại toàn bộ test `agent-desk-core`** → PASS (test Antigravity/Cline cũ vẫn xanh).
- [ ] **Step 5: Commit** `feat(core): support cursor and devin behavior in acp manager`.

### Task 3: Core — `AgentRuntime` bốn manager

**Files:**
- Modify: `crates/core/src/agent_runtime.rs`, `crates/core/src/acp/mod.rs`

**Interfaces:**
- Produces:
  - `AgentRuntime::from_all_configs(antigravity_cfg: AcpConfig, cline_cfg: Option<AcpConfig>, cursor_cfg: Option<AcpConfig>, devin_cfg: Option<AcpConfig>, auto_approve: Option<Arc<AutoApproveManager>>) -> (Self, mpsc::Receiver<AcpEvent>)`.
  - `from_configs(antigravity, cline, auto_approve)` gọi `from_all_configs(ag, cline, None, None, auto_approve)`.
  - `manager_for(agent)` trả manager cho `Antigravity | Cline | Cursor | Devin` khi được bật.
  - `manager_for_session(id)`: `cline-` → cline, `cursor-` → cursor, `devin-` → devin, còn lại → antigravity; agent chưa bật → `None` → lỗi `agent ... is not enabled`.
- [ ] **Step 1: Viết test fail** trong `tests` của `agent_runtime.rs`:
  - `from_all_configs_routes_start_for_cursor_and_devin`: start cho `AgentType::Cursor` gọi starter cursor với binary/args cursor; `Devin` gọi starter devin; `SessionCreateFailed` vẫn fan-in.
  - `cancel_and_shutdown_route_for_all_four_agents`: `cancel_session("cursor-abc")`, `cancel_session("devin-abc")` thành công khi bật; lỗi `not enabled` khi tắt.
  - `from_configs_keeps_two_agent_compatibility`: `from_configs` cũ; `cursor-abc` báo `not enabled`.
- [ ] **Step 2: Chạy test** → FAIL.
- [ ] **Step 3: Triển khai** thêm trường `cursor`/`devin`, forwarder, routing.
- [ ] **Step 4: Chạy lại** `cargo test -p agent-desk-core agent_runtime` → PASS.
- [ ] **Step 5: Commit** `feat(core): route four agents in AgentRuntime`.

### Task 4: Core — `agent_store` + `workspace` cho ba agent app-managed

**Files:**
- Modify: `crates/core/src/agent_store.rs`, `crates/core/src/workspace.rs`

**Interfaces:**
- Produces:
  - `pub fn agent_type_from_session_id(session_id: &str) -> Option<AgentType>`: `cline-` → Cline, `cursor-` → Cursor, `devin-` → Devin, còn lại `None`.
  - `pub fn record_agent_session_created(store: &SettingsStore, agent_type: &AgentType, session_id: &str, workspace_path: &str, project_name: &str, prompt: &str, now_ms: i64) -> Result<(), CoreError>` (đổi tên từ `record_cline_session_created`; bỏ qua nếu tiền tố không khớp `agent_type`). Tiêu đề mặc định `format!("Phiên {}", agent_type.display_name())`.
  - `record_agent_acp_event`: áp dụng cho cả 3 tiền tố; `agent_type` của `ChatMessage`/`Session` lấy từ `agent_type_from_session_id`.
  - `workspace::load_session_messages_raw`: đọc từ `agent_store` khi `agent_type` là Cline, Cursor hoặc Devin.
  - Merge phiên từ `state.db`: giữ `agent_type` đã lưu; nếu đang là Antigravity thì suy lại bằng `agent_type_from_session_id`.
- [ ] **Step 1: Viết test fail**:
  - `agent_store`: `record_agent_session_created` với `cursor-1` (Cursor) và `devin-1` (Devin) tạo đúng tiêu đề/agent; id `cursor-1` với `AgentType::Devin` bị bỏ qua; chuỗi event cho `cursor-1` lưu tin nhắn có `agent_type == Some(Cursor)`; xóa phiên xóa cả message.
  - `workspace`: snapshot chứa phiên `cursor-x`/`devin-x` đúng `agent_type`; `load_session_messages_with_store` trả tin nhắn đã lưu cho phiên Cursor/Devin.
- [ ] **Step 2: Chạy test** `cargo test -p agent-desk-core agent_store` và `workspace` → FAIL.
- [ ] **Step 3: Triển khai** tổng quát hóa.
- [ ] **Step 4: Chạy lại** toàn bộ test `agent-desk-core` → PASS.
- [ ] **Step 5: Commit** `feat(core): persist cursor and devin sessions in state.db`.

### Task 5: Server — nhận `cursor`/`devin` qua API

**Files:**
- Modify: `crates/server/src/routes.rs`, `crates/server/tests/http_ws_api.rs`
- Kiểm tra `crates/server/src/runtime.rs` (ghi `record_agent_acp_event` đã dùng chung).

**Interfaces:**
- Consumes: `agent_store::agent_type_from_session_id`, `record_agent_session_created`, `AgentRuntime::from_all_configs`, `AcpConfig::default_cursor/default_devin`.
- Hành vi:
  - `POST /api/sessions` nhận `agentType` = `antigravity | cline | cursor | devin` (không phân biệt hoa thường); khác → `400 unsupported_agent` với thông báo liệt kê 4 agent.
  - Cursor/Devin: từ chối branch/parent như Cline; cho phép ảnh; ghi `agent_session` qua `on_created` với đúng `agent_type`.
  - `POST /api/sessions/{id}/prompt`: cho phép 4 agent đơn; chỉ Cline bị chặn ảnh.
  - Test helper trong `http_ws_api.rs` dựng runtime 4 agent (dùng `from_all_configs`) với starter giả ghi lại args.
- [ ] **Step 1: Viết test fail** trong `crates/server/tests/http_ws_api.rs`:
  - `create_session_accepts_cursor_and_devin`: `POST /api/sessions` với `agentType: "cursor"` và `"devin"` trả 202, starter nhận đúng binary/args của từng agent, phiên xuất hiện trong `/api/state` (qua `state.db`).
  - `create_session_rejects_branch_and_sub_session_for_cursor_and_devin`: `parentSessionId` hoặc `branchFromSessionId` → `400 unsupported_agent`.
  - `create_session_allows_images_for_cursor_and_devin_but_not_cline`: Cursor/Devin với ảnh → 202; Cline với ảnh → `400 cline_image_unsupported`.
  - `send_prompt_allows_cursor_and_devin_sessions`: phiên Cursor/Devin gửi prompt trả 202 và starter nhận `session/prompt`.
  - `create_session_rejects_unknown_agent_type`: `"bogus"` → `400 unsupported_agent`.
- [ ] **Step 2: Chạy test** `cargo test -p agent-desk-server --test http_ws_api create_session_accepts_cursor` (và các tên trên) → FAIL.
- [ ] **Step 3: Triển khai** trong `routes.rs`.
- [ ] **Step 4: Chạy lại** `cargo test -p agent-desk-server` → PASS.
- [ ] **Step 5: Commit** `feat(server): accept cursor and devin sessions`.

### Task 6: Desktop GPUI — chọn 4 agent

**Files:**
- Modify: `crates/app/src/main.rs`, `crates/app/src/state.rs`, `crates/app/src/view.rs`

**Interfaces:**
- `main.rs`: `AgentRuntime::from_all_configs(AcpConfig::default_antigravity(...), Some(default_cline(...)), Some(default_cursor(...)), Some(default_devin(...)), Some(auto_approve))`.
- `state.rs`: `session_agent_type` và nhánh suy ra trong `SessionCreated` dùng `agent_type_from_session_id`; `composer_eligibility` cho phép `Antigravity | Cline | Cursor | Devin`.
- `view.rs`:
  - 4 nút agent trong màn tạo phiên, id `new-session-agent-antigravity|cline|cursor|devin`; chọn agent không nhận ảnh thì lọc bỏ chip ảnh; chọn agent app-managed thì xóa model đã chọn.
  - Tiêu đề `Phiên {display_name} mới`, placeholder và ghi chú theo agent (Cline giữ ghi chú chỉ tệp văn bản; Cursor/Devin ghi chú model mặc định).
  - Truyền `model = None` cho Cline, Cursor, Devin khi tạo phiên/gửi prompt/xếp hàng; chỉ Cline chặn ảnh; Rẽ nhánh / Phiên con chỉ Antigravity.
- [ ] **Step 1: Viết test fail** trong `state.rs` tests:
  - `session_agent_type_derives_cursor_and_devin_from_prefix`.
  - `composer_eligibility_allows_cursor_and_devin_sessions`.
  - `draft_agent_type_accepts_cursor_and_devin`.
- [ ] **Step 2: Chạy test** `cargo test -p agent-desk-app` (các tên trên) → FAIL.
- [ ] **Step 3: Triển khai** state/view/main.
- [ ] **Step 4: Chạy lại** `cargo test -p agent-desk-app` → PASS.
- [ ] **Step 5: Commit** `feat(app): add Grok Build and Devin agent selection`.

### Task 7: Web PWA — chọn 4 agent

**Files:**
- Modify: `web/src/lib/agents.ts`, `web/src/components/NewSessionSheet.tsx`, `web/src/components/SessionDetail.tsx`, `web/tests/agents.test.ts`
- Rebuild: `web/dist`

**Interfaces:**
- `SelectableAgentType = "antigravity" | "cline" | "cursor" | "devin"`.
- `isPromptCapableAgent`: 4 agent trên.
- `supportsImagesForAgent`: `antigravity | cursor | devin` → true; `cline` → false.
- `buildCreateSessionAgentFields`: Cline/Cursor/Devin chỉ trả `{ agentType }` (bỏ model).
- Thêm `isModelReadOnlyAgent(agentType)`: true cho `cline | cursor | devin`.
- UI: `NewSessionSheet` 4 chip agent, lọc ảnh chỉ khi chọn Cline, ghi chú theo agent, ẩn model cho agent app-managed; `SessionDetail` ẩn model + chặn ảnh chỉ theo `isModelReadOnlyAgent` (ảnh vẫn chỉ chặn Cline).
- [ ] **Step 1: Viết test fail** trong `web/tests/agents.test.ts`: cập nhật test cũ cho 4 agent; thêm test `supportsImagesForAgent("cursor"/"devin") === true`, `fileAcceptForAgent("cursor")` có ảnh, `buildCreateSessionAgentFields("cursor"/"devin", "m") === { agentType }`, `isModelReadOnlyAgent("cline"/"cursor"/"devin") === true`, `isModelReadOnlyAgent("antigravity") === false`, chặn branch cho `cursor`/`devin`.
- [ ] **Step 2: Chạy test** `node --test web/tests/*.test.ts` → FAIL.
- [ ] **Step 3: Triển khai** helper + components.
- [ ] **Step 4: Chạy lại** `node --test web/tests/*.test.ts`, `cd web && npm run typecheck && npm run build` → PASS.
- [ ] **Step 5: Commit** `feat(web): add Grok Build and Devin agent selection`.

### Task 8: Cổng kiểm tra, docs, hoàn tất nhánh

- [x] **Step 1:** Cập nhật roadmap (`docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md`) và `README.md`: đánh dấu 2F-2 xong (Grok Build/Cursor + Devin), còn Codex/OpenCode.
- [x] **Step 2:** Chạy đủ cổng:
  - `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo test --workspace`
  - `cargo build --bin agent-desk`
  - `node --test web/tests/*.test.ts`
  - `cd web && npm run typecheck && npm run build`
- [x] **Step 3:** Sửa mọi lỗi/cảnh báo, chạy lại tới khi 0 error, 0 warning.
- [x] **Step 4:** Commit docs; merge nhánh `feat/stage2f2-cursor-devin` vào `main` (fast-forward) khi xanh toàn bộ, rồi chạy lại `cargo test --workspace` sau merge.
