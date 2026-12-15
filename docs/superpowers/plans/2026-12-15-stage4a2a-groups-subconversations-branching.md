# Kế hoạch triển khai Chặng 4A-2a — Session Groups, Sub-conversations 1 cấp & Branching

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Hoàn thiện **Session Groups theo dự án**, **Sub-conversations 1 cấp**, và **Branching** (rẽ nhánh từ bất kỳ tin nhắn nào kèm handoff context) lưu bền qua lớp override/tombstone trong `~/.agent-desk/state.db` (giữ `~/.agent-manager/hub.db` 100% read-only) đồng bộ 2 chiều giữa **Desktop GPUI** và **Mobile PWA**.

**Architecture:**
- **`crates/core`:** Bổ sung `SessionBranchOrigin` & `Session.branch_origin` trong `models.rs`, đọc nhẹ `session_branch_origins` trong `hub_reader.rs`, tạo `branch.rs` (lọc bước, chuẩn hóa snapshot, đóng gói handoff prompt `<= 24KB` an toàn UTF-8), mở rộng `AcpManager::start_session_with_options` (`dispatched_prompt` + callback `on_created` ngoài khóa `state`), mở rộng `metadata.rs` với 5 bucket `state.db` (`session_group_def`, `deleted_group`, `session_group`, `session_parent`, `session_branch`), và cập nhật `workspace.rs` (hợp nhất group cả `inferred:*`, chuẩn hóa cây 1 cấp hậu hợp nhất, `load_session_messages_with_store`).
- **`crates/server`:** Thêm `groups` vào `StateResponse`, mở 7 PIN-protected REST routes (`/api/groups*`, `/api/sessions/{id}/{group,parent}`), mở rộng `POST /api/sessions` hỗ trợ `parentSessionId`, `groupId`, `branchFromSessionId`, `branchFromStepIndex`, dùng `load_session_messages_with_store` ở `GET /api/sessions/{id}/messages`, và phát `Resync` + `WorkspaceMetadataChanged`.
- **`crates/app`:** Nâng cấp `state.rs` (lọc `selected_group_id`, phân vùng Inbox theo Thread 1 cấp + thu gọn/mở rộng cha-con, `NewSessionDraft` cho sub-conversation/group/branch, `ActiveModal::{GroupManager, AttachParent}`, `ActiveHeaderPopover::Group`, `SpotlightItemKind::Group`) và dựng đầy đủ giao diện GPUI + đồng bộ trong `view.rs`.
- **`web/` & `web/dist/`:** Cập nhật `types.ts`, `api.ts` (7 API mới + mở rộng `createSession` + mã lỗi mới), `App.tsx`, `SessionInbox.tsx`, `SessionDetail.tsx`, `NewSessionSheet.tsx`, `SettingsSheet.tsx`, `styles.css`, và build lại `web/dist/`.

**Tech Stack:** Rust `2024`, GPUI `0.2.2`, `rusqlite 0.32`, `tokio 1`, `axum 0.8`, React 19, TypeScript 5, Vite 6 (**0 dependency mới trên toàn workspace**).

**Spec:** [2026-12-15-stage4a2a-groups-subconversations-branching-design.md](../specs/2026-12-15-stage4a2a-groups-subconversations-branching-design.md)

## Global Constraints
- **0 dependency ngoài mới:** Không sửa phiên bản hay thêm crate/package vào `Cargo.toml`, `Cargo.lock`, `crates/{core,server,app}/Cargo.toml`, hoặc `web/package.json`.
- **Biên phụ thuộc (`AGENTS.md`):** `crates/core` chỉ dùng `std`, `rusqlite`, `serde`, `serde_json` (cấm `gpui`, `tokio`, `axum`, `rand`); `crates/server` cấm `gpui`.
- **Bảo toàn dữ liệu gốc:** `~/.agent-manager/hub.db` luôn mở `SQLITE_OPEN_READ_ONLY`; không sửa/xóa dữ liệu hội thoại trong `~/.gemini/antigravity/`.
- **Tương thích ngược chữ ký:** Giữ nguyên `WorkspacePaths`, `load_workspace_snapshot`, `load_session_messages` (ủy quyền sang `load_session_messages_with_store(..., None)`), `SessionGroup { id, project_id, name }`, `AcpManager::{start_session, start_session_with_model}`, `AcpEvent::SessionCreated`, và `POST /api/sessions` trả `202 Accepted { "accepted": true }`.
- **An toàn sản phẩm & IME:** Không `unwrap()`/`expect()` trong code sản phẩm; mọi chỉ số/bộ đếm dùng `saturating_*`; cắt chuỗi UTF-8 an toàn theo biên `char`; giữ nguyên bảo vệ IME tiếng Việt trên GPUI (`is_composing_ime()`) và Web (`compositionstart`/`compositionend`); Mobile PWA cấm `window.confirm()` / `window.prompt()`.
- **Thứ tự khóa & cô lập handoff:** Không giữ khóa `AcpManager::state` hay `ServerLiveState` trong lúc chạy callback `on_created` ghi `state.db` hoặc phát `Resync`; không để lộ `[AGENT_MANAGER_HANDOFF_START]` ra `SessionCreated`, tiêu đề synthetic, bong bóng live, hay lịch sử chat.
- **Cổng macOS & Quality Gates:** Trên macOS cần `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` khi chạy `cargo` và `git`. Cuối mỗi task và trước khi kết thúc phải đạt 0 lỗi / 0 warning qua `cargo fmt`, `cargo clippy -- -D warnings`, `cargo test`, `cargo build`, kèm `npm --prefix web run typecheck && npm --prefix web run build`.

