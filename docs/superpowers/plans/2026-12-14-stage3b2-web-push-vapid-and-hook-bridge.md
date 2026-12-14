# Kế hoạch triển khai Nhịp 3B-2 — Web Push VAPID (RFC 8291), Hook HTTP Bridge (`/hook/*`) & CLI `hook` / `install-hooks`

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Khép trọn **Chặng 3** bằng Web Push Notification (VAPID ES256 + mã hóa RFC 8291/8188 `aes128gcm` + presence TTL 8s + auto-prune 404/410), Hook HTTP Bridge loopback-only (`POST /hook/{event}` với RAII `Drop` guard chống leak permission khi ngắt kết nối), nút bật Thông báo đẩy & Remote Intercept trên Mobile PWA (`web/`), và CLI không giao diện (`agent-desk hook`, `agent-desk install-hooks`, `agent-desk uninstall-hooks`) trong `crates/app`.

**Architecture:**
- `crates/core` (0 dependency mới): thêm `hooks.rs` (payload DTO, luật chặn `PreToolUse`, installer atomic opt-in cho khóa `"agent-desk"` trong `~/.gemini/config/hooks.json`, HTTP client `TcpStream` thuần hỗ trợ dual-stack `localhost`), và thêm `get_remote_intercept`/`set_remote_intercept` vào `settings_store.rs`.
- `crates/server`: thêm crypto/HTTP push crates (khớp phiên bản sẵn trong `Cargo.lock`, chỉ dùng trong `crates/server`) + `push.rs` + `hook_bridge.rs`, nối vào `live.rs`, `routes.rs`, `runtime.rs` với `into_make_service_with_connect_info::<SocketAddr>()`, RAII `PendingHookGuard`, và push background worker hủy ngay khi `shutdown_rx` bật.
- `web/`: bổ sung UI **Thông báo đẩy (Web Push)**, công tắc **Chặn duyệt từ xa (Remote Intercept)**, báo cáo `presence` (`visibilitychange` + heartbeat 6s + headers `X-App-Visible`/`X-Push-Endpoint`), `key={activeSession.id}`, và build lại `web/dist/`.
- `crates/app/src/main.rs`: phân tích subcommand CLI thuần trước khi khởi chạy GPUI (`hook`, `install-hooks`, `uninstall-hooks`, `--help`, bỏ qua `-psn_*` của macOS LaunchServices).

**Tech Stack:** Rust 2024, `p256 0.13`, `aes-gcm 0.10`, `hkdf 0.12`, `sha2 0.10`, `base64 0.22`, `rand 0.8`, `url 2`, `reqwest 0.12` (`rustls-tls`, `http2`), Axum `0.8`, Tokio `1`, React 19, Vite 6.

**Spec tham chiếu:** [2026-12-14-stage3b2-web-push-vapid-and-hook-bridge-design.md](../specs/2026-12-14-stage3b2-web-push-vapid-and-hook-bridge-design.md)

**Lưu ý lệnh Cargo trên macOS:** Nếu `xcode-select` đang trỏ vào `CommandLineTools`, luôn thêm `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` trước các lệnh `cargo` biên dịch `gpui` (KHÔNG hardcode vào `.cargo/config.toml`).

---

## Tổng quan 4 Task

1. **Task 1 (`crates/core`):** `hooks.rs` + `SettingsStore::get_remote_intercept`/`set_remote_intercept` (0 dependency mới).
2. **Task 2 (`Cargo.toml`, `crates/server`):** Thêm dependencies push ở workspace/`crates/server`, triển khai `push.rs` (VAPID ES256 + RFC 8291 `aes128gcm` + SSRF + `PushService`) và `hook_bridge.rs` (`HookBridge`), với đầy đủ unit test gồm decrypt roundtrip.
3. **Task 3 (`crates/server`):** Nối `push.rs` + `hook_bridge.rs` vào `live.rs`, `routes.rs`, `runtime.rs`, `lib.rs` (`/api/push/*`, `/api/settings/remote-intercept`, `POST /hook/{event}` loopback-only + RAII `PendingHookGuard` + `.fallback(static_ui::serve_static_asset)`), kèm integration tests loopback (mock push gateway + end-to-end hook PreToolUse).
4. **Task 4 (`web/` & `crates/app`):** Cập nhật Mobile PWA (`SettingsSheet`, `App`, `api`, `types`, `styles`) + build lại `web/dist/`; thêm CLI `hook` / `install-hooks` / `uninstall-hooks` vào `crates/app/src/main.rs`; chạy đủ 4 cổng kiểm tra `AGENTS.md`.

