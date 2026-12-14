# Kế hoạch triển khai Nhịp 3A — Embedded Axum HTTP/WS Server, PIN Auth & Core API

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Biến `crates/server` thành HTTP/WebSocket server Axum nhúng thật dùng chung `Arc<AcpManager>` với cửa sổ GPUI desktop, hỗ trợ PIN/Token auth, REST API + `/ws` realtime, và hiển thị trạng thái server gọn (không làm sập app nếu trùng cổng) ở đáy sidebar Cột 1 của `crates/app`.

**Architecture:**
- `crates/core` giữ nguyên 100% `std`-only (+ `rusqlite`/`serde`): nâng cấp `AcpManager` sang fan-out `subscribers` (`init_mu -> state -> subscribers`) với `subscribe()`, và chuẩn hóa `Serialize` (`camelCase`) trên các kiểu dữ liệu dùng cho API JSON.
- `crates/server` thêm `tokio` + `axum 0.8` (khai báo ở `[workspace.dependencies]` trong `Cargo.toml` gốc, CHỈ dùng bởi `crates/server`), chia thành 5 file gọn: `lib.rs` (`ServerConfig`, `ServerRuntimeStatus`), `auth.rs` (`constant_time_eq`, Bearer/Query/Cookie), `live.rs` (`ServerLiveState`, `WsServerMessage`), `routes.rs` (Axum REST + `/ws`), và `runtime.rs` (`EmbeddedServerHandle` với `TcpListener::bind` đồng bộ + `watch::Sender<bool>` graceful shutdown).
- `crates/app` khởi chạy server nhúng trong `main.rs` dùng chung `Arc<AcpManager>`, tắt `server_handle.shutdown()` trước `acp.shutdown()` trong `on_app_quit`, và hiển thị thanh trạng thái server ở đáy Cột 1 trong `view.rs`.

**Tech Stack:** Rust 2024, GPUI `0.2.2`, `tokio 1` (`rt-multi-thread`, `net`, `sync`, `time`, `macros`, `io-util`), `axum 0.8` (`ws`), `serde` / `serde_json`.

**Spec tham chiếu:** [2026-12-14-stage3a-embedded-axum-server-and-api-design.md](../specs/2026-12-14-stage3a-embedded-axum-server-and-api-design.md)

**Lưu ý lệnh Cargo trên macOS:** Nếu `xcode-select` đang trỏ vào `CommandLineTools`, luôn thêm `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` trước các lệnh `cargo` biên dịch `gpui` (KHÔNG hardcode vào `.cargo/config.toml`).

---

## Tổng quan 5 Task

1. **Task 1 (`crates/core`):** `AcpManager::subscribe()` Fan-Out + `Serialize` chuẩn `camelCase` cho các kiểu cốt lõi.
2. **Task 2 (`Cargo.toml`, `crates/server`):** Khai báo `tokio` + `axum` ở workspace, mở rộng `ServerConfig` + `ServerRuntimeStatus`, triển khai `crates/server/src/auth.rs`.
3. **Task 3 (`crates/server/src/live.rs`):** Triển khai trạng thái sống thuần `ServerLiveState` + `WsServerMessage` và đầy đủ unit test.
4. **Task 4 (`crates/server/src/{routes.rs, runtime.rs, lib.rs}`):** Triển khai Axum REST API + `/ws` + `EmbeddedServerHandle`, kèm test tích hợp loopback trên `127.0.0.1:0` (HTTP auth/REST + WebSocket + graceful shutdown).
5. **Task 5 (`crates/app/src/{main.rs, view.rs}`):** Tích hợp `start_embedded_server` vào `main.rs`, hiển thị trạng thái server ở đáy sidebar Cột 1 trong `view.rs`, và chạy đủ 4 cổng kiểm tra `AGENTS.md`.

---

### Task 1: `crates/core` — `AcpManager::subscribe()` Fan-Out & `Serialize` DTO

**Files:**
- Modify: `crates/core/src/lib.rs`
- Modify: `crates/core/src/skills.rs`
- Modify: `crates/core/src/acp/wire.rs`
- Modify: `crates/core/src/acp/manager.rs`