## Review Focus
1. **Tombstone & dọn dẹp cho Group/Parent nguồn `hub.db`:** Đổi tên/xóa nhóm từ `hub.db`, chuyển dự án phiên ghi tombstone `session_group = None`, tách phiên cha từ `hub.db` (`session_parent = None`), và xóa phiên cha tự tách con — tất cả không sửa byte nào của `hub.db` → ghim test ở **Task 2 & Task 3**.
2. **Handoff UTF-8 24KB, bỏ nested marker & đọc snapshot trước khi có `transcript.jsonl`:** Rẽ nhánh từ phiên đã có `is_branch_context` / nội dung tiếng Việt dài `> 24_000` bytes không panic, tách sạch `dispatched_prompt` khỏi `SessionCreated.prompt`, và `load_session_messages_with_store` trả ngay snapshot nhánh từ `state.db` kể cả khi Antigravity chưa tạo `transcript.jsonl` → ghim test ở **Task 1, Task 2 & Task 3**.
3. **Bất biến 1 cấp & ánh xạ dự án `inferred:*`:** Chặn tự trỏ mình, gắn vào phiên đang là con, gắn phiên đang có con làm con; chuẩn hóa tạo sub-conversation/branch từ phiên con lên phiên gốc; xóa `group_id` trên phiên con; và ánh xạ read-time nhóm `inferred:<name>` sang dự án quản lý `hub.db` trùng tên mà không xóa bản ghi `state.db` → ghim test ở **Task 2 & Task 3**.
4. **Phân vùng Inbox theo Thread 1 cấp & ưu tiên hiển thị khi lọc:** Phiên con đang `Running` hoặc được `Pinned` kéo cả thread cha-con vào `Đang hoạt động` / `Đã ghim`; bộ lọc chỉ khớp phiên con tự promote phiên con đó lên cấp ngoài; lọc theo `Group` giữ cả phiên gốc thuộc nhóm lẫn các phiên con của nó → ghim test ở **Task 4**.
5. **Cổng bảo vệ API, đồng bộ 2 chiều & Mobile PWA không dialog chặn:** 7 route mới yêu cầu PIN (`401`) và trả `503` khi thiếu store; `POST /api/sessions` chặn `400 unsupported_agent` / `400 empty_branch_snapshot` / `400 session_project_mismatch`; mọi mutation phát `Resync` + `WorkspaceMetadataChanged`; Mobile PWA 0 `window.confirm`/`window.prompt` và giữ đủ IME guard → ghim test ở **Task 3, Task 5 & Task 6**.

## Tổng quan cấu trúc file & 6 Task

| Task | Crate / Thư mục | Trọng tâm & File chính |
| :--- | :--- | :--- |
| **Task 1** | `crates/core` | `models.rs` (`SessionBranchOrigin`, `Session.branch_origin`), `hub_reader.rs` (`session_branch_origins`), tạo `branch.rs` (handoff 24KB + snapshot normalization), `acp/manager.rs` (`StartSessionOptions`, `start_session_with_options`), `lib.rs`. |
| **Task 2** | `crates/core` | `metadata.rs` (5 bucket `state.db` cho group/parent/branch + CRUD + cập nhật `set_session_project`/`delete_session`), `workspace.rs` (merge group + `inferred:*`, `normalize_session_hierarchy_and_groups`, `load_session_messages_with_store`). |
| **Task 3** | `crates/server` | `routes.rs` (`StateResponse.groups`, 7 routes mới, mở rộng `POST /api/sessions`, `get_session_messages`, error mapping, `Resync`), integration tests `tests/http_ws_api.rs`. |
| **Task 4** | `crates/app` | `state.rs` (`selected_group_id`, `collapsed_parent_ids`, `BranchDraftSource`, `NewSessionDraft`, `ActiveModal`/`ActiveHeaderPopover`/`GroupFormState`, thread-based `partitioned_sessions` & `InboxRow`, `SpotlightItemKind::Group`) + arm match tối thiểu ở `view.rs` nếu cần biên dịch. |
| **Task 5** | `crates/app` | `view.rs` (`group_name_input`, Sidebar nhóm dưới project + `GroupManager` modal, Inbox cây 1 cấp + pill nhóm, Chat Header Group/Phiên con/Gắn-Tách cha + `AttachParent` modal, banner `Nhánh từ ...`, nút `Rẽ nhánh` trên tin nhắn + draft composer, `SessionCreated` hydration). |
| **Task 6** | `web/` & `web/dist/` | `types.ts`, `api.ts`, `App.tsx`, `SessionInbox.tsx`, `SessionDetail.tsx`, `NewSessionSheet.tsx`, `SettingsSheet.tsx`, `styles.css`, rebuild `web/dist/`, chạy đủ cổng kiểm tra. |

---

### Task 1: `crates/core` — `SessionBranchOrigin`, `branch.rs` Handoff & `AcpManager::start_session_with_options`

**Files:**
- Modify: `crates/core/src/models.rs`
- Modify: `crates/core/src/hub_reader.rs`
- Create: `crates/core/src/branch.rs`
- Modify: `crates/core/src/acp/manager.rs`
- Modify: `crates/core/src/lib.rs`

**Interfaces:**
- **Produces (`models.rs`):**
  - `pub struct SessionBranchOrigin { pub source_session_id: String, pub source_session_title: String, pub source_step_index: i64, pub snapshot_count: usize, pub created_at_ms: i64 }` (`#[serde(rename_all = "camelCase", default)]`, `createdAt` alias `createdAtMs`/`created_at_ms`).
  - `Session.branch_origin: Option<SessionBranchOrigin>` (`#[serde(default, skip_serializing_if = "Option::is_none")]`).
- **Produces (`hub_reader.rs`):**
  - `HubData.session_branch_origins: HashMap<String, SessionBranchOrigin>` (đọc nhẹ chỉ trường `origin` của bucket `session_branch`, không deserialize `snapshotMessages`).
- **Produces (`branch.rs`):**
  - `pub const MAX_BRANCH_HANDOFF_BYTES: usize = 24_000;`
  - `pub const MAX_HANDOFF_FILES: usize = 20;`
  - `pub fn filter_messages_up_to_step(messages: &[ChatMessage], up_to_step: i64) -> Vec<ChatMessage>`
  - `pub fn normalize_branch_snapshot(new_session_id: &str, messages: &[ChatMessage]) -> Vec<ChatMessage>`
  - `pub fn strip_nested_handoff_blocks(text: &str) -> String`
  - `pub fn build_branch_handoff_prompt(target_agent: AgentType, snapshot_messages: &[ChatMessage], user_prompt: &str) -> (String, bool)`
