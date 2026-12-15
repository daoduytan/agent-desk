# AGENTS.md — Quy tắc phát triển `agent-desk-with-rust`

Tài liệu này quy định ranh giới kiến trúc, chuẩn code và quy trình làm việc bắt buộc cho cả lập trình viên và AI coding agent khi làm việc trên repo `agent-desk-with-rust`.

---

## 1. Bối cảnh & Nguyên tắc chung

- **Mục tiêu:** Viết lại toàn bộ `agent-manager` (Go + React PWA) bằng **Rust + GPUI** trên macOS thành một ứng dụng duy nhất thay thế hoàn toàn server Go (bao gồm cả giao diện truy cập từ điện thoại).
- **Nhịp độ "vừa làm vừa học":** Đi chậm, chắc theo từng chặng nhỏ (xem [lộ trình 6 chặng](./docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md)). Không nhồi nhét tính năng của chặng sau vào chặng hiện tại.
- **Dự án tham chiếu `../agent-manager`:** Chỉ dùng để **đọc đối chiếu nghiệp vụ**. Tuyệt đối không chỉnh sửa mã nguồn hoặc dữ liệu của `../agent-manager`.

---

## 2. Ranh giới kiến trúc (Dependency Boundaries)

Giữ đúng chiều phụ thuộc một hướng giữa các crate trong Cargo workspace:

```text
agent-desk-app (GPUI binary: agent-desk)
  ├── agent-desk-server (HTTP/WS, Web Push, static PWA, hook bridge)
  │     └── agent-desk-core
  └── agent-desk-core (domain models, SQLite, agent runners, engines)
```

- **`crates/core` (`agent-desk-core`):**
  - Chứa domain models, storage SQLite, adapter Antigravity/OpenCode, git diff, workflow/automation/gitforge engine.
  - **Cấm** phụ thuộc vào `gpui` hay bất kỳ HTTP/WebSocket framework nào (`axum`, `hyper`, ...).
- **`crates/server` (`agent-desk-server`):**
  - Chứa HTTP/WebSocket server, xác thực PIN, Web Push (VAPID), nhúng bản build tĩnh `web/dist/`, và CLI hook HTTP bridge.
  - Chỉ được phụ thuộc `agent-desk-core` và các thư viện server; **cấm** phụ thuộc `gpui`.
- **`crates/app` (`agent-desk-app`, binary `agent-desk`):**
  - Điểm khởi chạy chính, chứa giao diện GPUI và kết nối `core` + `server`.
- **`web/` *(từ Chặng 3)*:**
  - Nằm ở root repo song song với `crates/`. Tách biệt hoàn toàn mã nguồn frontend PWA khỏi code Rust.

---

## 3. Quy tắc viết code Rust & GPUI

- **Phiên bản & Workspace:**
  - Dùng Rust Edition `2024` và Cargo Workspace `resolver = "2"`.
  - Mọi dependency dùng chung phải khai báo ở `[workspace.dependencies]` trong `Cargo.toml` gốc.
  - Theo dõi `Cargo.lock` trong git vì workspace phát hành binary `agent-desk`.
- **YAGNI — Không kéo dependency sớm:**
  - Chỉ thêm crate ngoài (`rusqlite`, `tokio`, `axum`, `gpui-component`, ...) đúng ở chặng cần dùng.
- **Tách State thuần khỏi GPUI `Render`:**
  - Tách logic tính toán và trạng thái màn hình ra struct Rust thuần (ví dụ `AgentDeskState` trong `crates/app/src/view.rs`) để unit test chạy nhanh, ổn định và không cần GPU.
  - Struct implement `gpui::Render` (`AgentDeskView`) chỉ đảm nhiệm dựng layout, gắn event listener (`cx.listener(...)`) và gọi `cx.notify()`.
- **Hành vi cửa sổ macOS:**
  - Luôn gọi `cx.activate(true)` khi mở cửa sổ để cửa sổ nổi lên trên Terminal.
  - Đảm bảo ứng dụng thoát sạch khi đóng hết cửa sổ (`cx.on_window_closed`).
- **Xử lý lỗi & An toàn:**
  - Code sản phẩm trả về `Result<T, E>` rõ ràng; tránh `unwrap()` / `expect()` trừ những bất biến khởi động đã xác nhận hoặc trong `#[cfg(test)]`.
  - Dùng phép toán an toàn (`saturating_add`, `checked_*`, ...) cho bộ đếm và chỉ số để không panic ở debug build.
  - Không hardcode đường dẫn riêng của máy cục bộ (như `DEVELOPER_DIR=/Applications/Xcode.app/...`) vào `.cargo/config.toml` hay mã nguồn.

---

## 4. Quy trình phát triển & TDD

1. **Thiết kế trước khi code:** Với mỗi chặng hoặc tính năng mới, viết/cập nhật spec trong `docs/superpowers/specs/` và kế hoạch trong `docs/superpowers/plans/` trước khi sửa mã nguồn.
2. **TDD bắt buộc (RED → GREEN → REFACTOR):**
   - Viết unit test cho hành vi mong muốn trước và chạy để xác nhận test **fail đúng lý do**.
   - Viết phần triển khai tối thiểu để test **pass**.
   - Dọn gọn code sau khi toàn bộ test xanh.
3. **Cổng kiểm tra trước khi commit / kết thúc task:**
   Chạy đủ các lệnh sau và đảm bảo **0 error, 0 warning**:
   ```bash
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace
   cargo build --bin agent-desk
   ```
   *(Lưu ý trên macOS: nếu `xcode-select` đang trỏ vào `CommandLineTools`, thêm `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` trước lệnh `cargo`.)*
   - **Test socket & sandbox guard:**
     - Mọi mock TCP server dùng `TcpListener::accept()` trong unit test phải đặt timeout giới hạn (`set_nonblocking(true)` + deadline) thay vì block vô thời hạn, và trả body khác giá trị fallback để fail nhanh khi kết nối bị chặn.
     - Mọi lệnh chạy test socket (`agent-desk-core`, `agent-desk-server`, `--workspace`) hoặc `git`/`cargo` trên macOS cần đặt `NotificationTimeoutSeconds` (60–120s) và chạy lại với `BypassSandbox: true` nếu sandbox chặn localhost TCP hoặc `/var/db/xcode_select_link`.

---

## 5. Quy ước Git & Commit

- **Nhánh làm việc:** Tạo nhánh riêng cho từng chặng/tính năng (`feat/...`, `fix/...`, `docs/...`), chỉ merge vào `main` sau khi toàn bộ test và kiểm tra đều xanh.
- **Thông điệp commit:** Dùng Conventional Commits ngắn gọn, rõ phạm vi (`feat:`, `fix:`, `chore:`, `docs:`, `refactor:`, `test:`).
- **Gọn sạch repo:** Không commit thư mục `target/`, file tạm `.DS_Store`, `.env`, hoặc file nháp của agent.
