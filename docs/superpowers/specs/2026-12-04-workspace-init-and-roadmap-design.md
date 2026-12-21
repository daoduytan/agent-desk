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

Toàn bộ tính năng của `agent-manager` được chia thành **6 chặng** để triển khai và brainstorm dần từng chặng một *(cập nhật trạng thái ngày 2026-12-19)*:

### Chặng 0 — Khởi tạo Workspace & Cửa sổ GPUI tối giản *(Hoàn thành)*
- [x] Tạo Cargo workspace root + `.gitignore`
- [x] Tạo `crates/core` (`AppInfo` + unit test)
- [x] Tạo `crates/server` (`ServerConfig` + unit test)
- [x] Tạo `crates/app` với cửa sổ GPUI `0.2.2`, layout flex và 1 nút bấm có state reactive
- [x] Kiểm chứng `cargo test --workspace` và chạy thử cửa sổ native trên macOS

### Chặng 1 — Lõi dữ liệu SQLite & Giao diện 3 cột Read-Only *(Hoàn thành)*
- [x] `core`: Định nghĩa domain models tương ứng `internal/protocol/` (`Project`, `Session`, `ChatMessage`, `SessionLabel`, `SessionGroup`, `SessionLifecycleState`, `AgentType`, ...)
- [x] `core`: Tầng đọc SQLite (`rusqlite`) tương thích bảng `kv_records` trong `~/.agent-manager/hub.db` (read-only) & lưu state ghi riêng tại `~/.agent-desk/state.db`
- [x] `core`: Bộ đọc dữ liệu Antigravity local (`~/.gemini/antigravity/brain`, `transcript.jsonl`, `conversation_summaries.db`, danh sách skills)
- [x] `app`: Khung giao diện 3 cột GPUI (Sidebar Project, Session Inbox có filter/pin/label + tìm nhanh qua Spotlight `Cmd+K` & ô search trên Mobile PWA, Chat Stream viewer)
- [x] `app`: Hiển thị lịch sử tin nhắn (user/assistant, khối thinking, tool calls, phân trang tải thêm tin nhắn cũ)