**Yêu cầu kỹ thuật bắt buộc:**
- **KHÔNG** thêm bất kỳ dependency nào vào `crates/core/Cargo.toml` (`serde` và `serde_json` đã có sẵn).
- Trong `crates/core/src/acp/manager.rs`:
  - Đổi `event_tx: mpsc::Sender<AcpEvent>` trong `ManagerInner` thành `subscribers: Mutex<Vec<mpsc::Sender<AcpEvent>>>`.
  - Thứ tự khóa nghiêm ngặt **`init_mu -> state -> subscribers`**: `subscribers` là leaf lock thuần túy, không bao giờ khóa `state`/`init_mu` bên trong. **Giữ nguyên** hai vị trí hiện tại gọi `emit_event` khi đang giữ `state` (`send_prompt_with_model` cho `TurnStarted` và `handle_server_request` cho `PermissionRequested`).
  - `AcpManager::new(cfg) -> (Self, mpsc::Receiver<AcpEvent>)` giữ nguyên chữ ký, đưa sender đầu tiên vào `subscribers`.
  - `pub fn subscribe(&self) -> mpsc::Receiver<AcpEvent>`: khóa `subscribers`, kiểm tra `self.inner.shutting_down.load(Ordering::Acquire)` trong cùng vùng khóa; nếu chưa tắt thì tạo channel mới, push sender vào `subscribers` và trả `rx`; nếu đã tắt thì trả về `rx` đã đóng ngay.
  - `emit_event(&self, ev: AcpEvent)`: khóa `subscribers`, dùng `retain(|tx| tx.send(ev.clone()).is_ok())` để tự dọn subscriber đã drop.
  - `shutdown(&self)`: sau khi set `shutting_down = true` và join xong các worker thread, khóa `subscribers` và gọi `subscribers.clear()` để đóng mọi `Receiver`.
- Chuẩn hóa `Serialize` (`camelCase`):
  - `AppInfo` (`crates/core/src/lib.rs`): `#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]` + `#[serde(rename_all = "camelCase")]`.
  - `SkillInfo` (`crates/core/src/skills.rs`): `#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]` + `#[serde(rename_all = "camelCase")]`.
  - `AgentModelInfo` (`crates/core/src/acp/wire.rs`): thêm `#[serde(rename_all = "camelCase")]` (để `is_default` xuất ra `"isDefault"`).
  - `PendingPermissionInfo` (`crates/core/src/acp/wire.rs`): thêm `#[derive(Serialize)]`, `#[serde(rename_all = "camelCase")]`, và `#[serde(rename = "createdAt")]` trên `created_at_ms`.
  - `AcpUpdateKind` (`crates/core/src/acp/wire.rs`): thêm `#[derive(Serialize)]`, `#[serde(rename_all = "camelCase")]`.
  - `AcpEvent` (`crates/core/src/acp/manager.rs`): thêm `#[derive(Serialize)]`, `#[serde(tag = "kind", content = "data", rename_all = "camelCase")]` — giữ nguyên 100% chữ ký Rust của các variant (bao gồm `PermissionRequested(PendingPermissionInfo)`).

**TDD Steps:**
- [ ] **RED:** Thêm các unit test vào `crates/core/src/acp/manager.rs` và `crates/core/src/skills.rs`:
  - `subscribe_fans_out_events_to_multiple_receivers_and_prunes_dropped_ones`: đăng ký 2 receiver bổ sung qua `manager.subscribe()`, drop 1 receiver, kích hoạt event qua fake ACP process, xác nhận cả primary `rx` lẫn subscriber còn sống đều nhận đủ event theo đúng thứ tự.
  - `shutdown_closes_all_subscribers_and_post_shutdown_subscribe_is_closed`: sau `manager.shutdown()`, mọi `rx` hiện có đều nhận `Err(RecvError)` và `manager.subscribe().recv()` trả `Err` ngay lập tức.
  - `acp_event_and_core_dtos_serialize_with_camel_case`: xác nhận JSON của `AppInfo`, `SkillInfo`, `AgentModelInfo` (`"isDefault"`), `PendingPermissionInfo` (`"createdAt"`), `AcpEvent::PermissionRequested(...)` (`"kind": "permissionRequested"`, `"data": { ... }`), `AcpEvent::TurnStarted` (`"kind": "turnStarted"`, `"data": { "sessionId": ... }`).
  - Chạy `cargo test -p agent-desk-core` và xác nhận fail đúng lý do (chưa có `subscribe()` / chưa `Serialize`).
