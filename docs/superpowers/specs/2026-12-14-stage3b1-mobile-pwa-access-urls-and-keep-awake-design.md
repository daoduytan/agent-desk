# Thiết kế Nhịp 3B-1 — Mobile-First PWA (`web/` nhúng tĩnh), Link LAN/Tailscale & Keep-Awake macOS

- **Ngày:** 2026-12-14
- **Repo đích:** `agent-desk-with-rust`
- **Dự án tham chiếu:** `../agent-manager/cmd/agent-manager/main.go`, `../agent-manager/internal/node/keepawake.go`, `../agent-manager/internal/hub/server.go`, `../agent-manager/web/public/{manifest.json,sw.js}`
- **Phạm vi:** Nhịp **3B-1** trong Chặng 3 (**`3B-1 Mobile-First PWA + nhúng tĩnh web/dist/ + Link LAN/Tailscale/Bonjour + Keep-Awake macOS`** → `3B-2 Web Push VAPID + Hook HTTP Bridge /hook/* + CLI hook/install-hooks`).

---

## 1. Mục tiêu & Lý do (Intent & Why)

Sau Nhịp 3A, `agent-desk` đã có máy chủ HTTP/WebSocket nhúng (`crates/server`) dùng chung `Arc<AcpManager>` với cửa sổ macOS GPUI. Tuy nhiên khi truy cập từ điện thoại chỉ thấy trang HTML placeholder ở `/`, chưa biết địa chỉ LAN/Tailscale để mở nhanh, và máy Mac có thể tự ngủ làm đứt kết nối khi khóa màn hình.

Nhịp **3B-1** giải quyết trọn vẹn trải nghiệm **dùng ngay trên điện thoại**:
- **Giao diện Mobile-First PWA chuyên biệt cho điện thoại (`web/`):** vì máy Mac đã có app desktop GPUI native, `web/` được thiết kế 100% cho màn hình điện thoại (1 cột gọn, nút chạm ≥ 44px, bottom sheet, `100dvh`, `safe-area-inset`, không ôm code desktop thừa) và được build ra `web/dist/` nhúng thẳng vào binary `agent-desk` bằng `rust-embed`.
- **Phát hiện link truy cập điện thoại (Local / LAN / Bonjour / Tailscale):** hiển thị ngay trên chân sidebar app desktop (có nút copy 1 chạm) và trong màn hình Cài đặt mobile.
- **Keep-Awake macOS (`caffeinate`):** giữ máy Mac tỉnh táo khi chạy agent từ xa, điều khiển đồng bộ cả trên app desktop lẫn Mobile PWA, lưu bền vào cơ sở dữ liệu riêng **`~/.agent-desk/state.db`** (tiếp tục giữ `~/.agent-manager/hub.db` **100% read-only**!).

---

## 2. Goals, Non-Goals & Anti-Goals

### Goals
- **`crates/core` (giữ nguyên 100% `std`-only + `rusqlite`/`serde`, 0 dependency mới):**
  - **`settings_store.rs` (`SettingsStore`):** lưu KV SQLite gọn nhẹ tại `~/.agent-desk/state.db` (bảng `kv_records(bucket, id, payload, updated_at)`) dùng chung cho `keep_awake` ở 3B-1 và sẵn nền cho VAPID + push subscriptions ở 3B-2. Không bao giờ ghi vào `~/.agent-manager/hub.db`.
  - **`keepawake.rs` (`KeepAwakeManager` + `SleepInhibitor`):**
    - Triển khai `CaffeinateInhibitor` chạy `/usr/bin/caffeinate -d -i -m -s -w <pid>` trên macOS (tự thoát nếu tiến trình cha chết; `release()`/`Drop` dừng sạch không để zombie).
    - Trait `SleepInhibitor` tách rời để unit test bằng fake inhibitor mà không spawn `caffeinate` thật.
    - Phương thức `set_enabled_persisted(&self, enabled: bool, store: Option<&SettingsStore>) -> Result<bool, String>` giữ 1 mutex duy nhất xuyên suốt `acquire()/release()` + ghi `SettingsStore` + rollback khi lỗi SQLite để tuyệt đối không race giữa Desktop và Mobile.
  - **`network.rs` (`AccessUrlKind`, `AccessEndpoint`, `discover_access_endpoints`):**
    - Hàm thuần phân tích Tailscale IPv4 (CGNAT `100.64.0.0/10`), Bonjour hostname (`<LocalHostName>.local`), và LAN IPv4 (ưu tiên RFC1918 `192.168/16` > `10/8` > `172.16/12`, bỏ loopback/link-local/CGNAT).
    - `discover_access_endpoints(port: u16)` chạy nhanh với timeout ngắn (drain `stdout` trên thread phụ tránh deadlock ống pipe, không chặn startup GPUI).