### Chặng 2 — Điều phối Agent (6 Coding Agents) & Tương tác Chat *(Hoàn thành)*
- [x] `core`: Lõi **ACP JSON-RPC over stdio** cho **Antigravity** (`crates/core/src/acp/`)
- [x] `core`: Mở rộng ACP runner cho **Cline**, **Grok Build (`cursor`)**, **Devin** — *nhịp **2F-1** đã xong nền ACP đa agent + **Cline** đầu-cuối; nhịp **2F-2** đã xong **Grok Build (`cursor`)** + **Devin** ngang Cline (nhận ảnh, đổi model qua config option, Devin khóa chế độ `accept-edits` và từ chối `elicitation/create`, lưu phiên/tin nhắn trong `state.db`, Server + Desktop GPUI + Mobile PWA chọn 4 agent)*
- [x] `core`: **Antigravity Hooks CLI** (`agent-desk hook [Event]`, `install-hooks`, `uninstall-hooks` ghi key `"agent-desk"` vào `~/.gemini/config/hooks.json`)
- [x] `core`: **Antigravity Language Server client** *(dừng cascade/steps ở Chặng 4A-2b; permission interaction polling & targeted resolution + auto-approve + double-tap 409 guard ở nhịp **2G**)*
- [x] `core`: Adapter **OpenCode** và **Codex** (CLI/server runner, đồng bộ phiên, stream kết quả, danh sách model) — *nhịp **2F-4** đã xong **OpenCode** ngang Cline (nhận ảnh, đổi model qua config option, lưu phiên/tin nhắn trong `state.db`, Server + Desktop GPUI + Mobile PWA chọn 5 agent); nhịp **2F-5** đã xong **Codex** ngang Cline (app-server JSON-RPC, nhận ảnh, thẻ quyền/câu hỏi, Stop, lưu phiên/tin nhắn trong `state.db`, Server + Desktop GPUI + Mobile PWA chọn 6 agent)*
- [x] `core` + `server` + `app` + `web`: **Danh mục model đa agent (6 agent)** (`AgentModelCatalog`, làm mới song song có timeout + cache `state.db`, `POST /api/models/refresh`, đồng bộ WS, mở khóa Model Picker + nút `Làm mới` trên Desktop GPUI & Mobile PWA — *nhịp **2F-6***)
- [x] `core` + `server` + `app` + `web`: Chuyển đổi agent & model giữa phiên (**Cross-agent handoff** giữa 6 agent, delta handoff watermark, `session_agent_meta`/`multi_agent_message` trong `state.db`, peer routing + ẩn peer, Agent switcher & message agent badge trên Desktop GPUI & Mobile PWA) và chuẩn hóa thứ tự tin nhắn (`message_order`) — *nhịp **2F-7***
- [x] `core` + `app` + `server`: Hàng đợi tin nhắn khi phiên đang bận (**Message Queue**), cơ chế **Auto-Approve** (global / project / session) và **Remote Intercept**
- [x] `core` + `app` + `server` + `web`: Đính kèm file/ảnh (**Prompt Attachments** + `@` mention file workspace) — *nhịp **2E-1** đã xong (lõi lưu trữ/bảo mật/ACP multi-block, REST API, Desktop GPUI + Mobile PWA cho Chat Composer, Message Queue, New Session, Branching, Chat Stream thumbnails/Lightbox); nhịp **2E-2** (Workflows Attachments) đã xong (`WorkflowStepSpec.attachments`, `WorkflowAttachBar`/step editor `attachmentMode`, gộp Composer attachments theo chế độ Append/TemplateVars, vòng đời ràng buộc & dọn dẹp tệp theo run, Desktop GPUI + Mobile PWA)*
- [x] `core`: Bộ sinh **Git Diff** theo session (tóm tắt file thay đổi, lọc file task chạm tới, parse hunk từng file)
- [x] `app`: Khung soạn prompt cơ bản (chọn Model, Skill Picker, tạo phiên mới, gửi/xếp hàng/dừng phiên) — *đã xong, gồm chọn đa Agent (Antigravity, Cline, Grok Build/Cursor, Devin, OpenCode, Codex)*
- [x] `app` + `web`: Thẻ duyệt **Permission Card**, hộp thoại **Question Wizard** nhiều bước (`ask_question`), và **Git Diff Viewer**

### Chặng 3 — Thay thế hoàn toàn Server Go & Truy cập Điện thoại *(Hoàn thành)*
- [x] `server`: Máy chủ HTTP + WebSocket (`axum` + `tokio`), xác thực Bearer/Cookie/Query PIN token, đồng bộ trạng thái realtime (`/api/state`, `/ws`)
- [x] `server`: REST endpoints cho các tính năng Chặng 1–4A, 4C & 4D-1 (`/api/health`, `/api/auth/*`, `/api/state`, `/api/labels/*`, `/api/groups/*`, `/api/skills`, `/api/sessions/*`, `/api/sessions/*/subagents*`, `/api/permissions/*/decide`, `/api/settings/*`, `/api/push/*`, `/api/workflows/{templates,runs}*`, `/api/automations*`, `/hook/{event}`) — *các endpoint của Chặng 4B/5 bổ sung theo từng chặng*
- [x] `server` + `web`: Nhúng tĩnh và phục vụ giao diện **React Mobile PWA** (`web/dist/` qua `rust-embed`)
- [x] `server`: **Web Push Notification** chuẩn VAPID (ES256) + mã hóa RFC 8291 (`aes128gcm`) và quản lý subscription/presence
- [x] `core` + `app`: Phát hiện địa chỉ truy cập (**Local / LAN / Bonjour / Tailscale**) và **Keep-Awake** chống ngủ máy trên macOS
- [x] `core` + `server` + `app` + `web`: **Truy cập từ xa App-First (Chặng 3C)** — mã **QR** vẽ trực tiếp trong Desktop GPUI (`qrcode 0.14`, quiet zone 4 module, tùy chọn nhúng `?token=` chuẩn RFC 3986), quản lý **ngrok HTTPS Tunnel** (generation guard, process group cleanup, cảnh báo chưa có PIN, header `ngrok-skip-browser-warning` ở Mobile PWA), hộp thoại **Truy cập từ xa & Server** chỉnh **PIN / Tên máy / Roots / Auto-start Tunnel** áp dụng nóng (lưu `state.db`), đổi **Port** áp dụng khi mở lại app, nút 1 chạm Cài/Gỡ **Antigravity Hooks**, và tùy chọn CLI launch flags khi mở GUI (`[up] --port --token --roots --name --tunnel`)

