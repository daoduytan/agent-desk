# Kế hoạch triển khai Nhịp 3B-1 — Mobile-First PWA (`web/` nhúng tĩnh), Link LAN/Tailscale & Keep-Awake macOS

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Hoàn thiện trải nghiệm dùng `agent-desk` trực tiếp trên điện thoại bằng giao diện Mobile-First PWA trong `web/` (kế thừa bộ icon & phong cách mobile của `../agent-manager/web`, tinh gọn chỉ giữ phần mobile), nhúng tĩnh `web/dist/` vào `crates/server` bằng `rust-embed`, phát hiện link truy cập LAN/Tailscale/Bonjour, và bật/tắt **Keep-Awake macOS** đồng bộ 2 chiều giữa Desktop GPUI và Mobile PWA (lưu bền vào `~/.agent-desk/state.db`, giữ `~/.agent-manager/hub.db` 100% read-only).

**Architecture:**
- `crates/core` (0 dependency mới): thêm `settings_store.rs` (`~/.agent-desk/state.db`), `keepawake.rs` (`KeepAwakeManager` + `CaffeinateInhibitor` với khóa giao dịch `set_enabled_persisted`), và `network.rs` (`AccessEndpoint`, parser thuần + `discover_access_endpoints` chạy có timeout không deadlock pipe).
- `web/` (dựng & build ra `web/dist/` TRƯỚC khi compile `crates/server/src/static_ui.rs` để thỏa proc-macro `rust-embed`): Vite + React 19 + TypeScript + CSS thuần Mobile-First kế thừa tài nguyên `public/` & token giao diện tối từ `../agent-manager/web`.
- `crates/server` (chỉ thêm `rust-embed = "8"` + `mime_guess = "2"` ở `[workspace.dependencies]` và `crates/server`): thêm `static_ui.rs` phục vụ `web/dist/` với SPA fallback an toàn; mở rộng `live.rs`, `routes.rs`, `runtime.rs` cho `keepAwake`, `accessUrls`, `POST /api/settings/keep-awake`, `POST /api/auth/logout`, và kênh `std::sync::mpsc::Receiver<ServerUiEvent>` đẩy sự kiện về GPUI không cần `tokio` ở `crates/app`.
- `crates/app`: khởi tạo `SettingsStore` + `KeepAwakeManager` trong `main.rs`, tắt sạch theo thứ tự `server → keep_awake → acp`, pump `ServerUiEvent` trong `view.rs`, và nâng cấp chân sidebar Cột 1 với link ưu tiên + nút Copy + danh sách link + công tắc Keep-Awake đồng bộ 2 chiều.

**Tech Stack:** Rust 2024, GPUI `0.2.2`, `rusqlite 0.32`, `tokio 1`, `axum 0.8`, `rust-embed 8`, `mime_guess 2`, Vite 6, React 19, TypeScript 5.

**Spec tham chiếu:** [2026-12-14-stage3b1-mobile-pwa-access-urls-and-keep-awake-design.md](../specs/2026-12-14-stage3b1-mobile-pwa-access-urls-and-keep-awake-design.md)

**Lưu ý lệnh Cargo trên macOS:** Nếu `xcode-select` đang trỏ vào `CommandLineTools`, luôn thêm `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` trước các lệnh `cargo` biên dịch `gpui` (KHÔNG hardcode vào `.cargo/config.toml`).

---

## Tổng quan 4 Task (theo đúng thứ tự phụ thuộc biên dịch)

1. **Task 1 (`crates/core`):** `settings_store.rs`, `keepawake.rs`, `network.rs` + unit tests đầy đủ (0 dependency mới).
2. **Task 2 (`web/` & `.gitignore`):** Dựng Mobile-First PWA trong `web/` (copy `public/` assets & kế thừa mobile theme từ `../agent-manager/web`), kiểm chứng `npx tsc --noEmit` và `npm run build` tạo `web/dist/`.
3. **Task 3 (`Cargo.toml`, `crates/server`):** Thêm `rust-embed` + `mime_guess`, triển khai `static_ui.rs`, mở rộng `live.rs`/`routes.rs`/`runtime.rs` (`KeepAwakeChanged`, `ServerUiEvent`, `POST /api/settings/keep-awake`, `POST /api/auth/logout`, `accessUrls`), cập nhật & mở rộng integration tests loopback.
4. **Task 4 (`crates/app`):** Tích hợp `SettingsStore`, `KeepAwakeManager`, `ServerUiEvent` pump, và chân sidebar Cột 1 (Copy link + danh sách link + toggle Keep-Awake 2 chiều), chạy đủ 4 cổng `AGENTS.md`.