- [ ] **GREEN:** Triển khai các thay đổi tối thiểu trên ở 4 file của `crates/core`.
- [ ] **REFACTOR & VERIFY:**
  - Chạy `cargo test -p agent-desk-core` (toàn bộ test xanh, chạy lặp test `subscribe` & `shutdown` để chắc chắn không flake).
  - Chạy `cargo clippy -p agent-desk-core --all-targets -- -D warnings`.
  - Commit: `feat(core): add AcpManager::subscribe fan-out and camelCase Serialize DTOs`.

---

### Task 2: Workspace Dependencies, `ServerConfig` + `ServerRuntimeStatus`, và `crates/server/src/auth.rs`

**Files:**
- Modify: `Cargo.toml`
- Modify: `crates/server/Cargo.toml`
- Modify: `crates/server/src/lib.rs`
- Create: `crates/server/src/auth.rs`

**Yêu cầu kỹ thuật bắt buộc:**
- Trong `Cargo.toml` gốc `[workspace.dependencies]`, thêm:
  - `tokio = { version = "1", features = ["rt-multi-thread", "net", "sync", "time", "macros", "io-util"] }`
  - `axum = { version = "0.8", features = ["ws"] }`
- Trong `crates/server/Cargo.toml`, thêm:
  - `serde.workspace = true`
  - `serde_json.workspace = true`
  - `tokio.workspace = true`
  - `axum.workspace = true`
- Trong `crates/server/src/lib.rs`:
  - Mở rộng `ServerConfig`:
    ```rust
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct ServerConfig {
        pub host: String,
        pub port: u16,
        pub access_token: Option<String>,
        pub allowed_roots: Option<Vec<PathBuf>>,
        pub home_dir: Option<PathBuf>,
    }
    ```
  - `Default`: `host = "0.0.0.0"`, `port = 7420`, `access_token = None`, `allowed_roots = None`, `home_dir = None`.
  - `ServerConfig::from_env() -> Self` (tách helper thuần `from_env_lookup(get: impl Fn(&str) -> Option<String>) -> Self` để unit test không đụng global env vars!):
    - `AGENT_DESK_HOST` (nếu non-empty sau trim).
    - `AGENT_DESK_PORT` (parse `u16`, bỏ qua nếu lỗi hoặc `0` → fallback `DEFAULT_PORT`).
    - `AGENT_DESK_TOKEN` (trim; nếu rỗng → `None`).
    - `HOME` → `home_dir`.
  - `has_auth_token(&self) -> bool`: trả `true` nếu `access_token` có nội dung không rỗng sau trim.
  - `validate(&self) -> Result<(), String>`: giữ nguyên kiểm tra `host` rỗng và `port == 0`; bổ sung từ chối `access_token` chứa `\r`, `\n`, hoặc `;` (bảo vệ header `Set-Cookie`).
  - `pub(crate) fn validate_for_bind(&self, allow_ephemeral_port: bool) -> Result<(), String>`: dùng chung logic kiểm tra host + token, chỉ cho phép `port == 0` khi `allow_ephemeral_port == true`.
  - `pub enum ServerRuntimeStatus`:
    ```rust
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum ServerRuntimeStatus {
        Running {
            local_url: String,
            bind_addr: String,
            auth_enabled: bool,
        },
        Failed(String),
    }
    ```
  - Cập nhật các struct literal `ServerConfig { .. }` trong test cũ của `crates/server/src/lib.rs` thêm `..Default::default()`.
- Trong `crates/server/src/auth.rs`:
  - `pub const AUTH_COOKIE_NAME: &str = "agent_desk_token";`
  - `pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool` (so sánh không đoản mạch theo byte + kiểm tra độ dài không rò rỉ nội dung).
  - `pub fn extract_cookie_value<'a>(cookie_header: &'a str, name: &str) -> Option<&'a str>` (xử lý khoảng trắng quanh `;` và dấu `=`, giữ nguyên giá trị chứa `=`).
  - `pub fn is_authorized(expected_token: Option<&str>, headers: &HeaderMap, query_token: Option<&str>) -> bool`:
    - Nếu `expected_token` là `None` hoặc chuỗi rỗng sau trim → `true`.
    - Kiểm tra theo thứ tự: (1) `Authorization: Bearer <token>` (case-insensitive prefix `Bearer `), (2) `query_token`, (3) cookie `agent_desk_token` trong mọi header `Cookie`.
  - `pub fn build_auth_cookie_header(token: &str) -> String`: `format!("{AUTH_COOKIE_NAME}={token}; HttpOnly; SameSite=Lax; Path=/")`.