- **`crates/server` (chỉ thêm `rust-embed = "8"` và `mime_guess = "2"` vào root `[workspace.dependencies]`, chỉ dùng bởi `crates/server`):**
  - **`static_ui.rs`:** nhúng `../../web/dist` bằng `rust-embed` (vì proc-macro kiểm tra thư mục lúc biên dịch nên `web/` + `web/dist/` được dựng trước khi compile `static_ui.rs`), phục vụ file tĩnh với `Content-Type` chuẩn và `Cache-Control` đúng (`immutable` cho `assets/*`, `no-cache` cho `index.html`, `manifest.json`, `sw.js`), SPA fallback về `index.html` cho route giao diện (tuyệt đối KHÔNG fallback cho các segment `/api`, `/ws`, `/hook` — vẫn trả `404` JSON), chặn path traversal.
  - **API bổ sung trong `routes.rs` & `live.rs`:**
    - `POST /api/auth/logout` (public): xóa cookie `agent_desk_token` (`Max-Age=0`) giúp đăng xuất PIN sạch trên điện thoại.
    - `GET /api/state` bổ sung `keepAwake: bool` và `accessUrls: Vec<AccessEndpoint>`.
    - `GET /ws` bản tin `Hello` bổ sung `keepAwake: bool` (subscribe `ws_tx` trước khi đọc `keep_awake.is_enabled()`), thêm biến thể `WsServerMessage::KeepAwakeChanged { keep_awake: bool }`.
    - `POST /api/settings/keep-awake` (có bảo vệ PIN auth): nhận `{ "enabled": bool }`, gọi `keep_awake.set_enabled_persisted(enabled, settings_store.as_deref())` trong `spawn_blocking`, phát đồng bộ cả `ws_tx` (cho Mobile) lẫn `ui_events` (`std::sync::mpsc`, cho Desktop GPUI), trả `{ "keepAwake": bool }`.
  - **`runtime.rs`:** nhận `Arc<KeepAwakeManager>` + `Option<Arc<SettingsStore>>`, tự động chạy `discover_access_endpoints(actual_addr.port())` trên thread nền để không làm chậm khởi động cửa sổ desktop, phát `ServerUiEvent` qua kênh `std::sync::mpsc` thuần (`subscribe_ui_events()`, 0 `tokio` ở `crates/app`) khi phát hiện xong link hoặc khi Mobile đổi Keep-Awake!
