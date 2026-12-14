# Thiết kế Nhịp 3B-2 — Web Push VAPID (RFC 8291), Hook HTTP Bridge (`/hook/*`) & CLI `hook` / `install-hooks`

- **Ngày:** 2026-12-14
- **Repo đích:** `agent-desk-with-rust`
- **Dự án tham chiếu:** `../agent-manager/internal/push/*`, `../agent-manager/internal/hook/runner.go`, `../agent-manager/internal/node/antigravity/{bridge.go,installer.go}`, `../agent-manager/internal/hub/server.go`, `../agent-manager/web/src/components/PushPanel.tsx`
- **Phạm vi:** Nhịp **3B-2** — hoàn thiện trọn vẹn **Chặng 3** (`Web Push VAPID` + `Hook HTTP Bridge /hook/{event}` + CLI `agent-desk hook` / `install-hooks` + nút Thông báo đẩy trên Mobile PWA).

---

## 1. Mục tiêu & Lý do (Intent & Why)

Sau Nhịp 3B-1, `agent-desk` đã có Mobile-First PWA nhúng tĩnh, phát hiện link LAN/Tailscale/Bonjour và Keep-Awake macOS đồng bộ 2 chiều. Để khép trọn **Chặng 3** và thay thế hoàn toàn server Go cho luồng điều khiển từ xa trên điện thoại, Nhịp **3B-2** bổ sung 2 mảnh ghép cuối:
1. **Web Push Notification (chuẩn VAPID ES256 + mã hóa RFC 8291 / RFC 8188 `aes128gcm`):** gửi thông báo đẩy trực tiếp tới điện thoại (iOS Safari PWA / Android Chrome) khi agent **chờ duyệt lệnh**, **hoàn tất lượt trả lời**, hoặc **gặp lỗi** — kể cả khi điện thoại đã tắt màn hình; tự tắt tiếng thông báo khi điện thoại đang mở màn hình (`presence` TTL 8s).
2. **Hook HTTP Bridge (`POST /hook/{event}`) & CLI (`agent-desk hook`, `agent-desk install-hooks`):** cho phép Antigravity IDE chuyển tiếp sự kiện hook (`PreToolUse`, `PostToolUse`, `PostInvocation`, `Stop`, `SessionStart`) về máy chủ nhúng `agent-desk`, giữ nguyên tắc **opt-in** (tuyệt đối không tự ghi đè `~/.gemini/config/hooks.json` lúc khởi chạy app để không tranh chấp với `agent-manager` đang cài sẵn!).

---

## 2. Goals, Non-Goals & Anti-Goals

### Goals
- **`crates/core` (vẫn 100% `std` + `rusqlite`/`serde`, 0 dependency mới):**
  - **`hooks.rs`:**
    - DTOs `HookEventPayload`, `HookToolCall` khớp chuẩn JSON của Antigravity hooks.
    - Hàm thuần `should_intercept_pre_tool_use(payload)` (chỉ chặn `ask_question` hoặc `run_command` có `args["BypassSandbox"]` là `true`/`"true"`/`"1"`) và `fallback_hook_response(event)` (`PreToolUse` → `{"decision":"ask"}`, `Stop` → `{"decision":"allow"}`, khác → `{}`).
    - **Hook CLI Runner (`run_hook_cli`):** gọi `POST /hook/{event}` về `AGENT_DESK_NODE_URL` (mặc định `http://127.0.0.1:${AGENT_DESK_PORT:-7420}`) bằng `std::net::TcpStream` thuần (khởi động < 5ms, không đụng GPUI/Tokio, timeout 590s cho `PreToolUse` và 10s cho event khác, trả fallback an toàn nếu server không chạy).
    - **Hook Installer opt-in (`install_antigravity_hooks` / `uninstall_antigravity_hooks`):** đọc/ghi atomic (temp file + rename) khóa `"agent-desk"` trong `~/.gemini/config/hooks.json`, bảo toàn nguyên vẹn mọi khóa khác (kể cả `"agent-manager"` nếu đang tồn tại!).