**TDD Steps:**
- [ ] **RED:** Viết unit test trong `crates/server/src/lib.rs` (`from_env_lookup` với giá trị hợp lệ, port rác/0, token rỗng/whitespace, `validate` từ chối token chứa `\r`/`\n`/`;`, `validate_for_bind(true)` chấp nhận port `0`) và `crates/server/src/auth.rs` (`constant_time_eq`, `extract_cookie_value` với nhiều cookie/giá trị chứa `=`, `is_authorized` với open mode, Bearer, query token, cookie, sai token). Chạy `cargo test -p agent-desk-server` xác nhận fail.
- [ ] **GREEN:** Thêm dependencies vào `Cargo.toml` + `crates/server/Cargo.toml`, triển khai `ServerConfig`, `ServerRuntimeStatus`, và `auth.rs`.
- [ ] **REFACTOR & VERIFY:**
  - Chạy `cargo test -p agent-desk-server` và `cargo clippy -p agent-desk-server --all-targets -- -D warnings`.
  - Kiểm tra `Cargo.lock` cập nhật gọn gàng và `crates/core/Cargo.toml` không có `tokio`/`axum`.
  - Commit: `feat(server): add tokio/axum deps, ServerConfig env support, and PIN auth module`.

---

### Task 3: `crates/server/src/live.rs` — Pure `ServerLiveState` & `WsServerMessage`

**Files:**
- Create: `crates/server/src/live.rs`
- Modify: `crates/server/src/lib.rs` (declare `pub mod live;`)

**Yêu cầu kỹ thuật bắt buộc:**
- Định nghĩa các struct tuần tự hóa JSON (`camelCase`):
  - `ServerStreamingTurn`: `{ session_id, user_prompt, assistant_text, thought_text, started_at_ms }`.
  - `WsServerMessage` (`#[serde(tag = "type", rename_all = "camelCase")]`):
    - `Hello { app: AppInfo, pending_permissions: Vec<PendingPermissionInfo>, streaming_turns: Vec<ServerStreamingTurn>, available_models: Vec<AgentModelInfo>, default_model_id: Option<String>, session_errors: HashMap<String, String> }`
    - `AcpEvent { event: AcpEvent }` (chú ý: vì `AcpEvent` dùng `tag = "kind", content = "data"` nên **không** va chạm với `tag = "type"` của `WsServerMessage`!).
    - `Resync` (gửi khi `broadcast::error::RecvError::Lagged`).
- `ServerLiveState`:
  - `synthetic_sessions: HashMap<String, Session>`
  - `streaming_turns: HashMap<String, ServerStreamingTurn>`
  - `pending_permissions: HashMap<String, PendingPermissionInfo>`
  - `available_models: Vec<AgentModelInfo>`
  - `default_model_id: Option<String>`
  - `session_errors: HashMap<String, String>`