---

### Task 1: `crates/core` — `SettingsStore`, `KeepAwakeManager` & `network.rs`

**Files:**
- Create: `crates/core/src/settings_store.rs`
- Create: `crates/core/src/keepawake.rs`
- Create: `crates/core/src/network.rs`
- Modify: `crates/core/src/lib.rs` (declare 3 new modules)

**Yêu cầu kỹ thuật bắt buộc:**
- **0 dependency mới** trong `crates/core/Cargo.toml` (dùng `std`, `rusqlite`, `serde`, `serde_json` đã có).
- **`crates/core/src/settings_store.rs`:**
  - `pub const DEFAULT_STATE_DIR_NAME: &str = ".agent-desk";`
  - `pub const DEFAULT_STATE_DB_NAME: &str = "state.db";`
  - `pub fn default_state_db_path(home_dir: &Path) -> PathBuf`
  - `pub struct SettingsStore { conn: Mutex<Connection> }`:
    - `open(db_path: PathBuf) -> Result<Self, CoreError>`: chỉ gọi `create_dir_all(parent)` khi `parent` khác `""`; mở `Connection::open(&db_path)`, bật `PRAGMA journal_mode = WAL; PRAGMA busy_timeout = 2000;`, tạo bảng `kv_records(bucket TEXT NOT NULL, id TEXT NOT NULL, payload TEXT NOT NULL, updated_at TEXT NOT NULL, PRIMARY KEY (bucket, id))`.
    - `get_kv(&self, bucket: &str, id: &str) -> Result<Option<String>, CoreError>`
    - `set_kv(&self, bucket: &str, id: &str, payload: &str) -> Result<(), CoreError>` (upsert với timestamp RFC3339/epoch)
    - `delete_kv(&self, bucket: &str, id: &str) -> Result<(), CoreError>`
    - `list_bucket(&self, bucket: &str) -> Result<Vec<(String, String)>, CoreError>` (sắp xếp theo `id`)
    - `get_keep_awake(&self) -> Result<bool, CoreError>` (mặc định `false` nếu chưa có)
    - `set_keep_awake(&self, enabled: bool) -> Result<(), CoreError>`
- **`crates/core/src/keepawake.rs`:**
  - `pub trait SleepInhibitor: Send + Sync`: `is_supported(&self) -> bool`, `acquire(&self) -> Result<(), String>`, `release(&self) -> Result<(), String>`.
  - `pub struct CaffeinateInhibitor`: chạy `/usr/bin/caffeinate -d -i -m -s -w <pid>` trên `#[cfg(target_os = "macos")]` với `stdin/stdout/stderr(Stdio::null())`, kiểm tra child còn sống bằng `try_wait()` trước khi spawn lại, `release()` gọi `kill()` + `wait()`, `Drop` gọi `let _ = self.release();`. Non-macOS trả `is_supported() == false`.
  - `pub struct KeepAwakeManager`:
    - `new_default() -> Self`, `with_inhibitor(inhibitor: Arc<dyn SleepInhibitor>) -> Self`.
    - `is_supported(&self) -> bool`, `is_enabled(&self) -> bool`.
    - `set_enabled(&self, enabled: bool) -> Result<bool, String>` (ủy quyền `set_enabled_persisted(enabled, None)`).
    - `set_enabled_persisted(&self, enabled: bool, store: Option<&SettingsStore>) -> Result<bool, String>`: giữ 1 `Mutex<bool>` duy nhất xuyên suốt toàn bộ giao dịch:
      1. Nếu `enabled == *guard` và `store.is_none()` → trả `Ok(enabled)` nhanh (vẫn đảm bảo ghi `store` nếu `store.is_some()`).
      2. Nếu chuyển trạng thái: gọi `inhibitor.acquire()` (hoặc `release()`).
      3. Nếu có `store`: gọi `store.set_keep_awake(enabled)`; nếu lỗi thì rollback gọi lại `inhibitor.release()` / `acquire()` tương ứng trạng thái cũ và trả `Err(...)`!
      4. Cập nhật `*guard = enabled` và trả `Ok(enabled)`.
    - `shutdown(&self)`: gọi `let _ = self.set_enabled(false);`.
