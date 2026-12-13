# Agent Desk (Rust + GPUI)

Ứng dụng desktop native viết bằng **Rust + GPUI** trên macOS, viết lại toàn bộ [agent-manager](../agent-manager) (Go + React PWA) để quản lý, theo dõi và điều phối các coding agent (**Antigravity** và **OpenCode**) — thay thế hoàn toàn server Go, bao gồm cả truy cập từ điện thoại.

> Dự án được phát triển theo nhịp **vừa làm vừa học**, chia nhỏ thành 6 chặng nối tiếp nhau.

---

## 1. Yêu cầu môi trường

- **Hệ điều hành:** macOS (hỗ trợ Metal / AppKit cho GPUI).
- **Rust toolchain:** Rust Edition `2024` (khuyến nghị `rustc 1.95+`, cài qua `rustup`).
- **Xcode đầy đủ (bắt buộc):** `gpui` cần trình biên dịch shader `metal` đi kèm trong `Xcode.app` (bộ `CommandLineTools` độc lập không có `metal`).

### Xử lý lỗi `xcrun: error: unable to find utility "metal"`

Nếu `xcode-select -p` đang trỏ về `/Library/Developer/CommandLineTools`, chọn **1 trong 2 cách**:

- **Cách 1 — Đổi 1 lần cho toàn máy (khuyên dùng):**
  ```bash
  sudo xcode-select -s /Applications/Xcode.app/Contents/Developer
  ```
- **Cách 2 — Truyền tạm cho từng lệnh `cargo`:**
  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo run --bin agent-desk
  ```

---

## 2. Bắt đầu phát triển

Các lệnh dưới đây chạy từ thư mục gốc repo. Ứng dụng hiện chạy native trên macOS; khi clone repo lần đầu, làm lần lượt:

```bash
git clone <repo-url>
cd agent-desk-with-rust
rustup update stable
```

Đảm bảo `rustc` và `cargo` đã được cài qua `rustup` (`rustc --version`, `cargo --version`). Dự án dùng Edition 2024. Cài Xcode đầy đủ và chấp nhận license nếu máy chưa thiết lập Xcode:

```bash
xcode-select -p
xcodebuild -license
```

Nếu `xcode-select -p` trả về `/Library/Developer/CommandLineTools`, hãy chọn Xcode đầy đủ một lần:

```bash
sudo xcode-select -s /Applications/Xcode.app/Contents/Developer
```

### Chạy ứng dụng

```bash
cargo run --bin agent-desk
```

Cargo sẽ tải dependency và build lần đầu, nên lần đầu có thể mất vài phút. Những lần sau lệnh này build lại phần thay đổi rồi mở cửa sổ desktop. Nếu muốn build mà chưa mở app:

```bash
cargo build --bin agent-desk
```

Nếu cần build bản tối ưu để chạy:

```bash
cargo build --release --bin agent-desk
```

### Vòng lặp chỉnh sửa

Sau khi sửa Rust code, chạy lại `cargo run --bin agent-desk` để build và mở app. Kiểm tra nhanh định dạng và lint bằng:

```bash
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
```

Chạy tests khi cần kiểm tra thay đổi:

```bash
cargo test --workspace
cargo test -p agent-desk-core
```

`-p` có thể đổi thành `agent-desk-server` hoặc `agent-desk-app` để chạy test của crate tương ứng. Trước khi hoàn tất một thay đổi, chạy các cổng kiểm tra trong [AGENTS.md](./AGENTS.md):

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --bin agent-desk
```

Nếu gặp `xcrun: error: unable to find utility "metal"`, Xcode đầy đủ chưa được chọn hoặc chưa cài. Có thể chọn Xcode chỉ cho một lệnh thay vì đổi cấu hình toàn máy:

```bash
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo run --bin agent-desk
```

Áp dụng cùng tiền tố `DEVELOPER_DIR=...` cho lệnh `cargo` khác nếu lệnh đó cần build app. Không commit thư mục `target/`; Cargo tự tạo lại khi build.

---

## 3. Cấu trúc Workspace

```text
agent-desk-with-rust/
├── Cargo.toml                 # Workspace root (resolver = "2", edition = "2024")
├── AGENTS.md                  # Quy tắc dev & kiến trúc cho người và AI agent
├── README.md                  # Hướng dẫn cài đặt và chạy dự án
├── docs/
│   └── superpowers/
│       ├── specs/             # Tài liệu thiết kế từng chặng
│       └── plans/             # Kế hoạch triển khai chi tiết từng chặng
├── crates/
│   ├── core/                  # agent-desk-core: domain models, SQLite, agent runners (không phụ thuộc GPUI/HTTP)
│   ├── server/                # agent-desk-server: HTTP/WS server, Web Push, CLI hook bridge (chỉ phụ thuộc core)
│   └── app/                   # agent-desk-app (bin: agent-desk): ứng dụng desktop GPUI + entrypoint chính
└── web/                       # (Sẽ thêm ở Chặng 3) PWA cho điện thoại, nhúng tĩnh vào crates/server
```

---

## 4. Lộ trình 6 chặng

Xem danh sách feature & task đầy đủ đối chiếu từ `agent-manager` tại [docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md](./docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md).

- [x] **Chặng 0 — Init tối giản:** Cargo workspace 3 crate (`core`, `server`, `app`), cửa sổ GPUI `0.2.2` đầu tiên với state tương tác và unit tests ([Kế hoạch Chặng 0](./docs/superpowers/plans/2026-12-08-stage0-workspace-init.md)).
- [ ] **Chặng 1 — Lõi dữ liệu & Khung 3 cột Read-Only:** Đọc SQLite (`~/.agent-manager/hub.db`), đọc brain/transcript Antigravity, giao diện 3 cột GPUI.
- [ ] **Chặng 2 — Chạy Agent & Tương tác Chat:** Antigravity (ACP, Hooks CLI, Language Server), OpenCode, queue tin nhắn, Permission Card, Question Wizard, Git Diff Viewer.
- [ ] **Chặng 3 — Thay thế Go Server & Mobile:** Nhúng HTTP/WS (`axum`), PIN auth, phục vụ PWA `web/`, Web Push (VAPID), Keep-Awake, CLI flags.
- [ ] **Chặng 4 — Workspace nâng cao:** Labels/Pin/Lifecycle, Sub-conversations, Subagents, Kanban Tasks, Workflows nhiều bước, Scheduled Automations.
- [ ] **Chặng 5 — Tích hợp ngoài & Vận hành:** GitHub/GitLab PR/MR review & merge, Project import/tạo/clone, Error Logs.

---

## 5. Tài liệu liên quan

- [AGENTS.md](./AGENTS.md) — Quy ước kiến trúc, TDD, coding style và quy trình git của dự án.
- [Thiết kế & Lộ trình tổng thể](./docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md)
