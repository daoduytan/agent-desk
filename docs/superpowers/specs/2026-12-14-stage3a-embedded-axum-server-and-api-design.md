# Thiết kế Nhịp 3A — Embedded Axum HTTP/WS Server, PIN Auth & Core API

- **Ngày:** 2026-12-14
- **Repo đích:** `agent-desk-with-rust`
- **Dự án tham chiếu:** `../agent-manager/internal/hub/server.go`, `../agent-manager/cmd/agent-manager/main.go`
- **Phạm vi:** Nhịp **3A** trong Chặng 3 (**`3A Embedded Axum HTTP/WS + PIN Auth + Core API + Desktop Status`** → `3B Mobile PWA web/ nhúng tĩnh + Web Push VAPID + Keep-Awake + Hook HTTP Bridge`).

---

## 1. Mục tiêu & Lý do (Intent & Why)

Ở Chặng 1–2, `agent-desk` đã có đầy đủ lõi `crates/core` (`workspace`, `acp`, `gitdiff`, `skills`) và giao diện macOS GPUI 3 cột mượt 120Hz. Nhịp **3A** kích hoạt **`crates/server`** trở thành **HTTP/WebSocket server nhúng thật** chạy song song ngay trong binary `agent-desk`:
- Cho phép trình duyệt/điện thoại cùng mạng LAN (hoặc Tailscale) gọi REST API & nhận luồng WebSocket realtime từ **chính `Arc<AcpManager>` dùng chung với cửa sổ desktop GPUI** — thao tác chat/duyệt lệnh ở một đầu sẽ phản ánh tức thì ở đầu kia.
- Bảo vệ toàn bộ `/api/*` và `/ws` bằng **PIN / Access Token** (hỗ trợ `Authorization: Bearer`, `?token=...` cho WebSocket, và cookie `HttpOnly` từ `POST /api/auth/verify`).
- Giữ `~/.agent-manager/hub.db` **100% read-only** và **không bao giờ làm sập app desktop** nếu cổng `7420` đang bị server Go chiếm dụng (hiển thị trạng thái server gọn ở chân sidebar Cột 1).

---

## 2. Goals, Non-Goals & Anti-Goals

### Goals
- **`crates/core` — `AcpManager::subscribe()` Fan-Out + `Serialize` DTO (`std`-only, 0 dependency mới cho `core`):**
  - Nâng cấp `AcpManager` từ 1 `mpsc::Sender` duy nhất sang danh sách `subscribers: Mutex<Vec<mpsc::Sender<AcpEvent>>>`, giữ nguyên `AcpManager::new(cfg) -> (Self, mpsc::Receiver<AcpEvent>)` (tương thích ngược 100%) và bổ sung `pub fn subscribe(&self) -> mpsc::Receiver<AcpEvent>` tự loại bỏ subscriber đã đóng.
  - Chuẩn hóa `Serialize` (`camelCase`) trên các kiểu `crates/core` phục vụ JSON API:
    - Thêm `#[derive(Serialize)]` + `#[serde(rename_all = "camelCase")]` cho `AppInfo`, `SkillInfo`, `AcpUpdateKind`, `PendingPermissionInfo` (`created_at_ms` dùng `#[serde(rename = "createdAt")]` đồng bộ với `Session`/`ChatMessage`), và `AcpEvent` (dùng `#[serde(tag = "kind", rename_all = "camelCase")]` để không va chạm khóa `"type"` của lớp vỏ `WsServerMessage`, và đổi hoặc bọc `PermissionRequested { permission: PendingPermissionInfo }` / cấu trúc tương thích struct-variant nếu dùng internally tagged — ưu tiên dùng `#[serde(tag = "kind", content = "data", rename_all = "camelCase")]` để **không đổi chữ ký enum Rust `AcpEvent::PermissionRequested(PendingPermissionInfo)`** vốn đang dùng trong toàn bộ `crates/app` và test!).
    - Bổ sung `#[serde(rename_all = "camelCase")]` cho `AgentModelInfo` (đã có `Serialize, Deserialize`, chưa có test serialize nào, giúp `is_default` xuất ra `"isDefault"`).
    - Các kiểu `gitdiff` (`DiffFileStatus`, `DiffLineType`, `DiffLine`, `DiffHunk`, `DiffFileSummary`, `DiffSource`, `DiffCommitRange`, `SessionDiffSummary`, `SessionFileDiff`) **đã có sẵn `Serialize, Deserialize`** trong `crates/core/src/gitdiff/parse.rs` nên giữ nguyên không cần thêm lại.
