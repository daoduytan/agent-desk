# Thiết kế Chặng 3C — Truy cập từ xa (App-First), QR Code, ngrok HTTPS Tunnel & Cài đặt Server trực tiếp

- **Ngày:** 2026-12-19
- **Repo đích:** `agent-desk-with-rust`
- **Dự án tham chiếu:** `../agent-manager/cmd/agent-manager/main.go`, `../agent-manager/web/src/api.ts`
- **Phạm vi:** Nhịp **3C** — khép trọn **Chặng 3** (`QR code`, `ngrok HTTPS tunnel`, chỉnh cấu hình Server áp dụng nóng ngay trong Desktop GPUI, nút 1 chạm Cài/Gỡ Antigravity Hooks, và tùy chọn CLI launch flags khi mở app).

---

## 1. Mục tiêu & Lý do (Intent & Why)

Ở `agent-desk`, chỉ cần mở ứng dụng desktop GPUI là server nhúng đã chạy sẵn. Tuy nhiên đến trước Chặng 3C, người dùng vẫn còn phải gõ Terminal hoặc đặt biến môi trường khi muốn:
- quét mã **QR** để mở nhanh trên điện thoại thay vì gõ/copy địa chỉ,
- bật **ngrok HTTPS tunnel** khi dùng điện thoại ngoài mạng Wi-Fi / Tailscale,
- đổi **mã PIN**, **tên máy (`nodeName`/`nodeId`)**, **thư mục Workspace cho phép (`roots`)**, hoặc **cổng (`port`)**,
- cài hoặc gỡ **Antigravity Hooks** (`~/.gemini/config/hooks.json`).

Chặng **3C** chuyển toàn bộ trải nghiệm đó về **100% trong giao diện app Desktop** (*App-First*), để người dùng cài app xong không cần mở Terminal nữa.

---

## 2. Các hướng tiếp cận đã cân nhắc (Approaches)

| Hướng tiếp cận | Mô tả | Đánh đổi |
| :--- | :--- | :--- |
| **Cách 1 (Đã chọn):** Trọn bộ trong 1 hộp thoại "Truy cập từ xa & Server" + Áp dụng nóng | QR code sắc nét ngay trong app, bật/tắt ngrok Tunnel kèm trạng thái/lỗi, chỉnh PIN/Tên máy/Roots/Auto-start Tunnel áp dụng nóng không ngắt phiên, đổi Port lưu `state.db` và áp dụng khi mở lại app, nút 1 chạm Cài/Gỡ Antigravity Hooks, kèm optional CLI overrides khi mở app GUI. | Không thêm chế độ server headless `up` trên Terminal; riêng đổi Port cần mở lại app một lần. Đổi lại kiến trúc server sạch, an toàn, không ngắt Workflow/Automation/ACP đang chạy. |
| **Cách 2:** Gọn tối đa (chỉ QR + ngrok Tunnel + PIN) | Chỉ thêm QR, công tắc Tunnel (kèm vá header `ngrok-skip-browser-warning`), và đổi PIN nóng. | Nhanh nhất, ít UI nhất nhưng người dùng vẫn phải mở Terminal khi cần đổi Port hoặc cài Hooks. |
| **Cách 3:** Đầy đủ cả đổi Port nóng + chế độ headless `agent-desk up` | Bao gồm Cách 1 cộng thêm rebind TCP listener nóng và runtime headless in QR ra Terminal. | Phức tạp hơn hẳn (rebind listener, rollback cổng bận, signal handling riêng) cho hai nhu cầu ít dùng hàng ngày. |

**Lựa chọn:** **Cách 1** — đáp ứng trọn vẹn yêu cầu *"cài app xong chỉ thao tác trên app"* và khép gọn Chặng 3.

---

## 3. Goals, Non-Goals & Anti-Goals

### Goals
- **`crates/core`:**
  - Chỉ thêm duy nhất crate thuần Rust `qrcode = { version = "0.14", default-features = false }` (khai báo ở `[workspace.dependencies]`, chỉ tiêu thụ bởi `crates/core`).
  - `qr.rs`: `QrMatrix` (`EcLevel::M`) và `build_phone_access_url` có percent-encode `?token=` chuẩn RFC 3986 (đặt trước `#fragment`).
  - `network.rs`: bổ sung `AccessUrlKind::Tunnel` (ưu tiên cao nhất: `Tunnel -> Tailscale -> LAN -> Bonjour -> Local`), `access_url_priority`, `merge_tunnel_endpoint`, `slugify_node_id`, `detect_default_machine_name`.
  - `settings_store.rs`: lưu `RemoteServerSettings` trong `~/.agent-desk/state.db` (`bucket = "setting"`, `id = "remote_server_settings"`), validate chặt, mở rộng `~/`, sinh PIN ngẫu nhiên 8 ký tự dễ đọc (`generate_access_pin`).
  - `hooks.rs`: bổ sung `inspect_antigravity_hooks` (read-only) trả trạng thái đã cài/chưa cài, cổng đang cấu hình và command preview.
  - `tunnel.rs`: `NgrokTunnelManager` tách trait `TunnelBackend` (giống `SleepInhibitor`), `NgrokProcessBackend` dò binary (`PATH`, `/opt/homebrew/bin/ngrok`, `/usr/local/bin/ngrok`, `~/.local/bin/ngrok`), chạy trong process group riêng (`process_group(0)`), drain liên tục cả stdout/stderr vào ring buffer, parse log JSON + fallback `http://<web_addr>/api/tunnels`, chống race bằng generation counter, kill cả nhóm tiến trình khi `stop()` / `Drop`.
  - `workflow/engine.rs` & `automation/engine.rs`: bọc `node_id` trong `RwLock<String>` và bổ sung `set_node_id(&self, node_id: String)` để cập nhật nóng.