- **Produces (`acp/manager.rs`):**
  - `pub struct StartSessionOptions { pub model: Option<String>, pub dispatched_prompt: Option<String>, pub on_created: Option<Box<dyn FnOnce(&str) + Send>> }` (implement `Default`).
  - `pub fn start_session_with_options(&self, workspace_path: String, prompt: String, options: StartSessionOptions) -> Result<(), CoreError>` (gọi `on_created(&session_id)` ngoài khóa `inner.state` và trước `AcpEvent::SessionCreated`; truyền `dispatched_prompt.unwrap_or(prompt)` cho `execute_prompt_turn`).

- [ ] **Step 1: Viết unit tests FAIL cho `models`, `hub_reader`, `branch.rs`, và `start_session_with_options`**

  - Trong `models.rs` & `hub_reader.rs`:
    - `session_branch_origin_serde_roundtrips_and_omits_none`: xác nhận `Session.branch_origin: None` không serialize key `"branchOrigin"`, và `Some(SessionBranchOrigin { .. })` roundtrip camelCase (`sourceSessionId`, `sourceSessionTitle`, `sourceStepIndex`, `snapshotCount`, `createdAt`).
    - `read_hub_data_loads_session_branch_origins_without_failing_on_corrupt_rows`: chèn 1 bản ghi `session_branch` hợp lệ và 1 bản ghi JSON hỏng vào `hub.db`; xác nhận `data.session_branch_origins` chứa đúng `origin` hợp lệ và không làm fail `read_hub_data`.
  - Trong `branch.rs`:
    - `filter_and_normalize_branch_snapshot_preserves_order_and_negative_steps`: lọc `step_index <= up_to_step` (gồm cả `is_branch_context` bước âm), chuẩn hóa `id = "{sid}:branch:{i}"`, `step_index = i - n`, `is_branch_context = true`.
    - `build_branch_handoff_prompt_strips_nested_markers_extracts_files_and_caps_utf8_24kb`: kiểm tra loại bỏ `[AGENT_MANAGER_HANDOFF_START]...[AGENT_MANAGER_HANDOFF_END]` lồng nhau, gom tối đa `20` file path từ `tool_args`, cắt khối tiếng Việt `> 24_000` bytes an toàn trên biên `char` ưu tiên giữ lượt gần mốc rẽ nhánh nhất, và trả `(user_prompt, false)` khi không có lượt/file hợp lệ.
  - Trong `acp/manager.rs`:
    - `start_session_with_options_runs_on_created_outside_lock_before_event_and_dispatches_separate_prompt`: dùng fake ACP subprocess; trong `on_created(&sid)` kiểm tra có thể gọi phương thức cần khóa hoặc ghi cờ chứng minh chạy **trước** `AcpEvent::SessionCreated`, `SessionCreated.prompt` giữ đúng `display_prompt`, còn RPC `"session/prompt"` gửi tới fake subprocess nhận `dispatched_prompt` chứa `[AGENT_MANAGER_HANDOFF_START]`.

- [ ] **Step 2: Chạy test xác nhận FAIL**

  Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-core`
  Expected: FAIL do chưa có `SessionBranchOrigin`, `branch.rs`, và `start_session_with_options`.

- [ ] **Step 3: Triển khai `models.rs`, `hub_reader.rs`, `branch.rs`, `acp/manager.rs`, và khai báo `pub mod branch;` trong `lib.rs`**

  - Bổ sung `SessionBranchOrigin` và `Session.branch_origin` trong `models.rs` (cập nhật `..Session::default()` nếu có struct literal nào không dùng default).
  - Trong `hub_reader.rs`: truy vấn nhẹ `SELECT id, json_extract(payload, '$.origin') FROM kv_records WHERE bucket = 'session_branch'` (nếu `json_extract` lỗi hoặc payload lỗi -> ghi warning, bỏ qua dòng lỗi) và điền `data.session_branch_origins`.
  - Tạo `crates/core/src/branch.rs`: triển khai đầy đủ `filter_messages_up_to_step`, `normalize_branch_snapshot`, `strip_nested_handoff_blocks`, `build_branch_handoff_prompt` (dùng chung marker `[AGENT_MANAGER_HANDOFF_START]` / `[AGENT_MANAGER_HANDOFF_END]` với `antigravity.rs`, trích đường dẫn file từ `tool_args` tương tự logic `gitdiff`/JSON path extractor, giữ ngân sách `<= 24_000` bytes an toàn UTF-8).
  - Trong `acp/manager.rs`: thêm `StartSessionOptions` & `start_session_with_options`, ủy quyền `start_session` và `start_session_with_model` sang nó; cập nhật `run_start_session_worker` gọi `on_created(&session_id)` sau khi `create_session_and_register` nhả `inner.state` và trước `emit_event(SessionCreated)`, sau đó truyền `dispatched_prompt.unwrap_or(prompt)` vào `execute_prompt_turn`.

- [ ] **Step 4: Chạy fmt, clippy, unit test toàn workspace**

  Run:
  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-core
  ```
  Expected: PASS (0 error, 0 warning).