- **`crates/server` — Axum HTTP/WS Server + PIN Auth + Live Overlay (`tokio` + `axum` chỉ ở `crates/server`):**
  - Cấu hình `ServerConfig`: mở rộng thêm `access_token: Option<String>`, `allowed_roots: Option<Vec<PathBuf>>`, và `home_dir: Option<PathBuf>` (dùng `..Default::default()` cập nhật các test hiện có trong `crates/server/src/lib.rs`), kèm `ServerConfig::from_env()` đọc `AGENT_DESK_HOST` (mặc định `0.0.0.0`), `AGENT_DESK_PORT` (mặc định `7420`, bỏ qua giá trị không hợp lệ và fallback mặc định), `AGENT_DESK_TOKEN` (chuẩn hóa chuỗi rỗng/chỉ chứa khoảng trắng thành `None`, từ chối ký tự điều khiển `\r`/`\n`/`;` trong `validate()` để an toàn header `Set-Cookie`), và `HOME` (tùy chọn, có thể override trong test).
  - Xác thực `auth.rs`: so sánh byte thời gian hằng (`constant_time_eq`) tránh timing side-channel; chấp nhận `Authorization: Bearer <token>`, query `?token=<token>` (trích qua extractor / `axum::extract::Query` để giải mã URL percent-encoding sạch và không lặp field `token` ở từng route), hoặc cookie `agent_desk_token=<token>` (set bởi `POST /api/auth/verify` với `HttpOnly; SameSite=Lax; Path=/`). Khi `access_token` rỗng/`None` thì cho phép truy cập mở (khớp hành vi `s.cfg.AccessToken == ""` của Go).
  - Trạng thái sống `live.rs` (`ServerLiveState`): nhận sự kiện từ `acp.subscribe()` trên 1 bridge thread nhẹ đẩy vào `tokio::sync::broadcast::Sender<WsServerMessage>`, đồng thời giữ overlay `synthetic_sessions`, `streaming_turns`, `pending_permissions`, `available_models`, `default_model_id`, `session_errors` để `GET /api/state` và client WebSocket mới kết nối luôn thấy trạng thái sống mới nhất; dọn `synthetic_sessions` đã xuất hiện trên đĩa khi tải snapshot.
  - REST & WebSocket Router (`routes.rs`):
    - Công khai: `GET /api/health`, `POST /api/auth/verify`, `GET /` (trang trạng thái HTML tối giản cho đến khi Nhịp 3B nhúng `web/dist/`).
    - Có xác thực PIN:
      - `GET /api/state`: gộp `load_workspace_snapshot` (chạy trong `spawn_blocking`) với overlay từ `ServerLiveState` (synthetic sessions, trạng thái hiệu lực `Running`/`WaitingPermission`/`Error`, `pendingPermissions`, `streamingTurns`, `availableModels`, `defaultModelId`, `sessionErrors`, `app`).
      - `GET /api/skills`: chạy `discover_installed_skills(home_dir.as_deref(), &workspace_paths)` trong `spawn_blocking`; nếu truyền `?workspacePath=...` thì kiểm tra `allowed_roots` (nếu cấu hình), truyền `[workspacePath]` vào `discover_installed_skills` rồi lọc qua `skills_for_workspace`; trả `{ "skills": [...] }`.
      - `POST /api/sessions`: tạo phiên Antigravity mới (`{ workspacePath, prompt, model? }`), kiểm tra `workspacePath` tồn tại là thư mục hợp lệ và nằm trong `allowed_roots` (nếu cấu hình) trước khi gọi `acp.start_session_with_model` (`202 Accepted`).
      - `GET /api/sessions/{id}/messages`: tìm `Session` trong `merge_sessions(snapshot.sessions)` (`404` nếu không thấy), rồi gọi `load_session_messages(&paths, &session)` trong `spawn_blocking`, phân trang tail (`?limit=30&beforeStep=...`, mặc định `30`, kẹp `1..=200`, `400` nếu tham số không hợp lệ; trả `nextBeforeStep: Option<i64>` là `None` khi danh sách rỗng).
      - `POST /api/sessions/{id}/prompt` (và alias `POST /api/sessions/{id}/messages`): gửi prompt (`{ prompt, model? }`) cho phiên Antigravity single-agent qua `acp.send_prompt_with_model` (`202 Accepted`; map `CoreError::Acp` chứa `"already has an active turn"` sang `409 Conflict` và `"acp manager closed"` sang `503 Service Unavailable`).
      - `POST /api/sessions/{id}/stop`: dừng turn đang chạy qua `acp.cancel_session` (`200 OK` hoặc `404`/`409`/`503` tương ứng).
      - `GET /api/sessions/{id}/diff`: trả `SessionDiffSummary` qua `collect_session_diff_scope` + `compute_workspace_diff_summary` trong `spawn_blocking`.
      - `GET /api/sessions/{id}/diff/file?path=...`: kiểm tra `?path=` không rỗng và hợp lệ trước khi chạy `git`, sau đó tính `SessionFileDiff` qua `compute_workspace_file_diff` trong `spawn_blocking` (hỗ trợ cả working tree lẫn committed fallback; phân loại lỗi `CoreError::Git` rõ ràng: tiền tố `"diff file not found"` → `404 Not Found`, lỗi path/workspace/git-ref → `400 Bad Request`).
      - `POST /api/permissions/{id}/decide`: duyệt lệnh (`{ allow: bool }`) qua `acp.decide_permission` (`200 OK`; map lỗi `"not found"` / `"already resolved"` → `404 Not Found`, `"acp manager closed"` → `503 Service Unavailable`).
      - `GET /ws`: kiểm tra auth trước khi upgrade; đăng ký `ws_tx.subscribe()` **trước** khi đọc snapshot `ServerLiveState` cho bản tin `hello` để không mất sự kiện nào giữa chừng; stream mọi `AcpEvent` dạng JSON kèm ping keepalive (`Message::Ping(Bytes::new())`, 30s), lắng nghe tín hiệu `shutdown_rx` để đóng kết nối sạch khi server dừng, và tự dọn khi client ngắt kết nối.
  - Khởi chạy nhúng (`runtime.rs` — `EmbeddedServerHandle`):
    - Kiểm tra `config.validate()` (giữ nguyên `port == 0` là lỗi cho cấu hình người dùng, kèm hàm nội bộ `validate_for_bind(allow_ephemeral_port: bool)` để test bind `127.0.0.1:0` hợp lệ); bind `std::net::TcpListener` đồng bộ + `set_nonblocking(true)` ngay lúc `start_embedded_server(...)` để phát hiện lỗi cổng (`AddrInUse`, ...) tức thì và lấy `actual_addr.port()` đưa vào `ServerRuntimeStatus::Running.local_url`; chạy Tokio runtime trên thread nền `agent-desk-http`; cung cấp `shutdown()` & `Drop` phát tín hiệu dừng qua `watch::Sender<bool>` cho cả `axum::serve` lẫn mọi kết nối `/ws` đang mở rồi join thread `agent-desk-http` sạch sẽ (KHÔNG join bridge thread của `acp.subscribe()` để tránh deadlock khi `server_handle.shutdown()` chạy trước `acp.shutdown()`).