- **`crates/server` (chỉ bổ sung crypto/HTTP push crates ở root `[workspace.dependencies]` và CHỈ dùng trong `crates/server`):**
  - **`push.rs` (`PushService`):**
    - Lưu bền cặp khóa VAPID (`bucket = "vapid"`, `id = "default"`) và danh sách subscription (`bucket = "push_sub"`, `id = sha256_hex(endpoint)`) vào `SettingsStore` (`~/.agent-desk/state.db`, giữ `~/.agent-manager/hub.db` 100% read-only!). Tự sinh cặp khóa P-256 VAPID lần đầu nếu chưa có.
    - Kiểm tra chống SSRF cho subscription `endpoint` (production bắt buộc `https`, từ chối loopback/private/link-local IP; cho phép `http://127.0.0.1` trong test qua cờ `allow_loopback_endpoints`).
    - Mã hóa chuẩn **RFC 8291 + RFC 8188 `aes128gcm`** (`rs = 4096`, delimiter `0x02`) và ký **VAPID ES256 JWT** (`aud`, `exp = +12h`, `sub = AGENT_DESK_VAPID_SUBJECT` mặc định `mailto:noreply@agent-desk.app`).
    - Quản lý `presence` trong bộ nhớ (`visible_until`, TTL 8s, dọn khi > 64 mục); tự xóa subscription khi push gateway trả `404` / `410`.
    - Tự động gửi thông báo đẩy (async không chặn bridge thread) khi có `PermissionRequested` (`warn`), `TurnCompleted` sạch (`done`), `TurnCompleted` lỗi (`error`), và Hook `PreToolUse` permission (`warn`).
  - **`hook_bridge.rs` (`HookBridge`):**
    - Quản lý danh sách chờ quyết định hook (`hook-perm-<seq>`, tách biệt hoàn toàn không va chạm ID `acp-perm-*` của `AcpManager`).
    - Trạng thái `remote_intercept: bool` (lưu bền qua `SettingsStore` `bucket = "setting"`, `id = "remote_intercept"`, mặc định `false` để an toàn khi bật lần đầu — hoặc bật từ Cài đặt!).
    - Xử lý `POST /hook/{event}` (chỉ chấp nhận kết nối **loopback** `127.0.0.1` / `::1` / `::ffff:127.0.0.1` qua `Option<ConnectInfo<SocketAddr>>`, fail-closed `403 Forbidden` nếu `None` hoặc từ LAN/Tailscale; gắn `.fallback(static_ui::serve_static_asset)` trên route `/hook/{event}` để `GET /hook/unknown` vẫn trả `404 JSON` chứ không trả `405`):
      - `PreToolUse`: nếu không cần chặn → `{"decision":"allow"}`; nếu `conversationId` rỗng hoặc `(!is_acp && !remote_intercept) || (is_acp && !is_ask)` → `{"decision":"ask"}`; ngược lại tạo `PendingPermissionInfo`, đưa vào `ServerLiveState`, broadcast WS + bắn Web Push (phạm vi duyệt hook ở 3B-2 phục vụ Mobile PWA & Web Push, còn Desktop đã có cửa sổ Antigravity IDE trực tiếp), dùng **RAII `Drop` guard (`PendingHookGuard`)** bao quanh `tokio::select!` chờ `oneshot` quyết định từ `POST /api/permissions/{id}/decide` với timeout (`580s` mặc định) và `shutdown_rx.changed()` — đảm bảo cả khi client `hook` ngắt kết nối đột ngột (future bị drop) hay server tắt, mục chờ vẫn được dọn sạch khỏi `HookBridge` + `ServerLiveState` và phát `PermissionResolved`!
      - Khi `AcpEvent::ProcessExited` xảy ra, giữ lại các quyền `hook-perm-*` (thuộc HTTP hook, không thuộc tiến trình `agy acp`) ở cả `crates/server/src/live.rs` lẫn `web/src/App.tsx`.
      - `PostToolUse` / `PostInvocation` / `SessionStart` → `200 {}`; `Stop` → `200 {"decision":"allow"}`.
  - **API mới trong `routes.rs`:**
    - Bảo vệ PIN auth:
      - `GET /api/push/vapid-public-key` → `{ "publicKey": "..." }` (503 nếu chưa có `PushService`)
      - `POST /api/push/subscribe` → `{ "ok": true }` (400 nếu subscription không hợp lệ; ghi `SettingsStore` trong `spawn_blocking`)
      - `POST /api/push/unsubscribe` → `{ "ok": true }` (ghi `SettingsStore` trong `spawn_blocking`)
      - `POST /api/push/test` → chấp nhận body rỗng (không đòi `Content-Type: application/json`), trả `{ "ok": true, "sent": N, "error"?: "..." }` (bỏ qua presence)
      - `POST /api/push/presence` → `{ "ok": true }`
      - `POST /api/settings/remote-intercept` → `{ "remoteIntercept": bool }` (lưu `SettingsStore` trong `spawn_blocking`, broadcast `WsServerMessage::RemoteInterceptChanged { remote_intercept }`)
    - `GET /api/state`: bổ sung `remoteIntercept: bool`, `pushSupported: bool`, và hỗ trợ header `X-App-Visible: 1` + `X-Push-Endpoint` tự làm mới presence.
    - `GET /ws`: bản tin `Hello` bổ sung `remoteIntercept: bool`, bổ sung biến thể `WsServerMessage::RemoteInterceptChanged { remote_intercept: bool }`.
    - `POST /api/permissions/{id}/decide`: định tuyến ưu tiên `HookBridge::decide(&id, allow)` trước khi chuyển sang `AcpManager::decide_permission(&id, allow)`.
    - Nội bộ loopback-only: `POST /hook/{event}` (kèm `.fallback(static_ui::serve_static_asset)`).