- [ ] **Step 5: Commit Task 1**

  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git add crates/core/src/lib.rs crates/core/src/models.rs crates/core/src/hub_reader.rs crates/core/src/branch.rs crates/core/src/acp/manager.rs
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git commit -m "feat(core): add branch handoff prompt, SessionBranchOrigin, and ACP start_session_with_options"
  ```

---

### Task 2: `crates/core` — `state.db` Groups/Parent/Branch CRUD & Hợp nhất `workspace.rs`

**Files:**
- Modify: `crates/core/src/metadata.rs`
- Modify: `crates/core/src/workspace.rs`

**Interfaces:**
- **Consumes:** Task 1 (`models::SessionBranchOrigin`, `hub_reader::HubData.session_branch_origins`, `branch::normalize_branch_snapshot`).
- **Produces (`metadata.rs`):**
  - Hằng số: `pub const MAX_GROUP_NAME_CHARS: usize = 48;`
  - Mở rộng `StateOverrides`: thêm `groups: HashMap<String, SessionGroup>`, `deleted_groups: HashSet<String>`, `session_groups: HashMap<String, Option<String>>`, `session_parents: HashMap<String, Option<String>>`, `session_branch_origins: HashMap<String, SessionBranchOrigin>`.
  - Helpers quan hệ:
    - `pub fn resolve_root_session_id(sessions: &[Session], session_id: &str) -> Option<String>`
    - `pub fn session_belongs_to_project(sess: &Session, proj: &Project) -> bool`
    - `pub fn normalize_session_hierarchy_and_groups(sessions: &mut [Session], groups: &[SessionGroup], projects: &[Project])`
  - CRUD Groups:
    - `pub fn create_group(store: &SettingsStore, snapshot: &WorkspaceSnapshot, project_id: &str, name: &str, session_ids: &[String], now_ms: i64) -> Result<SessionGroup, MetadataError>`
    - `pub fn rename_group(store: &SettingsStore, snapshot: &WorkspaceSnapshot, group_id: &str, name: &str, now_ms: i64) -> Result<SessionGroup, MetadataError>`
    - `pub fn delete_group(store: &SettingsStore, snapshot: &WorkspaceSnapshot, group_id: &str, now_ms: i64) -> Result<(), MetadataError>`
    - `pub fn set_group_sessions(store: &SettingsStore, snapshot: &WorkspaceSnapshot, group_id: &str, session_ids: &[String], now_ms: i64) -> Result<SessionGroup, MetadataError>`
    - `pub fn set_session_group(store: &SettingsStore, snapshot: &WorkspaceSnapshot, session_id: &str, group_id: Option<&str>, now_ms: i64) -> Result<String, MetadataError>`
  - CRUD Parent & Branch:
    - `pub fn set_session_parent(store: &SettingsStore, snapshot: &WorkspaceSnapshot, child_id: &str, parent_id: Option<&str>, now_ms: i64) -> Result<(), MetadataError>`
    - `pub fn link_new_session_parent_raw(store: &SettingsStore, child_id: &str, parent_id: &str, now_ms: i64) -> Result<(), CoreError>`
    - `pub fn link_new_session_group_raw(store: &SettingsStore, session_id: &str, group_id: &str, now_ms: i64) -> Result<(), CoreError>`
    - `pub fn save_session_branch_and_parent(store: &SettingsStore, new_session_id: &str, parent_session_id: &str, origin: SessionBranchOrigin, snapshot_messages: &[ChatMessage], now_ms: i64) -> Result<(), CoreError>`
    - `pub fn load_state_branch_snapshots(store: &SettingsStore, session_id: &str) -> Result<Option<Vec<ChatMessage>>, CoreError>`
- **Produces (`workspace.rs`):**
  - `pub fn load_session_messages_with_store(paths: &WorkspacePaths, session: &Session, store: Option<&SettingsStore>) -> Result<Vec<ChatMessage>, CoreError>`
  - Re-export `normalize_session_hierarchy_and_groups` từ `metadata.rs` nếu cần cho `server` & `app`.

- [ ] **Step 1: Viết bộ unit tests FAIL trong `metadata.rs` & `workspace.rs`**

  - `group_crud_validates_bounds_duplicates_project_mismatch_and_shadows_hub_db`:
    - Tạo nhóm trên cả `hub.db` project lẫn `inferred:*` project, sinh ID `grp_<12hex>`, chặn `> 48` chars / `\0` (`invalid_group`), chặn trùng tên hoa/thường trong cùng project (`duplicate_group`), cho phép trùng tên ở project khác, chặn gán phiên khác project (`session_project_mismatch`).
    - Đổi tên và xóa nhóm gốc `hub.db` (ghi `deleted_group` + `session_group = None` cho phiên thành viên), kiểm tra `hub.db` không đổi bytes.
    - Kiểm tra `set_session_project` ghi tombstone `session_group = None` xóa sạch `group_id` từ `hub.db`.
  - `session_parent_enforces_one_level_invariant_clears_group_and_detaches_on_parent_delete`:
    - Chặn tự trỏ mình, chặn gắn vào phiên đang là con, chặn gắn phiên đang có con làm con (`invalid_session_parent`), chặn ID thiếu (`session_not_found`).
    - Gắn con thành công ghi `session_parent = Some(pid)` + `session_group = None`; tách cha (`None`/`""`) đè sạch `session_parent` từ `hub.db`.
    - `delete_session` xóa sạch `session_group`, `session_parent`, `session_branch` của phiên bị xóa trong `state.db`, và snapshot sau đó tự tách phiên con về độc lập.
  - `workspace_snapshot_remaps_inferred_groups_normalizes_hierarchy_and_reads_branch_origins`:
    - Nhóm `state.db` mang `project_id = "inferred:alpha"` tự ánh xạ read-time sang project quản lý `hub.db` tên `"Alpha"` khi `inferred:alpha` không còn; nhóm thuộc project tạm hết phiên bị ẩn khỏi `snapshot.groups` nhưng không bị xóa khỏi `state.db`.
    - `normalize_session_hierarchy_and_groups` cắt vòng lặp cha-con, làm phẳng dữ liệu 2 cấp cũ thành 1 cấp, xóa `group_id` trên phiên con, và gán `branch_origin` từ cả `hub.db` lẫn `state.db`.
  - `load_session_messages_with_store_returns_state_branch_snapshots_before_and_after_transcript`:
    - Ghi `save_session_branch_and_parent` vào `state.db`; kiểm tra khi chưa có `transcript.jsonl` trên đĩa vẫn trả đúng `snapshotMessages` (`is_branch_context == true`, `step_index < 0`); sau khi có `transcript.jsonl` trả `[snapshotMessages..., tx_msgs...]`; nếu không có trong `state.db` fallback sang `hub.db`.

- [ ] **Step 2: Chạy test xác nhận FAIL**

  Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-core`
  Expected: FAIL do chưa có các hàm và trường mới.

- [ ] **Step 3: Triển khai `metadata.rs` và `workspace.rs`**

  - Mở rộng `metadata.rs` với 5 bucket `session_group_def`, `deleted_group`, `session_group`, `session_parent`, `session_branch` (đọc nhẹ chỉ trường `origin` trong `read_state_overrides_tx` để tránh parse `snapshotMessages` lúc tải workspace, đọc đủ `snapshotMessages` trong `load_state_branch_snapshots`), toàn bộ hàm CRUD nguyên tử trong `with_transaction`, và cập nhật `set_session_project` + `delete_session` + `apply_state_overrides_to_session`.
  - Cập nhật `workspace.rs`: hợp nhất `groups` với ánh xạ `inferred:<name_key>` sang project quản lý trùng tên khi có, gọi `normalize_session_hierarchy_and_groups` sau khi hợp nhất phiên, và triển khai `load_session_messages_with_store` (giữ `load_session_messages` ủy quyền với `None`).