- **`web/` (Vite + React 19 + TypeScript + CSS thuần — Mobile-First PWA):**
  - Màn hình **PIN Gate** (`GET /api/health`, `POST /api/auth/verify` lấy `HttpOnly` cookie, hỗ trợ `?token=` một lần rồi xóa khỏi URL bằng `history.replaceState`).
  - Màn hình **Inbox phiên** (1 cột): trạng thái WS, tìm kiếm, chip lọc Project + lọc nhanh (`Tất cả` / `Cần duyệt` / `Đang chạy`), danh sách phiên rõ trạng thái & thời gian.
  - Màn hình **Chi tiết phiên**:
    - Header có nút quay lại + chuyển tab **`Chat` | `Diff`**.
    - **Tab Chat:** lịch sử tin nhắn có nút tải thêm (`beforeStep`), khối Thinking/Tool rút gọn bấm mở rộng, luồng Streaming realtime qua `/ws`, **Permission Card** (`Cho phép` / `Từ chối`), và **Bottom Composer** có nút chọn **Model** (bottom sheet), nút chèn **Skill `/`** (bottom sheet), gửi prompt / dừng turn.
    - **Tab Diff:** tóm tắt file thay đổi (`Phiên này | Toàn repo`), tải lười hunk từng file có màu xanh/đỏ cuộn ngang mượt.
  - **Bottom Sheet Tạo phiên mới (`+`):** chọn Project/Workspace, chọn Model, nhập prompt gửi `POST /api/sessions`.
  - **Bottom Sheet Cài đặt (⚙️):** công tắc **Keep-Awake**, danh sách link LAN/Tailscale/Bonjour (có nút copy), trạng thái kết nối, và nút đăng xuất PIN (xóa cookie).
  - **PWA chuẩn điện thoại:** `manifest.json` (`display: "standalone"`, `theme_color: "#0e1015"`), icon SVG/PNG sắc nét, `sw.js` (bypass `/api`, `/ws`, `/hook`; network-first cho navigation; sẵn khung `push` + `notificationclick` cho Nhịp 3B-2).
  - Bổ sung `web/node_modules` vào `.gitignore`; giữ `web/dist/` sạch gọn trong repo (build bằng `npm run build`) để `cargo test --workspace` và `cargo build --bin agent-desk` luôn thành công ngay cả trên máy chưa cài Node.
- **`crates/app`:**
  - `main.rs`: mở `SettingsStore` tại `~/.agent-desk/state.db`, khởi tạo `KeepAwakeManager` (khôi phục trạng thái `keep_awake` đã lưu nếu `true`), chia sẻ cùng `Arc<KeepAwakeManager>`, `Option<Arc<SettingsStore>>`, và `Option<Arc<EmbeddedServerHandle>>` cho `start_embedded_server` và `AgentDeskView`; trong `cx.on_app_quit` gọi `server_handle.shutdown()` → `keep_awake.shutdown()` → `acp.shutdown()`.
  - `view.rs`: nâng cấp chân sidebar Cột 1 hiển thị URL điện thoại (ưu tiên Tailscale > LAN > Bonjour > Local), nút copy 1 chạm (`cx.write_to_clipboard`), nút bung danh sách toàn bộ link truy cập, và nút bật/tắt **Keep-Awake** trực tiếp ngay trên desktop (chạy nền qua `background_executor()`, đồng bộ 2 chiều với Mobile qua `KeepAwakeManager` + `SettingsStore` + `ServerUiEvent` pump + `broadcast_keep_awake`).

### Non-Goals (để sang Nhịp 3B-2)
- Chưa triển khai Web Push VAPID (RFC 8291 `aes128gcm`, `/api/push/*`, presence TTL) — sang Nhịp 3B-2.
- Chưa triển khai Hook HTTP Bridge (`/hook/{event}`) và CLI `agent-desk hook` / `install-hooks` — sang Nhịp 3B-2.
- Chưa triển khai giao diện desktop web (3 cột, split panes, phím tắt desktop) trong `web/` — vì desktop đã có app GPUI native.
- Chưa thêm ngrok tunnel hay QR code SVG (có thể thêm sau nếu cần).

### Anti-Goals
- **Không kéo `rust-embed` / `mime_guess` vào `crates/core` hay `crates/app`:** chỉ dùng trong `crates/server`.
- **Không ghi vào `~/.agent-manager/hub.db`:** mọi cài đặt mới của `agent-desk` lưu ở `~/.agent-desk/state.db`.
- **Không chạy `tailscale` / `scutil` / `ifconfig` đồng bộ trên UI thread của GPUI:** chạy trên background thread và cập nhật lại khi có kết quả.
- **Không để rò rỉ tiến trình `caffeinate` khi thoát app hoặc panic:** luôn truyền `-w <pid>` và gọi `kill()` + `wait()` trong `release()` và `Drop`.
- **Không dùng Tailwind/UI kit nặng cho `web/`:** CSS thuần biến CSS gọn nhẹ, bundle nhỏ (~150–250 KB), build < 1 giây, dễ bảo trì.