- **`crates/app` — Khởi chạy nhúng & Chỉ báo trạng thái Server:**
  - `crates/app/src/main.rs`: khởi chạy `start_embedded_server(...)` dùng chung `Arc<AcpManager>` và `WorkspacePaths`; nếu bind lỗi (ví dụ cổng `7420` đang bị Go chiếm) vẫn mở cửa sổ GPUI bình thường và truyền `ServerRuntimeStatus` vào `AgentDeskView`; trong `cx.on_app_quit` gọi `server_handle.shutdown()` trước `acp.shutdown()`.
  - `crates/app/src/view.rs`: hiển thị dòng trạng thái server nhỏ gọn ở chân sidebar Cột 1 (`Server :7420 · PIN bật/tắt` màu xanh khi đang chạy, hoặc cảnh báo vàng gọn khi bind lỗi).

### Non-Goals (Nhịp 3A)
- Chưa tạo thư mục `web/` hay nhúng bản build tĩnh React/PWA (`web/dist/`) — sang Nhịp 3B.
- Chưa triển khai Web Push VAPID, Keep-Awake macOS (`IOPMAssertion`), hay Hook HTTP bridge (`/hook/*`) — sang Nhịp 3B.
- Chưa mở ghi `~/.agent-manager/hub.db` (chưa có các API sửa metadata như pin/label/group/lifecycle/delete session — sang Chặng 4).
- Chưa có CORS mở rộng cho origin ngoài (PWA ở 3B sẽ phục vụ cùng origin từ chính `crates/server`).