- **`web/` (Mobile PWA — cập nhật gọn + build lại `web/dist/`):**
  - Thêm mục **Thông báo đẩy (Web Push)** và công tắc **Chặn duyệt từ xa (Remote Intercept)** trong `SettingsSheet.tsx`: bật/tắt subscription qua `PushManager`, nút **Gửi thử thông báo** (`/api/push/test`), hiển thị hướng dẫn ngắn cho iOS Safari ("Thêm vào Màn hình chính" để dùng Web Push).
  - Thêm báo cáo `presence` (`POST /api/push/presence` khi `visibilitychange` + heartbeat 6s khi tab đang hiển thị và đã đăng ký push) + gửi header `X-App-Visible` / `X-Push-Endpoint` trong `getState()`.
  - Gắn `key={activeSession.id}` cho `<SessionDetail />` trong `App.tsx` để deep-link từ thông báo đẩy (`NAVIGATE_HASH` chuyển thẳng phiên A → phiên B) reset sạch draft/sheet cục bộ.
- **`crates/app/src/main.rs`:**
  - Phân tích subcommand CLI **trước** `Application::new().run(...)` (0 dependency CLI mới):
    - `agent-desk hook [Event]` (mặc định `PreToolUse`): đọc stdin, gọi `run_hook_cli`, in stdout, thoát ngay (`std::process::exit(0)`).
    - `agent-desk install-hooks [--port <PORT>]`: cài khóa `"agent-desk"` vào `~/.gemini/config/hooks.json`, in thông báo rõ ràng rồi thoát.
    - `agent-desk uninstall-hooks`: gỡ khóa `"agent-desk"` khỏi `~/.gemini/config/hooks.json`, in thông báo rồi thoát.
    - Không có subcommand → khởi chạy cửa sổ desktop GPUI như hiện tại.

### Non-Goals (để sang các chặng sau)
- Chưa làm **Auto-Approve rules** (global/project/session) hay **Question Wizard** nhiều câu hỏi phức tạp cho `ask_question` — thuộc Nhịp 2D (hiện tại `ask_question` qua Hook nếu bật Remote Intercept sẽ hiển thị dưới dạng PermissionCard duyệt/từ chối hoặc trả `{"decision":"ask"}` về IDE).
- Chưa nối `PostInvocation` / `Stop` với hàng đợi tin nhắn phía server (Message Queue hiện thuộc Desktop GPUI ở 2C-1; server-side queue nếu cần sẽ mở rộng ở Chặng 4).
- Chưa thay đổi hay ghi vào `~/.agent-manager/hub.db`.