---

### Task 1: `crates/core` — `hooks.rs` & `SettingsStore` Remote Intercept

**Files:**
- Create: `crates/core/src/hooks.rs`
- Modify: `crates/core/src/settings_store.rs`
- Modify: `crates/core/src/lib.rs` (declare `pub mod hooks;`)

**Yêu cầu kỹ thuật bắt buộc:**
- **0 dependency mới** trong `crates/core/Cargo.toml`.
- Trong `crates/core/src/settings_store.rs`:
  - Thêm `pub fn get_remote_intercept(&self) -> Result<bool, CoreError>` (`bucket = "setting"`, `id = "remote_intercept"`, mặc định `false`).
  - Thêm `pub fn set_remote_intercept(&self, enabled: bool) -> Result<(), CoreError>`.
- Trong `crates/core/src/hooks.rs`:
  - `pub const HOOK_ENTRY_KEY: &str = "agent-desk";`
  - `pub const DEFAULT_HOOK_PORT: u16 = 7420;`
  - `pub fn default_antigravity_hooks_path(home_dir: &Path) -> PathBuf` → `home_dir.join(".gemini").join("config").join("hooks.json")`.
  - `HookToolCall { pub name: String, pub args: serde_json::Value }` (`Deserialize, Serialize, Default`).
  - `HookEventPayload` (`#[serde(rename_all = "camelCase")]`, tất cả trường `#[serde(default)]`): `conversation_id`, `workspace_paths`, `transcript_path`, `artifact_directory_path`, `model_name`, `last_user_input`, `hook_event_name`, `cwd`, `termination_reason`, `error`, `fully_idle`, `continuation_active`, `step_idx`, `tool_call: Option<HookToolCall>`.
  - `pub fn is_truthy_json_flag(value: Option<&serde_json::Value>) -> bool` (`Bool(true)`, `Number(1)`, `String("true"|"1")` case-insensitive).
  - `pub fn should_intercept_pre_tool_use(payload: &HookEventPayload) -> bool`: `tool.name == "ask_question"` || (`tool.name == "run_command"` && `is_truthy_json_flag(tool.args.get("BypassSandbox"))`).
  - `pub fn fallback_hook_response(event: &str) -> &'static str`: `"PreToolUse"` → `{"decision":"ask"}`, `"Stop"` → `{"decision":"allow"}`, khác → `{}`.
  - `pub fn hook_timeout_for_event(event: &str) -> Duration`: `"PreToolUse"` → `590s`, khác → `10s`.
  - `pub fn resolve_hook_node_url_from_lookup(get: impl Fn(&str) -> Option<String>) -> String`: đọc `AGENT_DESK_NODE_URL` (trim, bỏ trailing `/`), fallback `http://127.0.0.1:${AGENT_DESK_PORT:-7420}`. Kèm wrapper `pub fn resolve_hook_node_url() -> String`.
  - `pub fn install_antigravity_hooks(hooks_path: &Path, exe_path: &Path, port: Option<u16>) -> Result<(), CoreError>`:
    - Bảo toàn 100% các khóa khác trong `hooks.json` (kể cả `"agent-manager"`!). Nếu file chưa tồn tại hoặc rỗng tạo JSON object `{}`. Nếu file không phải JSON object hợp lệ trả lỗi rõ ràng (không ghi đè làm mất file).
    - Tạo command có quote an toàn quanh `exe_path` (escape `"` và `\`), thêm `AGENT_DESK_PORT=<port> ` nếu `port.is_some_and(|p| p != DEFAULT_HOOK_PORT)`.
    - Ghi atomic qua file tạm trong cùng thư mục cha + `fs::rename`.
  - `pub fn uninstall_antigravity_hooks(hooks_path: &Path) -> Result<bool, CoreError>`: trả `Ok(false)` no-op sạch nếu file không tồn tại hoặc không có khóa `"agent-desk"`; nếu có thì xóa khóa `"agent-desk"` và ghi atomic, trả `Ok(true)`.
  - `pub fn run_hook_cli(event: &str, stdin_body: &[u8], node_url: &str, timeout: Duration) -> String`:
    - Parse `http://<host>:<port>[/base]` thuần bằng `std` (hỗ trợ IPv4, `[::1]`, `localhost`).
    - Duyệt **tất cả** `SocketAddr` từ `to_socket_addrs()` với `TcpStream::connect_timeout` (xử lý macOS `localhost` phân giải `[::1]` trước `127.0.0.1`!).
    - Gửi HTTP/1.1 `POST <base>/hook/<event>` (`Host`, `Content-Type: application/json`, `Content-Length`, `Connection: close`), đọc status + headers + body (giải mã `Transfer-Encoding: chunked` nếu có); mọi lỗi/non-200/body rỗng trả `fallback_hook_response(event)`.

**TDD Steps:**
- [ ] **RED:** Viết unit tests trong `settings_store.rs` (`remote_intercept` mặc định `false` + persist) và `hooks.rs` (`should_intercept_pre_tool_use`, `fallback_hook_response`, `install_antigravity_hooks` giữ nguyên `"agent-manager"` + đường dẫn có dấu cách + port tùy chỉnh, `uninstall_antigravity_hooks` no-op khi chưa có file, và `run_hook_cli` gọi loopback `TcpListener` giả lập `200 OK`, `chunked`, `500`, connection refused). Chạy `cargo test -p agent-desk-core` xác nhận fail.
- [ ] **GREEN:** Triển khai `hooks.rs`, cập nhật `settings_store.rs` và `lib.rs`.
- [ ] **REFACTOR & VERIFY:**
  - `cargo fmt --all -- --check`
  - `cargo clippy -p agent-desk-core --all-targets -- -D warnings`
  - `cargo test -p agent-desk-core`
  - Commit: `feat(core): add Antigravity hooks runner, opt-in installer, and remote-intercept setting`.

---

### Task 2: `crates/server` — Web Push VAPID (`push.rs`) & `HookBridge` (`hook_bridge.rs`)

**Files:**
- Modify: `Cargo.toml` (thêm 8 crate push vào `[workspace.dependencies]`, khớp phiên bản sẵn có trong `Cargo.lock`)
- Modify: `crates/server/Cargo.toml` (chỉ thêm vào `crates/server`, KHÔNG đụng `core` / `app`)
- Create: `crates/server/src/push.rs`
- Create: `crates/server/src/hook_bridge.rs`
- Modify: `crates/server/src/lib.rs` (declare `pub mod push;` và `pub mod hook_bridge;`)

**Yêu cầu kỹ thuật bắt buộc:**
- Dependencies mới trong `Cargo.toml` `[workspace.dependencies]` (CHỈ dùng bởi `crates/server`):
  - `aes-gcm = "0.10"`
  - `base64 = "0.22"`
  - `hkdf = "0.12"`
  - `p256 = { version = "0.13", features = ["ecdh", "ecdsa"] }`
  - `rand = "0.8"`
  - `reqwest = { version = "0.12", default-features = false, features = ["rustls-tls", "http2"] }`
  - `sha2 = "0.10"`
  - `url = "2"`
- **`crates/server/src/push.rs`:**
  - `DEFAULT_VAPID_SUBJECT = "mailto:noreply@agent-desk.app"`, `PRESENCE_TTL = Duration::from_secs(8)`, `MAX_VISIBLE_ENTRIES = 64`.
  - DTOs `VapidKeyPair`, `PushSubscriptionKeys`, `PushSubscription`, `PushPayload` (có helper `PushPayload::normalized()` cắt ngắn UTF-8 an toàn `title` ≤ 100 chars, `body` ≤ 240 chars, `url` fallback `"/#/"`), `PushSendReport`.
  - `decode_flexible_base64(input: &str) -> Result<Vec<u8>, String>`: chấp nhận cả standard base64 (`+`/`/`) và base64url (`-`/`_`) có/không `=`.
  - `generate_vapid_keypair() -> VapidKeyPair`: sinh P-256 `SecretKey::random(&mut OsRng)`, xuất raw 65B uncompressed public key + 32B private key (base64url no-pad).
  - `validate_subscription(sub: &PushSubscription, allow_loopback: bool) -> Result<(), String>`:
    - Kiểm tra `Url::parse(endpoint.trim())`, host không rỗng.
    - Khi `!allow_loopback`: bắt buộc `scheme == "https"`, từ chối `localhost`, `*.local`, `0.0.0.0`, loopback (`127/8`, `::1`), private (`10/8`, `172.16/12`, `192.168/16`), link-local (`169.254/16`, `fe80::/10`), CGNAT (`100.64/10`), IPv6 ULA (`fc00::/7`), unspecified, multicast, broadcast, và IPv4-mapped IPv6 (`::ffff:...`).
    - Khi `allow_loopback`: cho phép thêm `http` trên `127.0.0.1` / `localhost` / `::1` cho test cục bộ.
    - Kiểm tra `p256dh` giải mã 65B bắt đầu `0x04` và `p256::PublicKey::from_sec1_bytes` hợp lệ; `auth` ≥ 16B.
  - `build_vapid_auth_header(endpoint: &str, keys: &VapidKeyPair, subject: &str, now_epoch_secs: u64) -> Result<String, String>`: JWT `{"typ":"JWT","alg":"ES256"}` + `{"aud": "<scheme>://<host>[:port]", "exp": now + 43200, "sub": subject}`, ký bằng `p256::ecdsa::SigningKey` ra chữ ký raw 64B (`r || s`), trả `vapid t=<jwt>, k=<pub>`.
  - `encrypt_web_push_payload(ua_p256dh: &[u8], ua_auth: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, String>`: chuẩn RFC 8291 + RFC 8188 `aes128gcm` (`salt 16B || 4096u32 BE || 65u8 || as_pub 65B || ciphertext` với record delimiter `0x02`).
  - `PushService`:
    - `new(store: Arc<SettingsStore>, subject: String, allow_loopback: bool) -> Result<Self, String>`: tải/tạo VAPID keypair trong `store` (`vapid`/`default`), khởi tạo `reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(10)).build()`.
    - `public_key(&self) -> &str`
    - `subscribe(&self, mut sub: PushSubscription) -> Result<(), String>` (validate + lưu `push_sub` / `sha256_hex(endpoint)`)
    - `unsubscribe(&self, endpoint: &str) -> Result<(), String>`
    - `set_client_visibility(&self, endpoint: &str, visible: bool)` & `is_client_visible(&self, endpoint: &str) -> bool` (TTL 8s, prune khi > 64 mục).
    - `send_all(&self, payload: PushPayload, ignore_visibility: bool) -> PushSendReport`: async đọc `list_bucket("push_sub")` trong `spawn_blocking`, lọc presence (nếu `!ignore_visibility`), gửi POST kèm `TTL: 86400`, `Urgency: high`, `Content-Encoding: aes128gcm`, `Content-Type: application/octet-stream`, `Authorization: vapid ...`, tự xóa subscription trong `spawn_blocking` nếu gateway trả `404` hoặc `410`!
    - Không có `unwrap()`/`expect()` trong code sản phẩm!
- **`crates/server/src/hook_bridge.rs`:**
  - `pub const HOOK_PERM_ID_PREFIX: &str = "hook-perm-";`
  - `pub const DEFAULT_HOOK_DECISION_TIMEOUT: Duration = Duration::from_secs(580);`
  - `pub struct HookDecision { pub allow: bool }`
  - `pub struct HookBridge`:
    - `new(remote_intercept: bool) -> Self`, `with_timeout(remote_intercept: bool, decision_timeout: Duration) -> Self`.
    - `decision_timeout(&self) -> Duration`
    - `is_remote_intercept(&self) -> bool`
    - `set_remote_intercept_persisted(&self, enabled: bool, store: Option<&SettingsStore>) -> Result<bool, String>` (khóa mutex tuần tự, chỉ cập nhật bộ nhớ sau khi `SettingsStore` lưu thành công!).
    - `register_permission(&self, session_id: String, tool_name: String, summary: String, args_json: String, created_at_ms: i64) -> (PendingPermissionInfo, oneshot::Receiver<HookDecision>)` (sinh ID `hook-perm-<seq>`).
    - `decide(&self, perm_id: &str, allow: bool) -> Option<PendingPermissionInfo>`
    - `cancel_pending(&self, perm_id: &str) -> Option<PendingPermissionInfo>`

**TDD Steps:**
- [ ] **RED:** Viết unit tests trong `push.rs` (VAPID keygen + ES256 signature verify bằng `VerifyingKey`, **RFC 8291 `aes128gcm` encrypt → UA decrypt roundtrip** giải mã ra khớp từng byte plaintext, SSRF validation chặn `http://`, `127.0.0.1`, `192.168.1.1`, `100.64.0.1`, `::ffff:127.0.0.1`, chấp nhận `https://fcm.googleapis.com/...` và `http://127.0.0.1` khi `allow_loopback = true`, presence TTL/expiry, và `PushService` persist VAPID keypair + subscribe/unsubscribe) và trong `hook_bridge.rs` (`register_permission` + `decide`, `cancel_pending` idempotent, `set_remote_intercept_persisted`). Chạy `cargo test -p agent-desk-server` xác nhận fail.
- [ ] **GREEN:** Thêm dependencies vào `Cargo.toml` + `crates/server/Cargo.toml`, triển khai `push.rs` và `hook_bridge.rs`.
- [ ] **REFACTOR & VERIFY:**
  - `cargo fmt --all -- --check`
  - `cargo clippy -p agent-desk-server --all-targets -- -D warnings`
  - `cargo test -p agent-desk-server`
  - Kiểm tra `Cargo.lock` đã cập nhật và `crates/core/Cargo.toml` + `crates/app/Cargo.toml` hoàn toàn không đổi.
  - Commit: `feat(server): add RFC 8291 Web Push VAPID service and HookBridge`.

---

### Task 3: `crates/server` — REST/WS Push & Hook Routes, Push Worker & Integration Tests

**Files:**
- Modify: `crates/server/src/live.rs`
- Modify: `crates/server/src/routes.rs`
- Modify: `crates/server/src/runtime.rs`
- Modify: `crates/server/src/lib.rs`
- Modify: `crates/server/tests/http_ws_api.rs`

**Yêu cầu kỹ thuật bắt buộc:**
- **`crates/server/src/live.rs`:**
  - `WsServerMessage::Hello` thêm `remote_intercept: bool` (`"remoteIntercept"`).
  - Thêm `WsServerMessage::RemoteInterceptChanged { remote_intercept: bool }`.
  - Cập nhật `hello_message(&self, app_info: &AppInfo, keep_awake: bool, remote_intercept: bool)`.
  - Trong `apply_acp_event` cho `AcpEvent::ProcessExited`: **giữ lại các `pending_permissions` có key bắt đầu bằng `HOOK_PERM_ID_PREFIX` (`"hook-perm-"`)** (chỉ xóa quyền thuộc ACP khi `agy acp` thoát!).
- **`crates/server/src/routes.rs`:**
  - `AppServerState` thêm `pub push: Option<Arc<PushService>>`, `pub push_tx: Option<mpsc::UnboundedSender<PushPayload>>`, `pub hook_bridge: Arc<HookBridge>`.
  - Protected routes mới:
    - `GET /api/push/vapid-public-key`: `200 { "publicKey": ... }` hoặc `503` nếu `push` là `None`.
    - `POST /api/push/subscribe`: body `PushSubscription` (điền `user_agent` từ header `User-Agent` nếu rỗng, `created_at` nếu rỗng), gọi `push.subscribe(sub)` trong `spawn_blocking`, trả `200 { "ok": true }` (`400` nếu lỗi validation).
    - `POST /api/push/unsubscribe`: body `{ "endpoint": String }`, gọi `push.unsubscribe` trong `spawn_blocking`, trả `200 { "ok": true }` (`400` nếu rỗng).
    - `POST /api/push/test`: **chấp nhận body rỗng** (không đòi `Json<...>` / `Content-Type: application/json`), gọi `push.send_all(test_payload, true).await`, trả `200 { "ok": true, "sent": report.sent, "error": ... }` (bỏ field `error` khi `None`).
    - `POST /api/push/presence`: body `{ "endpoint": String, "visible": bool }`, gọi `push.set_client_visibility`, trả `200 { "ok": true }`.
    - `POST /api/settings/remote-intercept`: body `{ "enabled": bool }`, gọi `hook_bridge.set_remote_intercept_persisted(enabled, settings_store.as_deref())` trong `spawn_blocking`, broadcast `WsServerMessage::RemoteInterceptChanged { remote_intercept: enabled }`, trả `200 { "remoteIntercept": enabled }`.
  - Cập nhật `GET /api/state`:
    - Thêm `remote_intercept: bool` (`"remoteIntercept"`) và `push_supported: bool` (`"pushSupported"`).
    - Nếu header `X-App-Visible == "1"` và có header `X-Push-Endpoint` không rỗng → gọi `push.set_client_visibility(endpoint, true)`.
  - Cập nhật `POST /api/permissions/{id}/decide`:
    - Kiểm tra `state.hook_bridge.decide(&id, body.allow)` trước; nếu `Some(info)` → xóa `id` khỏi `state.live.pending_permissions`, broadcast `WsServerMessage::AcpEvent { event: AcpEvent::PermissionResolved { perm_id: id, session_id: info.session_id, allowed: body.allow } }`, trả `200 { "ok": true }`.
    - Ngược lại gọi `state.acp.decide_permission(&id, body.allow)` như cũ.
  - Cập nhật `handle_ws_socket`: đọc `remote_intercept = state.hook_bridge.is_remote_intercept()` cùng với `keep_awake` sau khi `ws_tx.subscribe()`.
  - Route nội bộ loopback-only **`POST /hook/{event}`**:
    - Đăng ký `.route("/hook/{event}", post(handle_hook).fallback(static_ui::serve_static_asset))` (để `GET /hook/unknown` vẫn trả `404 JSON`!).
    - Extract `connect_info: Option<ConnectInfo<SocketAddr>>`; kiểm tra `is_loopback_peer(connect_info)` (chấp nhận `127.0.0.1`, `::1`, và IPv4-mapped `::ffff:127.0.0.1`), trả `403 Forbidden` JSON `{"error": "hook endpoint is loopback-only"}` nếu `None` hoặc non-loopback!
    - Parse body JSON `HookEventPayload` (nếu body rỗng hoặc JSON lỗi trả `fallback_hook_response(&event)` với `200 OK` để không làm treo IDE!).
    - `PreToolUse`:
      1. `!should_intercept_pre_tool_use(&payload)` → `200 {"decision":"allow"}`.
      2. `session_id = payload.conversation_id.trim()`: nếu rỗng → `200 {"decision":"ask"}`.
      3. `is_acp = live.streaming_turns.contains_key(session_id)`, `is_ask = tool_name == "ask_question"`: nếu `(!is_acp && !hook_bridge.is_remote_intercept()) || (is_acp && !is_ask)` → `200 {"decision":"ask"}`.
      4. Đăng ký `PendingPermissionInfo` vào `hook_bridge.register_permission(...)`, chèn vào `state.live.pending_permissions`, broadcast `PermissionRequested` qua `ws_tx`, đẩy `PushPayload` (`kind: "warn"`) vào `state.push_tx`.
      5. Tạo **RAII `PendingHookGuard`** (implement `Drop`: gọi `hook_bridge.cancel_pending(&perm_id)` — nếu trả `Some(info)`, xóa `perm_id` khỏi `live.pending_permissions` và broadcast `PermissionResolved { allowed: false }` — đảm bảo dọn sạch 100% dù client ngắt kết nối đột ngột, timeout, hay server shutdown!).
      6. `tokio::select!`: `decision_rx` → trả `allow`/`deny`; `tokio::time::sleep(timeout)` hoặc `shutdown_rx.changed()` → trả `{"decision":"ask"}`.
    - `PostToolUse` / `PostInvocation` / `SessionStart` → `200 {}`; `Stop` → `200 {"decision":"allow"}`.
- **`crates/server/src/runtime.rs`:**
  - Giữ nguyên chữ ký public `start_embedded_server` và `start_embedded_server_on_ephemeral_port`! Bên trong `start_inner`, truyền `allow_loopback_push = allow_ephemeral_port`.
  - Đọc `AGENT_DESK_VAPID_SUBJECT` (mặc định `DEFAULT_VAPID_SUBJECT`), khởi tạo `PushService` khi `settings_store.is_some()` (non-fatal nếu lỗi), và `HookBridge` (khôi phục `remote_intercept` từ `settings_store`).
  - Dùng `axum::serve(tokio_listener, router.into_make_service_with_connect_info::<SocketAddr>())`.
  - Spawn background push worker task trên Tokio runtime `agent-desk-http` đọc từ `push_rx: mpsc::UnboundedReceiver<PushPayload>` với `tokio::select!` lắng nghe `shutdown_rx.changed()` để hủy ngay cả request push đang bay khi `EmbeddedServerHandle::shutdown()` chạy!
  - Trong `agent-desk-acp-bridge`: khi nhận `AcpEvent::PermissionRequested(info)` → đẩy `PushPayload` (`warn`); `AcpEvent::TurnCompleted { session_id, cancelled: false, error, .. }` → đẩy `PushPayload` (`error` hoặc `done`).

**TDD Steps:**
- [ ] **RED:** Thêm integration tests trong `crates/server/tests/http_ws_api.rs`:
  1. `web_push_endpoints_encrypt_deliver_to_mock_gateway_and_prune_410_gone`: mở 1 mock Axum push gateway trên `127.0.0.1:0` nhận `/push/ok` (`201`) và `/push/gone` (`410`), kiểm tra `GET /api/push/vapid-public-key`, `POST /api/push/subscribe` (cả 2 endpoint), `POST /api/push/presence` (ẩn thông báo thường), `POST /api/push/test` (bỏ qua presence, xác minh header `Authorization: vapid ...` + `Content-Encoding: aes128gcm` + giải mã AES-128-GCM khớp JSON payload!), kiểm tra subscription `410` đã bị tự xóa khỏi `SettingsStore`, và `POST /api/push/unsubscribe`.
  2. `hook_pre_tool_use_waits_for_permission_decide_and_cleans_up_on_disconnect`: bật `POST /api/settings/remote-intercept` (`true`, xác minh nhận `remoteInterceptChanged` qua `/ws`), gửi `POST /hook/PreToolUse` (`run_command` + `BypassSandbox: true`) trên task song song, thấy `hook-perm-*` xuất hiện trên `/ws`, gọi `POST /api/permissions/{id}/decide` (`allow: true`) → HTTP hook nhận `{"decision":"allow",...}`! Tiếp đó gửi 1 `POST /hook/PreToolUse` khác rồi **ngắt TCP socket đột ngột** trước khi quyết định → xác nhận RAII `PendingHookGuard` xóa sạch quyền khỏi `GET /api/state` và phát `permissionResolved`! Kiểm tra thêm `GET /hook/unknown` vẫn trả `404 JSON`, và `build_router` gọi không có `ConnectInfo` trả `403 Forbidden`.
  - Chạy `cargo test -p agent-desk-server` xác nhận fail.
- [ ] **GREEN:** Triển khai các thay đổi trong `live.rs`, `routes.rs`, `runtime.rs`, `lib.rs`.
- [ ] **REFACTOR & VERIFY:**
  - `cargo fmt --all -- --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo test -p agent-desk-server`
  - Commit: `feat(server): wire Web Push VAPID routes, loopback Hook HTTP bridge, and push worker`.

---

### Task 4: `web/` (Push & Remote Intercept UI) & `crates/app` (CLI `hook` / `install-hooks`) + 4 Cổng `AGENTS.md`

**Files:**
- Modify: `web/src/types.ts`, `web/src/api.ts`, `web/src/App.tsx`, `web/src/components/SettingsSheet.tsx`, `web/src/styles.css`
- Regenerate: `web/dist/*` (`npm run build`)
- Modify: `crates/app/src/main.rs`

**Yêu cầu kỹ thuật bắt buộc:**
- **`web/`:**
  - `types.ts`: bổ sung `remoteIntercept: boolean`, `pushSupported: boolean` trong `StateResponse`; `remoteIntercept: boolean` trong `WsServerMessage::Hello`; `WsServerMessage` variant `{ type: "remoteInterceptChanged"; remoteIntercept: boolean }`; `VapidPublicKeyResponse`, `PushTestResponse`, `RemoteInterceptResponse`.
  - `api.ts`: thêm `getVapidPublicKey()`, `subscribePush(sub)`, `unsubscribePush(endpoint)`, `sendTestPush()`, `reportPushPresence(endpoint, visible)`, `setRemoteIntercept(enabled)`; cập nhật `getState(presence?: { visible: boolean; endpoint?: string | null })` gửi header `X-App-Visible: 1` & `X-Push-Endpoint` khi hợp lệ.
  - `App.tsx`:
    - Quản lý state `remoteIntercept`, `pushSupported`, `pushEndpoint`, `pushSubscribed`, `pushBusy`, `pushMessage`.
    - Lắng nghe `remoteInterceptChanged` trên WS; trên `processExited` chỉ xóa quyền ACP (`prev.filter((p) => p.id.startsWith("hook-perm-"))`); trên `permissionRequested`, nếu `sessionId` chưa nằm trong `sessions` thì gọi `void loadState()` để phiên IDE hiện lên ngay!
    - Gắn `key={activeSession.id}` trên `<SessionDetail />` để deep-link từ thông báo đẩy reset sạch draft/pickers khi nhảy thẳng từ phiên này sang phiên khác.
    - Quản lý `presence`: khi đã đăng ký push (`pushEndpoint != null`), gửi `reportPushPresence(endpoint, !document.hidden)` trên `visibilitychange` + `pagehide` + heartbeat 6 giây khi tab đang visible.
  - `SettingsSheet.tsx`:
    - Thêm công tắc **Chặn duyệt từ xa (Remote Intercept)** (`POST /api/settings/remote-intercept`).
    - Thêm mục **Thông báo đẩy (Web Push)**: phát hiện hỗ trợ trình duyệt (`"serviceWorker" in navigator && "PushManager" in window && "Notification" in window`), nếu trên iOS Safari chưa cài ra Màn hình chính hiển thị gợi ý ngắn rõ ràng; khi hỗ trợ hiển thị nút **Bật/Tắt thông báo đẩy** (`applicationServerKey` chuyển từ base64url → `Uint8Array`) và nút **Gửi thử thông báo** (`/api/push/test`).
  - Chạy `npm --prefix web run typecheck` và `npm --prefix web run build` để cập nhật `web/dist/`.
- **`crates/app/src/main.rs`:**
  - Tách hàm thuần `parse_cli_command(args: &[String]) -> Result<CliCommand, String>` (bỏ qua cờ LaunchServices macOS bắt đầu bằng `-psn_`, hỗ trợ `hook [Event]`, `install-hooks [--port <PORT>]`, `uninstall-hooks`, `--help`/`-h`, và trả `CliCommand::Gui` khi không có subcommand).
  - Trong `main()`, chạy `parse_cli_command` **trước** `Application::new().run(...)`:
    - `CliCommand::Hook { event }`: đọc toàn bộ `stdin`, gọi `agent_desk_core::hooks::run_hook_cli(&event, &stdin_buf, &resolve_hook_node_url(), hook_timeout_for_event(&event))`, in ra `stdout` và thoát ngay (`return`) — KHÔNG khởi chạy GPUI!
    - `CliCommand::InstallHooks { port }`: lấy `std::env::current_exe()`, gọi `install_antigravity_hooks(&default_antigravity_hooks_path(&home_dir), &exe, port)`, in kết quả rõ ràng và thoát.
    - `CliCommand::UninstallHooks`: gọi `uninstall_antigravity_hooks(&default_antigravity_hooks_path(&home_dir))`, in kết quả rõ ràng và thoát.
    - `CliCommand::Help`: in hướng dẫn ngắn gọn các lệnh CLI và thoát.
    - `CliCommand::Gui`: chạy GPUI desktop app như hiện tại.

**TDD Steps:**
- [ ] **RED:** Thêm unit tests trong `crates/app/src/main.rs` cho `parse_cli_command` (không tham số → `Gui`, `-psn_0_12345` → `Gui`, `hook` → `Hook("PreToolUse")`, `hook Stop` → `Hook("Stop")`, `install-hooks` / `install-hooks --port 7421`, `uninstall-hooks`, `--help`, port không hợp lệ → `Err`). Chạy `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app` xác nhận fail.
- [ ] **GREEN:** Cập nhật `web/` + build lại `web/dist/`, triển khai CLI dispatch trong `crates/app/src/main.rs`.
- [ ] **REFACTOR & FULL 4-GATE VERIFICATION (`AGENTS.md`):**
  - Chạy `npm --prefix web run typecheck` & `npm --prefix web run build`.
  - Chạy đủ 4 cổng kiểm tra bắt buộc:
    ```bash
    DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
    DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings
    DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace
    DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo build --bin agent-desk
    ```
  - Kiểm tra lại ranh giới `AGENTS.md` (`crates/core/Cargo.toml` 0 dep mới, `crates/app/Cargo.toml` 0 dep mới, `crates/server/Cargo.toml` không có `gpui`, `../agent-manager` không bị chỉnh sửa).
  - Commit: `feat(web,app): add Web Push/Remote Intercept UI and headless hook CLI subcommands`.
