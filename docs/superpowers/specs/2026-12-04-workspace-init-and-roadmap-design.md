# Thiết kế Khởi tạo Workspace & Lộ trình Viết lại `agent-manager` bằng Rust + GPUI

- **Ngày:** 2026-12-04
- **Repo đích:** `agent-desk-with-rust`
- **Dự án tham chiếu:** `agent-manager` (Go + React 19 PWA)
- **Phạm vi bước này:** Chặng 0 (Khởi tạo Cargo workspace tối giản + cửa sổ GPUI đầu tiên) kèm danh sách đầy đủ feature/task toàn dự án chia theo 6 chặng để vừa làm vừa học.

---

## 1. Mục tiêu & Lý do

Viết lại toàn bộ `agent-manager` bằng **Rust + GPUI** thành một ứng dụng duy nhất trên macOS:
- **Giao diện desktop native** viết bằng GPUI.
- **Thay thế hoàn toàn server Go**, bao gồm cả phần điều phối agent, lưu trữ SQLite, CLI hooks và máy chủ HTTP/WebSocket + Web Push phục vụ truy cập từ điện thoại.
- **Nhịp triển khai chậm, chắc (vừa làm vừa học):** chia dự án thành 6 chặng nối tiếp nhau; mỗi chặng chạy được độc lập, giải thích rõ các khái niệm Rust/GPUI trước khi sang chặng tiếp theo.

## 2. Goals, Non-Goals & Anti-Goals (Chặng 0)

**Goals (Chặng 0):**
- Dựng sẵn khung **Cargo workspace 3 crate** (`core`, `server`, `app`) đúng kiến trúc đường dài ngay từ đầu.
- Mở được cửa sổ macOS native đầu tiên bằng `gpui` với một state tương tác cực nhỏ (hiển thị thông tin từ `core` + nút bấm tăng bộ đếm để thực hành `Entity`, `Render`, `cx.notify()`).
- Có unit test cơ bản chạy được bằng `cargo test --workspace`.

**Non-Goals (Chặng 0):**
- Chưa kết nối SQLite, chưa mở HTTP/WebSocket server, chưa chạy Antigravity/OpenCode.
- Chưa kéo thêm thư viện UI ngoài (`gpui-component`), chưa thêm `tokio` hay `axum` vào Chặng 0.

**Anti-Goals:**
- Tránh dựng quá nhiều boilerplate/abstraction rỗng khiến người mới học khó theo dõi dòng chạy thực tế của Rust và GPUI.
- Tránh sửa đổi mã nguồn hay dữ liệu của dự án `agent-manager` hiện có.

## 3. Ràng buộc kỹ thuật

- **Hệ điều hành:** macOS (GPUI dùng Metal/AppKit; một số tính năng sau như Keep-Awake và Antigravity desktop cũng đặc thù macOS).
- **Toolchain hiện có:** `rustc 1.95.0`, `cargo 1.95.0` (cần Xcode Command Line Tools để biên dịch phần Objective-C/Metal của GPUI).
- **Tương thích dữ liệu đường dài:** về sau có thể đọc/ghi cùng định dạng hoặc migrate từ `~/.agent-manager/hub.db` và cài hook vào `~/.gemini/config/hooks.json`.

## 4. Các hướng tiếp cận đã cân nhắc (Approaches)

| Hướng tiếp cận | Mô tả | Đánh đổi |
| :--- | :--- | :--- |
| **Cách 1:** 1 Cargo crate duy nhất dùng `gpui` thuần | Chỉ có 1 `Cargo.toml` + `src/main.rs`, tách workspace sau ở Chặng 1–3. | Ít file nhất lúc mới học, nhưng sau này phải refactor cấu trúc sang workspace. |
| **Cách 2:** 1 Cargo crate dùng `gpui` + `gpui-component` ngay từ đầu | Kéo sẵn bộ widget giống Zed/shadcn ngay buổi đầu. | Đỡ viết widget sau này, nhưng nhiều boilerplate và khó thấy rõ cơ chế gốc của GPUI lúc mới học. |
| **Cách 3 (Đã chọn):** Cargo workspace đa crate (`core`, `server`, `app`) dùng `gpui` thuần | Tách sẵn 3 crate ranh giới rõ ràng từ ngày 1, nhưng mỗi crate ở Chặng 0 cực kỳ tối giản. | Thêm vài file `Cargo.toml` ban đầu, đổi lại cấu trúc bền vững cho đường dài khi thay thế hoàn toàn Go server. |