### Anti-Goals
- **Không kéo `p256`, `aes-gcm`, `reqwest`, `tokio` vào `crates/core` hoặc `crates/app`:** giữ ranh giới `AGENTS.md` nghiêm ngặt (`core` thuần `std` + `rusqlite`/`serde`; `app` không phụ thuộc `tokio`/crypto).
- **Không mở `/hook/*` cho mạng ngoài (LAN/Tailscale):** bắt buộc kiểm tra `ConnectInfo<SocketAddr>` là loopback (`ip().is_loopback()`).
- **Không tự động ghi `~/.gemini/config/hooks.json` khi mở app desktop:** chỉ ghi khi người dùng chủ động chạy `agent-desk install-hooks`.
- **Không để `POST /hook/PreToolUse` làm treo `EmbeddedServerHandle::shutdown()`:** mọi `PreToolUse` đang chờ phải lắng nghe `shutdown_rx.changed()` và trả `{"decision":"ask"}` ngay lập tức khi server tắt.

---

## 3. Ràng buộc kỹ thuật & Dependencies

- **Dependencies mới ở root `[workspace.dependencies]` (CHỈ dùng bởi `crates/server`, căn đúng phiên bản đã có trong `Cargo.lock` để tránh trùng bản):**
  - `base64 = "0.22"` *(đã có `0.22.1` trong `Cargo.lock`)*
  - `hkdf = "0.12"` *(đã có `0.12.4`)*
  - `sha2 = "0.10"` *(đã có `0.10.9`)*
  - `rand = "0.8"` *(đã có `0.8.8`, khớp `p256 0.13`)*
  - `url = "2"` *(đã có `2.5.9`)*
  - `p256 = { version = "0.13", features = ["ecdh", "ecdsa"] }`
  - `aes-gcm = "0.10"`
  - `reqwest = { version = "0.12", default-features = false, features = ["rustls-tls", "http2"] }` *(dùng `rustls` đã có trong `Cargo.lock`, không cần OpenSSL)*
- **`crates/core/Cargo.toml` và `crates/app/Cargo.toml`:** **0 dependency mới**.
- **An toàn & 4 cổng `AGENTS.md`:** không `unwrap()`/`expect()` trong code sản phẩm; toàn bộ 4 cổng `cargo fmt`, `cargo clippy -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk` + `web` `tsc --noEmit` & `vite build` đều xanh.

---

## 4. Thiết kế chi tiết

### 4.1. `crates/core/src/hooks.rs` (0 dependency mới)

- Struct & helper thuần:
  - `HookToolCall { pub name: String, pub args: serde_json::Value }`
  - `HookEventPayload` (`#[serde(rename_all = "camelCase")]`, tất cả trường đều `#[serde(default)]` để chống gãy khi IDE thay đổi schema): `conversation_id`, `workspace_paths`, `transcript_path`, `artifact_directory_path`, `model_name`, `last_user_input`, `hook_event_name`, `cwd`, `termination_reason`, `error`, `fully_idle`, `continuation_active`, `step_idx`, `tool_call`.
  - `pub fn is_truthy_json_flag(value: Option<&serde_json::Value>) -> bool`: nhận `Bool(true)`, `Number(1)`, hoặc `String("true"|"1")` (case-insensitive).
  - `pub fn should_intercept_pre_tool_use(payload: &HookEventPayload) -> bool`: `tool.name == "ask_question"` hoặc (`tool.name == "run_command"` && `is_truthy_json_flag(tool.args.get("BypassSandbox"))`).
  - `pub fn fallback_hook_response(event: &str) -> &'static str`: `"PreToolUse"` → `{"decision":"ask"}`, `"Stop"` → `{"decision":"allow"}`, khác → `{}`.
- Hook installer opt-in (`install_antigravity_hooks(hooks_path: &Path, exe_path: &Path, port: Option<u16>)` & `uninstall_antigravity_hooks(hooks_path: &Path)`):
  - Đọc JSON hiện có (nếu file chưa tồn tại hoặc rỗng thì khởi tạo `{}`; nếu hỏng trả lỗi rõ ràng để không mất cấu hình người dùng).
  - Ghi vào `root["agent-desk"]` với `enabled: true`, `SessionStart`, `PreToolUse` (`matcher: "run_command|ask_question"`, timeout `600`), `PostToolUse` (timeout `5`), `PostInvocation` (timeout `10`), `Stop` (timeout `10`), bọc quote an toàn quanh `exe_path` (hỗ trợ đường dẫn có khoảng trắng), kèm prefix `AGENT_DESK_PORT=<port> ` nếu `port` khác `None` và khác `Some(7420)`.
  - `uninstall_antigravity_hooks`: trả `Ok(())` no-op sạch nếu `hooks.json` chưa tồn tại; nếu có thì gỡ khóa `"agent-desk"` và giữ nguyên các khóa khác.
  - Ghi atomic qua `<hooks_path>.tmp.<pid>` + `fs::rename` (tạo thư mục cha nếu cần).