### Chặng 4 — Không gian làm việc nâng cao (Tasks, Workflows, Automations) *(Đang triển khai — đã xong 4A, 4C, 4D & 4E)*
- [x] `core` + `app` + `server` + `web`: Quản lý metadata Session 2 chiều (sửa tiêu đề, đổi project, ẩn/xóa phiên qua tombstone, CRUD **Labels** + gán nhãn, ghim/bỏ ghim **Pin**, vòng đời `active`/`on_hold`/`complete`/`dropped`)
- [x] `core` + `app` + `server` + `web`: **Session Groups** theo project, **Sub-conversations** 1 cấp, tách nhánh **Branching** kèm handoff context & snapshot
- [x] `core` + `app` + `server` + `web`: Xem & dừng **Runtime Subagents** *(Chặng 4A-2b)*
- [x] `core` + `app`: **Spotlight Search (`Cmd+K`)** trên desktop GPUI (tìm nhanh Phiên/Dự án/Nhãn/Nhóm/Workflow/Lịch tự động/Lệnh, hỗ trợ bỏ dấu tiếng Việt NFC/NFD & ghim trực tiếp)
- [x] `app`: Nâng cao trải nghiệm desktop — **Split Panes**, phím tắt tùy chỉnh và **Quote Reply** *(Nhịp 4E — module thuần `quote_reply.rs`, `shortcuts.rs`, `split_layout.rs`, modal phím tắt 2 tab, Quote Reply bar & sửa đoạn, lưới Split Panes đệ quy kéo thả & lưu `state.db`)*
- [ ] `core` + `app` + `server`: **Kanban Tasks** (trạng thái `todo`/`reopen`/`doing`/`review`/`done`, lọc theo project, liên kết nhiều session, chạy trực tiếp task với agent) *(tạm hoãn theo ưu tiên hiện tại)*
- [x] `core` + `app` + `server` + `web`: **Workflows nhiều bước — Nhịp 4C-1** (lõi `WorkflowEngine`, SQLite overlay `state.db` + read-only `hub.db`, CRUD templates, chạy/điều khiển runs, checkpoint card inline, dynamic auto-approve & Web Push trên Desktop GPUI + Mobile PWA)
- [x] `app` + `web`: **Workflows nhiều bước — Nhịp 4C-2** (`+ Chain steps` ngay trong Composer, UI sửa tail steps đang chạy, đổi project của run đang chạy & tích hợp Workflows vào Spotlight `Cmd+K`)
- [x] `core` + `app` + `server` + `web`: **Scheduled Automations — Nhịp 4D-1** (lõi `AutomationEngine`, lịch 5 loại `once`/`daily`/`weekly`/`monthly`/`interval` + múi giờ cục bộ, overlay an toàn `hub.db` read-only + `state.db`, REST `/api/automations*` + WS/Push & guard xóa session, tab `Schedules` + form cốt lõi trên Desktop GPUI & Mobile PWA)
- [x] `app` + `web`: **Scheduled Automations — Nhịp 4D-2** (UI nhiều khung giờ/ngày `timesOfDay`, nhiều mốc `once` `runAts`, ngày loại trừ `skipWeekdays`/`skipDates`, trình soạn chuỗi Follow-up Workflows/Steps, nút tắt Schedule trên Template & tích hợp Spotlight `Cmd+K`)