- Phương thức thuần (không phụ thuộc async hay đĩa):
  - `apply_acp_event(&mut self, event: &AcpEvent, now_ms: i64)`:
    - `SessionCreated { session_id, workspace_path, prompt }`: tạo/cập nhật `synthetic_sessions` với `AgentType::Antigravity`, `status: SessionStatus::Running`, title cắt ngắn UTF-8 an toàn từ `prompt` (tối đa ~60 ký tự, fallback `"Phiên mới"`), xóa `session_errors` cho phiên đó.
    - `SessionCreateFailed { workspace_path: _, error }` / `SessionError { session_id, error }`: lưu lỗi vào `session_errors` (cho `SessionError`), dọn `streaming_turns` và `pending_permissions` liên quan nếu `SessionError`.
    - `TurnStarted { session_id, prompt }`: tạo `ServerStreamingTurn` với `started_at_ms: now_ms`, xóa `session_errors` cho phiên đó, cập nhật `updated_at_ms` nếu là synthetic session.
    - `Update { session_id, kind, text }`: nối vào `assistant_text` (cho `AgentMessageChunk`) hoặc `thought_text` (cho `AgentThoughtChunk`) — giữ nguyên whitespace delta; nếu chưa có `streaming_turns` thì tạo tối thiểu.
    - `PermissionRequested(info)`: đưa vào `pending_permissions`.
    - `PermissionResolved { request_id, .. }`: xóa khỏi `pending_permissions`.
    - `TurnCompleted { session_id, .. }`: xóa `streaming_turns`, xóa mọi `pending_permissions` thuộc `session_id`, nếu là synthetic session thì đặt `status = SessionStatus::Idle`, `updated_at_ms = now_ms`.
    - `ModelsDiscovered { models, default_model_id }`: cập nhật `available_models` và `default_model_id`.
  - `merge_sessions(&self, disk_sessions: Vec<Session>) -> Vec<Session>`:
    - Gộp mọi `synthetic_sessions` chưa có `id` trong `disk_sessions`.
    - Tính trạng thái hiệu lực theo ưu tiên: có `pending_permissions` cho phiên → `WaitingPermission`; đang có `streaming_turns` → `Running`; có `session_errors` → `Error`; ngược lại giữ trạng thái từ đĩa.
    - Sắp xếp giảm dần theo `updated_at_ms` (tie-breaker theo `id` cho deterministic).
  - `prune_known_sessions(&mut self, disk_ids: &HashSet<String>)`: xóa khỏi `synthetic_sessions` những phiên đã có trên đĩa.
  - `hello_message(&self, app_info: &AppInfo) -> WsServerMessage`: dựng `WsServerMessage::Hello` với danh sách `pending_permissions` và `streaming_turns` sắp xếp ổn định.

**TDD Steps:**
- [ ] **RED:** Viết unit test trong `crates/server/src/live.rs`:
  - `apply_acp_event_tracks_synthetic_session_streaming_permissions_and_completion`
  - `merge_sessions_applies_effective_status_priority_and_prunes_disk_duplicates`
  - `ws_server_message_serializes_hello_acp_event_and_resync_without_tag_collision`
  - Chạy `cargo test -p agent-desk-server` xác nhận fail.
- [ ] **GREEN:** Triển khai `crates/server/src/live.rs`.
- [ ] **REFACTOR & VERIFY:**
  - Chạy `cargo test -p agent-desk-server` và `cargo clippy -p agent-desk-server --all-targets -- -D warnings`.
  - Commit: `feat(server): implement pure ServerLiveState overlay and WsServerMessage`.

---

### Task 4: `crates/server/src/{routes.rs, runtime.rs, lib.rs}` — Axum REST API, `/ws`, `EmbeddedServerHandle`, và Integration Tests

**Files:**
- Create: `crates/server/src/routes.rs`
- Create: `crates/server/src/runtime.rs`
- Modify: `crates/server/src/lib.rs`

**Yêu cầu kỹ thuật bắt buộc:**
- **`AppServerState` (trong `routes.rs`):**
  ```rust
  pub struct AppServerState {
      pub config: ServerConfig,
      pub paths: WorkspacePaths,
      pub acp: Arc<AcpManager>,
      pub app_info: AppInfo,
      pub live: Arc<RwLock<ServerLiveState>>,
      pub ws_tx: broadcast::Sender<WsServerMessage>,
      pub shutdown_rx: watch::Receiver<bool>,
  }
  ```
- **Auth middleware/helper chung (`routes.rs`):**
  - Trích `?token=` qua `Query<AuthQuery>` (tự URL percent-decode) + `HeaderMap` và gọi `auth::is_authorized`.
  - Trả `(StatusCode::UNAUTHORIZED, Json(json!({ "error": "unauthorized" })))` khi không hợp lệ.