### Anti-Goals
- **Cấm kéo `tokio` / `axum` vào `crates/core` hoặc kéo `gpui` vào `crates/server`:** giữ nghiêm ranh giới 1 chiều của `AGENTS.md` (`app → server → core`, `app → core`).
- **Không chạy SQLite / `git` / quét đĩa trực tiếp trên Tokio worker async task:** mọi thao tác blocking (`load_workspace_snapshot`, `load_session_messages`, `compute_workspace_diff_summary`, `compute_workspace_file_diff`, `discover_installed_skills`) đều bọc trong `tokio::task::spawn_blocking`.
- **Không để lỗi bind cổng làm sập cửa sổ GPUI desktop:** `EADDRINUSE` phải hạ cấp mượt thành trạng thái cảnh báo trên sidebar.
- **Không để rò rỉ thread hay tiến trình khi thoát app:** `EmbeddedServerHandle::shutdown()` đóng `broadcast`/bridge thread + Tokio runtime sạch sẽ khi `Cmd+Q`.

---

## 3. Ràng buộc kỹ thuật & Dependencies

- **Dependencies mới (khai báo ở `[workspace.dependencies]` trong `Cargo.toml` gốc, CHỈ dùng bởi `crates/server`):**
  - `tokio = { version = "1", features = ["rt-multi-thread", "net", "sync", "time", "macros", "io-util"] }`
  - `axum = { version = "0.8", features = ["ws"] }`
