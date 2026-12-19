# Thiết kế Chặng 5A — Quản lý Project & Editors

- **Ngày:** 2026-12-19
- **Repo đích:** `agent-desk-with-rust`
- **Dự án tham chiếu:** `../agent-manager/internal/projectfs/`, `../agent-manager/internal/editors/`, `../agent-manager/internal/hub/projects.go`, `../agent-manager/internal/hub/editors.go`, `../agent-manager/internal/store/projects.go`
- **Phạm vi:** Nhịp **5A** — Quản lý Project & Editors (duyệt thư mục local, import project có sẵn, tạo project mới, clone từ Git URL có trạng thái live, mở thư mục Finder / mở project & file trong Editor cài trên máy, ẩn/xóa/hiện lại/dọn project nhàn rỗi).

---

## 1. Mục tiêu & Lý do (Intent & Why)

Đến trước Chặng 5A, `agent-desk` mới đọc danh sách `project` và `hidden_project` dạng read-only từ `~/.agent-manager/hub.db` rồi suy diễn thêm từ session; người dùng chưa thể:
- duyệt thư mục trên máy (`$HOME`-jailed) để import dự án có sẵn hoặc tạo dự án mới (kèm tùy chọn `git init`),
- clone kho Git từ xa có theo dõi tiến độ live,
- mở nhanh thư mục dự án trong Finder hoặc mở project/file (nhảy đúng dòng từ Git Diff) trong các Editor cài trên macOS,
- gỡ đăng ký, ẩn, khôi phục hoặc dọn các dự án nhàn rỗi mà không bao giờ ghi đè `hub.db` hay xóa file trên đĩa.

Chặng **5A** bổ sung đầy đủ vòng đời Project & Editors trên cả `core`, `server`, `web` (Mobile PWA) và `app` (Desktop GPUI), giữ tương thích ngược để Chặng 5B (GitHub/GitLab PAT Accounts & PR/MR) gắn thêm tài khoản lưu sẵn mà không cần đổi schema.

---

## 2. Các hướng tiếp cận đã cân nhắc (Approaches)

| Hướng tiếp cận | Mô tả | Đánh đổi |
| :--- | :--- | :--- |
| **Cách 1 (Đã chọn):** Clone trực tiếp từ Git URL + tùy chọn PAT dùng 1 lần (forward-compatible) | Hỗ trợ HTTPS/HTTP/SSH/SCP Git URL kèm ô Access Token (PAT) tạm thời chỉ dùng trong RAM qua script `GIT_ASKPASS` `0o700` tự xóa (RAII `Drop`), không lưu xuống DB và che `[REDACTED]` trong mọi log/lỗi. `Project` thêm sẵn `gitAccountId` và `remoteFullName` cho Chặng 5B. | Không chờ Chặng 5B mới có tính năng Clone; khi có tài khoản PAT ở Chặng 5B chỉ cần nối thêm selector mà không migrate dữ liệu. |
| **Cách 2:** Làm luôn tài khoản PAT GitHub/GitLab trước khi làm Clone | Triển khai quản lý đa tài khoản PAT trước rồi mới hỗ trợ Clone repo qua danh sách repo từ xa. | Phình phạm vi Chặng 5A quá lớn, đi ngược nhịp "từng chặng nhỏ, chắc" của dự án. |
| **Cách 3:** Tạm hoãn Clone cho tới Chặng 5B | Chỉ làm import/tạo mới/ẩn/dọn/Editors trong lượt này. | Thiếu tính năng Clone trong hạng mục Quản lý Project & Editors của lộ trình. |

**Lựa chọn:** **Cách 1** — đáp ứng trọn vẹn hạng mục **Quản lý Project & Editors**, an toàn và sẵn sàng nối tiếp sang Chặng 5B.

---

## 3. Goals, Non-Goals & Anti-Goals