- **`crates/core/src/network.rs`:**
  - `AccessUrlKind` (`Tailscale`, `Lan`, `Bonjour`, `Local`, `Serialize`, `camelCase`) & `AccessEndpoint { kind, label, url }` (`Serialize`, `camelCase`).
  - Các hàm thuần:
    - `pub fn is_tailscale_cgnat(ip: Ipv4Addr) -> bool` (`octets[0] == 100 && (octets[1] & 0b1100_0000) == 64`)
    - `pub fn parse_tailscale_ipv4(output: &str) -> Option<String>`
    - `pub fn parse_bonjour_hostname(output: &str) -> Option<String>` (cắt `.local` không phân biệt hoa thường, từ chối chuỗi rỗng/khoảng trắng/ký tự lạ)
    - `pub fn parse_ifconfig_ipv4_addrs(output: &str) -> Vec<Ipv4Addr>` (khớp dòng bắt đầu `inet ` bỏ `inet6`, parse token kế tiếp kể cả `utun` có `-->`)
    - `pub fn select_lan_ipv4(candidates: &[Ipv4Addr]) -> Option<Ipv4Addr>` (bỏ loopback `127/8`, link-local `169.254/16`, unspecified/multicast/broadcast, CGNAT `100.64/10`; ưu tiên `192.168/16` > `10/8` > `172.16-31/12` > địa chỉ còn lại)
    - `pub fn build_access_endpoints(port: u16, tailscale_ip: Option<&str>, bonjour_host: Option<&str>, lan_ip: Option<Ipv4Addr>) -> Vec<AccessEndpoint>` (thứ tự `Tailscale -> Lan -> Bonjour -> Local`, không trùng URL).
  - `pub fn discover_access_endpoints(port: u16) -> Vec<AccessEndpoint>`:
    - `run_command_with_timeout(program, args, Duration::from_millis(1500))`: gán `stderr(Stdio::null())`, drain `child.stdout.take()` trên thread phụ để tuyệt đối không deadlock buffer pipe 64KB, poll `try_wait`, `kill()` + `wait()` nếu quá hạn.

**TDD Steps:**
- [ ] **RED:** Viết unit tests trong cả 3 file (`settings_store`: open/create dir/CRUD KV/keep_awake persist across reopen; `keepawake`: fake inhibitor acquire/release/idempotent/error rollback when store fails; `network`: `is_tailscale_cgnat`, `parse_tailscale_ipv4`, `parse_bonjour_hostname`, `parse_ifconfig_ipv4_addrs`, `select_lan_ipv4`, `build_access_endpoints`). Chạy `cargo test -p agent-desk-core` xác nhận fail.
- [ ] **GREEN:** Triển khai `settings_store.rs`, `keepawake.rs`, `network.rs`, và khai báo trong `crates/core/src/lib.rs`.
- [ ] **REFACTOR & VERIFY:**
  - `cargo fmt --all -- --check`
  - `cargo clippy -p agent-desk-core --all-targets -- -D warnings`
  - `cargo test -p agent-desk-core`
  - Commit: `feat(core): add SettingsStore, KeepAwakeManager, and network URL discovery`.

---

### Task 2: `web/` — Mobile-First PWA (kế thừa tài nguyên & giao diện mobile từ `../agent-manager/web`)

**Files:**
- Modify: `.gitignore` (thêm `/web/node_modules`)
- Create: `web/package.json`, `web/package-lock.json`, `web/tsconfig.json`, `web/vite.config.ts`, `web/index.html`
- Create/Copy: `web/public/{manifest.json, sw.js, favicon.svg, apple-touch-icon.png, icon-192.png, icon-512.png, icon-maskable-512.png, agent-logo/antigravity-color.webp}`
- Create: `web/src/{main.tsx, App.tsx, api.ts, types.ts, styles.css}`
- Create: `web/src/components/{PinGate.tsx, SessionInbox.tsx, SessionDetail.tsx, DiffPanel.tsx, NewSessionSheet.tsx, SettingsSheet.tsx}`
- Generated (committed): `web/dist/*` (tạo bằng `npm run build` để `rust-embed` biên dịch sạch mọi lúc)