**Lựa chọn của bạn:** **Cách 3** — hợp lý cho đường dài, giữ đúng ranh giới kiến trúc ngay từ đầu trong khi nội dung từng crate ở Chặng 0 vẫn tối giản để dễ học.

## 5. Thiết kế chi tiết Chặng 0

### 5.1. Cấu trúc thư mục

```text
agent-desk-with-rust/
├── Cargo.toml                 # Workspace root (resolver = "2")
├── .gitignore                 # /target, .DS_Store, *.swp
├── docs/
│   └── superpowers/
│       └── specs/             # Tài liệu thiết kế từng chặng
├── crates/
│   ├── core/                  # Package: agent-desk-core (lib)
│   │   ├── Cargo.toml
│   │   └── src/
│   │       └── lib.rs         # AppInfo + 1 unit test
│   ├── server/                # Package: agent-desk-server (lib)
│   │   ├── Cargo.toml
│   │   └── src/
│   │       └── lib.rs         # ServerConfig placeholder + 1 unit test
│   └── app/                   # Package: agent-desk-app (bin: agent-desk)
│       ├── Cargo.toml         # Phụ thuộc: gpui, agent-desk-core, agent-desk-server
│       └── src/
│           └── main.rs        # Khởi chạy GPUI, mở cửa sổ native tối giản
└── web/                       # (Chưa tạo ở Chặng 0 — thêm ở Chặng 3)
                               # PWA cho điện thoại (React/Vite); bản build web/dist/
                               # sẽ được crates/server nhúng bằng rust-embed và phục vụ tại `/`
```

### 5.2. Vai trò từng crate & luồng phục vụ Web cho điện thoại

- **`crates/core` (`agent-desk-core`):** Chứa domain model, storage SQLite, tích hợp agent (Antigravity, OpenCode), workflow/automation/gitforge engine. Không phụ thuộc vào GPUI hay HTTP framework.
  - *Ở Chặng 0:* chỉ có struct `AppInfo` (tên app, phiên bản, đường dẫn dữ liệu mặc định) và 1 unit test.
- **`crates/server` (`agent-desk-server`):** Chứa HTTP/WebSocket API (`/api/*`, `/ws`, `/hook/*`), auth PIN, Web Push (VAPID), và nhúng tĩnh bản build `web/dist/` (bằng `rust-embed`) để phục vụ giao diện điện thoại tại `/` (tương tự `internal/hub/ui/embed.go` bên Go). Phụ thuộc `agent-desk-core`.
  - *Ở Chặng 0:* chỉ có struct `ServerConfig` (host, port mặc định `7420`) và 1 unit test; chưa thêm `tokio`/`axum`.
- **`crates/app` (`agent-desk-app`, binary `agent-desk`):** Điểm khởi chạy chính — mở giao diện desktop GPUI, về sau chạy nền `agent-desk-server` trong cùng tiến trình, hiển thị sẵn các link truy cập điện thoại (Local, Tailscale, Bonjour/LAN, hoặc QR code) ngay trên app/terminal, và hỗ trợ CLI subcommand (`up`, `hook`, `install-hooks`).
  - *Ở Chặng 0:* tạo một view `AgentDeskView` implement `Render`, hiển thị tiêu đề từ `agent_desk_core::AppInfo`, thông số cổng dự kiến từ `agent_desk_server::ServerConfig`, và 1 nút bấm tăng bộ đếm (`cx.listener(...)` + `cx.notify()`) để kiểm chứng tương tác GPUI.
- **`web/` *(thêm ở Chặng 3)*:** Nằm ở root repo song song với `crates/` (giống bố cục `agent-manager/web/`), tách riêng hoàn toàn mã nguồn frontend web (HTML/CSS/TS/PWA `manifest.json` + `sw.js`) khỏi code Rust. Khi build phát hành, `web/dist/` được nhúng gọn vào binary `agent-desk`; khi dev giao diện, Vite dev server chạy song song và proxy `/api` + `/ws` về cổng của `crates/server`.

