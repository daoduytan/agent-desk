# Stage 2F-4 — OpenCode ngang Cline — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Thêm OpenCode vào ACP đa agent ở mức ngang Cline: tạo phiên, streaming, thẻ quyền, Stop, gửi tiếp, lưu lịch sử `state.db` trên Desktop GPUI và PWA.

**Architecture:** `AcpConfig`/`AcpManager` nhận thêm hồ sơ OpenCode (binary `opencode`, args `acp`, tiền tố `opencode-`, ảnh, đổi model qua `session/set_config_option`, thông báo lỗi). `AgentRuntime` giữ thêm manager OpenCode và định tuyến theo tiền tố `opencode-`. `agent_store` và `workspace` dùng chung luồng `agent_type_from_session_id`. Server, GPUI, PWA mở rộng các nhánh theo agent.

**Tech Stack:** Rust 2024, serde/serde_json, rusqlite (`SettingsStore`), axum, GPUI, React PWA (node:test).

**Spec:** `docs/superpowers/specs/2026-12-18-stage2f4-opencode-design.md`

## Global Constraints

- Core không phụ thuộc gpui/axum/tokio; server không phụ thuộc gpui.
- Không sửa `../agent-manager`.
- Không thêm dependency mới.
- Giữ nguyên hành vi Antigravity, Cline, Cursor, Devin (test cũ là cổng chặn).
- Ảnh bị chặn chỉ với Cline (`cline_image_unsupported`); OpenCode nhận ảnh.
- Bucket `agent_session`, `agent_session_message` trong `kv_records` giữ nguyên.
- TDD: viết test fail trước, rồi code tối thiểu, rồi commit.
- macOS: thêm `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` trước lệnh `cargo` nếu cần.

## Review Focus

1. Thiếu binary `opencode`: lỗi tiếng Việt rõ, không treo, không để lại tiến trình.
2. Lỗi chưa đăng nhập (`authRequired`, `opencode auth login`, `not authenticated`): thấy hướng dẫn `opencode auth login`, không phải thông báo "không tương thích ACP".
3. Phiên OpenCode có id `opencode-<wire>`; RPC gửi đi dùng `<wire>` (bỏ tiền tố).
4. Khởi động lại app: phiên OpenCode còn nguyên phiên + tin nhắn + `agent_type`; bản ghi `state.db` hỏng bị bỏ qua an toàn.
5. Không phá 4 agent cũ: test Antigravity/Cline/Cursor/Devin vẫn xanh.

---

### Task 1: Core — client resolver/args OpenCode

**Files:**
- Modify: `crates/core/src/acp/client.rs`, `crates/core/src/acp/mod.rs`

**Interfaces:**
- Produces:
  - `pub fn resolve_opencode_binary(home_dir: Option<&Path>, path_env: Option<&OsStr>) -> Option<PathBuf>`: tên `opencode`, thứ tự `~/.local/bin`, `PATH`, `/opt/homebrew/bin`, `/usr/local/bin`.
  - `pub fn build_opencode_acp_args() -> Vec<String>` → `["acp"]`.
- Export thêm hai hàm trên trong `crates/core/src/acp/mod.rs`.

- [ ] **Step 1: Viết test fail** trong `mod tests` của `client.rs`:
  - `resolve_opencode_binary` thấy `opencode` trong `~/.local/bin` hoặc `PATH`; trả `None` khi không có.
  - `build_opencode_acp_args()` == `["acp"]`.
- [ ] **Step 2: Chạy test** `DEVELOPER_DIR=... cargo test -p agent-desk-core acp::client` → FAIL do thiếu hàm.
- [ ] **Step 3: Triển khai** hai hàm và export.
- [ ] **Step 4: Chạy lại** `cargo test -p agent-desk-core acp::client` → PASS.
- [ ] **Step 5: Commit** `feat(core): add opencode acp client helpers`.

### Task 2: Core — hồ sơ hành vi OpenCode trong `AcpManager`

**Files:**
- Modify: `crates/core/src/acp/manager.rs`