**Yêu cầu kỹ thuật bắt buộc:**
- **Đọc tham chiếu (KHÔNG chỉnh sửa `../agent-manager`):**
  - Copy file tĩnh icon từ `../agent-manager/web/public/` (`apple-touch-icon.png`, `favicon.svg`, `icon-192.png`, `icon-512.png`, `icon-maskable-512.png`, `agent-logo/antigravity-color.webp`).
  - Dựng `web/public/manifest.json` (`name: "Agent Desk"`, `short_name: "AgentDesk"`, `display: "standalone"`, `background_color: "#0e1015"`, `theme_color: "#0e1015"`, đủ 3 icon) và `web/public/sw.js` (dựa trên bản Go: bypass `/sw.js`, `/api`, `/ws`, `/hook`, network-first cho navigation fallback `/`, sẵn khung `push` & `notificationclick` cho Nhịp 3B-2).
  - Kế thừa bảng màu tối `#0e1015` / `#14171f` / `#1c202b` / `#27272a`, font `Geist` / `JetBrains Mono` / `system-ui`, và ngôn ngữ thẻ/badge/permission/diff của `../agent-manager/web/src/styles.css`, nhưng **100% Mobile-First 1 cột** (`max-width: 680px; margin: 0 auto`, `height: 100dvh`, `env(safe-area-inset-*)`, nút chạm ≥ `44px`).
- **Khớp 100% JSON DTO từ `crates/core` & `crates/server` (đã đối chiếu Builder Check):**
  - `Session`: `id`, `title`, `projectName`, `workspacePath`, `agentType`, `status` (`"running" | "waiting_permission" | "idle" | "error"`), `lifecycleState` (`"active" | "on_hold" | "complete" | "dropped"`), `updatedAt`, `pinnedAt`, `lastCompletedAt`, `isMultiAgent`, `labels`.
  - `Project`: `name`, `workspacePath`, `createdAt`, `sessionCount` (kiểm tra chính xác `crates/core/src/models.rs` khi viết `types.ts`!).
  - `ChatMessage`: `stepIndex`, `role`, `content`, `thinking`, `toolCalls`, `attachments`, `createdAt`.
  - `PendingPermissionInfo`: `id`, `sessionId`, `toolName`, `command`, `summary`, `argsJson`, `createdAt`.
  - `ServerStreamingTurn`: `sessionId`, `userPrompt`, `assistantText`, `thoughtText`, `startedAt`.
  - `SessionDiffSummary` & `DiffFileSummary`: `hasTaskFilter`, `touchedByTask`, `files`, `source`, `committedRange`; `DiffLine`: `type` (`"context" | "add" | "del"`), `oldLine`, `newLine`, `content`.
  - `WsServerMessage`: `type: "hello" | "acpEvent" | "keepAwakeChanged" | "resync"`; trong `acpEvent`, `event` có `kind` (`"sessionCreated" | "sessionCreateFailed" | "turnStarted" | "update" | "permissionRequested" | "permissionResolved" | "turnCompleted" | "modelsDiscovered" | "processExited"`) và `data`.