### Goals
- **`crates/core`:**
  - Dùng lại dependency `url` đã có sẵn ở `[workspace.dependencies]` (không kéo thêm crate mới vào root `Cargo.toml`).
  - `models.rs`: mở rộng `Project` (`git_account_id`, `remote_full_name`), hằng số `PROJECT_SOURCE_*`, `DirEntry`, `DirListing`, `ProjectCloneStatus`, `ProjectCloneJob`, `EditorInfo`, `EditorsSnapshot`.
  - `settings_store.rs`: thêm helper `get/set_default_workspace_dir` và `get/set_default_editor`.
  - `projectfs.rs`: `ProjectFsService` khóa chặt trong `$HOME` (kiểm tra symlink đệ quy tối đa 40 tầng, chặn symlink treo thoát khỏi `$HOME`, bảo vệ `$HOME` và các thư mục nhạy cảm `.ssh`, `.gnupg`, `.agent-manager`, `.agent-desk`, `Library/Keychains`), `validate_project_name`, `parse_and_validate_clone_url`, `redact_secret`, `GitCloneRunner` trait + `DefaultGitCloneRunner` (Unix `process_group(0)`, timeout/cancel kill `-pid`, bounded buffer), `ProjectCloneManager` (chạy nền, chống trùng target đang clone, dọn job sau 15 phút, RAII `GIT_ASKPASS` `0o700`, `close()`/`Drop` dừng sạch).
  - `editors.rs`: catalog 12 editor (`cursor`, `vscode`, `antigravity`, `zed`, `windsurf`, `vscode-insiders`, `sublime`, `webstorm`, `goland`, `intellij`, `pycharm`, `xcode`), trait `EditorEnv` + `HostEditorEnv`, 3 kiểu nhảy dòng (`--goto file:line`, `file:line`, `--line line file`), `Xcode` mở thư mục qua `open -a`, `open_folder` mở Finder/file manager hệ điều hành.
  - `metadata.rs`, `projects.rs`, `workspace.rs`: lớp overlay ghi vào `state.db` cho `project`, `deleted_project` tombstone, `hidden_project` (`{"hidden": bool}` để giá trị `false` ghi đè được `hidden_project` read-only từ `hub.db`); `upsert_project`, `unregister_project` (gỡ kèm cascade xóa nhóm), `hide_project` (chặn khi có phiên/queue/workflow active), `unhide_project`, `clean_idle_projects` (bảo vệ project đang hoạt động), `resolve_default_workspace_dir`, `effective_hidden_projects_list`. Tái sử dụng chung helper `tombstone_sessions_tx` với `delete_session`.
- **`crates/server`:**
  - `WsServerMessage::ProjectCloneJobsUpdated` và `ServerUiEvent::{ProjectCloneJobsUpdated, EditorsUpdated}`.
  - 13 REST endpoint mới (tất cả yêu cầu auth):
    - `GET /api/fs/dirs`, `POST /api/projects/import-local`, `POST /api/projects/create-local`, `POST /api/projects/clone`, `DELETE /api/projects/{id}`, `POST /api/projects/delete`, `POST /api/projects/unhide`, `POST /api/projects/clean`, `PATCH /api/settings/workspace-dir`.
    - Host-local only (403 với remote/proxy): `POST /api/editors/refresh`, `PUT /api/settings/default-editor`, `POST /api/editors/open`, `POST /api/editors/open-folder`.
  - Mở rộng `StateResponse` với `defaultWorkspaceDir`, `projectCloneJobs`, `editors`, `hiddenProjects`.
  - Guard `is_local_client_request` chặt chẽ: loopback `ConnectInfo<SocketAddr>`, không có `Tailscale-User-*`, không có IP non-loopback trong `X-Forwarded-For` / `X-Real-IP` / `Forwarded`.
  - Tôn trọng `allowed_roots` khi được cấu hình trên import/create/clone/open-editor/open-folder.
  - Không bao giờ broadcast `EditorsSnapshot` qua `/ws`; phát `WsServerMessage::Resync` để từng client tự gọi `GET /api/state` qua guard host-local.
