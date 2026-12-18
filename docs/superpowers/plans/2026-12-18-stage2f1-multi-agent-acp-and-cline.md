# Stage 2F-1 — Nền ACP đa agent & Cline đầu-cuối — Implementation Plan

**Goal:** Tổng quát hóa ACP để phục vụ Antigravity + Cline, thêm `AgentRuntime` đa manager, lưu phiên/tin nhắn Cline vào `state.db`, và nối đầu-cuối server, GPUI, PWA.

**Architecture:** `AcpConfig` mang danh tính agent + profile hành vi; `AcpManager` dùng chung một bộ máy ACP, map ID Cline `cline-<id gốc>`, ép `auto_approve=false`, đặt model bằng `session/set_config_option`. `AgentRuntime` sở hữu `HashMap<AgentType, Arc<AcpManager>>`, gom sự kiện fan-in và định tuyến lệnh. `agent_store` lưu/đọc `agent_session`/`agent_session_message` trong `kv_records` của `state.db`; `workspace.rs` merge phiên Cline vào snapshot và đọc tin nhắn từ `state.db`.

**Tech Stack:** Rust 2024, serde/serde_json, rusqlite (`SettingsStore`), axum server, GPUI desktop, React PWA.

**Spec:** `docs/superpowers/specs/2026-12-18-stage2f1-multi-agent-acp-and-cline-design.md`

## Global Constraints
- Core không phụ thuộc gpui/axum/tokio; server không phụ thuộc gpui.
- Không sửa `../agent-manager`.
- Không thêm dependency mới.
- Không auto-approve Cline (`auto_approve=false`).
- Giữ nguyên hành vi Antigravity (test cũ là cổng chặn).
- Dùng bucket `agent_session`, `agent_session_message` trong `kv_records`.

## Review Focus
- Thiếu binary `cline`: lỗi rõ, không treo, không để lại tiến trình.
- Lỗi `authRequired` từ Cline: map đúng thông điệp `cline auth`.
- Ảnh gửi cho Cline: bị chặn ở core/server/UI, không mất dữ liệu âm thầm.
- Xóa phiên Cline: xóa cả session + message trong `state.db`.
- Dữ liệu `state.db` hỏng: bỏ qua an toàn, không làm hỏng snapshot Antigravity.

---

### Task 1: Wire + client hỗ trợ Cline

**Files:** `crates/core/src/acp/wire.rs`, `crates/core/src/acp/client.rs`, `crates/core/src/acp/mod.rs`

- Thêm `build_session_set_config_option_params(session_id, config_id, value) -> Value` (`{sessionId, configId, value}`).
- Thêm `build_cline_prompt_blocks(prompt, attachments) -> Result<Vec<Value>, CoreError>`: chỉ text block; ảnh bị từ chối với lỗi có mã `cline_image_unsupported`; upload văn bản inline vào text; workspace giữ tham chiếu đường dẫn.
- Thêm `resolve_cline_binary(home_dir, path_env) -> Option<PathBuf>` theo thứ tự `$HOME/.local/bin/cline`, `PATH`, `/opt/homebrew/bin/cline`, `/usr/local/bin/cline`.
- Test: params shape, từ chối ảnh, inline text, thứ tự resolve binary (dùng TempDir).

### Task 2: `AcpConfig` đa agent

**Files:** `crates/core/src/acp/manager.rs`

- Thêm `agent_type: AgentType` vào `AcpConfig`; methods `default_cline(home_dir)`, `acp_args() -> Vec<String>`, `supports_images() -> bool`, `forces_auto_approve_off() -> bool`, `uses_config_option_model() -> bool`, `session_prefix() -> Option<&'static str>` (`cline-` cho Cline).
- Cập nhật các struct literal test hiện có thêm `agent_type: AgentType::Antigravity`.
- Test: `default_cline` resolve binary & args `["--acp"]`, `default_antigravity` giữ nguyên.

### Task 3: Hành vi Cline trong `AcpManager`

**Files:** `crates/core/src/acp/manager.rs`

- Map session ID: public API/event dùng ID app (`cline-<gốc>`), RPC gửi đi dùng ID gốc (strip prefix); notification/permission từ agent map sang ID app.
- `session/new`: với Cline gọi `session/set_config_option {sessionId, configId:"auto_approve", value:false}`; lỗi bước này = lỗi tạo phiên. `session/load` tương tự.
- `ensure_session_model`: Cline dùng `session/set_config_option configId:"model"`; nếu catalog Cline có và không chứa model thì giữ mặc định.
- Prompt blocks: Cline dùng `build_cline_prompt_blocks`; ảnh bị từ chối trước khi spawn.
- Lỗi: thiếu binary Cline → thông điệp cài đặt; lỗi initialize → `Cline CLI không tương thích ACP`; lỗi có `auth`/`authRequired` → thông điệp `cline auth`.
- Thêm `owns_permission(&self, perm_id) -> bool`.
- Test: fake ACP server cho Cline (initialize → session/new → set auto_approve → prompt → stream → permission → cancel → next prompt set model config option), ảnh bị từ chối, map lỗi auth/thiếu binary.

### Task 4: `AgentRuntime` facade

**Files:** `crates/core/src/agent_runtime.rs`, `crates/core/src/acp/mod.rs`, `crates/core/src/lib.rs`