### 5.3. Các lựa chọn mặc định (đề xuất của mình để bạn kiểm tra)

- **Phiên bản GPUI:** dùng `gpui = "0.2.2"` từ crates.io (tải và build gọn hơn nhiều so với kéo trực tiếp git Zed monorepo; sau này cần API mới hơn có thể chuyển sang git rev của Zed hoặc `gpui-unofficial`).
- **Tên binary & crates:** `agent-desk` (binary), `agent-desk-core`, `agent-desk-server`, `agent-desk-app`.
- **Rust edition:** `2024` (tương thích `rustc 1.95.0`).
- **Chặng 0 không kéo `tokio`/`axum`/`rusqlite`:** giữ lần build đầu gọn nhẹ nhất để tập trung học GPUI; các dependency này sẽ thêm đúng lúc ở Chặng 1 và Chặng 3.

---

## 6. Danh sách Feature & Task toàn dự án (đối chiếu từ `agent-manager`)

Toàn bộ tính năng của `agent-manager` được chia thành **6 chặng** để triển khai và brainstorm dần từng chặng một:

### Chặng 0 — Khởi tạo Workspace & Cửa sổ GPUI tối giản *(chặng hiện tại)*
- [ ] Tạo Cargo workspace root + `.gitignore`
- [ ] Tạo `crates/core` (`AppInfo` + unit test)
- [ ] Tạo `crates/server` (`ServerConfig` + unit test)
- [ ] Tạo `crates/app` với cửa sổ GPUI `0.2.2`, layout flex và 1 nút bấm có state reactive
- [ ] Kiểm chứng `cargo test --workspace` và chạy thử cửa sổ native trên macOS

### Chặng 1 — Lõi dữ liệu SQLite & Giao diện 3 cột Read-Only
- [ ] `core`: Định nghĩa domain models tương ứng `internal/protocol/` (`MachineNode`, `Project`, `Session`, `ChatMessage`, `PermissionRequest`, `SessionLabel`, `SubagentInfo`)
- [ ] `core`: Tầng đọc/ghi SQLite (`rusqlite`) tương thích bảng `kv_records` trong `~/.agent-manager/hub.db`
- [ ] `core`: Bộ đọc dữ liệu Antigravity local (`~/.gemini/antigravity/brain`, `transcript.jsonl`, `conversation_summaries.db`, danh sách skills)
- [ ] `app`: Khung giao diện 3 cột GPUI (Sidebar Project, Session Inbox có search/filter/pin/label, Chat Stream viewer)
- [ ] `app`: Hiển thị lịch sử tin nhắn (user/assistant, khối thinking, gom nhóm tool calls, phân trang `beforeStep`)

### Chặng 2 — Điều phối Agent (6 Coding Agents) & Tương tác Chat
- [ ] `core`: Lõi **ACP JSON-RPC over stdio** dùng chung cho các agent hỗ trợ ACP (**Antigravity**, **Cline**, **Grok Build [`cursor`]**, **Devin**)
- [ ] `core`: **Antigravity Hooks CLI** (`agent-desk hook <event>`, `install-hooks` ghi vào `~/.gemini/config/hooks.json`) & **Language Server client**
- [ ] `core`: Adapter **OpenCode** và **Codex** (CLI/server runner, đồng bộ phiên, stream kết quả, danh sách model)
- [ ] `core`: Chuyển đổi agent & model giữa phiên (**Cross-agent handoff** giữa 6 agent), chuẩn hóa thứ tự tin nhắn (`message_order`), và làm mới danh mục model
- [ ] `core`: Hàng đợi tin nhắn khi phiên đang bận (**Message Queue**), đính kèm file/ảnh (**Prompt Attachments** + `@` mention file workspace), cơ chế **Auto-Approve** (global / project / session) và **Remote Intercept**
- [ ] `core`: Bộ sinh **Git Diff** theo session (tóm tắt file thay đổi, lọc file task chạm tới, parse hunk từng file)
- [ ] `app`: Khung soạn prompt (chọn Agent/Model, Skill Picker, đính kèm file, gửi/xếp hàng/dừng phiên)
- [ ] `app`: Thẻ duyệt **Permission Card**, hộp thoại **Question Wizard** nhiều bước, và **Git Diff Viewer**