**Interfaces:**
- Consumes: các hàm Task 1.
- Produces:
  - `AcpConfig::default_opencode(home_dir: Option<&Path>) -> Self` (binary `resolve_opencode_binary`, `disable_sandbox: true`, `agent_type: OpenCode`, `app_data_dir: ""`, starter mặc định).
  - `acp_args()`: OpenCode → `build_opencode_acp_args()`.
  - `extra_env()`: OpenCode rỗng.
  - `uses_config_option_model()`: gồm `OpenCode`.
  - `session_id_prefix()`: OpenCode → `"opencode-"`.
  - `owns_session` cho Antigravity loại trừ `opencode-`.
  - Hằng thông báo lỗi tiếng Việt:
    - thiếu CLI: `Không tìm thấy OpenCode CLI. Cài \`opencode\` rồi chạy \`opencode auth login\`.`
    - không tương thích: `OpenCode CLI không tương thích ACP`
    - chưa đăng nhập: `OpenCode chưa đăng nhập. Chạy \`opencode auth login\` trong terminal rồi thử lại.`
  - `map_agent_error_text`: với OpenCode nhận thêm `auth login`, `not authenticated`, `unauthorized` (không phân biệt hoa thường); các agent khác giữ nguyên.
  - `map_init_error_text`: OpenCode → thông báo không tương thích.
  - `resolve_binary_str`: dùng thông báo thiếu CLI của OpenCode.
- [ ] **Step 1: Viết test fail** trong `mod tests` của `manager.rs`:
  - `default_opencode_config_sets_expected_flags`: binary `opencode` trong `~/.local/bin`; args `["acp"]`; prefix `opencode-`; `supports_images() == true`; `forces_auto_approve_off() == false`; `uses_config_option_model() == true`; `extra_env().is_empty()`.
  - `opencode_flow_maps_prefix_and_accepts_images`: fake ACP server trả `"raw-o1"` → event `opencode-raw-o1`; RPC `session/prompt` dùng `"raw-o1"`; prompt kèm ảnh thành công.
  - `opencode_maps_missing_binary_auth_and_incompatible_errors`: thiếu binary → thông báo OpenCode; initialize lỗi auth (`opencode auth login`) → thông báo chưa đăng nhập; initialize lỗi thường → không tương thích.
  - `opencode_model_uses_config_option_string`: `session/set_config_option` `configId: "model"`, value chuỗi.
- [ ] **Step 2: Chạy test** `cargo test -p agent-desk-core acp::manager` → FAIL.
- [ ] **Step 3: Triển khai** các thay đổi trên.
- [ ] **Step 4: Chạy lại toàn bộ test `agent-desk-core`** → PASS (test cũ vẫn xanh).
- [ ] **Step 5: Commit** `feat(core): support opencode behavior in acp manager`.

### Task 3: Core — `AgentRuntime` năm manager

**Files:**
- Modify: `crates/core/src/agent_runtime.rs`

**Interfaces:**
- Produces:
  - `AgentRuntime::from_all_configs(antigravity_cfg: AcpConfig, cline_cfg: Option<AcpConfig>, cursor_cfg: Option<AcpConfig>, devin_cfg: Option<AcpConfig>, opencode_cfg: Option<AcpConfig>, auto_approve: Option<Arc<AutoApproveManager>>) -> (Self, mpsc::Receiver<AcpEvent>)`.
  - `from_configs(antigravity, cline, auto_approve)` gọi `from_all_configs(ag, cline, None, None, None, auto_approve)`.
  - `manager_for(agent)` trả manager cho `Antigravity | Cline | Cursor | Devin | OpenCode` khi được bật.
  - `manager_for_session(id)`: `opencode-` → opencode; còn lại như cũ.
- [ ] **Step 1: Viết test fail** trong `tests` của `agent_runtime.rs`:
  - `from_all_configs_routes_start_for_opencode`: start cho `AgentType::OpenCode` gọi starter opencode với binary `fake-opencode` và args `["acp"]`; `SessionCreateFailed` vẫn fan-in.
  - `cancel_routes_for_all_five_agents_and_disabled_errors`: `cancel_session("opencode-abc")` thành công khi bật; `from_configs` cũ báo `not enabled`.