---

## 3. Ràng buộc kỹ thuật & Dependencies

- **Dependencies Rust mới (khai báo ở `[workspace.dependencies]` trong `Cargo.toml` gốc, CHỈ dùng bởi `crates/server`):**
  - `rust-embed = "8"`
  - `mime_guess = "2"`
- **`crates/core/Cargo.toml` và `crates/app/Cargo.toml`:** 0 dependency ngoài mới (`crates/core` đã có `rusqlite`, `serde`, `serde_json`).
- **Frontend `web/`:** `react`, `react-dom`, `vite`, `@vitejs/plugin-react`, `typescript`, `@types/react`, `@types/react-dom` (dùng `npm`, lockfile `web/package-lock.json`; thêm `/web/node_modules` vào `.gitignore`).
- **4 cổng `AGENTS.md`:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk` đều 0 error, 0 warning, kèm `npm run build` & `npx tsc --noEmit` trong `web/`.

---

## 4. Thiết kế chi tiết

### 4.1. `crates/core` — `settings_store.rs`, `keepawake.rs`, `network.rs`

1. **`crates/core/src/settings_store.rs`:**
   - `pub const DEFAULT_STATE_DIR_NAME: &str = ".agent-desk";`
   - `pub const DEFAULT_STATE_DB_NAME: &str = "state.db";`
   - `pub struct SettingsStore { db_path: PathBuf }` (mở connection theo thao tác hoặc bọc `Mutex<Connection>` với `WAL` mode + `busy_timeout(2s)` để thread-safe giữa desktop GPUI và Tokio `spawn_blocking`).
   - `SettingsStore::open(db_path: PathBuf) -> Result<Self, CoreError>` tạo thư mục cha nếu chưa có và chạy `CREATE TABLE IF NOT EXISTS kv_records (bucket TEXT NOT NULL, id TEXT NOT NULL, payload TEXT NOT NULL, updated_at TEXT NOT NULL, PRIMARY KEY (bucket, id))`.
   - `get_kv(&self, bucket: &str, id: &str) -> Result<Option<String>, CoreError>`
   - `set_kv(&self, bucket: &str, id: &str, payload: &str) -> Result<(), CoreError>`
   - `delete_kv(&self, bucket: &str, id: &str) -> Result<(), CoreError>`
   - `list_bucket(&self, bucket: &str) -> Result<Vec<(String, String)>, CoreError>`
   - Helpers tiện dụng: `get_keep_awake(&self) -> Result<bool, CoreError>`, `set_keep_awake(&self, enabled: bool) -> Result<(), CoreError>`.

2. **`crates/core/src/keepawake.rs`:**
   - `pub trait SleepInhibitor: Send + Sync`:
     - `fn is_supported(&self) -> bool`
     - `fn acquire(&self) -> Result<(), String>`
     - `fn release(&self) -> Result<(), String>`
   - `pub struct CaffeinateInhibitor { pid: u32, child: Mutex<Option<Child>> }`:
     - Trên `#[cfg(target_os = "macos")]`: `acquire()` kiểm tra nếu tiến trình cũ còn sống thì giữ nguyên; nếu chưa có hoặc đã thoát thì spawn `/usr/bin/caffeinate -d -i -m -s -w <pid>` với `stdin/stdout/stderr(Stdio::null())`.
     - `release()`: `take()` child, gọi `kill()` (bỏ qua nếu đã thoát) rồi `wait()`.
     - `impl Drop`: gọi `let _ = self.release();`.
     - Trên non-macOS: `is_supported() -> false`, `acquire()` trả `Err("keep-awake is only supported on macOS")`.
   - `pub struct KeepAwakeManager { inhibitor: Arc<dyn SleepInhibitor>, enabled: Mutex<bool> }`:
     - `new_default() -> Self` (dùng `CaffeinateInhibitor::for_current_process()`).
     - `with_inhibitor(inhibitor: Arc<dyn SleepInhibitor>) -> Self`.
     - `is_supported(&self) -> bool`, `is_enabled(&self) -> bool`.
     - `set_enabled(&self, enabled: bool) -> Result<bool, String>` và `set_enabled_persisted(&self, enabled: bool, store: Option<&SettingsStore>) -> Result<bool, String>`: khóa `enabled` xuyên suốt toàn bộ giao dịch (`acquire()/release()` + ghi `SettingsStore` + rollback về trạng thái cũ nếu ghi SQLite thất bại) để loại bỏ hoàn toàn race condition giữa Desktop và Mobile.
     - `shutdown(&self)`: gọi `let _ = self.set_enabled(false);`.