### Chặng 5 — Tích hợp GitHub/GitLab, Quản lý Project, Extensions & Vận hành *(Đang triển khai — đã xong 5A, 5B & 5C)*
- [x] `core` + `app` + `server` + `web`: **GitHub & GitLab PR/MR — Nhịp 5B** (lõi `gitforge` dùng `GitForgeHttpTransport` + overlay `state.db` giữ `hub.db` read-only, đa tài khoản PAT GitHub/GitLab tự host không bao giờ lộ token, watched repos + gợi ý repo local, poller nền 60s có `ETag` + backoff + Web Push chống spam, danh sách & chi tiết PR/MR, diff từng file on-demand, bình luận, approve/request-changes, merge có xác nhận, GitLab Cherry-pick có tự rollback nhánh tạm + liên kết cha–con parent–child lineage, nối tài khoản PAT đã lưu vào luồng Clone 5A trên cả Desktop GPUI và Mobile PWA)
- [x] `core` + `app` + `server` + `web`: **Quản lý Project & Editors — Nhịp 5A** (duyệt thư mục `$HOME`-jailed, import project có sẵn, tạo project mới kèm `git init`, clone từ Git URL + PAT tạm thời qua `GIT_ASKPASS` `0o700` có trạng thái live, mở Finder/Editor + nhảy dòng từ Diff chỉ cho máy host, gỡ đăng ký/ẩn/khôi phục/dọn project nhàn rỗi qua overlay `state.db` giữ `hub.db` read-only)
- [x] `core` + `app` + `server` + `web`: **Extensions & MCP/Skills — Nhịp 5C** (lõi `extensions` thuần 0 dependency mới: overlay `state.db` giữ `hub.db` read-only, Custom Subagents sync OpenCode/Codex/Antigravity + external discovery/import + `@handle` Composer preview & `hiddenContext`, Skills CRUD/duplicate/symlink sync/overlay `ModelBinding` 6 agent + `SkillModelHint` Undo, MCP Servers stdio/http với patcher JSONC/TOML giữ comment + backup `.bak` + cô lập secret project-scope + nhập JSON/JSONC + external discovery che secret + Probe `initialize`/`tools/list` qua `McpHttpTransport` & `setpgid`/`killpg`, 21 REST endpoints `/api/extensions/*`, đầy đủ màn hình 3 tab trên cả Desktop GPUI và Mobile PWA)
- [x] `core` + `app` + `web`: **Điều khiển giọng nói (Voice) — Nhịp 5D-1** (0 dependency mới, 0 endpoint HTTP/WS mới: lõi `crates/core/src/voice/` gồm settings `state.db`, sanitizer lọc code/markdown + khử `[[`/`]]`, parser lệnh thoại thuần Rust, `DesktopVoiceRuntime` + `MacOsSayBackend` `/usr/bin/say -f -` và ranh giới `DesktopSttBackend`/`NoopSttBackend`; Mobile PWA đầy đủ 2 chiều TTS + STT + lệnh thoại + tối ưu iOS Safari PWA + `web/dist/` nhúng lại; Desktop GPUI đầy đủ TTS, modal Cài đặt Voice, nút loa từng tin nhắn, Voice Status Strip, 4 lệnh Spotlight `Cmd+K` và hỗ trợ Split Panes)
- [x] `core` + `app`: **Điều khiển giọng nói (Voice) — Nhịp 5D-2** (Micro native Desktop qua macOS `Speech.framework` + `AVAudioEngine` trong `crates/core/src/voice/macos_stt.m`, nhúng `Info.plist` TCC vào `__TEXT,__info_plist` của binary `agent-desk`, 0 dependency mới, `DesktopVoiceRuntime::with_stt` có barge-in & echo guard 400ms, `voice_dispatch.rs` thuần Rust, nút Mic ở Composer/Subagent/New Session, `VoiceStatusStrip` có *interim transcript*, trạng thái TCC trực tiếp trong Settings & `VoiceSettings`, lệnh Spotlight `Voice: Start / Stop Listening`, và phím `Escape` hủy nghe)
- [ ] `core` + `app` + `server`: **Error Logs** (`errors.jsonl` có gom nhóm fingerprint, lọc `backend`/`frontend`/`agent`, resolve/resolve-all, nút tạo phiên "Debug with Agent")
- [ ] **Mục cân nhắc quyết định ở các chặng sau:** đồng bộ nhiều máy (`hub`/`node`), tự rebuild & restart từ UI, và click cửa sổ Antigravity qua macOS Accessibility (**AX**).