- [ ] **Step 4: Chạy fmt, clippy, unit test**

  Run:
  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy -p agent-desk-core --all-targets -- -D warnings
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-core
  ```
  Expected: PASS (0 error, 0 warning).

- [ ] **Step 5: Commit Task 2**

  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git add crates/core/src/metadata.rs crates/core/src/workspace.rs
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git commit -m "feat(core): add state.db session groups, 1-level parent, branch storage, and workspace merge"
  ```

---

### Task 3: `crates/server` — 7 REST Routes Groups/Parent, Mở rộng `POST /api/sessions` & `Resync`

**Files:**
- Modify: `crates/server/src/routes.rs`
- Modify: `crates/server/tests/http_ws_api.rs`

**Interfaces:**
- **Consumes:** Task 1 (`SessionBranchOrigin`, `branch::*`, `AcpManager::start_session_with_options`, `StartSessionOptions`), Task 2 (`metadata::{create_group, rename_group, delete_group, set_group_sessions, set_session_group, set_session_parent, resolve_root_session_id, session_belongs_to_project, normalize_session_hierarchy_and_groups, link_new_session_parent_raw, link_new_session_group_raw, save_session_branch_and_parent}`, `workspace::load_session_messages_with_store`).
- **Produces (`routes.rs`):**
  - `StateResponse.groups: Vec<SessionGroup>`
  - 7 PIN-protected REST routes:
    - `GET /api/groups` -> `200 { "groups": Vec<SessionGroup> }`
    - `POST /api/groups` (`{ projectId, name, sessionIds? }`) -> `201 SessionGroup`
    - `PUT /api/groups/{id}` (`{ name }`) -> `200 SessionGroup`
    - `DELETE /api/groups/{id}` -> `200 { "ok": true }`
    - `PUT /api/groups/{id}/sessions` (`{ sessionIds }`) -> `200 { "group": SessionGroup }`
    - `PUT /api/sessions/{id}/group` (`{ groupId }`) -> `200 Session`
    - `PUT /api/sessions/{id}/parent` (`{ parentSessionId }`) -> `200 Session`
  - Mở rộng `CreateSessionRequest` (`POST /api/sessions` vẫn trả `202 Accepted { "accepted": true }`): thêm `agentType?: String`, `parentSessionId?: String`, `groupId?: String`, `branchFromSessionId?: String`, `branchFromStepIndex?: i64`.
  - Cập nhật `get_session_messages` dùng `load_session_messages_with_store` và `merge_live_sessions_with_overrides` chạy thêm `normalize_session_hierarchy_and_groups`.
  - Mã lỗi HTTP nhất quán: `400` (`invalid_group`, `session_project_mismatch`, `invalid_session_parent`, `invalid_branch`, `empty_branch_snapshot`, `unsupported_agent`, `invalid_project`), `404` (`group_not_found`, `project_not_found`, `session_not_found`), `409` (`duplicate_group`).

- [ ] **Step 1: Viết integration tests FAIL trong `crates/server/tests/http_ws_api.rs`**

  - `groups_and_parent_routes_enforce_auth_503_validation_and_emit_resync`:
    - Kiểm tra cả 7 route mới trả `401` khi thiếu PIN và `503` khi `settings_store: None`.
    - Test `GET/POST/PUT/DELETE /api/groups`, `PUT /api/groups/{id}/sessions`, `PUT /api/sessions/{id}/group`, `PUT /api/sessions/{id}/parent`: kiểm tra `201`/`200`, `409 duplicate_group`, `400 session_project_mismatch`, `400 invalid_session_parent` (lồng 2 cấp & tự trỏ mình), `StateResponse.groups`, phát `WsServerMessage::Resync` + `ServerUiEvent::WorkspaceMetadataChanged`, và xác nhận file `hub.db` nguyên vẹn.
  - `create_session_supports_subconversation_group_and_branching_with_state_db_snapshots`:
    - Chạy server với fake `agy acp` subprocess (theo pattern sẵn có trong test ACP):
    - Kiểm tra `POST /api/sessions` với `branchFromSessionId` thiếu `branchFromStepIndex` (`400 invalid_branch`), `agentType: "opencode"` (`400 unsupported_agent`), `branchFromStepIndex` không có tin nhắn nào (`400 empty_branch_snapshot`).
    - Kiểm tra `POST /api/sessions` rẽ nhánh hợp lệ từ phiên nguồn (kể cả phiên nguồn đọc từ `hub.db`): nhận `202 Accepted`, nhận `SessionCreated` mang prompt sạch + `Resync`, `GET /api/state` thấy phiên mới có `parentSessionId` = gốc của nguồn và `branchOrigin` đúng, `GET /api/sessions/{new_id}/messages` trả ngay các tin nhắn `isBranchContext: true` từ `state.db`, còn fake ACP subprocess nhận `dispatched_prompt` chứa `[AGENT_MANAGER_HANDOFF_START]`.
    - Kiểm tra `POST /api/sessions` với `parentSessionId` (tự quy về phiên gốc) và `groupId` (chặn `400 session_project_mismatch` khi sai workspace).

- [ ] **Step 2: Chạy integration test xác nhận FAIL**

  Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-server`
  Expected: FAIL do chưa có các route và field mới.

- [ ] **Step 3: Triển khai `crates/server/src/routes.rs`**

  - Bổ sung `groups: Vec<SessionGroup>` vào `StateResponse` và chạy `normalize_session_hierarchy_and_groups` trong `merge_live_sessions_with_overrides` (nhận thêm `groups` & `projects`).
  - Đăng ký 7 route mới trong `build_router` (dưới `require_auth`) và triển khai 7 handler gọi `crates/core::metadata::*` trên `spawn_blocking`, cập nhật `map_metadata_error` cho đầy đủ mã lỗi mới, phát `emit_metadata_resync(&state)`.
  - Cập nhật `get_session_messages` dùng `load_session_messages_with_store(&paths, &session, state.settings_store.as_deref())`.
  - Mở rộng `create_session`: validate `agentType`, `branchFromSessionId`/`branchFromStepIndex`, `parentSessionId`, `groupId` đồng bộ trước khi dispatch; truyền `StartSessionOptions { model, dispatched_prompt, on_created }` vào `state.acp.start_session_with_options(...)`; trong `on_created(new_sid)` ghi `state.db` và gọi `emit_metadata_resync(&state)`.

- [ ] **Step 4: Chạy fmt, clippy, và test toàn server**

  Run:
  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-server
  ```
  Expected: PASS (0 error, 0 warning).