- **Tất cả các route theo spec (`axum 0.8` dùng `{id}`, KHÔNG dùng `:id`):**
  - `GET /` (public): HTML tối giản hiển thị tên app, phiên bản, link `/api/health`, ghi chú PWA sẽ ở Nhịp 3B.
  - `GET /api/health` (public): `{ "ok": true, "app": app_info, "authRequired": config.has_auth_token() }`.
  - `POST /api/auth/verify` (public): nhận `{ "token": "..." }`; nếu hợp lệ trả `200 OK` kèm header `Set-Cookie: agent_desk_token=...; HttpOnly; SameSite=Lax; Path=/` (nếu server có token) và `{ "ok": true }`; sai trả `401`.
  - `GET /api/state` (auth): chạy `load_workspace_snapshot(&paths)` trong `spawn_blocking`, dọn `prune_known_sessions`, gộp `merge_sessions`, trả `{ app, sessions, projects, pendingPermissions, streamingTurns, availableModels, defaultModelId, sessionErrors, warnings }`.
  - `GET /api/skills` (auth): hỗ trợ `?workspacePath=...`; kiểm tra `allowed_roots` nếu cấu hình và có `workspacePath`; chạy `discover_installed_skills(config.home_dir.as_deref(), &ws_paths)` trong `spawn_blocking` (nếu có `workspacePath` thì lọc thêm bằng `skills_for_workspace`); trả `{ "skills": [...] }`.
  - `POST /api/sessions` (auth): nhận `{ workspacePath, prompt, model? }`; kiểm tra `prompt` không rỗng, `workspacePath` tồn tại là thư mục hợp lệ và nằm trong `allowed_roots` (nếu cấu hình) trước khi gọi `acp.start_session_with_model(...)`; trả `202 Accepted` `{ "accepted": true }` (map lỗi validation `400`, closed `503`).
  - `GET /api/sessions/{id}/messages` (auth): nhận `?limit=...&beforeStep=...` (mặc định `limit = 30`, kẹp `1..=200`, `400` nếu tham số không parse được); tìm `Session` qua `load_workspace_snapshot` + `merge_sessions` (`404` nếu không thấy); chạy `load_session_messages(&paths, &session)` trong `spawn_blocking`; lọc `step_index < before_step` (nếu có), lấy `limit` tin nhắn cuối, trả `{ session, messages, hasMore, nextBeforeStep }` (`nextBeforeStep: Option<i64>` là `None` khi `messages` rỗng).
  - `POST /api/sessions/{id}/prompt` và alias `POST /api/sessions/{id}/messages` (auth): nhận `{ prompt, model? }`; kiểm tra `prompt` không rỗng (`400`), tìm phiên (`404`), kiểm tra `AgentType::Antigravity` + `!is_multi_agent` + `!workspace_path.trim().is_empty()` (`400`); gọi `acp.send_prompt_with_model(...)` (`202 Accepted`); map lỗi `CoreError::Acp` chứa `"already has an active turn"` → `409 Conflict`, `"acp manager closed"` → `503 Service Unavailable`.
  - `POST /api/sessions/{id}/stop` (auth): gọi `acp.cancel_session(&id)` → `200 OK` `{ "ok": true }` (map `"acp manager closed"` → `503`, `"no active turn"` / không tồn tại → `409` hoặc `404` nhất quán).
  - `GET /api/sessions/{id}/diff` (auth): tìm phiên (`404`), chạy `collect_session_diff_scope` + `compute_workspace_diff_summary` trong `spawn_blocking`, trả `SessionDiffSummary` JSON (phân loại lỗi `CoreError::Git` rõ ràng → `400` cho workspace/path/git-ref không hợp lệ).
  - `GET /api/sessions/{id}/diff/file` (auth): query `?path=...` bắt buộc không rỗng (`400`); kiểm tra nhanh tính hợp lệ của `path` (từ chối rỗng, `\0`, absolute path, `..`) trước khi gọi `git`; tìm phiên (`404`); chạy summary để xác định `old_path` & `committed_range` rồi gọi `compute_workspace_file_diff` trong `spawn_blocking`; phân loại `CoreError::Git`: bắt đầu bằng `"diff file not found"` → `404 Not Found`, lỗi path/workspace/git-ref → `400 Bad Request`.
  - `POST /api/permissions/{id}/decide` (auth): nhận `{ allow: bool }`; gọi `acp.decide_permission(&id, allow)` → `200 OK` `{ "ok": true }`; map `"not found"` / `"already resolved"` → `404 Not Found`, `"acp manager closed"` → `503 Service Unavailable`.
  - `GET /ws` (auth trước khi upgrade):
    - Subscribe `let mut ws_rx = state.ws_tx.subscribe();` **trước** khi lấy snapshot `state.live.read()` cho `hello` để không mất sự kiện giữa chừng.
    - Gửi `WsServerMessage::Hello` ngay khi kết nối mở.
    - Vòng `tokio::select!`:
      - `ws_rx.recv()`: `Ok(msg)` → gửi JSON text; `Err(Lagged(_))` → gửi `WsServerMessage::Resync`; `Err(Closed)` → thoát.
      - `socket.recv()`: trả `Pong` khi nhận `Ping`, thoát khi nhận `Close`/`None`/`Err`.
      - `ping_interval.tick()` (30s): gửi `Message::Ping(Bytes::new())`.
      - `shutdown_rx.changed()` (khi `*shutdown_rx.borrow()` là `true`): gửi `Message::Close(None)` và thoát vòng lặp ngay lập tức!