### UI — Làm mới giao diện Desktop GPUI (5 phần, đồng bộ tiếng Anh) *(Hoàn thành cả 5 phần trên các nhánh feat/ui-part1..5)*
- [x] `app`: **Phần 1 — Nền Design System + Khung 3 cột & Sidebar** *(spec `2026-12-19-ui-part1-design-system-and-sidebar-design.md`)* — theme 8 bảng màu × 2 chế độ + persistence, icon SVG nhúng qua `AssetSource`, UI kit thuần + widget, khung 3 cột kéo giãn có min–max/double-click reset, Sidebar mới bằng tiếng Anh (Recently finished, menu dự án `…`, footer `node:port`/`⌘`/sun-moon), modal Settings thống nhất với tab Appearance & General.
- [x] `app`: **Phần 2 — Session Inbox & `SessionCard` (Cột 2)** *(spec `2026-12-20-ui-part2-session-inbox-design.md`)* — `inbox_state.rs` + `inbox_view.rs` thuần `ThemeTokens`/`label_color_tokens`, header động + Filter Popover + Active Filter Pills + Project Auto-Approve bar + `Needs approval`, `SessionCard` / `SubSessionItem`, Session Context Menu, `Recently finished` sorting + `Show more` pagination, unread dot.
- [x] `app`: **Phần 3 — Chat Header, Markdown Stream, Thinking/ToolGroup & Diff Viewer (Cột 3)** *(spec `2026-12-20-ui-part3-chat-markdown-diff-design.md`)* — `markdown.rs` thuần Rust (0 crate mới), `diff_view.rs` theo `diff_*`, `chat_view.rs` với Chat Header tiếng Anh + inline rename (`Pencil`) + `Chat`/`Diff` toggle + smart tool summary + `Subagents` card & read-only footer. *Smoke test OK.*
- [x] `app`: **Phần 4 — Composer, Split Panes & Spotlight** *(spec `2026-12-20-ui-part4-composer-split-spotlight-design.md`)* — `ComposerTheme::from_tokens`, restyle Composer bar/quote bar/external notice/Spotlight modal/Split Panes & header controls sang `ThemeTokens` + Lucide SVGs + Markdown trong split panes + copy tiếng Anh.
- [x] `app`: **Phần 5 — Các màn phụ, Modal, Popover & đồng bộ toàn bộ 53 input** *(spec `2026-12-20-ui-part5-secondary-screens-modals-design.md`)* — `status_ink_for_hex`/`status_tint_for_hex`, `sync_all_input_themes`, retokenize toàn bộ `view.rs`, `workflow_view.rs`, `gitforge_view.rs`, `extensions_view.rs`, `project_manager_view.rs`, `automation_view.rs`, `desktop_ux_view.rs`, `voice_view.rs` (màu cứng prod `1.503 → 30`), gỡ `col3_is_legacy_dark` và `legacy_dark_guard`, chuyển menu Spotlight sang `"Quick Search (Spotlight)"`.
- [ ] `web`: **Phần 6 (tùy chọn)** — Mobile PWA.

---

## 7. Những điểm để ngỏ cho các chặng sau

- Từ Chặng 1 trở đi: tự xây bộ widget GPUI hay đưa thêm `gpui-component` vào `crates/app`.
- Ở Chặng 3: nhúng trực tiếp bản build của React PWA từ `agent-manager/web` hay thiết kế lại giao diện mobile riêng.
- Ở Chặng 5: quyết định giữ hay bỏ các tính năng đặc thù bản Go (multi-node sync, self-rebuild, desktop AX, Voice trên desktop).