- **Luồng tương tác đầy đủ trên điện thoại:**
  - `PinGate`: kiểm tra `GET /api/health` + `GET /api/state` (nếu có `?token=` trên URL thì tự gửi `POST /api/auth/verify` rồi xóa khỏi URL bằng `history.replaceState`); khi `401` hiển thị màn hình nhập PIN rõ ràng.
  - `SessionInbox`: header `Agent Desk` + chấm WS (`Đã kết nối` / `Đang kết nối lại` / `Mất kết nối`) + nút `+` (tạo phiên mới) + nút `⚙️` (Cài đặt); ô tìm kiếm; chip lọc trạng thái (`Tất cả` / `Cần duyệt` / `Đang chạy`) + chip lọc Project; danh sách thẻ phiên có badge đếm quyền chờ duyệt.
  - `SessionDetail`: header `←` + tiêu đề phiên + tab `Chat | Diff`; tab `Chat` tải `GET /api/sessions/{id}/messages`, có nút tải thêm (`beforeStep`), thu gọn/mở rộng Thinking & Tool Calls, bong bóng Streaming live từ WS, **PermissionCard** (`Cho phép` / `Từ chối`), bottom **Composer** có bottom sheet chọn **Model**, bottom sheet chèn **Skill `/`**, gửi prompt (`POST /api/sessions/{id}/prompt`) / dừng turn (`POST /api/sessions/{id}/stop`); tab `Diff` lọc `Phiên này | Toàn repo` và bấm file để mở diff hunk (`GET /api/sessions/{id}/diff/file?path=...`).
  - `NewSessionSheet`: chọn Project/Workspace từ `projects` (hoặc nhập đường dẫn), chọn Model tùy chọn, nhập prompt và gửi `POST /api/sessions` (tự chuyển vào phiên mới ngay khi nhận WS `sessionCreated`).
  - `SettingsSheet`: công tắc **Keep-Awake** (`POST /api/settings/keep-awake`), danh sách `accessUrls` với nút Copy, phiên bản app, nút **Đăng xuất PIN** (`POST /api/auth/logout`, chỉ hiện khi `authRequired`).
- **Xác minh frontend:**
  - Chạy `npm install`, `npx tsc --noEmit`, `npm run build` trong `web/`.
  - Kiểm tra `web/dist/index.html`, `web/dist/manifest.json`, `web/dist/sw.js`, `web/dist/assets/*` tồn tại và gọn sạch; `web/node_modules` đã bị `.gitignore` bỏ qua.
  - Commit: `feat(web): add mobile-first PWA reusing agent-manager visual assets`.

---

### Task 3: `crates/server` — Nhúng `web/dist/` (`rust-embed`), Keep-Awake API, `ServerUiEvent` & Integration Tests

**Files:**
- Modify: `Cargo.toml` (thêm `rust-embed = "8"`, `mime_guess = "2"` vào `[workspace.dependencies]`)
- Modify: `crates/server/Cargo.toml` (thêm `rust-embed.workspace = true`, `mime_guess.workspace = true`)
- Create: `crates/server/src/static_ui.rs`
- Modify: `crates/server/src/lib.rs`, `crates/server/src/live.rs`, `crates/server/src/routes.rs`, `crates/server/src/runtime.rs`
- Modify: `crates/server/tests/http_ws_api.rs`
- Modify: `crates/app/src/main.rs` *(tạm cập nhật callsite `start_embedded_server` tối thiểu nếu cần giữ workspace compile xanh giữa Task 3 và Task 4 — hoặc dùng default/builder gọn! Khuyến nghị: thêm `ServerDeps` hoặc cập nhật callsite `main.rs` tối thiểu để `cargo test --workspace` luôn xanh ngay sau Task 3!)*

**Yêu cầu kỹ thuật bắt buộc:**
- **`crates/server/src/static_ui.rs`:**
  - `#[derive(RustEmbed)] #[folder = "../../web/dist"] struct MobilePwaAssets;`
  - `pub async fn serve_static_asset(uri: Uri) -> Response`:
    - Chặn segment `/api`, `/ws`, `/hook` (`path == "api" || path.starts_with("api/") || ...`) → `404` JSON `{"error": "not found"}`.
    - Chặn `..` và `\0` → `404`.
    - `assets/*` → `Cache-Control: public, max-age=31536000, immutable`; `index.html`, `manifest.json`, `sw.js`, khác → `Cache-Control: no-cache`.
    - SPA fallback về `index.html` khi không phải đuôi file tĩnh (xử lý `None` an toàn không panic).
- **`crates/server/src/live.rs`:**
  - `WsServerMessage::Hello` thêm `keep_awake: bool`.
  - Thêm `WsServerMessage::KeepAwakeChanged { keep_awake: bool }`.
  - Cập nhật `hello_message(&self, app_info: &AppInfo, keep_awake: bool)` và unit test `live::tests`.