- `AgentRuntime::new(cfg)` / `from_configs(antigravity, cline, auto_approve)` (trả `(Self, Receiver<AcpEvent>)`), `subscribe()`, `manager_for(agent)`.
- Fan-in sự kiện từ mọi manager ra subscriber chung; đóng sạch khi `shutdown()`.
- Facade giữ tên cũ (mặc định Antigravity): `start_session*`, `send_prompt*`, `cancel_session`, `decide_permission`, `invalidate_idle_session`, `sweep_auto_approve_pending`, `set_subagent_resolver`, `shutdown`.
- Thêm `start_session_for_agent`, `send_prompt_for_agent`.
- Định tuyến: `cancel_session`/`invalidate_idle_session` theo prefix `cline-`; `decide_permission` thử manager sở hữu (`owns_permission`).
- Test: fan-in, start cline vs antigravity, routing cancel/permission, shutdown đóng cả hai.

### Task 5: `agent_store` lưu phiên/tin nhắn Cline

**Files:** `crates/core/src/agent_store.rs`, `crates/core/src/lib.rs`

- Bucket `agent_session` (payload JSON `Session`) và `agent_session_message` (key `<sid>:<step 10 chữ số>`, payload JSON `ChatMessage`).
- API: `save_agent_session`, `load_agent_sessions` (bỏ qua bản hỏng, có warning), `delete_agent_session` (xóa session + mọi message của phiên), `save_agent_message`, `load_agent_messages` (sort step), `record_agent_acp_event(store, event, now_ms) -> Result<(), CoreError>`.
- `record_agent_acp_event`: SessionCreated (chỉ prefix cline) → tạo Session; TurnStarted → lưu user message; Update → gộp assistant message; TurnCompleted → chốt status idle/error + updatedAt; ModelsDiscovered → cập nhật model phiên.
- Test: roundtrip ghi/đọc, sort, delete, dữ liệu hỏng bỏ qua, event sequence.

### Task 6: Snapshot + message đọc từ `state.db`

**Files:** `crates/core/src/workspace.rs`

- `load_workspace_snapshot_with_meta`: chèn phiên Cline từ `agent_session` chưa có trong merged (không đè trùng id, tôn trọng tombstone), sau đó áp overlay metadata hiện có.
- `load_session_messages_raw`: nếu `agent_type == Cline` đọc `load_agent_messages` từ store (thiếu store → rỗng).
- Test: phiên Cline xuất hiện + overlay metadata hoạt động; message Cline đọc từ state.db; Antigravity không đổi.

### Task 7: Server nhận Cline

**Files:** `crates/server/src/routes.rs`, `crates/server/src/runtime.rs`, `crates/server/src/workflow_bridge.rs`, `crates/server/tests/http_ws_api.rs`

- Đổi `Arc<AcpManager>` → `Arc<AgentRuntime>`; cập nhật test wrapper (`AgentRuntime::new(cfg)`).
- `POST /api/sessions`: chấp nhận `agentType: "antigravity" | "cline"`; agent khác `400 unsupported_agent`; Cline từ chối branch/parent (`400 unsupported_agent`) và ảnh (`400 cline_image_unsupported`); callback `on_created` lưu `agent_session`; gọi `start_session_for_agent`.
- `POST /api/sessions/{id}/prompt`: cho phép Cline (chặn ảnh), gọi `send_prompt_for_agent`.
- Bridge sự kiện: ghi `record_agent_acp_event` cho phiên Cline.
- `DELETE /api/sessions/{id}`: xóa `agent_session` + message.
- Test: create/prompt/stop/permission Cline dùng fake ACP; reject branch/parent/image/agent khác.

### Task 8: Desktop GPUI

**Files:** `crates/app/src/main.rs`, `crates/app/src/state.rs`, `crates/app/src/view.rs`

- `main.rs` tạo `AgentRuntime` với antigravity + cline config; server + view nhận `Arc<AgentRuntime>`.
- `NewSessionDraft` thêm `agent_type: AgentType` (mặc định Antigravity); mở khóa composer cho phiên Cline; Synthetic session dùng agent type từ prefix `cline-`.
- View: bộ chọn Antigravity | Cline ở header tạo phiên (khi không phải con/nhánh); chặn ảnh Cline; submit qua `start_session_for_agent`; lưu phiên Cline trong `on_created`; ghi sự kiện Cline vào `state.db`.
- Test state: composer eligible cho Cline, draft agent_type, SessionCreated Cline tạo synthetic đúng agent.

### Task 9: Web PWA

**Files:** `web/src/components/NewSessionSheet.tsx`, `web/src/components/SessionDetail.tsx`, `web/src/components/PermissionCard.tsx`, `web/tests/*`

- `NewSessionSheet`: chọn agent Antigravity/Cline (ẩn với sub-session), gửi `agentType`, ẩn model picker + chặn ảnh với Cline.
- `SessionDetail`: cho phép gửi prompt cho Cline; ẩn/chặn ảnh Cline; hiển thị model Cline chỉ đọc; thông báo disabled đúng.
- `PermissionCard`: nhãn tiếng Việt cho tool Cline thường gặp.
- Test vitest: NewSessionSheet gửi agentType + chặn ảnh Cline; SessionDetail gửi được prompt Cline.

### Task 10: Cổng kiểm tra

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`
- `cargo build --bin agent-desk`
- `cd web && npm test && npm run build`
- Cập nhật roadmap Chặng 2F-1.