### Chặng 3 — Thay thế hoàn toàn Server Go & Truy cập Điện thoại
- [ ] `server`: Máy chủ HTTP + WebSocket (`axum` + `tokio`), xác thực Bearer/PIN token, đồng bộ trạng thái realtime (`/api/state`, `/ws`)
- [ ] `server`: Toàn bộ REST endpoints tương thích giao diện mobile (`/api/sessions/*`, `/api/permissions/*`, `/api/settings/*`, `/hook/*`, ...)
- [ ] `server`: Nhúng và phục vụ giao diện mobile (tái sử dụng React PWA `web/` hoặc bản web rút gọn)
- [ ] `server`: **Web Push Notification** chuẩn VAPID (ES256) + mã hóa RFC 8291 (`aes128gcm`) và quản lý subscription/presence
- [ ] `core` / `app`: Phát hiện địa chỉ truy cập (**Local / LAN / Bonjour / Tailscale / ngrok**), **Keep-Awake** chống ngủ máy trên macOS, CLI flags (`up`, `--port`, `--token`, `--roots`, `--name`, `--tunnel`)

### Chặng 4 — Không gian làm việc nâng cao (Tasks, Workflows, Automations)
- [ ] `core` + `app` + `server`: Quản lý metadata Session đầy đủ (sửa tiêu đề, đổi project, xóa phiên, CRUD **Labels**, **Session Groups** theo project, ghim **Pin**, vòng đời `active`/`on_hold`/`complete`/`dropped`, **Sub-conversations** 1 cấp, tách nhánh **Branching**, xem & dừng **Subagents**)
- [ ] `app`: Nâng cao trải nghiệm desktop — **Spotlight Search (`Cmd+K`)**, **Split Panes**, phím tắt tùy chỉnh và Quote Reply
- [ ] `core` + `app` + `server`: **Kanban Tasks** (trạng thái `todo`/`reopen`/`doing`/`review`/`done`, lọc theo project, liên kết nhiều session, chạy trực tiếp task với agent)
- [ ] `core` + `app` + `server`: **Workflows nhiều bước** (CRUD templates, engine chạy step `agent_prompt` continue/new/existing, `checkpoint`, `update_task_status`, pause/resume/retry/skip/cancel, gắn workflow vào composer)
- [ ] `core` + `app` + `server`: **Scheduled Automations** (lịch `once`/`daily`/`weekly`/`interval`, kích hoạt session hoặc workflow, chuỗi follow-up templates/steps, lịch sử run)

### Chặng 5 — Tích hợp GitHub/GitLab, Quản lý Project, Extensions & Vận hành
- [ ] `core` + `app` + `server`: **GitHub & GitLab PR/MR** (quản lý nhiều tài khoản PAT, watched repos, poller nền, xem danh sách & chi tiết PR/MR, diff, bình luận, approve, merge)
- [ ] `core` + `app` + `server`: **Quản lý Project & Editors** (duyệt thư mục local, import project có sẵn, tạo project mới, clone từ GitHub/GitLab có trạng thái live, mở thư mục/Editor, ẩn/xóa/dọn project)
- [ ] `core` + `app` + `server`: **Extensions & MCP/Skills** (quản lý MCP servers, skills, model bindings)
- [ ] `core` + `app` + `server`: **Error Logs** (`errors.jsonl` có gom nhóm fingerprint, lọc `backend`/`frontend`/`agent`, resolve/resolve-all, nút tạo phiên "Debug with Agent")
- [ ] **Mục cân nhắc quyết định ở các chặng sau:** đồng bộ nhiều máy (`hub`/`node`), điều khiển giọng nói (**Voice**), tự rebuild & restart từ UI, và click cửa sổ Antigravity qua macOS Accessibility (**AX**).

---

## 7. Những điểm để ngỏ cho các chặng sau

- Từ Chặng 1 trở đi: tự xây bộ widget GPUI hay đưa thêm `gpui-component` vào `crates/app`.
- Ở Chặng 3: nhúng trực tiếp bản build của React PWA từ `agent-manager/web` hay thiết kế lại giao diện mobile riêng.
- Ở Chặng 5: quyết định giữ hay bỏ các tính năng đặc thù bản Go (multi-node sync, self-rebuild, desktop AX, Voice trên desktop).