- [ ] **Step 2: Chạy test** → FAIL.
- [ ] **Step 3: Triển khai** thêm trường `opencode`, forwarder, routing; cập nhật các caller `from_all_configs` trong test hiện có.
- [ ] **Step 4: Chạy lại** `cargo test -p agent-desk-core agent_runtime` → PASS.
- [ ] **Step 5: Commit** `feat(core): route five agents in AgentRuntime`.

### Task 4: Core — `agent_store` + `workspace` cho OpenCode

**Files:**
- Modify: `crates/core/src/agent_store.rs`, `crates/core/src/workspace.rs`

**Interfaces:**
- Produces:
  - `pub const OPENCODE_SESSION_PREFIX: &str = "opencode-";`
  - `agent_type_from_session_id`: `opencode-` → `OpenCode`.
- [ ] **Step 1: Viết test fail**:
  - `agent_store`: `record_agent_session_created` với `opencode-1` (OpenCode) tạo đúng tiêu đề `Phiên OpenCode`/agent; chuỗi event cho `opencode-1` lưu tin nhắn có `agent_type == Some(OpenCode)`; xóa phiên xóa cả message.
  - `workspace`: snapshot chứa phiên `opencode-x` đúng `agent_type`; `load_session_messages_with_store` trả tin nhắn đã lưu cho phiên OpenCode.
- [ ] **Step 2: Chạy test** `cargo test -p agent-desk-core agent_store` và `workspace` → FAIL.
- [ ] **Step 3: Triển khai** thêm prefix và nhánh map.
- [ ] **Step 4: Chạy lại** toàn bộ test `agent-desk-core` → PASS.
- [ ] **Step 5: Commit** `feat(core): persist opencode sessions in state.db`.

### Task 5: Server — nhận `opencode` qua API

**Files:**
- Modify: `crates/server/src/routes.rs`, `crates/server/tests/http_ws_api.rs`

**Interfaces:**
- Consumes: `agent_store::agent_type_from_session_id`, `record_agent_session_created`, `AgentRuntime::from_all_configs`, `AcpConfig::default_opencode`.
- Hành vi:
  - `POST /api/sessions` nhận `agentType` = `antigravity | cline | cursor | devin | opencode` (không phân biệt hoa thường); khác → `400 unsupported_agent` với thông báo liệt kê 5 agent.
  - OpenCode: từ chối branch/parent như Cline; cho phép ảnh; ghi `agent_session` qua `on_created` với đúng `agent_type`.
  - `POST /api/sessions/{id}/prompt`: cho phép 5 agent đơn; chỉ Cline bị chặn ảnh.
  - Test helper trong `http_ws_api.rs` dựng runtime 5 agent (dùng `from_all_configs`) với starter giả.
- [ ] **Step 1: Viết test fail** trong `crates/server/tests/http_ws_api.rs`:
  - `opencode_sessions_create_prompt_persist_and_allow_images`: `POST /api/sessions` với `agentType: "opencode"` trả 202, starter nhận binary/args `["acp"]`, phiên xuất hiện trong `/api/state` với `agentType == "opencode"`, gửi tiếp prompt được, ảnh được chấp nhận.
  - `create_session_rejects_branch_and_sub_session_for_opencode`: `parentSessionId` hoặc `branchFromSessionId` → `400 unsupported_agent`.
  - `create_session_rejects_unknown_agent_type`: `"bogus"` → `400 unsupported_agent`.
- [ ] **Step 2: Chạy test** → FAIL.
- [ ] **Step 3: Triển khai** trong `routes.rs` và cập nhật caller `from_all_configs` trong test.
- [ ] **Step 4: Chạy lại** `cargo test -p agent-desk-server` → PASS.
- [ ] **Step 5: Commit** `feat(server): accept opencode sessions`.

### Task 6: Desktop GPUI — chọn 5 agent