- Hook CLI HTTP client (`run_hook_cli(event: &str, stdin_body: &[u8], node_url: &str, timeout: Duration) -> String`):
  - Parse `http://<host>:<port>[/prefix]` thuần bằng `std` (hỗ trợ IPv4/IPv6 `[::1]`/`localhost`), duyệt **toàn bộ danh sách `SocketAddr`** từ `to_socket_addrs()` với `TcpStream::connect_timeout` (tránh lỗi macOS phân giải `localhost` ra `[::1]` trước trong khi server bind IPv4 `0.0.0.0`), thiết lập `set_read_timeout`/`set_write_timeout`, gửi `POST /hook/<event> HTTP/1.1` với `Host`, `Content-Type: application/json`, `Content-Length`, `Connection: close`.
  - Đọc phản hồi HTTP: tách status code & headers, hỗ trợ `Transfer-Encoding: chunked` và body thường; nếu status != 200 hoặc body rỗng hoặc bất kỳ lỗi mạng/timeout nào → trả `fallback_hook_response(event)`.

### 4.2. `crates/server/src/push.rs` — Web Push VAPID (RFC 8291 + ES256)

- DTOs (`#[serde(rename_all = "camelCase")]`):
  - `VapidKeyPair { public_key: String, private_key: String }`
  - `PushSubscriptionKeys { p256dh: String, auth: String }`
  - `PushSubscription { endpoint: String, keys: PushSubscriptionKeys, #[serde(default)] user_agent: String, #[serde(default)] created_at: String }`
  - `PushPayload { title: String, body: String, tag: String, url: String, kind: String, #[serde(default)] session_id: String }` (cắt ngắn UTF-8 an toàn `title` ≤ 100 chars, `body` ≤ 240 chars, `url` mặc định `"/#/"`).
  - `PushSendReport { pub sent: usize, pub last_error: Option<String> }`
- Crypto thuần (100% unit-test được không cần mạng):
  - `generate_vapid_keypair() -> VapidKeyPair` (65B uncompressed P-256 pub + 32B raw priv, base64url no-pad).
  - `validate_subscription(sub: &PushSubscription, allow_loopback: bool) -> Result<(), String>`: kiểm tra URL scheme/host/SSRF (khi `allow_loopback == false`: bắt buộc `https`, từ chối `0.0.0.0`, loopback, private RFC1918, link-local, CGNAT `100.64.0.0/10`, IPv6 ULA `fc00::/7`, IPv6 link-local `fe80::/10`, và IPv4-mapped IPv6), giải mã `p256dh` linh hoạt cả standard base64 (`+`/`/`) lẫn base64url (`-`/`_`, có/không `=`) thành điểm P-256 hợp lệ 65B (`0x04...`), và `auth` ≥ 16B.
  - `build_vapid_auth_header(endpoint: &str, keys: &VapidKeyPair, subject: &str, now_epoch_secs: u64) -> Result<String, String>`: tạo JWT ES256 (`r || s` 64B raw) → `vapid t=<jwt>, k=<pub>`.
  - `encrypt_web_push_payload(ua_p256dh: &[u8], ua_auth: &[u8], plaintext: &[u8]) -> Result<Vec<u8>, String>`: chuẩn RFC 8291 + RFC 8188 `aes128gcm` (`salt 16B || rs 4096 (4B BE) || 65 (1B) || as_pub (65B) || ciphertext`). Viết unit test **decrypt roundtrip** xác nhận phía UA (dùng `ua_priv`) giải mã ra đúng từng byte `plaintext`!