- [ ] **Step 5: Commit Task 3**

  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git add crates/server/src/routes.rs crates/server/tests/http_ws_api.rs
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git commit -m "feat(server): add session groups, parent, and branching REST APIs with Resync"
  ```

---

### Task 4: `crates/app` — Pure State Nhóm, Thread 1 cấp Inbox, Draft Rẽ nhánh & Spotlight Group

**Files:**
- Modify: `crates/app/src/state.rs`
- Modify *(chỉ arm match tối thiểu nếu `ActiveModal`/`ActiveHeaderPopover`/`InboxRow`/`SpotlightItemKind` exhaustive match yêu cầu để biên dịch)*: `crates/app/src/view.rs`

**Interfaces:**
- **Consumes:** Task 1 (`SessionBranchOrigin`), Task 2 (`StateOverrides`, `normalize_session_hierarchy_and_groups`).
- **Produces (`state.rs`):**
  - `pub struct BranchDraftSource { pub session_id: String, pub session_title: String, pub step_index: i64, pub preview_snippet: String, pub snapshot_count: usize }`
  - Mở rộng `NewSessionDraft`: thêm `parent_session_id: Option<String>`, `parent_session_title: Option<String>`, `group_id: Option<String>`, `group_name: Option<String>`, `branch_source: Option<BranchDraftSource>`.
  - `ActiveModal` thêm: `GroupManager { project_id: String }`, `AttachParent { session_id: String }`.
  - `ActiveHeaderPopover` thêm: `Group`.
  - `pub struct GroupFormState { pub editing_group_id: Option<String>, pub pending_delete_group_id: Option<String>, pub member_session_ids: HashSet<String> }` kèm helper reset/start_edit/request_delete/cancel_delete.
  - `InboxRow::Session` bổ sung metadata hiển thị cây 1 cấp (`is_child: bool`, `child_count: usize`, `children_collapsed: bool`).
  - `SpotlightItemKind` thêm: `Group { group_id: String, project_name: String }`.
  - Trường & methods mới trên `WorkspaceState`:
    - `selected_group_id: Option<String>`, `collapsed_parent_ids: HashSet<String>`, `group_form: GroupFormState`
    - `groups_for_project_name(&self, project_name: &str) -> Vec<&SessionGroup>`
    - `resolve_project_id_for_name(&self, project_name: &str) -> Option<String>`
    - `select_group(&mut self, group_id: Option<String>)`, `select_group_from_spotlight(&mut self, group_id: &str, project_name: &str)`
    - `toggle_parent_collapsed(&mut self, parent_id: &str)`
    - `begin_sub_session_draft(&mut self, parent_session_id: &str) -> bool`
    - `begin_branch_session_draft(&mut self, source_session_id: &str, step_index: i64, preview_snippet: String, snapshot_count: usize) -> bool`
    - `valid_parent_candidates_for(&self, session_id: &str) -> Vec<&Session>`
    - `can_attach_parent(&self, session_id: &str) -> bool`
    - `child_sessions_of(&self, parent_id: &str) -> Vec<&Session>`
  - Cập nhật `partitioned_sessions` & `build_inbox_rows` sang phân vùng theo **Thread 1 cấp** (đẩy thread lên `Đã ghim`/`Đang hoạt động` nếu cha **hoặc** con được ghim/đang chạy; promote phiên con khi chỉ con khớp filter; tự mở rộng cha khi đang chọn con); cập nhật `replace_snapshot_with_overrides` chạy `normalize_session_hierarchy_and_groups` trên `synthetic_sessions`, tự xóa `selected_group_id` nếu nhóm bị xóa, và giữ `group_id`/`parent_session_id` hợp lệ.

- [ ] **Step 1: Viết unit tests FAIL trong `crates/app/src/state.rs`**

  - `thread_partitioning_promotes_parent_with_running_or_pinned_child_and_handles_collapse`:
    - Phiên cha `Idle` có phiên con `Running` → cả thread nằm cùng nhau ở `Đang hoạt động` với `child_count == 1`, `is_child == false` rồi `is_child == true`.
    - Phiên cha không ghim có phiên con được ghim → cả thread vào `Đã ghim`.
    - `toggle_parent_collapsed` ẩn dòng con khi không chọn con, nhưng tự bung dòng con khi `selected_session_id` là con.
    - Khi bộ lọc Lifecycle/Label chỉ khớp phiên con (cha không khớp) → phiên con được promote thành dòng cấp ngoài (`is_child == false`) để không bị ẩn.
  - `group_filter_keeps_grouped_roots_and_their_children_and_clears_when_removed`:
    - Chọn `selected_group_id` giữ phiên gốc có `group_id == gid` **và** các phiên con của nó; đổi sang project khác hoặc xóa nhóm trong `replace_snapshot_with_overrides` tự reset `selected_group_id = None`.
  - `spotlight_finds_groups_and_jumps_clearing_competing_filters`:
    - `build_spotlight_rows` khớp truy vấn tiếng Việt với `SpotlightItemKind::Group` và tăng điểm cho phiên thuộc nhóm qua `secondaries`; `select_group_from_spotlight` đặt `selected_project` + `selected_group_id` và xóa `selected_label_id`/`selected_lifecycle`/`only_active`.
  - `draft_helpers_for_sub_session_branch_and_parent_candidates_enforce_one_level`:
    - `begin_sub_session_draft` từ phiên con tự quy `parent_session_id` về phiên gốc; `begin_branch_session_draft` lưu đúng `BranchDraftSource`; `valid_parent_candidates_for` loại trừ chính nó và mọi phiên đang là con; `can_attach_parent` trả `false` khi phiên đang có con.

- [ ] **Step 2: Chạy test xác nhận FAIL**

  Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app state::tests`
  Expected: FAIL do chưa có các kiểu và phương thức mới.