3. **`crates/core/src/network.rs`:**
   - `#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)] #[serde(rename_all = "camelCase")] pub enum AccessUrlKind { Tailscale, Lan, Bonjour, Local }`
   - `#[derive(Debug, Clone, PartialEq, Eq, Serialize)] #[serde(rename_all = "camelCase")] pub struct AccessEndpoint { pub kind: AccessUrlKind, pub label: String, pub url: String }`
   - Các hàm thuần (unit-test 100%):
     - `is_tailscale_cgnat(ip: Ipv4Addr) -> bool` (`octets[0] == 100 && (octets[1] & 0b1100_0000) == 64`, chuẩn `100.64.0.0/10`)
     - `parse_tailscale_ipv4(output: &str) -> Option<String>` (parse `Ipv4Addr` hợp lệ thuộc `is_tailscale_cgnat`)
     - `parse_bonjour_hostname(output: &str) -> Option<String>` (trim, cắt đuôi `.local` không phân biệt hoa thường trước khi ghép `.local`)
     - `parse_ifconfig_ipv4_addrs(output: &str) -> Vec<Ipv4Addr>` (khớp dòng `inet ` không phải `inet6`, parse token kế tiếp — hỗ trợ cả dòng `utun` `inet 100.x.y.z --> 100.x.y.z`)
     - `select_lan_ipv4(candidates: &[Ipv4Addr]) -> Option<Ipv4Addr>` (bỏ loopback `127/8`, link-local `169.254/16`, unspecified/multicast/broadcast, CGNAT `100.64/10`; ưu tiên `192.168/16` > `10/8` > `172.16-31/12` > IP còn lại)
     - `build_access_endpoints(port: u16, tailscale_ip: Option<&str>, bonjour_host: Option<&str>, lan_ip: Option<Ipv4Addr>) -> Vec<AccessEndpoint>` (thứ tự: Tailscale → LAN → Bonjour → Local).
   - `discover_access_endpoints(port: u16) -> Vec<AccessEndpoint>`:
     - Chạy các lệnh hệ thống với helper `run_command_with_timeout(program, args, Duration::from_millis(1500))`: gán `stderr(Stdio::null())`, đọc `child.stdout.take()` trên thread phụ song song với vòng poll `try_wait` (tránh tuyệt đối deadlock đầy buffer pipe 64KB), `kill()` + `wait()` nếu quá hạn.
     - Thử `tailscale` theo danh sách `["tailscale", "/Applications/Tailscale.app/Contents/MacOS/Tailscale", "/opt/homebrew/bin/tailscale"]`; fallback lấy địa chỉ `is_tailscale_cgnat` từ `ifconfig` nếu binary `tailscale` không có trong PATH.
     - Lấy Bonjour từ `scutil --get LocalHostName`; lấy LAN IPv4 từ `ifconfig`.

### 4.2. `crates/server` — Nhúng Tĩnh `web/dist/`, Keep-Awake API & Access URLs