- `PushService`:
  - Khởi tạo `PushService::new(store: Arc<SettingsStore>, subject: String, allow_loopback: bool) -> Result<Self, String>`: tải hoặc sinh mới `VapidKeyPair` trong `store` (`vapid` / `default`); cấu hình `reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(10))` để chặn SSRF qua redirect `302`.
  - `public_key(&self) -> &str`
  - `subscribe(&self, sub: PushSubscription) -> Result<(), String>` *(gọi trong `spawn_blocking`)*
  - `unsubscribe(&self, endpoint: &str) -> Result<(), String>` *(gọi trong `spawn_blocking`)*
  - `set_client_visibility(&self, endpoint: &str, visible: bool)` (map `visible_until`, TTL 8s, tự dọn khi > 64 mục).
  - `send_all(&self, payload: PushPayload, ignore_visibility: bool) -> PushSendReport` (async đọc `list_bucket("push_sub")` trong `spawn_blocking`, gửi header `TTL: 86400`, `Urgency: high`, `Content-Encoding: aes128gcm`, `Content-Type: application/octet-stream`, `Authorization: vapid ...`; tự xóa subscription trong `spawn_blocking` khi nhận `404` hoặc `410`).

### 4.3. `crates/server/src/hook_bridge.rs` — Hook HTTP Bridge

- `HookDecision { pub allow: bool }`
- `HookBridge`:
  - `pending: Mutex<HashMap<String, HookPendingEntry>>` (mỗi entry giữ `info: PendingPermissionInfo` + `tx: oneshot::Sender<HookDecision>`).
  - `next_id: AtomicU64` sinh ID `hook-perm-<n>`.
  - `remote_intercept: AtomicBool` + `decision_timeout: Duration` (mặc định `580s`, có constructor cấu hình timeout ngắn trong test!).
  - `is_remote_intercept(&self) -> bool`, `set_remote_intercept(&self, enabled: bool, store: Option<&SettingsStore>) -> Result<bool, String>`.
  - `register_permission(&self, info: PendingPermissionInfo) -> (PendingPermissionInfo, oneshot::Receiver<HookDecision>)`
  - `decide(&self, perm_id: &str, allow: bool) -> Option<PendingPermissionInfo>`: lấy entry, gửi `HookDecision { allow }` qua `oneshot`, trả về `info` để caller xóa khỏi `ServerLiveState` và broadcast `PermissionResolved`.
  - `cancel_pending(&self, perm_id: &str) -> Option<PendingPermissionInfo>`: gọi từ RAII `Drop` guard khi timeout, ngắt kết nối client, hoặc server shutdown.
- **Route `POST /hook/{event}` trong `routes.rs`:**
  - Dùng `Option<ConnectInfo<SocketAddr>>` từ `into_make_service_with_connect_info::<SocketAddr>()` trong `axum::serve(...)`: nếu `None` hoặc địa chỉ không phải loopback (`!is_loopback_ip(addr.ip())`, hỗ trợ cả IPv4 `127.0.0.1`, IPv6 `::1`, và IPv4-mapped `::ffff:127.0.0.1`) → fail-closed `403 Forbidden` JSON `{"error": "hook endpoint is loopback-only"}`!
  - Gắn `.fallback(static_ui::serve_static_asset)` trên route `/hook/{event}` để mọi method khác `POST` (như `GET /hook/unknown`) vẫn trả `404 JSON` sạch.
  - Với `PreToolUse`:
    1. Kiểm tra `should_intercept_pre_tool_use(&payload)`; nếu `false` → `200 {"decision":"allow"}`.
    2. Kiểm tra `conversation_id` không rỗng; kiểm tra `is_acp = live.streaming_turns.contains_key(&session_id)` và `is_ask = tool_name == "ask_question"`; nếu `(!is_acp && !hook_bridge.is_remote_intercept()) || (is_acp && !is_ask)` → `200 {"decision":"ask"}`.
    3. Đăng ký `PendingPermissionInfo` vào `HookBridge` + chèn vào `ServerLiveState::pending_permissions` + broadcast `WsServerMessage::AcpEvent { event: AcpEvent::PermissionRequested(info) }` + bắn Web Push (`warn`), khởi tạo **`PendingHookGuard`** (RAII `Drop` tự gọi `cancel_pending` + xóa khỏi `ServerLiveState` + broadcast `PermissionResolved` nếu future bị drop do client ngắt kết nối / timeout / shutdown!).
    4. `tokio::select!`:
       - `Ok(decision) = decision_rx`: trả `{"decision":"allow","reason":"Approved via Agent Desk"}` hoặc `{"decision":"deny","reason":"Denied via Agent Desk"}`.
       - `_ = tokio::time::sleep(timeout)` hoặc `shutdown_rx.changed()`: trả `200 {"decision":"ask"}` (RAII `PendingHookGuard` tự dọn sạch khi ra khỏi scope!).
  - `PostToolUse` / `PostInvocation` / `SessionStart` → `200 {}`.
  - `Stop` → `200 {"decision":"allow"}`.