- **`web/` (Mobile PWA):**
  - Cập nhật `types.ts`, `api.ts`, `styles.css`.
  - Thêm `ProjectsSheet.tsx` 4 tab (**Import**, **Tạo mới**, **Clone Git**, **Quản lý**).
  - Nút **"Dự án"** (kèm badge khi có clone job đang chạy) trên `SessionInbox.tsx`.
  - Nút `Editor`/`Finder` trên `SessionDetail.tsx` và nút `Mở` file (+ nhảy dòng) trên `DiffPanel.tsx` chỉ hiện khi `editors.localSupported` và có editor.
- **`crates/app` (Desktop GPUI):**
  - Tách state thuần (`project_manager_state.rs`, test không cần GPU) khỏi view (`project_manager_view.rs`).
  - Modal 4 tab `ActiveModal::ProjectManager`, popover `ActiveHeaderPopover::EditorPicker`, 7 `ComposerView` input đăng ký đủ trong `capture_previous_focus` và xóa sạch `pm_clone_token_input` khi đóng modal.
  - Tích hợp vào Sidebar Dự án (`+ Thêm`, `Quản lý`, quick action `Editor` / `▾` / `Finder` / `Ẩn`), Chat Header (`Editor` / `▾` / `Finder`), Git Diff Viewer (`Mở` file & bấm số dòng `new_line`), và Spotlight `Cmd+K` (4 action mới).

### Non-Goals
- Không triển khai quản lý nhiều tài khoản PAT GitHub/GitLab hay duyệt/duyệt PR/MR (để ở Chặng 5B).
- Không xóa thư mục hay mã nguồn trên đĩa khi gỡ đăng ký, ẩn hoặc dọn project nhàn rỗi.
- Không mở file/editor từ thiết bị từ xa qua mạng LAN/Tailscale/ngrok.

### Anti-Goals
- **Không ghi vào `~/.agent-manager/hub.db`:** mọi thay đổi lưu 100% ở `~/.agent-desk/state.db`.
- **Không vi phạm ranh giới crate `AGENTS.md`:** `core` không phụ thuộc `gpui`/`axum`/`tokio`/`reqwest`; `server` không phụ thuộc `gpui`.
- **Không rò rỉ PAT hoặc tiến trình con:** token không lưu đĩa, không xuất hiện trong error/state; cả `EditorManager` và `ProjectCloneManager` đều giới hạn buffer stderr và thu hồi tiến trình sạch.
- **Không mở editor GUI thật hay chạy git clone qua mạng thật trong unit/integration test:** luôn tiêm mock `EditorEnv` và mock `GitCloneRunner`.

---

## 4. Các lựa chọn mặc định đã chốt
1. **Đường dẫn nhạy cảm được bảo vệ:** `$HOME` (chặn import/create/open-project, vẫn cho browse và làm `defaultWorkspaceDir`), `.ssh`, `.gnupg`, `.agent-manager`, `.agent-desk`, `Library/Keychains`.
2. **Giá trị `hidden_project` trong `state.db`:** lưu JSON `{"hidden": true|false}` (vẫn đọc được boolean thô) để có thể ghi đè `hidden_project` cũ trong `hub.db` read-only.
3. **Clone URL:** chỉ chấp nhận `https://`, `http://`, `ssh://` và cú pháp SCP `git@host:owner/repo[.git]`; từ chối `file://`, `ext::`, credentials nhúng trong URL HTTP/HTTPS, query/fragment, đường dẫn local, `..`, hoặc tham số bắt đầu bằng `-`.
4. **Hành vi `POST /api/projects/create-local` với `initGit`:** mặc định `true`; nếu `git init` thất bại thì tự xóa thư mục vừa tạo.

---

## 5. Cổng kiểm tra hoàn thành
- `cd web && npx tsc --noEmit && npm run build` (0 error, cập nhật sạch `web/dist/`).
- `cargo fmt --all -- --check` (0 diff).
- `cargo clippy --workspace --all-targets -- -D warnings` (0 warning, 0 error).
- `cargo test --workspace` (100% pass).
- `cargo build --bin agent-desk` (0 warning, 0 error).
- Đánh dấu hoàn thành **Quản lý Project & Editors** trong `docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md`.