- **`crates/server/src/routes.rs` & `runtime.rs`:**
  - Định nghĩa `pub enum ServerUiEvent { KeepAwakeChanged(bool), AccessUrlsUpdated(Vec<AccessEndpoint>) }`.
  - `AppServerState` thêm `keep_awake: Arc<KeepAwakeManager>`, `settings_store: Option<Arc<SettingsStore>>`, `access_urls: Arc<RwLock<Vec<AccessEndpoint>>>`, `ui_event_tx: Arc<Mutex<Vec<std::sync::mpsc::Sender<ServerUiEvent>>>>`.
  - `POST /api/auth/logout` (public router): trả `200 { "ok": true }` kèm `Set-Cookie: agent_desk_token=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0`.
  - `GET /api/state` thêm `keepAwake: bool` và `accessUrls: Vec<AccessEndpoint>`.
  - `POST /api/settings/keep-awake` (protected): nhận `{ "enabled": bool }`, chạy `keep_awake.set_enabled_persisted(enabled, settings_store.as_deref())` trong `spawn_blocking`, gửi `WsServerMessage::KeepAwakeChanged { keep_awake: enabled }` vào `ws_tx` VÀ `ServerUiEvent::KeepAwakeChanged(enabled)` tới mọi subscriber `ui_event_tx`, trả `200 { "keepAwake": enabled }` (500 nếu lỗi).
  - Trong `handle_ws_socket`: subscribe `ws_tx` + đọc `live` + đọc `keep_awake.is_enabled()` nhất quán để không bỏ lỡ `KeepAwakeChanged`.
  - `build_router`: dùng `.fallback(static_ui::serve_static_asset)` thay cho `get_root_html`.
  - `EmbeddedServerHandle`:
    - `start_embedded_server(..., keep_awake: Arc<KeepAwakeManager>, settings_store: Option<Arc<SettingsStore>>)` và `start_embedded_server_on_ephemeral_port(...)`.
    - Spawn thread nền ngắn `agent-desk-net-discover` gọi `discover_access_endpoints(actual_addr.port())` (chỉ chạy cho `start_embedded_server` hoặc luôn chạy và cập nhật `access_urls` + phát `ServerUiEvent::AccessUrlsUpdated`).
    - Expose `subscribe_ui_events(&self) -> std::sync::mpsc::Receiver<ServerUiEvent>`, `access_urls(&self) -> Vec<AccessEndpoint>`, `broadcast_keep_awake(&self, enabled: bool)` (gửi vào `ws_tx`).
    - Trong `shutdown()`: xóa sạch `ui_event_tx` để GPUI pump thoát tự nhiên.

**TDD Steps:**
- [ ] **RED:** Cập nhật & bổ sung tests trong `crates/server/src/static_ui.rs` và `crates/server/tests/http_ws_api.rs` (dùng `FakeSleepInhibitor` trong integration tests để không spawn `caffeinate` thật):
  - `GET /` trả `200`, `Content-Type: text/html`, `Cache-Control: no-cache`, có `<div id="root">`.
  - `GET /manifest.json` và `GET /sw.js` trả `200` đúng `Content-Type` và `no-cache`.
  - `GET /sessions/abc` SPA fallback về `index.html`, còn `GET /api/nonexistent` và `GET /hook/unknown` trả `404` JSON (KHÔNG trả HTML!).
  - `POST /api/settings/keep-awake` bật/tắt thành công, lưu vào `SettingsStore` tạm, phản ánh trong `GET /api/state`, phát `keepAwakeChanged` qua `/ws` và `ServerUiEvent::KeepAwakeChanged` ra kênh UI.
  - `POST /api/auth/logout` xóa cookie `agent_desk_token` (`Max-Age=0`).
- [ ] **GREEN:** Thêm `rust-embed` + `mime_guess`, triển khai `static_ui.rs`, cập nhật `live.rs`/`routes.rs`/`runtime.rs`/`lib.rs` (và callsite `crates/app/src/main.rs` tối thiểu để workspace xanh).
- [ ] **REFACTOR & VERIFY:**
  - `cargo fmt --all -- --check`
  - `cargo clippy -p agent-desk-server --all-targets -- -D warnings`
  - `cargo test -p agent-desk-server`
  - Commit: `feat(server): embed mobile PWA via rust-embed and add Keep-Awake API & UI events`.

---

### Task 4: `crates/app` — Desktop Keep-Awake, Link Truy cập Điện thoại & 4 Cổng Kiểm Tra

**Files:**
- Modify: `crates/app/src/main.rs`
- Modify: `crates/app/src/view.rs`

