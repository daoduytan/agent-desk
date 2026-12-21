# Agent Desk (Rust + GPUI)

Ứng dụng desktop native viết bằng **Rust + GPUI** trên macOS, viết lại toàn bộ [agent-manager](../agent-manager) (Go + React PWA) để quản lý, theo dõi và điều phối các coding agent (**Antigravity**, **Cline**, **Grok Build**, **Devin**, **OpenCode** và **Codex**) — thay thế hoàn toàn server Go, bao gồm cả truy cập từ điện thoại.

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
└── web/                       # PWA cho điện thoại (React/Vite), nhúng tĩnh vào crates/server
```

---

## 4. Lộ trình 6 chặng

Xem danh sách feature & task đầy đủ đối chiếu từ `agent-manager` tại [docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md](./docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md).

- [x] **Chặng 0 — Init tối giản:** Cargo workspace 3 crate (`core`, `server`, `app`), cửa sổ GPUI `0.2.2` đầu tiên với state tương tác và unit tests ([Kế hoạch Chặng 0](./docs/superpowers/plans/2026-12-08-stage0-workspace-init.md)).
- [x] **Chặng 1 — Lõi dữ liệu & Khung 3 cột Read-Only:** Đọc SQLite read-only (`~/.agent-manager/hub.db`) + lưu state riêng (`~/.agent-desk/state.db`), đọc brain/transcript/skills Antigravity, giao diện 3 cột GPUI ([Kế hoạch Chặng 1](./docs/superpowers/plans/2026-12-13-stage1-data-and-3col-ui.md)).
- [x] **Chặng 2 — Chạy Agent & Tương tác Chat *(Hoàn thành)*:** Đã xong Antigravity ACP, Antigravity Language Server cancel (4A-2b) và permission interaction polling & targeted resolution (nhịp 2G: SHA-256 thuần Rust, tail pagination, Auto-Approve kế thừa subagent, double-tap 409 guard, bảo toàn quyền ngoại vi qua ACP `TurnCompleted`/`ProcessExited`), Hooks CLI (`hook`, `install-hooks`, `uninstall-hooks`), Message Queue, Model/Skill Picker, Auto-Approve, Remote Intercept, Permission Card, Question Wizard, Git Diff Viewer, Prompt Attachments & `@` mention file workspace (nhịp 2E-1, Desktop GPUI + Mobile PWA), Attachments/`@` mention cho Workflows (nhịp 2E-2, Desktop GPUI + Mobile PWA), nền ACP đa agent + Cline đầu-cuối (nhịp 2F-1, Desktop GPUI + Mobile PWA), Grok Build (Cursor) + Devin ngang Cline (nhịp 2F-2, Desktop GPUI + Mobile PWA), OpenCode ngang Cline (nhịp 2F-4, Desktop GPUI + Mobile PWA), Codex ngang Cline (nhịp 2F-5, Desktop GPUI + Mobile PWA), danh mục model đa agent + mở khóa Model Picker & nút `Làm mới` cho cả 6 agent (nhịp 2F-6, Desktop GPUI + Mobile PWA), và chuyển đổi agent giữa phiên (Cross-agent handoff 6 agent với delta watermark, ẩn peer, badge agent trên tin nhắn) + chuẩn hóa thứ tự tin nhắn `message_order` (nhịp 2F-7, Desktop GPUI + Mobile PWA).
- [x] **Chặng 3 — Thay thế Go Server & Mobile *(Hoàn thành)*:** Đã xong Axum HTTP/WS, PIN auth, nhúng React Mobile PWA (`web/dist/`), Web Push (VAPID + RFC 8291), phát hiện URL (Tailscale/LAN/Bonjour/Local), macOS Keep-Awake, và **Truy cập từ xa App-First** gồm QR code trong Desktop GPUI, ngrok HTTPS tunnel, hộp thoại cài đặt PIN/Tên máy/Roots/Port/Auto-start Tunnel áp dụng nóng, nút Cài/Gỡ Antigravity Hooks 1 chạm, cùng CLI launch flags `[up] --port --token --roots --name --tunnel` ([Kế hoạch 3C](./docs/superpowers/plans/2026-12-19-stage3c-remote-access-qr-tunnel.md)).
- [ ] **Chặng 4 — Workspace nâng cao *(đang triển khai — đã xong 4A, 4C, 4D & 4E)*:** Đã xong CRUD metadata Session 2 chiều (đổi tên, ghim, lifecycle, CRUD & gán nhãn, đổi dự án, ẩn/xóa phiên), Spotlight Search (`Cmd+K`) bỏ dấu tiếng Việt ([Kế hoạch 4A-1](./docs/superpowers/plans/2026-12-15-stage4a1-session-metadata-and-spotlight.md)), Session Groups + Sub-conversations 1 cấp + Branching 2 chiều ([Kế hoạch 4A-2a](./docs/superpowers/plans/2026-12-15-stage4a2a-groups-subconversations-branching.md)), Runtime Subagents xem & dừng trên Desktop GPUI + Mobile PWA ([Kế hoạch 4A-2b](./docs/superpowers/plans/2026-12-15-stage4a2b-runtime-subagents.md)), trọn bộ **Workflows nhiều bước** ([4C-1](./docs/superpowers/plans/2026-12-16-stage4c1-workflows-core-and-ui.md) & [4C-2](./docs/superpowers/plans/2026-12-16-stage4c2-workflows-advanced.md)), trọn bộ **Scheduled Automations** gồm lõi `AutomationEngine`, overlay an toàn `hub.db`/`state.db`, REST `/api/automations*`, Web Push, tab `Schedules` + form cốt lõi ([4D-1](./docs/superpowers/plans/2026-12-17-stage4d1-scheduled-automations-core-and-ui.md)) cùng UI nâng cao đa khung giờ/nhiều mốc `once`, ngày loại trừ `skipWeekdays`/`skipDates` (ngày lẻ & khoảng ngày), trình soạn chuỗi Follow-up Workflows/Steps, nút tắt `Lập lịch` trên Template & tích hợp Spotlight `Cmd+K` ([4D-2](./docs/superpowers/plans/2026-12-17-stage4d2-scheduled-automations-advanced.md)), và **Desktop UX nâng cao** gồm Quote Reply, phím tắt tùy chỉnh 2 tab, và lưới Split Panes đệ quy kéo thả lưu `state.db` ([Kế hoạch 4E](./docs/superpowers/plans/2026-12-19-stage4e-desktop-ux.md)). *Còn lại:* Kanban Tasks *(tạm hoãn)*.
- [ ] **Chặng 5 — Tích hợp ngoài & Vận hành *(đang triển khai — đã xong 5A, 5B, 5C, 5D-1 & 5D-2)*:** Đã xong **Quản lý Project & Editors (5A)** gồm duyệt thư mục `$HOME`-jailed, import/tạo mới (`git init`), clone Git URL + PAT có tiến độ live, mở Finder/Editor (+ nhảy dòng từ Git Diff, guard host-local trên server/web), gỡ/ẩn/khôi phục/dọn project nhàn rỗi qua overlay `state.db` ([Kế hoạch 5A](./docs/superpowers/plans/2026-12-19-stage5a-projects-and-editors.md)); **GitHub & GitLab PR/MR (5B)** gồm đa tài khoản PAT (GitHub & GitLab tự host), watched repos + gợi ý repo local, poller nền có `ETag` + Web Push, xem danh sách/chi tiết PR/MR, diff từng file on-demand, bình luận/approve/request-changes/merge, GitLab Cherry-pick có tự rollback nhánh tạm + liên kết cha–con parent–child lineage, và nối tài khoản PAT đã lưu vào luồng Clone 5A trên cả Desktop GPUI và Mobile PWA ([Kế hoạch 5B](./docs/superpowers/plans/2026-12-19-stage5b-gitforge-pr-mr.md)); **Extensions — Custom Subagents, Skills & MCP Servers (5C)** gồm overlay `state.db` giữ `hub.db` read-only, Custom Subagents (`@handle`, sync OpenCode/Codex/Antigravity, import external, preview & `hiddenContext`), Skills (`SKILL.md` CRUD/nhân bản/symlink sync/model bindings 6 agent + `SkillModelHint` hoàn tác 1 chạm), MCP Servers (`stdio`/`http`, patcher JSONC/TOML giữ comment + backup `.bak`, cô lập secret project-scope, nhập JSON/JSONC, external discovery che secret, Test/Probe `initialize`/`tools/list` với cleanup process group), 21 endpoint `/api/extensions/*`, cùng workspace 3 tab trên Desktop GPUI & Mobile PWA ([Kế hoạch 5C](./docs/superpowers/plans/2026-12-19-stage5c-extensions-mcp-skills.md)); **Voice — Điều khiển giọng nói (5D-1 & 5D-2)** với 0 dependency mới: Mobile PWA 2 chiều (TTS + STT + tối ưu iOS Safari), Desktop GPUI TTS (`/usr/bin/say`) và micro native macOS (`Speech.framework` + `AVAudioEngine` + nhúng TCC `Info.plist` vào binary `agent-desk`, barge-in, echo-guard 400ms, *interim transcript*, lệnh thoại duyệt Permission/Question, nút Mic ở Composer/Subagent/New Session, trạng thái TCC trực tiếp trong Settings, Spotlight `Cmd+K` và `Escape` hủy nghe) ([Kế hoạch 5D-2](./docs/superpowers/plans/2026-12-21-stage5d2-desktop-native-stt.md)); và đã hoàn thành làm mới giao diện Desktop GPUI **UI Phần 1–5** (Design System 8 bảng màu × 2 chế độ, Sidebar/Inbox/Chat/Markdown/Diff/Composer/Split Panes/Spotlight và đồng bộ 53 input sang tiếng Anh). *Còn lại:* Error Logs.

---

## 5. Tài liệu liên quan

- [AGENTS.md](./AGENTS.md) — Quy ước kiến trúc, TDD, coding style và quy trình git của dự án.
- [Thiết kế & Lộ trình tổng thể](./docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md)