**Files:**
- Modify: `crates/app/src/main.rs`, `crates/app/src/state.rs`, `crates/app/src/view.rs`

**Interfaces:**
- `main.rs`: `AgentRuntime::from_all_configs(..., Some(AcpConfig::default_opencode(Some(&home_dir))), Some(auto_approve))`.
- `state.rs`: `composer_eligibility` cho phép `OpenCode`.
- `view.rs`:
  - `is_app_managed_agent` gồm `OpenCode`; `agent_model_locked` theo đó; `agent_supports_images` vẫn chỉ chặn Cline.
  - Nút agent thứ 5 `OpenCode`, id `new-session-agent-opencode`.
  - Tiêu đề/placeholder/ghi chú theo agent (OpenCode dùng ghi chú model mặc định).
- [ ] **Step 1: Viết test fail** trong `state.rs` tests:
  - `session_agent_type_derives_opencode_from_prefix`.
  - `composer_eligibility_allows_opencode_sessions`.
  - `draft_agent_type_accepts_opencode_selection`.
  - `session_created_for_opencode_prefix_creates_matching_synthetic_session`.
- [ ] **Step 2: Chạy test** `cargo test -p agent-desk-app` (các tên trên) → FAIL.
- [ ] **Step 3: Triển khai** state/view/main.
- [ ] **Step 4: Chạy lại** `cargo test -p agent-desk-app` → PASS.
- [ ] **Step 5: Commit** `feat(app): add OpenCode agent selection`.

### Task 7: Web PWA — chọn 5 agent

**Files:**
- Modify: `web/src/lib/agents.ts`, `web/src/components/NewSessionSheet.tsx`, `web/tests/agents.test.ts`
- Rebuild: `web/dist`

**Interfaces:**
- `SelectableAgentType = "antigravity" | "cline" | "cursor" | "devin" | "opencode"`.
- `isPromptCapableAgent`: 5 agent trên.
- `isModelReadOnlyAgent`: thêm `"opencode"`.
- `supportsImagesForAgent`: thêm `"opencode"`.
- `buildCreateSessionAgentFields`: OpenCode chỉ trả `{ agentType }`.
- UI: `NewSessionSheet` 5 chip agent, lọc ảnh chỉ khi chọn Cline, ghi chú theo agent, ẩn model cho OpenCode; `SessionDetail` dùng helper chung.
- [ ] **Step 1: Viết test fail** trong `web/tests/agents.test.ts`: cập nhật test cũ cho 5 agent; thêm test `supportsImagesForAgent("opencode") === true`, `fileAcceptForAgent("opencode")` có ảnh, `buildCreateSessionAgentFields("opencode", "m") === { agentType: "opencode" }`, `isModelReadOnlyAgent("opencode") === true`, `isPromptCapableAgent("opencode") === true`, `canBranchOrCreateSubSession("opencode") === false`.
- [ ] **Step 2: Chạy test** `node --test web/tests/*.test.ts` → FAIL.
- [ ] **Step 3: Triển khai** helper + components.
- [ ] **Step 4: Chạy lại** `node --test web/tests/*.test.ts`, `cd web && npm run typecheck && npm run build` → PASS.
- [ ] **Step 5: Commit** `feat(web): add OpenCode agent selection`.

### Task 8: Cổng kiểm tra, docs, hoàn tất nhánh

- [ ] **Step 1:** Cập nhật roadmap (`docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md`) và `README.md`: đánh dấu 2F-4 xong (OpenCode), còn Codex.
- [ ] **Step 2:** Chạy đủ cổng:
  - `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo test --workspace`
  - `cargo build --bin agent-desk`
  - `node --test web/tests/*.test.ts`
  - `cd web && npm run typecheck && npm run build`
- [ ] **Step 3:** Sửa mọi lỗi/cảnh báo, chạy lại tới khi 0 error, 0 warning.
- [ ] **Step 4:** Commit docs; merge nhánh `feat/stage2f4-opencode` vào `main` (fast-forward) khi xanh toàn bộ, rồi chạy lại `cargo test --workspace` sau merge.