1. **`crates/server/src/static_ui.rs`:**
   - `#[derive(RustEmbed)] #[folder = "../../web/dist"] struct MobilePwaAssets;` *(trong debug build `rust-embed` v8 đọc trực tiếp từ `web/dist` tiện dev, còn release build nhúng toàn bộ byte vào binary `agent-desk`!)*.
   - `pub async fn serve_static_asset(uri: Uri) -> Response`:
     - Chuẩn hóa đường dẫn `path = uri.path().trim_start_matches('/')`.
     - Chặn theo ranh giới segment: nếu `path == "api" || path.starts_with("api/") || path == "ws" || path.starts_with("ws/") || path == "hook" || path.starts_with("hook/")` → trả `404` JSON `{"error": "not found"}` (tuyệt đối không trả `index.html` cho API lỗi!).
     - Từ chối bất kỳ path chứa `..` hoặc `\0` → `404`.
     - Nếu `path.is_empty()` → phục vụ `index.html` (xử lý `None` an toàn trả `503`/`404` không panic).
     - Tìm exact match trong `MobilePwaAssets::get(path)`:
       - Nếu có: gán `Content-Type` từ `mime_guess::from_path(path).first_or_octet_stream()`, gán `Cache-Control` (`"public, max-age=31536000, immutable"` nếu `path.starts_with("assets/")`, ngược lại `"no-cache"`).
       - Nếu không có và path không có đuôi file tĩnh: fallback phục vụ `index.html` với `Cache-Control: no-cache`; nếu có đuôi file tĩnh (`.js`, `.css`, `.png`, `.svg`, `.json`, `.ico`, `.map`) thì trả `404`.
2. **Cập nhật `routes.rs`, `live.rs`, `runtime.rs`:**
   - `pub enum ServerUiEvent { KeepAwakeChanged(bool), AccessUrlsUpdated(Vec<AccessEndpoint>) }` (kênh `std::sync::mpsc` thuần để `crates/app` nhận thông báo từ server mà KHÔNG cần kéo `tokio` vào `crates/app`!).
   - `WsServerMessage::Hello` thêm `keep_awake: bool`, thêm `WsServerMessage::KeepAwakeChanged { keep_awake: bool }`. Trong `handle_ws_socket`, đăng ký `ws_tx.subscribe()` cùng vùng khóa đọc `live` và đọc `keep_awake.is_enabled()` sau khi subscribe để không bỏ lỡ `KeepAwakeChanged`.
   - `AppServerState` thêm:
     - `pub keep_awake: Arc<KeepAwakeManager>`
     - `pub settings_store: Option<Arc<SettingsStore>>`
     - `pub access_urls: Arc<RwLock<Vec<AccessEndpoint>>>`
     - `pub ui_event_tx: Mutex<Vec<std::sync::mpsc::Sender<ServerUiEvent>>>`
   - `POST /api/auth/logout` (public router để luôn xóa cookie sạch kể cả khi chưa/đã hết auth): xóa cookie `agent_desk_token=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0`.
   - `GET /api/state` thêm `keepAwake: bool` và `accessUrls: Vec<AccessEndpoint>`.
   - `POST /api/settings/keep-awake` (protected):
     - Chạy `keep_awake.set_enabled_persisted(enabled, settings_store.as_deref())` trong `spawn_blocking`.
     - Thành công: phát `WsServerMessage::KeepAwakeChanged { keep_awake: enabled }` vào `ws_tx` VÀ `ServerUiEvent::KeepAwakeChanged(enabled)` tới Desktop GPUI, trả `200 { "keepAwake": enabled }`.
   - `build_router`: thay `route("/", get(get_root_html))` bằng `.fallback(static_ui::serve_static_asset)` (giữ nguyên toàn bộ route `/api/*` và `/ws` ưu tiên trước fallback; cập nhật assertion `GET /` trong `crates/server/tests/http_ws_api.rs` kiểm tra `index.html` + `Content-Type: text/html` + `Cache-Control: no-cache`).
   - `EmbeddedServerHandle` (`runtime.rs`):
     - Nhận thêm `keep_awake: Arc<KeepAwakeManager>` và `settings_store: Option<Arc<SettingsStore>>` (trong integration tests tiêm `FakeSleepInhibitor` để không spawn `/usr/bin/caffeinate` thật).
     - Khởi tạo `access_urls` ban đầu với `[AccessEndpoint { kind: Local, label: "Local", url: status.local_url }]`, sau đó spawn 1 thread ngắn `agent-desk-net-discover` gọi `discover_access_endpoints(actual_addr.port())`, ghi vào `access_urls`, và phát `ServerUiEvent::AccessUrlsUpdated(...)`.
     - Expose `pub fn subscribe_ui_events(&self) -> std::sync::mpsc::Receiver<ServerUiEvent>`, `pub fn access_urls(&self) -> Vec<AccessEndpoint>`, và `pub fn broadcast_keep_awake(&self, enabled: bool)` (để khi Desktop bấm toggle thì Mobile nhận `KeepAwakeChanged` tức thì). Trong `shutdown()` xóa `ui_event_tx` để GPUI UI-event pump thoát sạch khi tắt app!