- **`EmbeddedServerHandle` (`runtime.rs`):**
  - `pub fn start_embedded_server(config, paths, acp, app_info) -> Result<EmbeddedServerHandle, String>`: gọi `validate_for_bind(false)`.
  - `pub fn start_embedded_server_on_ephemeral_port(...)` (hoặc `#[cfg(test)]` / `pub fn start_embedded_server_with_ephemeral_port(...)`): gọi `validate_for_bind(true)` để test bind `127.0.0.1:0` hợp lệ.
  - Bind `std::net::TcpListener::bind(config.bind_addr())` đồng bộ + `set_nonblocking(true)` + lấy `actual_addr = listener.local_addr()`, tạo `ServerRuntimeStatus::Running { local_url: format_local_url(&config.host, actual_addr.port()), bind_addr: actual_addr.to_string(), auth_enabled: config.has_auth_token() }`.
  - Tạo `watch::channel(false)` (`shutdown_tx`/`shutdown_rx`) và `broadcast::channel(256)`.
  - Spawn bridge thread `agent-desk-acp-bridge` đọc `acp_rx.recv()` → cập nhật `ServerLiveState` → `ws_tx.send(WsServerMessage::AcpEvent { event })` (thoát khi `acp_rx` đóng hoặc `*shutdown_rx.borrow()` là `true`).
  - Spawn thread `agent-desk-http` chạy `tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()`, `tokio::net::TcpListener::from_std(listener)`, `axum::serve(listener, router).with_graceful_shutdown(...)`.
  - `pub fn status(&self) -> ServerRuntimeStatus` và `pub fn local_addr(&self) -> SocketAddr`.
  - `pub fn shutdown(&self)` (idempotent) và `impl Drop`: gửi `true` qua `shutdown_tx` rồi join thread `agent-desk-http` (KHÔNG join bridge thread để không bao giờ deadlock khi tắt theo thứ tự `server_handle.shutdown()` → `acp.shutdown()`).

**TDD Steps:**
- [ ] **RED:** Viết bộ integration tests loopback trong `crates/server/src/runtime.rs` (hoặc `crates/server/tests/http_ws_api.rs` — dùng `127.0.0.1:0` + `tokio::net::TcpStream` thuần không kéo thêm crate ngoài):
  1. `health_is_public_and_protected_routes_enforce_pin_bearer_query_and_cookie`: kiểm tra `GET /api/health` (`200`), `GET /api/state` thiếu token (`401`), `POST /api/auth/verify` sai token (`401`) & đúng token (`200` + `Set-Cookie: agent_desk_token=...; HttpOnly`), gọi lại `GET /api/state` bằng Cookie / Bearer / `?token=` đều `200`.
  2. `state_messages_skills_and_diff_endpoints_serve_temp_workspace_and_reject_traversal`: tạo temp workspace + temp Git repo + temp `SKILL.md`, xác nhận `GET /api/state`, `GET /api/skills?workspacePath=...`, `GET /api/sessions/{id}/diff`, `GET /api/sessions/{id}/diff/file?path=...` (`200`), path traversal `../secret` (`400`), file không tồn tại (`404`), và session không tồn tại (`404`).
  3. `websocket_sends_hello_streams_live_acp_event_and_unblocks_graceful_shutdown`: kết nối WebSocket thật (bằng HTTP Upgrade handshake + đọc frame WebSocket tối giản), nhận `hello`, gửi sự kiện hoặc đóng server trong lúc client `/ws` vẫn đang mở → xác nhận `server_handle.shutdown()` hoàn tất nhanh (< 2 giây, không treo!).
  4. `bind_conflict_returns_err_without_panicking`: bind sẵn 1 `TcpListener` trên `127.0.0.1:0`, gọi `start_embedded_server` vào đúng cổng đó → nhận `Err(...)` sạch sẽ.
  - Chạy `cargo test -p agent-desk-server` xác nhận fail.