**Yêu cầu kỹ thuật bắt buộc:**
- **0 dependency mới** trong `crates/app/Cargo.toml` (không `tokio`, không `rust-embed`).
- **`crates/app/src/main.rs`:**
  - Mở `SettingsStore::open(default_state_db_path(&home_dir))` (non-fatal nếu lỗi).
  - Tạo `keep_awake = Arc::new(KeepAwakeManager::new_default())`; nếu `settings_store` đọc `get_keep_awake()` là `Ok(true)` thì gọi `let _ = keep_awake.set_enabled(true);`.
  - Khởi chạy `start_embedded_server(..., Arc::clone(&keep_awake), settings_store.clone())`.
  - Truyền `server_handle.clone()`, `server_status`, `Arc::clone(&keep_awake)`, `settings_store` vào `AgentDeskView::new(...)`.
  - Trong `cx.on_app_quit`: `if let Some(handle) = &server_handle { handle.shutdown(); }` → `keep_awake.shutdown()` → `acp.shutdown()`.
- **`crates/app/src/view.rs`:**
  - Lưu `server_handle: Option<Arc<EmbeddedServerHandle>>`, `keep_awake: Arc<KeepAwakeManager>`, `settings_store: Option<Arc<SettingsStore>>`, `access_urls: Vec<AccessEndpoint>`, `keep_awake_enabled: bool`, `keep_awake_pending: bool`, `show_access_urls: bool`, `copied_url: Option<String>`.
  - Spawn `_server_ui_pump_task` đọc `server_handle.subscribe_ui_events()` trên `cx.background_executor()` (giống `_acp_pump_task`): cập nhật `keep_awake_enabled` khi nhận `ServerUiEvent::KeepAwakeChanged(v)` và `access_urls` khi nhận `ServerUiEvent::AccessUrlsUpdated(urls)` rồi gọi `cx.notify()`.
  - Tách hàm thuần `server_footer_model(status: &ServerRuntimeStatus, access_urls: &[AccessEndpoint], keep_awake_enabled: bool)` (và giữ tương thích với test `server_status_badge_model` hiện có):
    - Chọn URL ưu tiên hiển thị theo thứ tự `Tailscale -> Lan -> Bonjour -> Local` (fallback về `status.local_url`).
    - Nhãn gọn nút Keep-Awake (`"Giữ thức: Bật"` / `"Giữ thức: Tắt"`).
  - Nâng cấp `render_sidebar_server_status`:
    - Dòng 1: chấm trạng thái + URL ưu tiên (truncate) + nút **Copy** 1 chạm (`cx.write_to_clipboard(ClipboardItem::new_string(url))`) + badge `PIN`/`Mở`/`Lỗi`.
    - Dòng 2: nút toggle **Giữ thức** (chạy `keep_awake.set_enabled_persisted(next, store.as_deref())` trên `cx.background_executor()`, chặn nhấn đúp qua `keep_awake_pending`, báo lỗi lên `load_error` nếu thất bại, gọi `server_handle.broadcast_keep_awake(next)` khi thành công) + nút bung/thu danh sách tất cả link truy cập (`show_access_urls`, mỗi dòng có nhãn `Tailscale`/`LAN`/`Bonjour`/`Local` + nút Copy).

**TDD Steps:**
- [ ] **RED:** Thêm unit tests thuần trong `crates/app/src/view.rs` cho `server_footer_model` (ưu tiên Tailscale > LAN > Bonjour > Local, fallback về `local_url`, trạng thái `keep_awake_enabled` bật/tắt, trạng thái `Failed`). Chạy `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app` xác nhận fail.
- [ ] **GREEN:** Triển khai `crates/app/src/main.rs` và `crates/app/src/view.rs`.
- [ ] **REFACTOR & FULL 4-GATE VERIFICATION (`AGENTS.md`):**
  - Chạy đủ 4 cổng kiểm tra bắt buộc:
    ```bash
    DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
    DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings
    DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace
    DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo build --bin agent-desk
    ```
  - Kiểm tra lại `web/` (`npx tsc --noEmit` & `npm run build`), `crates/core/Cargo.toml` (0 dep mới), `crates/app/Cargo.toml` (0 dep mới), `../agent-manager` không bị sửa.
  - Commit: `feat(app): integrate Keep-Awake toggle, phone access URLs, and 2-way UI sync`.