- **`crates/server/Cargo.toml`**: bổ sung thêm `serde.workspace = true`, `serde_json.workspace = true`, `tokio.workspace = true`, `axum.workspace = true` (đều đã/sẽ khai báo ở root `[workspace.dependencies]`).
- **`crates/core/Cargo.toml`** và **`crates/app/Cargo.toml`**: không thêm dependency ngoài mới (chỉ giữ `agent-desk-server = { path = "../server" }` vốn đã có sẵn trong `crates/app/Cargo.toml`!).
- **An toàn & Không panic:** không `unwrap()`/`expect()` trong code sản phẩm; so sánh token bằng `constant_time_eq`; kiểm tra path diff chặt chẽ; giới hạn kích thước request body JSON (mặc định Axum `2 MiB` là an toàn).
- **4 cổng `AGENTS.md`:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk` đều 0 error, 0 warning.

---

## 4. Thiết kế chi tiết

### 4.1. `crates/core` — Fan-Out `AcpManager::subscribe()` & `Serialize`

- Trong `crates/core/src/acp/manager.rs`:
  - Đổi `event_tx: mpsc::Sender<AcpEvent>` trong `ManagerInner` thành `subscribers: Mutex<Vec<mpsc::Sender<AcpEvent>>>` với **thứ tự khóa một chiều nghiêm ngặt `init_mu → state → subscribers`**:
    - `subscribers` là **leaf lock** thuần túy (không bao giờ khóa `state` hay `init_mu` bên trong và không bao giờ gọi callback vào `AcpManager`).
    - Giữ nguyên hai vị trí hiện tại gọi `emit_event` trong khi đang giữ `state` (`send_prompt_with_model` phát `TurnStarted` và `handle_server_request` phát `PermissionRequested`) để bảo toàn bất biến thứ tự sự kiện `TurnStarted < TurnCompleted` và `PermissionRequested < PermissionResolved`.
  - `AcpManager::new(cfg)` tạo 1 channel khởi đầu, đưa sender vào `subscribers`, trả về `(manager, rx)`.
  - `pub fn subscribe(&self) -> mpsc::Receiver<AcpEvent>`: khóa `subscribers`, kiểm tra `self.inner.shutting_down.load(Ordering::Acquire)` trong cùng vùng khóa (tránh race với `shutdown()`), chỉ push sender nếu chưa tắt; nếu đã tắt thì trả về `rx` đã đóng ngay.
  - `emit_event(&self, ev: AcpEvent)`: khóa `subscribers`, `retain(|tx| tx.send(ev.clone()).is_ok())`.
  - Trong `shutdown()`: sau khi đặt `shutting_down = true` và join xong các worker thread, khóa `subscribers` rồi gọi `subscribers.clear()` để đóng mọi `Receiver` đang chờ (giúp cả GPUI pump lẫn server bridge thread thoát sạch tự nhiên!).
- Chuẩn hóa `Serialize` cho `AppInfo`, `SkillInfo`, `AcpUpdateKind`, `PendingPermissionInfo` (`created_at_ms` → `"createdAt"`), `AgentModelInfo` (`#[serde(rename_all = "camelCase")]`), và `AcpEvent` (`#[serde(tag = "kind", content = "data", rename_all = "camelCase")]` giữ nguyên chữ ký enum `PermissionRequested(PendingPermissionInfo)`). *(Các kiểu `gitdiff` đã có sẵn `Serialize, Deserialize` nên giữ nguyên.)*

### 4.2. `crates/server` — Cấu trúc Module

Tổ chức gọn thành 5 file dưới `crates/server/src/`:
1. `lib.rs`:
   - `ServerConfig { host, port, access_token: Option<String>, allowed_roots: Option<Vec<PathBuf>>, home_dir: Option<PathBuf> }` (giữ nguyên `DEFAULT_HOST`, `DEFAULT_PORT`, `bind_addr()`, `local_url()`, `validate()` từ chối `port == 0` và token chứa `\r`/`\n`/`;`, `banner()`; bổ sung `validate_for_bind(allow_ephemeral_port: bool)`, `from_env()`, `has_auth_token()`, cập nhật các struct literal test cũ thêm `..Default::default()`).
   - `ServerRuntimeStatus` (`Running { local_url, bind_addr, auth_enabled }`, `Failed(String)`).
   - Re-export `EmbeddedServerHandle`, `start_embedded_server`, `start_embedded_server_on_ephemeral_port` (hoặc tùy chọn bind port `0` cho test), `build_router`, `AppServerState`.
2. `auth.rs`:
   - `pub const AUTH_COOKIE_NAME: &str = "agent_desk_token";`
   - `pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool`
   - `pub fn extract_cookie_value<'a>(cookie_header: &'a str, name: &str) -> Option<&'a str>`
   - `pub fn is_authorized(expected_token: Option<&str>, headers: &HeaderMap, query_token: Option<&str>) -> bool`
   - `pub fn build_auth_cookie_header(token: &str) -> String` (`agent_desk_token=<token>; HttpOnly; SameSite=Lax; Path=/`)