- **`crates/server`:**
  - Mở rộng `ServerConfig` (`node_name`, `auto_start_tunnel`, đọc env `AGENT_DESK_ROOTS`, `AGENT_DESK_NAME`, `AGENT_DESK_TUNNEL`, precedence: **mặc định → `state.db` → env → CLI overrides**).
  - `LiveServerSettings` dùng `Arc<RwLock<...>>` cho auth (`require_auth`, `get_health`, `verify_auth`), `allowed_roots` (trên toàn bộ REST handler + `ServerWorkflowRunner`), `node_name`/`node_id` (xuất `nodeName` trong `/api/health` và `/api/state`).
  - `WsServerMessage::AccessUrlsUpdated { access_urls }` và `ServerUiEvent::{TunnelStateChanged, ServerStatusUpdated}`.
  - `EmbeddedServerHandle` thêm `live_settings()`, `tunnel_state()`, `start_tunnel()`, `stop_tunnel()`, `apply_live_settings(&RemoteServerSettings, &Path)`.
  - Dừng `ngrok` sạch trong `EmbeddedServerHandle::shutdown()`; không bao giờ spawn `ngrok` thật trong unit/integration tests.
- **`web/` (Mobile PWA):**
  - Gắn header `"ngrok-skip-browser-warning": "true"` vào toàn bộ `fetch()` trong `web/src/api.ts` (để vượt trang cảnh báo HTML của ngrok free tier).
  - Bổ sung `AccessUrlKind = "tunnel"`, xử lý WS `accessUrlsUpdated`, hiển thị `nodeName` ở footer `SettingsSheet.tsx`, build lại `web/dist/`.
- **`crates/app` (Desktop GPUI):**
  - Tách state thuần (`remote_access_state.rs`, unit test không cần GPU) khỏi render GPUI (`remote_access_view.rs`).
  - Custom `QrCodeElement` vẽ trực tiếp `QrMatrix` bằng `window.paint_quad` trên nền trắng có quiet zone 4 module và kích thước module nguyên pixel để sắc nét trên Retina.
  - Hộp thoại `ActiveModal::RemoteAccess` (2 tab: **Kết nối điện thoại** | **Cấu hình Server & Hooks**), mở từ nút **QR & Cài đặt** ở chân sidebar và lệnh **Spotlight (`Cmd+K`)**.
  - Hỗ trợ optional CLI launch overrides khi mở GUI: `agent-desk [up] [--port N] [--token T] [--roots R1,R2] [--name X] [--tunnel]` (vẫn mở cửa sổ GPUI, không chạy headless).

### Non-Goals
- Không thêm chế độ server headless trên Terminal.
- Không rebind TCP listener nóng khi đổi Port (đổi Port lưu `state.db` và báo rõ *"Áp dụng khi mở lại app"*).
- Không tự cài hoặc ghi đè `~/.gemini/config/hooks.json` lúc mở app.

### Anti-Goals
- **Không ghi vào `~/.agent-manager/hub.db`:** luôn giữ 100% read-only; mọi cài đặt mới lưu ở `~/.agent-desk/state.db`.
- **Không vi phạm ranh giới crate `AGENTS.md`:** không kéo `gpui`, `axum`, `tokio`, `reqwest` vào `core`; không kéo `gpui` vào `server`; không kéo `tokio`/`axum`/`qrcode` trực tiếp vào `app`.
- **Không rò rỉ tiến trình `ngrok`:** luôn chạy trong process group riêng và `kill(-pid, SIGKILL)` + `wait()` khi tắt hoặc `Drop`.
- **Không khóa pipe stdout/stderr của `ngrok`:** luôn drain liên tục trên thread phụ vào buffer giới hạn.

---

## 4. Các lựa chọn mặc định đã chốt
1. **Dùng `qrcode = "0.14"` (`default-features = false`):** nhẹ, pure Rust, đảm bảo độ tin cậy khi quét camera iOS/Android.
2. **Mặc định bật "Nhúng mã PIN vào mã QR & link copy"** khi đã đặt PIN (`web/src/App.tsx` tự xác thực `?token=` và xóa khỏi URL ngay), đồng thời `GET /api/state` vẫn trả URL sạch không kèm token.
3. **PIN tạo nhanh gồm 8 ký tự** từ bảng chữ/số không gây nhầm `ABCDEFGHJKLMNPQRSTUVWXYZ23456789` (~40 bit entropy).
4. **Cảnh báo vàng khi bật Tunnel mà chưa có PIN** kèm nút **"Tạo PIN nhanh"** 1 chạm.
5. **CLI `agent-desk up ...` là alias mở GUI kèm flags ghi đè**, giữ nguyên `hook`, `install-hooks`, `uninstall-hooks`, `--help`.

---

## 5. Cổng kiểm tra hoàn thành
- `cd web && npx tsc --noEmit && npm run build` (0 error, cập nhật sạch `web/dist/`).
- `cargo fmt --all -- --check` (0 diff).
- `cargo clippy --workspace --all-targets -- -D warnings` (0 warning, 0 error).
- `cargo test --workspace` (100% pass).
- `cargo build --bin agent-desk` (0 warning, 0 error).
- Đánh dấu hoàn thành trọn vẹn **Chặng 3** trong `docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md`.