### 4.4. Cập nhật `routes.rs`, `runtime.rs`, `web/` & `crates/app/src/main.rs`

- **`runtime.rs`:**
  - Giữ nguyên chữ ký public `start_embedded_server` và `start_embedded_server_on_ephemeral_port`; bên trong `start_inner`, truyền `allow_loopback_push = allow_ephemeral_port` để test tích hợp loopback chạy mock push gateway mượt mà mà không mở lỗ hổng SSRF ở production!
  - Dùng `router.into_make_service_with_connect_info::<SocketAddr>()` trong `axum::serve`.
  - Khởi tạo `PushService` (từ `settings_store` nếu có) và `HookBridge` (khôi phục `remote_intercept` từ `settings_store`, mặc định `false`).
  - Bridge thread `agent-desk-acp-bridge`: khi nhận `AcpEvent::PermissionRequested` hoặc `AcpEvent::TurnCompleted { cancelled: false, .. }`, gửi tín hiệu nhẹ qua `tokio::sync::mpsc::UnboundedSender<PushPayload>` sang background push worker trong Tokio runtime `agent-desk-http`; push worker dùng `tokio::select!` với `shutdown_rx.changed()` để hủy ngay mọi request push đang bay khi `EmbeddedServerHandle::shutdown()` chạy (tuyệt đối không chờ 10s!).
- **`web/`:**
  - Cập nhật `types.ts`, `api.ts`, `App.tsx`, `SettingsSheet.tsx`:
    - Hỗ trợ `remoteIntercept`, `pushSupported`, `WsServerMessage::RemoteInterceptChanged`, Push Subscribe / Unsubscribe / Test + báo cáo `presence` (`visibilitychange` + heartbeat 6s + headers `X-App-Visible` / `X-Push-Endpoint` trong `getState`).
    - Giữ lại quyền `hook-perm-*` khi nhận `AcpEvent::ProcessExited`; khi nhận `permissionRequested` cho `sessionId` chưa có trong `sessions`, tự gọi `void loadState()` để phiên IDE hiện lên ngay trong Inbox.
    - Thêm công tắc **Chặn duyệt từ xa (Remote Intercept)** trong `SettingsSheet.tsx`.
    - Gắn `key={activeSession.id}` trên `<SessionDetail />` để deep-link từ thông báo đẩy chuyển phiên sạch sẽ.
  - Rebuild `web/dist/` (`tsc --noEmit` + `vite build`).
- **`crates/app/src/main.rs`:**
  - Hàm thuần `parse_cli_command(args: &[String]) -> CliCommand` (unit-tested!) chạy ngay đầu `main()` trước `Application::new()` (bỏ qua cờ LaunchServices macOS `-psn_*` về `CliCommand::Gui`!):
    - `CliCommand::Gui` (mặc định khi không truyền subcommand hoặc chỉ có `-psn_*`)
    - `CliCommand::Hook { event: String }` (`agent-desk hook [Event]`)
    - `CliCommand::InstallHooks { port: Option<u16> }` (`agent-desk install-hooks [--port <PORT>]`)
    - `CliCommand::UninstallHooks` (`agent-desk uninstall-hooks`)
    - `CliCommand::Help` (`--help` / `-h`)

---

## 5. Phần để ngỏ cho người triển khai (Left to the Builder)

- Cách sinh test mock push gateway trong integration test `crates/server/tests/http_ws_api.rs` (dùng 1 Axum listener loopback `127.0.0.1:0` giả lập Web Push gateway nhận `POST /push/ok` → `201 Created` và `POST /push/gone` → `410 Gone`, xác minh header `Authorization: vapid ...`, `Content-Encoding: aes128gcm`, giải mã payload AES-128-GCM khớp 100%, và kiểm chứng subscription `410 Gone` bị tự động xóa khỏi `SettingsStore`!).
- Cách trình bày ngắn gọn mục Web Push & Remote Intercept trong `web/src/components/SettingsSheet.tsx` đồng bộ với phong cách mobile dark theme sẵn có.