### 4.3. `web/` — Mobile-First PWA (Tái sử dụng tài nguyên & phong cách Mobile từ `../agent-manager/web`)

- **Copy trực tiếp từ `../agent-manager/web/public/`** (chỉ đọc, không sửa bản gốc): `apple-touch-icon.png`, `favicon.svg`, `icon-192.png`, `icon-512.png`, `icon-maskable-512.png`, `agent-logo/antigravity-color.webp`, và bộ khung `manifest.json` + `sw.js` (đổi tên app thành `Agent Desk`, giữ nguyên cơ chế bypass `/api`, `/ws`, `/hook` và listener `push`/`notificationclick` cho Nhịp 3B-2).
- **Tái sử dụng thiết kế & bảng màu mobile** từ `../agent-manager/web/src/styles.css` (tone tối `#0e1015`, card phiên, permission card, diff add/del gutter, composer chân trang, `viewport-fit=cover`, `safe-area-inset`) nhưng **tinh gọn chỉ giữ phần Mobile** (~10 file gọn sạch, loại bỏ 100+ file desktop/Chặng 4–5 như Split Panes, Spotlight, Voice, Tasks, Workflows, GitForge để không có nút chết hay gọi API chưa tồn tại):

```text
web/
├── package.json
├── package-lock.json
├── tsconfig.json
├── vite.config.ts
├── index.html
├── public/
│   ├── manifest.json
│   ├── sw.js
│   ├── favicon.svg
│   ├── apple-touch-icon.png
│   ├── icon-192.png
│   ├── icon-512.png
│   ├── icon-maskable-512.png
│   └── agent-logo/antigravity-color.webp
├── src/
│   ├── main.tsx
│   ├── App.tsx              # State gốc, auth gate, WS live sync, chuyển màn Inbox <-> Session
│   ├── api.ts               # Typed REST client + WebSocket auto-reconnect (exponential backoff)
│   ├── types.ts             # TypeScript DTOs khớp 100% camelCase từ crates/core & crates/server
│   ├── styles.css           # CSS Mobile-First kế thừa token giao diện từ agent-manager/web
│   └── components/
│       ├── PinGate.tsx      # Màn hình nhập PIN (khi authRequired = true)
│       ├── SessionInbox.tsx # Danh sách phiên 1 cột, search, lọc project/trạng thái
│       ├── SessionDetail.tsx# Header + tab Chat | Diff + PermissionCard + Composer
│       ├── DiffPanel.tsx    # Danh sách file diff + lazy hunk viewer
│       ├── NewSessionSheet.tsx # Bottom sheet tạo phiên Antigravity mới
│       └── SettingsSheet.tsx   # Bottom sheet Keep-Awake + link truy cập + đăng xuất PIN
└── dist/                    # Bản build tĩnh được rust-embed nhúng vào crates/server
```