3. `live.rs`:
   - `ServerLiveState`: giữ `synthetic_sessions: HashMap<String, Session>`, `streaming_turns: HashMap<String, ServerStreamingTurn>`, `pending_permissions: HashMap<String, PendingPermissionInfo>`, `available_models: Vec<AgentModelInfo>`, `default_model_id: Option<String>`, `session_errors: HashMap<String, String>`.
   - `apply_acp_event(&mut self, event: &AcpEvent, now_ms: i64)` (hàm thuần, unit-tested!).
   - `merge_sessions(&self, disk_sessions: Vec<Session>) -> Vec<Session>`: hợp nhất `synthetic_sessions` chưa có trên đĩa, áp dụng `effective_status` (`WaitingPermission` > `Running` > `Error` > disk status), sắp xếp `updated_at_ms` giảm dần; kèm `prune_known_sessions(&mut self, disk_ids: &HashSet<String>)` dọn `synthetic_sessions` đã ghi xuống đĩa.
4. `routes.rs`:
   - `AppServerState { config, paths, acp, app_info, live: Arc<RwLock<ServerLiveState>>, ws_tx: broadcast::Sender<WsServerMessage>, shutdown_rx: watch::Receiver<bool> }`.
   - `pub fn build_router(state: Arc<AppServerState>) -> Router`:
     - Auth check helper (trích `?token=` qua `axum::extract::Query<AuthQuery>` kết hợp `HeaderMap`) dùng chung cho mọi route được bảo vệ (trả `401 Unauthorized` JSON `{"error": "unauthorized"}`).
     - Các handler REST & `/ws` như liệt kê ở §2:
       - `POST /api/sessions` xác thực `workspacePath` tồn tại là thư mục và thuộc `allowed_roots` (nếu cấu hình) trước khi gọi `acp.start_session_with_model`.
       - `POST /api/sessions/{id}/prompt` kiểm tra phiên có tồn tại trong `merge_sessions(snapshot.sessions)`, là `AgentType::Antigravity`, `!is_multi_agent`, có `workspace_path` không rỗng; trả `404` / `400` / `409` / `503` rõ ràng (kể cả khi xảy ra race với turn đang chạy trong `AcpManager`).
       - `GET /api/sessions/{id}/messages`: tìm `Session` rồi gọi `load_session_messages(&paths, &session)` trong `spawn_blocking`, phân trang tail (`beforeStep` lấy các tin nhắn có `step_index < before_step` nếu cung cấp, lấy `limit` tin nhắn cuối, trả `{ session, messages, hasMore, nextBeforeStep }`).
       - `GET /api/sessions/{id}/diff/file?path=...`: kiểm tra `?path=` hợp lệ trước khi chạy `git`, lấy summary để xác định `old_path` & `committed_range` rồi gọi `compute_workspace_file_diff` — map `"diff file not found"` → `404`, các lỗi path/workspace/ref → `400`.
       - `GET /ws`: kiểm tra auth trước khi upgrade; gọi `let mut ws_rx = state.ws_tx.subscribe()` **trước** khi đọc `state.live.read()` để gửi bản tin `{ "type": "hello", "app", "pendingPermissions", "streamingTurns", "availableModels", "defaultModelId", "sessionErrors" }`, rồi dùng `tokio::select!` giữa `ws_rx.recv()`, `socket.recv()` (xử lý `Ping`/`Close`), `tokio::time::interval(Duration::from_secs(30))` (gửi `Message::Ping(Bytes::new())`), và `shutdown_rx.changed()` (gửi `Message::Close(None)` và thoát vòng lặp ngay lập tức khi server tắt!).