- [ ] **Step 3: Triển khai `crates/app/src/state.rs` (và arm match tối thiểu ở `view.rs` nếu cần)**

  - Triển khai đầy đủ các struct/enum/method ở khối Interfaces trong `state.rs`.
  - Cập nhật `select_project`, `select_session_from_spotlight`, `select_project_from_spotlight`, `select_label_from_spotlight` xử lý sạch `selected_group_id` để các bộ lọc không xung đột.
  - Cập nhật `apply_acp_event(SessionCreated)` hỗ trợ `NewSessionDraft` có `parent_session_id` / `group_id` / `branch_source` (reset draft sau khi phiên synthetic xuất hiện).
  - Nếu `crates/app/src/view.rs` có exhaustive match trên `ActiveModal`, `ActiveHeaderPopover`, `InboxRow`, `SpotlightItemKind`, thêm nhánh tạm gọn để workspace biên dịch xanh sạch (không thêm `#[allow(dead_code)]` dư thừa).

- [ ] **Step 4: Chạy fmt, clippy, và unit test `agent-desk-app`**

  Run:
  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app
  ```
  Expected: PASS (0 error, 0 warning).

- [ ] **Step 5: Commit Task 4**

  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git add crates/app/src/state.rs crates/app/src/view.rs
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git commit -m "feat(app): add thread-based 1-level inbox, group filters, and branch draft pure state"
  ```

---

### Task 5: `crates/app` — Giao diện GPUI Groups, Sub-conversations 1 cấp & Branching trong `view.rs`

**Files:**
- Modify: `crates/app/src/view.rs`

**Interfaces:**
- **Consumes:** Task 1 (`branch::{filter_messages_up_to_step, build_branch_handoff_prompt}`, `StartSessionOptions`, `AcpManager::start_session_with_options`), Task 2 (`metadata::*`, `workspace::load_session_messages_with_store`), Task 4 (`WorkspaceState` group/thread/draft/modal/spotlight APIs).

- [ ] **Step 1: Viết unit tests FAIL trong `crates/app/src/view.rs`**

  - `format_metadata_error_covers_group_parent_and_branch_codes`: kiểm tra thông điệp tiếng Việt rõ ràng cho `invalid_group`, `duplicate_group`, `group_not_found`, `session_project_mismatch`, `invalid_session_parent`, `empty_branch_snapshot`, `unsupported_agent`.
  - `group_usage_count_counts_root_sessions_and_branch_preview_truncates_utf8_safely`: kiểm tra helper thuần đếm số phiên gốc thuộc mỗi nhóm (gồm `synthetic_sessions`, không đếm trùng) và helper tạo `preview_snippet` cắt an toàn chuỗi tiếng Việt cho banner rẽ nhánh.

- [ ] **Step 2: Chạy test xác nhận FAIL**

  Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app view::tests`
  Expected: FAIL do chưa có helper và bản dịch lỗi mới.

- [ ] **Step 3: Dựng giao diện GPUI & luồng ghi/đồng bộ trong `crates/app/src/view.rs`**

  - Khởi tạo `group_name_input: Entity<ComposerView>` chế độ `single_line` trong `AgentDeskView::new` (cùng bảo vệ IME `Esc`/`Enter`, giữ `Subscription`).
  - **Sidebar Cột 1 (`render_sidebar_projects`):** Khi một dự án được chọn, hiển thị danh sách **Nhóm** của dự án đó lồng ngay dưới mục dự án (bấm để lọc theo nhóm, bấm lại để bỏ lọc), kèm nút **`Quản lý`** mở `ActiveModal::GroupManager { project_id }`.
  - **Inbox Cột 2 (`render_session_card`):**
    - Thẻ phiên gốc hiển thị pill tên **Nhóm** (nếu có) và nút **`▾ N` / `▸ N`** (`stop_propagation`) để thu gọn/mở rộng phiên con.
    - Thẻ phiên con (`is_child == true`) thụt lề trái với đường nối dọc mảnh và huy hiệu `Nhánh` (nếu `branch_origin.is_some()`) hoặc `Con`.
  - **Chat Header & Stream Cột 3:**
    - Header: pill **Nhóm** (trên phiên gốc → mở popover `ActiveHeaderPopover::Group` chọn nhóm thuộc project / `Không thuộc nhóm` / `Quản lý nhóm...`); nút **`Phiên con`** (mở `begin_sub_session_draft`); nút **`Gắn cha`** (khi `can_attach_parent` → mở `ActiveModal::AttachParent { session_id }`) hoặc pill **`Cha` + nút `Tách cha`** (khi đang là phiên con, bấm pill nhảy về phiên cha).
    - Banner đầu luồng chat khi `session.branch_origin` có giá trị: `"Nhánh từ <source_session_title> (bước #<source_step_index>, <snapshot_count> tin nhắn)"` kèm nút nhảy về phiên nguồn (nếu còn tồn tại).
    - Nút **`Rẽ nhánh`** trên thanh meta từng tin nhắn (`render_chat_message`) khi phiên có workspace hợp lệ → gọi `begin_branch_session_draft` và focus `composer`.
    - Banner trên khung Composer khi `new_session_draft` mang `branch_source` / `parent_session_id` / `group_id` kèm nút hủy.
  - **Modals & Spotlight:**
    - `render_group_manager_modal`: form tạo/đổi tên nhóm (`group_name_input`), danh sách nhóm của project kèm số phiên gốc, chọn/bỏ thành viên nhóm (`set_group_sessions`) hoặc xóa 2 bước nội bộ.
    - `render_attach_parent_modal`: liệt kê `valid_parent_candidates_for` để bấm gắn phiên cha.
    - `render_spotlight_modal` & `execute_spotlight_item`: hiển thị tag `Nhóm` và gọi `select_group_from_spotlight`.
  - **Thực thi nền & đồng bộ:**
    - Mọi mutation (`create_group`, `rename_group`, `delete_group`, `set_group_sessions`, `set_session_group`, `set_session_parent`) chạy trên `cx.background_executor()`, reload metadata, gọi `server_handle.broadcast_resync()`.
    - Khi submit `new_session_draft` (nhánh / phiên con / phiên trong nhóm): với nhánh thì chạy `load_session_messages_with_store` + `filter_messages_up_to_step` + `build_branch_handoff_prompt` trên background rồi gọi `acp.start_session_with_options` với `on_created` ghi `state.db` + `server_handle.broadcast_resync()` (nhóm / phiên con cũng ghi qua `on_created`).
    - Thay mọi điểm gọi `load_session_messages` trong `view.rs` bằng `load_session_messages_with_store(..., self.settings_store.as_deref())`; khi nhận `AcpEvent::SessionCreated`, lập tức nạp lại `StateOverrides` lên `synthetic_sessions` và tải snapshot nhánh (nếu có) để hiển thị ngay tin nhắn `"Nhánh cha"`.

- [ ] **Step 4: Chạy fmt, clippy, test toàn workspace & build binary**

  Run:
  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo build --bin agent-desk
  ```
  Expected: PASS (0 error, 0 warning).