**Hành vi chính trên Mobile PWA:**
- **Đồng bộ WS realtime:** mở `/ws` ngay sau khi qua xác thực; nhận `hello` khởi tạo `pendingPermissions`, `streamingTurns`, `availableModels`, `keepAwake`; xử lý `acpEvent` (`sessionCreated`, `turnStarted`, `update`, `permissionRequested`, `permissionResolved`, `turnCompleted`, `modelsDiscovered`, `processExited`), `keepAwakeChanged`, và `resync` (tự gọi lại `GET /api/state`); tự reconnect với exponential backoff (1s → 10s) khi điện thoại chuyển mạng Wi-Fi ↔ 4G/Tailscale hoặc quay lại từ background (`visibilitychange`).
- **Tối ưu thao tác 1 tay trên điện thoại:**
  - Chiều cao `100dvh` + `padding-bottom: env(safe-area-inset-bottom)` để Composer không bị thanh home indicator iOS che.
  - Phản hồi chạm tức thì (`disabled` trong khi đang gửi, hiện lỗi toast/banner gọn nếu `409`/`400`/`503`).
  - Khi bấm `Cho phép` / `Từ chối` trên Permission Card hoặc gửi prompt, UI cập nhật ngay qua WS mà không cần reload trang.

### 4.4. `crates/app` — Desktop Keep-Awake & Link Truy cập Điện thoại

- **`crates/app/src/main.rs`:**
  - Mở `SettingsStore::open(home_dir.join(".agent-desk").join("state.db"))` (nếu mở lỗi vẫn non-fatal, tiếp tục chạy).
  - Tạo `keep_awake = Arc::new(KeepAwakeManager::new_default())`; nếu `settings_store` đọc thấy `keep_awake == true` thì kích hoạt `let _ = keep_awake.set_enabled(true);`.
  - Truyền `Arc::clone(&keep_awake)` và `settings_store.clone()` vào `start_embedded_server(...)`; truyền cả `server_handle.clone()`, `server_status`, `Arc::clone(&keep_awake)`, `settings_store` vào `AgentDeskView::new(...)`.
  - Trong `cx.on_app_quit`: `if let Some(handle) = &server_handle { handle.shutdown(); }` → `keep_awake.shutdown()` → `acp.shutdown()` (đảm bảo `keep_awake` luôn tắt kể cả khi server bind lỗi!).
- **`crates/app/src/view.rs`:**
  - Nâng cấp footer Cột 1 (`render_sidebar_server_status`):
    - Giữ nguyên `ServerRuntimeStatus` và tách hàm thuần `server_footer_model(status, access_urls, keep_awake_enabled)` để unit test không cần GPU.
    - Pump `server_handle.subscribe_ui_events()` trên `cx.background_executor()` (tương tự `_acp_pump_task`) để khi Mobile bật/tắt Keep-Awake hoặc khi `agent-desk-net-discover` tìm xong link LAN/Tailscale, sidebar Desktop tự cập nhật tức thì qua `cx.notify()`!
    - Hiển thị link ưu tiên mở từ điện thoại (Tailscale > LAN > Bonjour > Local), nút **Copy** (gọi `cx.write_to_clipboard(ClipboardItem::new_string(url))` + feedback ngắn `"Đã chép"`), nút bung/thu danh sách tất cả link (nếu có > 1 link), và nút toggle **Giữ thức** (`Keep-Awake`, chặn nhấn đúp bằng `keep_awake_pending`, hiển thị lỗi lên `load_error` nếu có, chạy nền trên `background_executor()` rồi gọi `server_handle.broadcast_keep_awake(enabled)`).

---

## 5. Phần để ngỏ cho người triển khai (Left to the Builder)

- Chi tiết hoạt ảnh mượt (transition bottom sheet, chấm nhấp nháy streaming) và màu sắc trạng thái trong `web/src/styles.css` miễn kế thừa tone tối `#0e1015` của `agent-manager/web` / `agent-desk` và đạt độ tương phản tốt ngoài trời trên điện thoại.
- Tần suất làm mới `access_urls` trên desktop GPUI (đọc ngay khi nhận `ServerUiEvent::AccessUrlsUpdated` từ `agent-desk-net-discover` và khi người dùng bấm `Cmd+R` Reload Workspace, không polling liên tục).