5. `runtime.rs`:
   - `EmbeddedServerHandle`:
     - `start_embedded_server(config, paths, acp, app_info) -> Result<EmbeddedServerHandle, String>` (và helper `start_embedded_server_with_options` cho phép `port == 0` trong test):
       1. Kiểm tra `config.validate()` (hoặc `validate_for_bind(true)` trong test).
       2. Bind `std::net::TcpListener::bind(config.bind_addr())` đồng bộ + `set_nonblocking(true)`, lấy `actual_addr = listener.local_addr()` để tạo `ServerRuntimeStatus::Running { local_url: format!("http://localhost:{}", actual_addr.port()), bind_addr: actual_addr.to_string(), auth_enabled }`.
       3. Subscribe `acp_rx = acp.subscribe()`, dựng `broadcast::channel(256)`, `watch::channel(false)` (`shutdown_tx`/`shutdown_rx`) và `ServerLiveState`.
       4. Spawn 1 bridge thread nhẹ (`agent-desk-acp-bridge`) đọc `acp_rx.recv()` → cập nhật `ServerLiveState` → gửi `WsServerMessage::AcpEvent` vào `ws_tx` (thoát sạch khi `acp_rx` đóng lúc `acp.shutdown()` hoặc thấy `*shutdown_rx.borrow()` là `true`).
       5. Spawn 1 thread `agent-desk-http` tạo `tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()`, chuyển `std::net::TcpListener` sang `tokio::net::TcpListener::from_std`, chạy `axum::serve(listener, router).with_graceful_shutdown(...)` lắng nghe `shutdown_rx.changed()`.
     - `shutdown(&self)` & `impl Drop`: gửi `true` qua `shutdown_tx` (idempotent — đánh thức đồng thời `axum::serve` và mọi kết nối `/ws` đang mở) rồi join thread `agent-desk-http` sạch sẽ; **không** block join `agent-desk-acp-bridge` để giữ đúng thứ tự tắt `server_handle.shutdown()` → `acp.shutdown()` không bao giờ deadlock.

### 4.3. `crates/app` — Nhúng Server & Trạng thái Sidebar

- `crates/app/src/main.rs`:
  - Đọc `let server_config = ServerConfig::from_env();`
  - Gọi `start_embedded_server(server_config.clone(), paths.clone(), Arc::clone(&acp_manager), app_info.clone())`:
    - `Ok(handle)` → lấy `status = handle.status()`, giữ `Arc<EmbeddedServerHandle>` trong `cx.on_app_quit` gọi `server_handle.shutdown()` trước `acp.shutdown()`.
    - `Err(err)` → giữ `status = ServerRuntimeStatus::Failed(err)` (không crash!).
  - Truyền `server_status: ServerRuntimeStatus` vào `AgentDeskView::new(...)`.
- `crates/app/src/view.rs`:
  - Thêm dòng trạng thái server nhỏ gọn ở đáy Cột 1 (`render_sidebar`):
    - Khi `Running { local_url, auth_enabled, .. }`: chấm xanh `#22c55e`, hiện `local_url` (ví dụ `http://localhost:7420`) + badge `PIN` (xanh) hoặc `Mở` (xám).
    - Khi `Failed(msg)`: chấm vàng `#f59e0b`, hiện cảnh báo gọn cắt ngắn an toàn theo biên ký tự UTF-8 (kết hợp `.truncate()` layout của GPUI).

---

## 5. Phần để ngỏ cho người triển khai (Left to the Builder)

- Cách định dạng HTML tối giản cho `GET /` (hiển thị tên ứng dụng, phiên bản, liên kết `/api/health`, và ghi chú giao diện PWA sẽ có ở Nhịp 3B).
- Chiến lược kiểm thử HTTP + WebSocket trong `crates/server` (dùng `start_embedded_server` trên `127.0.0.1:0` với `tokio::net::TcpStream` hoặc `axum` test client — không kéo thêm dependency test ngoài trừ khi thực sự cần; ưu tiên test trực tiếp qua loopback `127.0.0.1:0` bằng `tokio` đã có sẵn!).
- Chi tiết xử lý `broadcast::error::RecvError::Lagged` trên WebSocket (gửi thông điệp `{ "type": "resync" }` để client biết cần gọi lại `GET /api/state` thay vì đóng socket).