- [ ] **GREEN:** Triển khai `crates/server/src/routes.rs`, `crates/server/src/runtime.rs`, và re-export trong `crates/server/src/lib.rs`.
- [ ] **REFACTOR & VERIFY:**
  - Chạy `cargo test -p agent-desk-server` (mọi test pass, không treo).
  - Chạy `cargo clippy -p agent-desk-server --all-targets -- -D warnings`.
  - Commit: `feat(server): implement embedded Axum HTTP/WS server, REST API, and graceful shutdown`.

---

### Task 5: `crates/app` — Khởi chạy Server Nhúng & Chỉ báo Trạng thái Sidebar

**Files:**
- Modify: `crates/app/src/main.rs`
- Modify: `crates/app/src/view.rs`

**Yêu cầu kỹ thuật bắt buộc:**
- **`crates/app/src/main.rs`:**
  - Đọc `let mut server_config = ServerConfig::from_env();` (nếu `server_config.home_dir.is_none()` thì gán `Some(home_dir.clone())`).
  - Khởi chạy:
    ```rust
    let (server_handle, server_status) = match start_embedded_server(
        server_config,
        paths.clone(),
        Arc::clone(&acp_manager),
        app_info.clone(),
    ) {
        Ok(handle) => {
            let status = handle.status();
            (Some(Arc::new(handle)), status)
        }
        Err(err) => (None, ServerRuntimeStatus::Failed(err)),
    };
    ```
  - Trong `cx.on_app_quit`: nếu có `server_handle`, gọi `server_handle.shutdown()` **trước** `acp.shutdown()`.
  - Truyền `server_status` vào `AgentDeskView::new(paths, Arc::clone(&acp_manager), acp_rx, server_status, window, cx)`.
- **`crates/app/src/view.rs`:**
  - Lưu `server_status: ServerRuntimeStatus` trong `AgentDeskView` (và tách hàm helper thuần `server_status_badge_model(status: &ServerRuntimeStatus)` để unit test không cần GPU!).
  - Render thanh trạng thái gọn ở đáy sidebar Cột 1 (`render_sidebar`), ngay dưới danh sách phiên:
    - Khi `Running { local_url, auth_enabled, .. }`: chấm xanh `#22c55e`, hiện `local_url` (`.truncate()`), và badge nhỏ `PIN` (xanh) nếu `auth_enabled` hoặc `Mở` (xám) nếu không có token.
    - Khi `Failed(msg)`: chấm vàng `#f59e0b`, nhãn `Server tắt` + thông báo lỗi cắt ngắn an toàn theo biên ký tự UTF-8 (`.chars().take(...)` kết hợp `.truncate()` của GPUI).

**TDD Steps:**
- [ ] **RED:** Thêm unit test thuần trong `crates/app/src/view.rs` cho `server_status_badge_model`:
  - `Running` với `auth_enabled = true` → nhãn URL + badge `"PIN"`, trạng thái running.
  - `Running` với `auth_enabled = false` → nhãn URL + badge `"Mở"`.
  - `Failed` với chuỗi tiếng Việt dài (UTF-8 đa byte) → cắt ngắn an toàn không panic.
  - Chạy `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app` xác nhận fail.
- [ ] **GREEN:** Cập nhật `crates/app/src/main.rs` và `crates/app/src/view.rs`.
- [ ] **REFACTOR & FULL 4-GATE VERIFICATION (`AGENTS.md`):**
  - Chạy đủ 4 cổng kiểm tra bắt buộc (với `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` trên macOS):
    ```bash
    DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
    DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings
    DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace
    DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo build --bin agent-desk
    ```
  - Kiểm tra lại `AGENTS.md` dependency boundaries (`crates/core/Cargo.toml` không có `tokio`/`axum`/`gpui`; `crates/server/Cargo.toml` không có `gpui`; `../agent-manager` hoàn toàn không bị chỉnh sửa).
  - Commit: `feat(app): start embedded HTTP/WS server on launch and show sidebar status`.