- [ ] **Step 5: Commit Task 5**

  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git add crates/app/src/view.rs
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git commit -m "feat(app): add GPUI UI for session groups, 1-level sub-conversations, and branching"
  ```

---

### Task 6: `web/` & `web/dist/` — Mobile PWA Groups, Sub-conversations, Branching & Kiểm tra Toàn chặng

**Files:**
- Modify: `web/src/types.ts`
- Modify: `web/src/api.ts`
- Modify: `web/src/App.tsx`
- Modify: `web/src/components/SessionInbox.tsx`
- Modify: `web/src/components/SessionDetail.tsx`
- Modify: `web/src/components/NewSessionSheet.tsx`
- Modify: `web/src/components/SettingsSheet.tsx`
- Modify: `web/src/styles.css`
- Regenerate: `web/dist/*`

**Interfaces:**
- **Consumes:** `StateResponse.groups`, `Session.branchOrigin`, 7 REST routes mới, và `POST /api/sessions` mở rộng (Task 3).
- **Produces:** `SessionGroup`, `SessionBranchOrigin`, `MAX_GROUP_NAME_CHARS = 48`, 7 hàm API nhóm/cha + `createSession` mở rộng trong `api.ts`, UI Mobile đầy đủ không `window.confirm`/`window.prompt`, và bundle `web/dist/` nhúng sẵn vào binary.

- [ ] **Step 1: Cập nhật `web/src/types.ts` và `web/src/api.ts`**

  - `types.ts`: thêm `SessionGroup`, `SessionBranchOrigin`, `MAX_GROUP_NAME_CHARS = 48`, `groups: SessionGroup[]` trên `StateResponse`, `branchOrigin?: SessionBranchOrigin` trên `Session`.
  - `api.ts`: thêm đầy đủ thông điệp tiếng Việt trong `ERROR_CODE_MESSAGES` cho `invalid_group`, `duplicate_group`, `group_not_found`, `project_not_found`, `session_project_mismatch`, `invalid_session_parent`, `invalid_branch`, `empty_branch_snapshot`, `unsupported_agent`; mở rộng `createSession` nhận `parentSessionId?`, `groupId?`, `branchFromSessionId?`, `branchFromStepIndex?`; thêm 7 hàm `fetchGroups`, `createGroup`, `renameGroup`, `deleteGroup`, `setGroupSessions`, `setSessionGroup`, `setSessionParent`.

- [ ] **Step 2: Cập nhật `App.tsx`, `SessionInbox.tsx`, `SessionDetail.tsx`, `NewSessionSheet.tsx`, `SettingsSheet.tsx`, và `styles.css`**

  - `App.tsx`: lưu state `groups` từ `getState()` / `resync`, thêm `handleGroupUpserted` / `handleGroupDeleted` (cập nhật ngay + tiến `loadGenRef`), truyền `groups` và preset mở `NewSessionSheet` theo phiên cha xuống các component con.
  - `SessionInbox.tsx`: thêm hàng chip lọc **Nhóm** khi đã chọn Project có nhóm; dựng cây 1 cấp theo thread (phiên con thụt lề dưới cha, thu gọn/mở rộng, đẩy thread lên `Đã ghim` khi con ghim, promote phiên con khi chỉ con khớp filter); badge tên nhóm & huy hiệu nhánh; tìm tiếng Việt khớp luôn tên nhóm.
  - `SessionDetail.tsx`: banner `"Nhánh từ ..."` (bấm mở phiên nguồn) và badge `"Nhánh cha"` trên tin nhắn `isBranchContext`; nút **`Rẽ nhánh`** trên mỗi tin nhắn mở **Branch Bottom Sheet** (trích đoạn mốc rẽ nhánh, chọn Model, nhập prompt chặn IME); bổ sung vào **Session Actions Bottom Sheet** các phần chọn **Nhóm**, **Tạo phiên con mới**, **Gắn / Tách phiên cha**.
  - `NewSessionSheet.tsx`: hỗ trợ preset `parentSession` (khóa workspace theo phiên cha, hiện banner `"Phiên con của ..."`) và dropdown chọn `groupId` tùy chọn theo project đang chọn.
  - `SettingsSheet.tsx`: thêm thẻ **Quản lý Nhóm** (chọn Project, hiển thị số phiên gốc mỗi nhóm, tạo/đổi tên chặn IME `<= 48` chars, xác nhận xóa 2 bước nội bộ).
  - `styles.css`: style dark-mode nhất quán (`#09090b` / `#18181b` / `#27272a`), touch target `>= 44px`, đường nối thụt lề phiên con, banner nguồn nhánh và Branch Bottom Sheet.

- [ ] **Step 3: Typecheck & Build tái tạo `web/dist/`**

  Run:
  ```bash
  npm --prefix web run typecheck
  npm --prefix web run build
  ```
  Expected: PASS (0 TS error, Vite sinh mới `web/dist/`).

- [ ] **Step 4: Chạy đủ 4 cổng kiểm tra `AGENTS.md` + xác nhận 0 dependency mới**

  Run:
  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo build --bin agent-desk
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git diff -- Cargo.toml Cargo.lock crates/*/Cargo.toml web/package.json web/package-lock.json
  ```
  Expected: 4 cổng đều PASS (0 error, 0 warning), diff dependency trống, không có `window.confirm`/`window.prompt` trong `web/src/`.

- [ ] **Step 5: Commit Task 6**

  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git add web/
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git commit -m "feat(web): add mobile session groups, 1-level sub-conversations, and branching UI"
  ```
