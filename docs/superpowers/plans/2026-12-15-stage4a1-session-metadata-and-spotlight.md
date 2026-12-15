# Kế hoạch triển khai Chặng 4A-1 — Quản lý Session 2 chiều & Spotlight Search (`Cmd+K`)

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Hoàn thiện quản lý metadata phiên 2 chiều (**đổi tên, ghim/bỏ ghim, lifecycle, CRUD & gán nhãn, đổi dự án, ẩn/xóa phiên**) lưu qua lớp override/tombstone trong `~/.agent-desk/state.db` (giữ `~/.agent-manager/hub.db` 100% read-only) đồng bộ giữa **Desktop GPUI** và **Mobile PWA**, kèm **Spotlight Search (`Cmd+K`)** trên macOS GPUI.

**Architecture:**
- **`crates/core`:** Mở rộng `SettingsStore` với giao dịch nguyên tử `with_transaction`, tạo `metadata.rs` (CRUD 7 bucket override/tombstone + validate + error code chuẩn Go), mở rộng `workspace.rs` (`load_workspace_snapshot_with_store` trộn `hub.db` + `state.db`), tạo `spotlight.rs` (chuẩn hóa & chấm điểm tìm kiếm tiếng Việt bỏ dấu NFC/NFD), và thêm `AcpManager::invalidate_idle_session` (`session/close` ngoài khóa `state`).
- **`crates/server`:** Trả thêm `labels` ở `GET /api/state`, mở 10 REST routes (`/api/labels*`, `/api/sessions/{id}/*`), thêm đồng bộ hàng đợi Desktop (`queued_sessions`), gọi `acp.invalidate_idle_session` khi đổi dự án/xóa phiên, và phát `WsServerMessage::Resync` + `ServerUiEvent::WorkspaceMetadataChanged`.
- **`crates/app`:** Mở rộng `ComposerView` với chế độ `single_line` + `Esc`/`Up`/`Down` an toàn với IME tiếng Việt, gắn phím `cmd-k -> ToggleSpotlight`, bổ sung trạng thái modal/popover/Spotlight thuần trong `state.rs` và dựng giao diện 2 chiều + `Cmd+K` trong `view.rs`.
- **`web/`:** Thêm `lib/search.ts`, 10 API client kèm `ApiRequestError` trong `api.ts`, lọc Lifecycle/Label & badge trên `SessionInbox.tsx`, Session Actions Bottom Sheet trong `SessionDetail.tsx`, Quản lý Nhãn trong `SettingsSheet.tsx`, và build lại `web/dist/`.

**Tech Stack:** Rust `2024`, GPUI `0.2.2`, `rusqlite 0.32`, `tokio 1`, `axum 0.8`, React 19, TypeScript 5, Vite 6 (**0 dependency mới trên toàn workspace**).

**Spec tham chiếu:** [2026-12-15-stage4a1-session-metadata-and-spotlight-design.md](../specs/2026-12-15-stage4a1-session-metadata-and-spotlight-design.md)

## Global Constraints
- **0 dependency ngoài mới:** Không sửa phiên bản hay thêm crate/package vào `Cargo.toml`, `crates/{core,server,app}/Cargo.toml`, hoặc `web/package.json`.
- **Biên phụ thuộc (`AGENTS.md`):** `crates/core` chỉ dùng `std`, `rusqlite`, `serde`, `serde_json` (cấm `gpui`, `tokio`, `axum`, `rand`, `unicode-normalization`); `crates/server` cấm `gpui`.
- **Bảo toàn dữ liệu gốc:** `~/.agent-manager/hub.db` luôn mở `SQLITE_OPEN_READ_ONLY`; không sửa/xóa file hội thoại trong `~/.gemini/antigravity/`.
- **Tương thích ngược chữ ký:** Giữ nguyên 3 trường của `WorkspacePaths`, giữ `load_workspace_snapshot(paths, now_ms)` ủy quyền `load_workspace_snapshot_with_store(paths, None, now_ms)`, giữ `models::SessionLabel { id, name, color }`, và giữ `start_embedded_server*` cùng chữ ký.
- **An toàn sản phẩm & IME:** Không `unwrap()`/`expect()` trong code sản phẩm; mọi chỉ số/bộ đếm dùng `saturating_*`; `Esc`/`Up`/`Down`/`Enter` chỉ chạy khi `!is_composing_ime()`; Mobile PWA cấm dùng `window.confirm()` / `window.prompt()`.
- **Thứ tự khóa:** Không giữ khóa `AcpManager::state`, `AutoApproveManager`, hay `ServerLiveState` trong lúc chạy I/O SQLite hoặc gửi ACP RPC `session/close`.
- **Cổng macOS & Quality Gates:** Trên macOS cần `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` khi chạy `cargo`. Cuối mỗi task và trước khi kết thúc phải đạt 0 lỗi / 0 warning qua `cargo fmt`, `cargo clippy -- -D warnings`, `cargo test`, `cargo build`, kèm `npm --prefix web run typecheck && npm --prefix web run build`.

## Review Focus
1. **Quyền ưu tiên Tombstone đè `hub.db`:** Bỏ ghim (`{"pinnedAt": null}`), xóa tiêu đề (`{"cleared": true}` khôi phục tên gốc trước `hub.db`), xóa lifecycle (`{"state": null}` về `Active`), gán `labelIds: []`, và xóa nhãn gốc `hub.db` (tự loại khỏi `sess.label_ids`) mà `hub.db` không đổi byte nào → ghim test trong **Task 1**.
2. **Tiếng Việt NFC/NFD & bảo vệ IME:** Folding `đ`/`Đ -> d` + dấu kết hợp macOS NFD (`U+0300..=U+036F`), cùng khóa phím `Esc`/`Up`/`Down`/`Enter` khi `is_composing_ime() == true` và chặn paste xuống dòng ở `single_line` → ghim test trong **Task 2 & Task 4**.
3. **Chặn xung đột & vô hiệu hóa cache ACP ngoài khóa:** `409 session_active`, `409 session_has_queue` khi Desktop đang giữ prompt tạm dừng, và `AcpManager::invalidate_idle_session` nhả khóa `state` trước khi gửi `session/close` → ghim test trong **Task 2 & Task 3**.
4. **Phiên Synthetic & dọn sạch phiên đã xóa:** Phiên synthetic nhận đúng override từ `state.db` trước khi xuất hiện ở `conversation_summaries.db`, và `delete_session` quét sạch khỏi `state.db`, `auto_approve_config.sessions`, `ServerLiveState`, và 7 bản đồ trạng thái trong `WorkspaceState` → ghim test trong **Task 3 & Task 4**.
5. **Dữ liệu `state.db` lỗi từng dòng & giới hạn đầu vào:** Một bản ghi JSON hỏng trong `state.db` chỉ thêm warning chứ không làm fail `load_workspace_snapshot_with_store`; kiểm tra biên tên `>200` chars / NUL, nhãn `>32` chars / trùng tên hoa-thường / màu lạ / `>10` nhãn / ID lạ / thư mục đích không tồn tại → ghim test trong **Task 1 & Task 3**.

## Tổng quan cấu trúc file & 6 Task

| Task | Crate / Thư mục | Trọng tâm & File chính |
| :--- | :--- | :--- |
| **Task 1** | `crates/core` | `settings_store.rs` (`with_transaction`), tạo `metadata.rs` (CRUD + tombstone), cập nhật `workspace.rs` (`load_workspace_snapshot_with_store`) & `lib.rs`. |
| **Task 2** | `crates/core` | Tạo `spotlight.rs` (`normalize_search_text`, `score_spotlight_match`), cập nhật `acp/manager.rs` (`invalidate_idle_session`) & `lib.rs`. |
| **Task 3** | `crates/server` | Cập nhật `routes.rs` (10 API mới, `StateResponse.labels`, `queued_sessions`, `ServerUiEvent::WorkspaceMetadataChanged`), `runtime.rs`, integration tests `tests/http_ws_api.rs` (+ arm match tối thiểu ở `crates/app/src/view.rs` nếu cần). |
| **Task 4** | `crates/app` | Cập nhật `composer.rs` (`single_line`, `Esc`/`Up`/`Down`, `"k"`), `main.rs` (`cmd-k`, seed nhãn khởi động), `state.rs` (`SpotlightState`, `ActiveModal`, `prune_deleted_session`, `replace_snapshot`). |
| **Task 5** | `crates/app` | Cập nhật `view.rs`: modal `Cmd+K`, sửa tên inline, nút Ghim, popover Lifecycle/Nhãn, modal Quản lý Nhãn / Đổi dự án / Xóa phiên, đồng bộ `set_queued_sessions` & `Resync`. |
| **Task 6** | `web/` & `web/dist/` | Tạo `web/src/lib/search.ts`, cập nhật `types.ts`, `api.ts`, `App.tsx`, `SessionInbox.tsx`, `SessionDetail.tsx`, `SettingsSheet.tsx`, `styles.css`, build lại `web/dist/`, chạy đủ cổng kiểm tra. |

---

### Task 1: `crates/core` — Transaction `state.db`, `metadata.rs` CRUD & Hợp nhất `workspace.rs`

**Files:**
- Modify: `crates/core/src/settings_store.rs`
- Create: `crates/core/src/metadata.rs`
- Modify: `crates/core/src/workspace.rs`
- Modify: `crates/core/src/lib.rs`

**Interfaces:**
- **Produces (`settings_store.rs`):**
  - `pub struct SettingsTx<'a>` với `get_kv`, `set_kv`, `delete_kv`, `list_bucket` hoạt động trên `&rusqlite::Transaction<'a>`.
  - `SettingsStore::with_transaction<T, F>(&self, f: F) -> Result<T, CoreError>` (gọi `conn.unchecked_transaction()`, `commit()` khi `Ok`).
- **Produces (`metadata.rs`):**
  - Hằng số: `VALID_LABEL_COLORS: [&str; 8] = ["blue", "red", "purple", "amber", "green", "teal", "pink", "slate"]`, `MAX_SESSION_TITLE_CHARS = 200`, `MAX_LABEL_NAME_CHARS = 32`, `MAX_LABELS_PER_SESSION = 10`.
  - Kiểu: `MetadataError::{InvalidInput, NotFound, Conflict, Core}` kèm `.code() -> Option<&'static str>`, `TitleOverride::{Set(String), Cleared}`, `StateOverrides`.
  - Đọc/áp dụng: `read_state_overrides(&SettingsStore) -> Result<(StateOverrides, Vec<String>), CoreError>`, `is_deleted_in_state_overrides(&StateOverrides, session_id: &str) -> bool`, `apply_state_overrides_to_session(&mut Session, base_title: &str, &StateOverrides, valid_label_ids: &HashSet<String>)`.
  - Nhãn: `ensure_default_labels_seeded(&SettingsStore, &WorkspacePaths, now_ms: i64) -> Result<bool, CoreError>`, `list_effective_labels(&SettingsStore, &WorkspacePaths) -> Result<Vec<SessionLabel>, CoreError>`, `create_label(&SettingsStore, &WorkspacePaths, name: &str, color: Option<&str>, now_ms: i64) -> Result<SessionLabel, MetadataError>`, `update_label(&SettingsStore, &WorkspacePaths, label_id: &str, name: &str, color: &str, now_ms: i64) -> Result<SessionLabel, MetadataError>`, `delete_label(&SettingsStore, &WorkspacePaths, label_id: &str, now_ms: i64) -> Result<(), MetadataError>`.
  - Metadata phiên (mọi hàm từ chối `session_id.trim().is_empty()` với `InvalidInput "invalid_session_id"`): `set_session_title(&SettingsStore, session_id: &str, title: &str) -> Result<(), MetadataError>`, `set_session_pin(&SettingsStore, session_id: &str, pinned: bool, existing_pinned_at: Option<i64>, now_ms: i64) -> Result<Option<i64>, MetadataError>`, `set_session_lifecycle(&SettingsStore, session_id: &str, raw_state: &str) -> Result<SessionLifecycleState, MetadataError>`, `set_session_labels(&SettingsStore, &WorkspacePaths, session_id: &str, label_ids: &[String]) -> Result<Vec<String>, MetadataError>`, `set_session_project(&SettingsStore, &WorkspaceSnapshot, session_id: &str, project_id: Option<&str>, workspace_path: Option<&str>, is_active: bool, has_queue: bool) -> Result<SessionProjectOverride, MetadataError>`, `delete_session(&SettingsStore, session_id: &str, is_active: bool, now_ms: i64) -> Result<(), MetadataError>`.
- **Produces (`workspace.rs`):**
  - `pub fn load_workspace_snapshot_with_store(paths: &WorkspacePaths, store: Option<&SettingsStore>, now_ms: i64) -> Result<WorkspaceSnapshot, CoreError>`.

- [ ] **Step 1: Viết bộ unit test FAIL trước cho transaction, metadata CRUD, tombstone và workspace merge**

  Trong `settings_store.rs`: viết test `with_transaction_commits_and_rolls_back_on_error` (rollback khi closure trả `Err`, không lưu partial write).
  Trong `metadata.rs` & `workspace.rs`: viết test phủ 5 nhóm:
  - `ensure_default_labels_seeded_inserts_four_defaults_once_and_skips_when_hub_has_labels`: seed `Work`/`blue`, `Bug`/`red`, `Research`/`purple`, `Feature`/`green` và đặt `setting/labels_seeded = "true"`; bỏ qua nếu `hub.db` đã có nhãn.
  - `label_crud_validates_duplicates_auto_picks_least_used_color_and_cascades_delete`: sinh ID `lbl_<12hex>`, tự chọn màu ít dùng nhất (ưu tiên theo thứ tự mảng `VALID_LABEL_COLORS`), chặn tên trùng không phân biệt hoa/thường (`Conflict "duplicate_label"`), sửa nhãn gốc `hub.db` vào `state.db`, xóa nhãn gỡ khỏi `session_labels` kể cả nhãn `hub.db` và giữ `deleted_label` tombstone.
  - `session_metadata_tombstones_override_hub_db_without_modifying_hub`: kiểm tra `set_session_title` (chặn `>200` chars & `\0`, lưu rỗng ghi `{"cleared": true}` khôi phục tiêu đề thô `base_title` trước `session_title` của `hub.db`), `set_session_pin` (`pinned: true` giữ nguyên `existing_pinned_at`, `pinned: false` xóa ghim từ `hub.db`), `set_session_lifecycle` (`""` đưa `hub.db` lifecycle về `Active`, chuỗi lạ -> `InvalidInput`), `set_session_labels` (dedupe, tối đa 10, ID lạ -> `InvalidInput`, `[]` che sạch nhãn từ `hub.db`), xác nhận file `hub.db` còn nguyên mtime/bytes.
  - `set_session_project_and_delete_enforce_guards_and_tombstones`: kiểm tra chuyển dự án đòi hỏi thư mục đích `is_dir()`, chặn `Conflict "session_active"` và `Conflict "session_has_queue"`, xóa `group_id` sau merge; `delete_session` chặn `session_active`, xóa 5 bucket override trong `state.db` + ghi `deleted_session` trong 1 TX, và cập nhật `parent_session_id` trỏ vào phiên đã xóa.
  - `corrupt_state_db_rows_emit_warnings_without_failing_snapshot`: ghi 1 dòng JSON hỏng vào `session_title` và `session_label_def` trong `state.db`, xác nhận `load_workspace_snapshot_with_store` vẫn trả `Ok` kèm `warnings`.

- [ ] **Step 2: Chạy test xác nhận FAIL đúng lý do**

  Run: `cargo test -p agent-desk-core`
  Expected: FAIL do chưa có `with_transaction`, module `metadata`, và `load_workspace_snapshot_with_store`.

- [ ] **Step 3: Triển khai `settings_store.rs`, `metadata.rs`, `workspace.rs` và khai báo trong `lib.rs`**

  - Refactor nhẹ `get_kv`/`set_kv`/`delete_kv`/`list_bucket` trong `settings_store.rs` để dùng chung helper trên `&rusqlite::Connection` / `&rusqlite::Transaction<'_>`, expose `SettingsTx<'a>` và `SettingsStore::with_transaction`.
  - Tạo `crates/core/src/metadata.rs` triển khai đầy đủ schema 7 bucket override/tombstone (`session_title`, `session_pin`, `session_lifecycle`, `session_label_def`, `deleted_label`, `session_labels`, `session_project`, `deleted_session` + `setting/labels_seeded`), sinh ID `lbl_<12hex>` thuần `std` (`SystemTime` + `process::id()` + `AtomicU64` + SplitMix64), và `MetadataError`.
  - Cập nhật `crates/core/src/workspace.rs`: lưu `base_title` trước khi `apply_session_overlays` đè `hub_data.session_titles`; áp `StateOverrides` (kể cả ẩn `deleted_sessions`, lọc `deleted_labels`, đè title/pin/lifecycle/labels/project, cắt trùng & nhãn không hợp lệ trong `sess.label_ids`, dọn `parent_session_id`); giữ `load_workspace_snapshot` gọi `load_workspace_snapshot_with_store(..., None, ...)`.
  - Khai báo `pub mod metadata;` trong `crates/core/src/lib.rs`.

- [ ] **Step 4: Chạy fmt, clippy, unit test xác nhận PASS**

  Run:
  ```bash
  cargo fmt --all -- --check
  cargo clippy -p agent-desk-core --all-targets -- -D warnings
  cargo test -p agent-desk-core
  ```
  Expected: PASS (0 error, 0 warning).

- [ ] **Step 5: Commit Task 1**

  ```bash
  git add crates/core/src/lib.rs crates/core/src/settings_store.rs crates/core/src/metadata.rs crates/core/src/workspace.rs
  git commit -m "feat(core): add state.db metadata CRUD, tombstones, and workspace overlay merge"
  ```

---

### Task 2: `crates/core` — Tìm kiếm tiếng Việt `spotlight.rs` & `AcpManager::invalidate_idle_session`

**Files:**
- Create: `crates/core/src/spotlight.rs`
- Modify: `crates/core/src/acp/manager.rs`
- Modify: `crates/core/src/lib.rs`

**Interfaces:**
- **Consumes:** `crates/core/src/acp/{client.rs, wire.rs}` (`AcpProcess::call_with_cancel`, `CoreError::Acp`, khóa `inner.state`).
- **Produces (`spotlight.rs`):**
  - `pub fn normalize_search_text(input: &str) -> String`
  - `pub fn score_spotlight_match(query: &str, primary: &str, secondaries: &[&str]) -> Option<u32>`
- **Produces (`acp/manager.rs`):**
  - `pub fn invalidate_idle_session(&self, session_id: &str) -> Result<(), CoreError>` (trả lỗi `CoreError::Acp` nếu phiên đang chạy `active_turns` hoặc còn `pending_permissions`; xóa cache phiên khi rảnh rồi **nhả khóa `state` trước** khi gọi `session/close` timeout ~2s).

- [ ] **Step 1: Viết unit test FAIL cho `spotlight.rs` và `invalidate_idle_session`**

  - Trong `spotlight.rs`:
    - `normalize_search_text_folds_vietnamese_nfc_mac_nfd_and_d_stroke`: test `"Định dạng Dự án"`, `"Du\u{031b} a\u{0301}n Tiếng Vie\u{0323}\u{0302}t"` (NFD từ macOS) -> `"du an tieng viet"`, và `"đồ án ĐẶC BIỆT"` -> `"do an dac biet"`.
    - `score_spotlight_match_ranks_tiers_requires_and_tokens_and_avoids_secondary_fuzzy`: test exact (`1000`) > prefix (`820`) > word-boundary (`700`) > substring (`560`) > fuzzy subsequence (`320..=400`), kiểm tra đa token AND (thiếu 1 token trả `None`), kiểm tra secondary match tính `1/4` điểm và không fuzzy (`score_spotlight_match("ab", "xyz", &["a_b"]) == None`), kiểm tra full-query bonus.
  - Trong `acp/manager.rs`:
    - `invalidate_idle_session_rejects_busy_or_pending_permission_without_evicting`: phiên đang có turn hoặc đang chờ permission trả `Err(CoreError::Acp(_))` và giữ nguyên `loaded_sessions`.
    - `invalidate_idle_session_closes_idle_session_and_reloads_with_new_cwd`: tạo session & chạy xong turn 1 với `workspace_a`; gọi `invalidate_idle_session(sid)` -> fake subprocess nhận `"session/close"` (và nhả khóa `state`); chạy turn 2 với `workspace_b` -> fake subprocess nhận `"session/load"` chứa `cwd == workspace_b`. Test thêm case `invalidate_idle_session` khi chưa có process vẫn trả `Ok(())`.

- [ ] **Step 2: Chạy test xác nhận FAIL**

  Run: `cargo test -p agent-desk-core`
  Expected: FAIL do chưa có `spotlight.rs` và `invalidate_idle_session`.

- [ ] **Step 3: Triển khai `spotlight.rs`, `AcpManager::invalidate_idle_session`, và thêm `pub mod spotlight;` ở `lib.rs`**

  - Viết `normalize_search_text` thuần `std` (bảng map nguyên âm tiếng Việt dựng sẵn + `đ`/`Đ -> d` + lọc `'\\u{0300}'..='\\u{036F}'`) và `score_spotlight_match` khớp chính xác trọng số Spec §5.1.4.
  - Viết `AcpManager::invalidate_idle_session`: giữ bất biến thứ tự khóa trong `acp/manager.rs`, xóa `loaded_sessions`/`session_models`/`session_projects` khi rảnh, `drop(state)` trước khi gọi `proc.call_with_cancel("session/close", json!({ "sessionId": sid }), &AtomicBool::new(false), ACP_SESSION_CLOSE_TIMEOUT)` (timeout 2s, bỏ qua lỗi RPC/EOF vì cache đã dọn).

- [ ] **Step 4: Chạy fmt, clippy, test**

  Run:
  ```bash
  cargo fmt --all -- --check
  cargo clippy -p agent-desk-core --all-targets -- -D warnings
  cargo test -p agent-desk-core
  ```
  Expected: PASS (0 error, 0 warning).

- [ ] **Step 5: Commit Task 2**

  ```bash
  git add crates/core/src/lib.rs crates/core/src/spotlight.rs crates/core/src/acp/manager.rs
  git commit -m "feat(core): add Vietnamese spotlight fuzzy search and ACP idle session invalidation"
  ```

---

### Task 3: `crates/server` — REST API Metadata/Nhãn, `StateResponse.labels`, `Resync` & Đồng bộ Hàng đợi

**Files:**
- Modify: `crates/server/src/routes.rs`
- Modify: `crates/server/src/runtime.rs`
- Modify: `crates/server/tests/http_ws_api.rs`
- Modify *(nếu `ServerUiEvent` exhaustive match yêu cầu biên dịch)*: `crates/app/src/view.rs`

**Interfaces:**
- **Consumes:** Task 1 (`metadata::*`, `workspace::load_workspace_snapshot_with_store`, `read_state_overrides`, `apply_state_overrides_to_session`, `is_deleted_in_state_overrides`), Task 2 (`AcpManager::invalidate_idle_session`).
- **Produces (`routes.rs`):**
  - `ServerUiEvent::WorkspaceMetadataChanged`
  - `AppServerState.queued_sessions: Arc<RwLock<HashSet<String>>>` *(cập nhật 2 struct literal ở `runtime.rs:297` và `tests/http_ws_api.rs:2032`)*
  - `StateResponse.labels: Vec<SessionLabel>`
  - `ApiError::with_code(status: StatusCode, code: &'static str, message: impl Into<String>)` (serialize `{"error": ..., "code": ...}` khi `code.is_some()`)
  - 10 PIN-protected REST routes: `GET /api/labels`, `POST /api/labels`, `PUT /api/labels/{id}`, `DELETE /api/labels/{id}`, `PUT /api/sessions/{id}/title`, `PUT /api/sessions/{id}/pin`, `PUT /api/sessions/{id}/lifecycle`, `PUT /api/sessions/{id}/labels`, `PUT /api/sessions/{id}/project`, `DELETE /api/sessions/{id}`.
- **Produces (`runtime.rs`):**
  - `EmbeddedServerHandle::{broadcast_resync(&self), prune_deleted_session(&self, session_id: &str), set_queued_sessions(&self, session_ids: HashSet<String>)}`
  - Gọi `ensure_default_labels_seeded` khi khởi động `start_embedded_server_on_ephemeral_port` / `start_embedded_server` nếu có `settings_store`.

- [ ] **Step 1: Viết integration tests FAIL trong `crates/server/tests/http_ws_api.rs`**

  Thêm các kịch bản integration trên server thực + `TempDir` (`hub.db` read-only + `state.db`):
  - `labels_crud_api_seeds_defaults_enforces_validation_and_cascades_delete`: `GET /api/labels` & `GET /api/state` trả 4 nhãn mặc định; `POST /api/labels` tự chọn màu (201), trả `409 duplicate_label` khi trùng; `PUT /api/labels/{id}` sửa tên/màu; `DELETE /api/labels/{id}` gỡ nhãn khỏi phiên đã gắn và phát `WsServerMessage::Resync` + `ServerUiEvent::WorkspaceMetadataChanged`.
  - `session_metadata_apis_persist_to_state_db_sync_synthetic_and_leave_hub_untouched`: thử đủ `title` (+ `""` reset), `pin`/`unpin`, `lifecycle` (+ `""` reset, chuỗi lạ `400`), `labels` (hợp lệ, `>10` hoặc ID lạ -> `400`), `project` (đổi sang thư mục tồn tại -> `200`, sai đường dẫn -> `400 invalid_project`), và kiểm tra phiên synthetic mới tạo cũng nhận các override này trong `GET /api/state`; xác nhận file `hub.db` gốc không bị chỉnh sửa.
  - `session_move_project_and_delete_enforce_active_and_queue_blockers_and_cleanup`: chặn `409 session_active` khi có hook permission hoặc streaming turn đang chạy; chặn `409 session_has_queue` trên `PUT /api/sessions/{id}/project` sau khi gọi `handle.set_queued_sessions(...)`; `DELETE /api/sessions/{id}` thành công xóa khỏi `synthetic_sessions`, xóa khóa trong `auto_approve_config.sessions` + phát `AutoApproveChanged`, phát `Resync` + `WorkspaceMetadataChanged`.
  - `metadata_routes_require_auth_and_return_503_without_store`: kiểm tra cả 10 route mới trả `401` khi thiếu PIN và `503` khi `settings_store: None`.

- [ ] **Step 2: Chạy integration test xác nhận FAIL**

  Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-server`
  Expected: FAIL do chưa có các route và kiểu mới.

- [ ] **Step 3: Triển khai `routes.rs` & `runtime.rs`**

  - Viết helper chung trong `routes.rs` tải `(snapshot, state_overrides)` bằng `load_workspace_snapshot_with_store` + `read_state_overrides`, lọc `synthetic_sessions` bỏ `deleted_sessions`, áp `apply_state_overrides_to_session`, và dựng danh sách session hợp nhất cho cả `get_state`, `resolve_session`, `get_skills`, `set_auto_approve` và các route metadata mới.
  - Bổ sung 10 handler map `MetadataError -> ApiError` (`400`/`404`/`409`/`500`), kiểm tra `is_session_active` và `queued_sessions`, gọi `acp.invalidate_idle_session` ngoài khóa cho `move_project`/`delete`, dọn `synthetic_sessions`/`session_errors`/`auto_approve` khi xóa phiên, và phát `WsServerMessage::Resync` + `ServerUiEvent::WorkspaceMetadataChanged`.
  - Thêm `queued_sessions` vào `AppServerState` + 3 phương thức mới trên `EmbeddedServerHandle` + seed nhãn khi khởi động server.
  - Nếu `crates/app/src/view.rs` báo thiếu match arm `ServerUiEvent::WorkspaceMetadataChanged`, tạm nối vào `self.reload(cx)` ở `handle_server_ui_event` để cả workspace biên dịch xanh.

- [ ] **Step 4: Chạy fmt, clippy, và test toàn server (cùng workspace build)**

  Run:
  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-server
  ```
  Expected: PASS (0 error, 0 warning).

- [ ] **Step 5: Commit Task 3**

  ```bash
  git add crates/server/src/routes.rs crates/server/src/runtime.rs crates/server/tests/http_ws_api.rs crates/app/src/view.rs
  git commit -m "feat(server): add session metadata and labels REST APIs with Resync and queue sync"
  ```

---

### Task 4: `crates/app` — `ComposerView` 1 dòng/IME, phím `Cmd+K` & Pure State Spotlight/Modal

**Files:**
- Modify: `crates/app/src/composer.rs`
- Modify: `crates/app/src/state.rs`
- Modify: `crates/app/src/main.rs`
- Modify: `crates/app/src/view.rs` *(khai báo action `ToggleSpotlight` và handler tối thiểu nếu cần cho `main.rs` biên dịch)*

**Interfaces:**
- **Consumes:** Task 1 (`metadata::ensure_default_labels_seeded`, `StateOverrides`, `apply_state_overrides_to_session`, `is_deleted_in_state_overrides`), Task 2 (`spotlight::score_spotlight_match`).
- **Produces (`composer.rs`):** `"k"` trong `should_propagate_global_shortcut`; `normalize_single_line_paste(&str) -> String`; `ComposerView::{set_single_line(&mut self, bool), set_on_escape(...), set_on_navigate(...), select_all(&mut self, &mut Context<Self>)}`.
- **Produces (`view.rs` / `main.rs`):** `ToggleSpotlight` trong `gpui::actions!`, `cmd-k -> ToggleSpotlight` trong `app_keybindings`, mục `"Tìm kiếm nhanh (Spotlight)"` trong `app_menus`, gọi `ensure_default_labels_seeded` lúc khởi chạy `run_gui_app`.
- **Produces (`state.rs`):**
  - `ActiveModal::{None, Spotlight, LabelManager, MoveProject { session_id }, DeleteSessionConfirm { session_id }}`
  - `ActiveHeaderPopover::{None, Lifecycle, Labels}`
  - `SpotlightActionKind`, `SpotlightItem`, `SpotlightRow::{SectionHeader(String), Item(SpotlightItem)}`, `SpotlightState`, `InlineRenameState`, `LabelFormState`
  - `pub fn build_spotlight_rows(state: &WorkspaceState, keep_awake: bool, global_auto_approve: bool, query: &str) -> Vec<SpotlightRow>`
  - Methods trên `WorkspaceState`: `open_modal`, `close_modal`, `toggle_header_popover`, `close_header_popover`, `move_spotlight_selection`, `active_spotlight_item`, `prune_deleted_session`, `apply_state_overrides_to_synthetics`, `queued_session_ids`.
  - Cập nhật `WorkspaceState::replace_snapshot`: tự xóa `selected_label_id` nếu nhãn bị xóa và đóng modal nếu `session_id` không còn tồn tại.

- [ ] **Step 1: Viết unit test FAIL ở `composer.rs`, `main.rs`, `state.rs`**

  - `composer.rs`:
    - `global_shortcut_propagation_allows_cmd_q_w_r_b_k_and_keeps_edit_keys_local` (thêm `"k"`).
    - `single_line_mode_blocks_newline_normalizes_paste_and_guards_ime_navigation`: kiểm tra `normalize_single_line_paste("dòng 1\r\ndòng 2")` -> `"dòng 1 dòng 2"`, helper quyết định action `Esc`/`Up`/`Down`/`Enter` trả no-op khi `is_composing_ime() == true`, và `select_all` với chuỗi tiếng Việt `"Phiên làm việc 1"`.
  - `main.rs`:
    - `app_keybindings_register_all_five_global_shortcuts` (bao gồm `cmd-k`) & `app_menus_define_agent_desk_menu_with_expected_items` (bao gồm mục Spotlight).
  - `state.rs`:
    - `build_spotlight_rows_builds_empty_sections_and_ranks_vietnamese_queries`: query rỗng ra tối đa 6/6/6 + 5 lệnh nhanh; query `"du an"` khớp phiên `"Dự án Alpha"` gắn nhãn `"Công việc"`, query `"cong viec"` khớp cả `Label` lẫn `Session` gắn nhãn đó.
    - `spotlight_selection_skips_headers_and_modals_close_popovers`: `move_spotlight_selection` bỏ qua `SectionHeader` và wrap an toàn; `open_modal` đóng `model_picker_open`, `skill_picker_open`, và `active_header_popover`.
    - `prune_deleted_session_clears_all_session_caches_and_reselects_next`: dọn cả `synthetic_sessions`, `messages_by_session`, `diff_by_session`, `queued_prompts`, `question_drafts`, `session_errors`, `selected_model_by_session`, chọn phiên hợp lệ tiếp theo.
    - `replace_snapshot_clears_removed_selected_label_and_applies_synthetic_overrides`: xóa `selected_label_id` khi nhãn mất khỏi snapshot và cập nhật `synthetic_sessions` qua `apply_state_overrides_to_synthetics`.

- [ ] **Step 2: Chạy test xác nhận FAIL**

  Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app`
  Expected: FAIL do chưa có API mới.

- [ ] **Step 3: Triển khai `composer.rs`, `main.rs`, và `state.rs`**

  - Trong `composer.rs`: thêm `"k"` vào `should_propagate_global_shortcut`, trạng thái `single_line` áp dụng cho cả `Shift+Enter`, `Cmd+V`, và `replace_text_in_range` khi dán nội dung có `\r`/`\n`, kèm `set_on_escape` / `set_on_navigate` chỉ gọi khi `!self.state.is_composing_ime()`, và style chiều cao 1 dòng khi `single_line == true`.
  - Trong `state.rs`: triển khai đầy đủ pure structs/enums, `build_spotlight_rows`, modal/popover mutators, `prune_deleted_session`, `apply_state_overrides_to_synthetics`, `queued_session_ids`, và logic dọn `selected_label_id` ở `replace_snapshot`.
  - Trong `main.rs` & `view.rs`: khai báo `ToggleSpotlight`, gắn `cmd-k` và menu item, gọi `ensure_default_labels_seeded` lúc mở app.

- [ ] **Step 4: Chạy fmt, clippy, test xác nhận PASS**

  Run:
  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app
  ```
  Expected: PASS (0 error, 0 warning).

- [ ] **Step 5: Commit Task 4**

  ```bash
  git add crates/app/src/composer.rs crates/app/src/state.rs crates/app/src/main.rs crates/app/src/view.rs
  git commit -m "feat(app): add single-line ComposerView keys, Cmd+K binding, and pure Spotlight/modal state"
  ```

---

### Task 5: `crates/app` — Modal `Cmd+K` GPUI & Điều khiển 2 chiều Session/Nhãn trong `view.rs`

**Files:**
- Modify: `crates/app/src/view.rs`

**Interfaces:**
- **Consumes:** Task 1 (`metadata::*`, `load_workspace_snapshot_with_store`, `read_state_overrides`), Task 2 (`AcpManager::invalidate_idle_session`), Task 3 (`ServerUiEvent::WorkspaceMetadataChanged`, `EmbeddedServerHandle::{broadcast_resync, broadcast_auto_approve, prune_deleted_session, set_queued_sessions}`), Task 4 (`ComposerView` single-line APIs, `ToggleSpotlight`, `WorkspaceState` modal/popover/Spotlight APIs).

- [ ] **Step 1: Viết unit test FAIL trong `view.rs`**

  - `label_usage_count_and_metadata_error_helpers`: kiểm tra hàm thuần tính số phiên đang dùng mỗi nhãn (bao gồm `synthetic_sessions`) và chuẩn hóa thông điệp lỗi tiếng Việt khi xung đột `session_active` / `session_has_queue` / `duplicate_label`.
  - `reload_workspace_state_applies_state_db_overrides_and_tombstones`: kiểm tra helper `reload_workspace_state_with_store` nạp lại `state.db` title/pin/label overrides và lọc bỏ `deleted_sessions` từ `state.db`.

- [ ] **Step 2: Chạy test xác nhận FAIL**

  Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app view::tests`
  Expected: FAIL do chưa có các helper mới.

- [ ] **Step 3: Dựng đầy đủ giao diện GPUI & luồng đồng bộ trong `view.rs`**

  - Thay cả 3 điểm gọi `load_workspace_snapshot` (`704`, `782`, `1454`, cùng `reload`) bằng `load_workspace_snapshot_with_store` + `read_state_overrides` -> `apply_state_overrides_to_synthetics`, và luôn gọi `rebuild_label_index()` sau mỗi lần cập nhật snapshot để Sidebar/Inbox/Header/Modal dùng nhãn mới nhất.
  - Khởi tạo trong `AgentDeskView::new` 3 `Entity<ComposerView>` chế độ `single_line` (`spotlight_input`, `rename_input`, `label_name_input`) + `cx.observe` & giữ `Subscription`.
  - Gắn `.relative()` và `.on_action(cx.listener(Self::on_toggle_spotlight))` trên `AgentDeskView::render`; render lớp modal `.absolute().inset_0()` theo `self.state.active_modal`:
    - `render_spotlight_modal`: hộp 620px giữa màn hình, `spotlight_input`, danh sách cuộn theo mục đang chọn, phím `↑`/`↓`/`Enter`/`Esc`, nút **`Ghim` / `Bỏ ghim`** ngay trên dòng Session (giữ mở Spotlight và cập nhật dòng tức thì).
    - `render_label_manager_modal`: form tạo/sửa nhãn (`label_name_input` + 8 ô màu `VALID_LABEL_COLORS`) và danh sách nhãn kèm số phiên sử dụng, nút Sửa, và Xóa 2 bước ngay trong modal.
    - `render_move_project_modal`: liệt kê `state.projects` (vô hiệu hóa dự án hiện tại, hiển thị banner nếu bị chặn).
    - `render_delete_session_confirm_modal`: giải thích giữ nguyên dữ liệu Antigravity trên đĩa, khóa nút xác nhận nếu đang bận.
  - Điểm chạm cột 1–3: nút **`Quản lý`** ở Sidebar Nhãn; nút **`Tìm ⌘K`**, icon Ghim bấm trực tiếp (`stop_propagation`), và mờ `0.65` cho `Dropped` ở Inbox; thanh tiêu đề Chat có nút **`Sửa`** (chuyển sang `rename_input` + `Lưu`/`Hủy`), nút **`Ghim`/`Bỏ ghim`**, popover **`Lifecycle`**, popover **`Nhãn`** (<=10 + `Quản lý nhãn...`), nút **`Đổi dự án`**, nút **`Xóa`**.
  - Gắn `sync_queued_sessions_to_server()` tại cả 4 điểm sửa `queued_prompts` (`1510`, `1705`, `1847`, `1853`) + `prune_deleted_session`; mọi mutation từ Desktop chạy trên `cx.background_executor()` (gọi `acp.invalidate_idle_session` ngoài khóa cho Move Project & Delete), reload snapshot, dọn `server_handle.prune_deleted_session` (khi xóa) + `broadcast_resync()` (+ `broadcast_auto_approve` nếu xóa auto-approve session); `handle_server_ui_event` gọi `self.reload(cx)` khi nhận `ServerUiEvent::WorkspaceMetadataChanged`.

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
  git add crates/app/src/view.rs
  git commit -m "feat(app): add GPUI Spotlight modal and 2-way session metadata and label controls"
  ```

---

### Task 6: `web/` & `web/dist/` — Mobile PWA Metadata, Quản lý Nhãn, Tìm tiếng Việt & Kiểm tra Toàn chặng

**Files:**
- Create: `web/src/lib/search.ts`
- Modify: `web/src/types.ts`
- Modify: `web/src/api.ts`
- Modify: `web/src/App.tsx`
- Modify: `web/src/components/SessionInbox.tsx`
- Modify: `web/src/components/SessionDetail.tsx`
- Modify: `web/src/components/SettingsSheet.tsx`
- Modify: `web/src/styles.css`
- Regenerate: `web/dist/*`

**Interfaces:**
- **Consumes:** 10 REST endpoints + `StateResponse.labels` + `WsServerMessage::Resync` (Task 3).
- **Produces:** `normalizeSearchText` (`web/src/lib/search.ts`), `SessionLabel`, `ApiRequestError` mang `code?: string`, 10 hàm client ở `web/src/api.ts`, UI Mobile đầy đủ (không `window.confirm`/`window.prompt`), và bundle `web/dist/` nhúng sẵn vào binary.

- [ ] **Step 1: Viết `web/src/lib/search.ts`, cập nhật `web/src/types.ts` và `web/src/api.ts`**

  - `web/src/lib/search.ts`: `normalizeSearchText(input: string): string` dùng `.normalize("NFD")`, bỏ `[\u0300-\u036f]`, đổi `đ/Đ -> d`, `.toLowerCase()`.
  - `web/src/types.ts`: thêm `SessionLabel`, `LABEL_COLORS`, trường `labels: SessionLabel[]` trên `StateResponse`.
  - `web/src/api.ts`: thêm `ApiRequestError` giữ `status` & `code`, cập nhật `requestJson` đọc `code` từ error body, và thêm đủ 10 hàm `fetchLabels`, `createLabel`, `updateLabel`, `deleteLabel`, `renameSession`, `pinSession`, `setSessionLifecycle`, `setSessionLabels`, `moveSessionProject`, `deleteSession`.

- [ ] **Step 2: Cập nhật `App.tsx`, `SessionInbox.tsx`, `SessionDetail.tsx`, `SettingsSheet.tsx`, và `styles.css`**

  - `App.tsx`: lưu state `labels` từ `getState()`, truyền xuống `SessionInbox`, `SessionDetail`, `SettingsSheet`, và callback `onMetadataUpdated` gọi `void loadState()`.
  - `SessionInbox.tsx`: thêm chip lọc **Lifecycle** & **Nhãn**; tìm kiếm dùng `normalizeSearchText` trên cả `title`, `projectName`, `summary`, `id` lẫn tên các nhãn đang gắn; thẻ phiên hiện nhóm/huy hiệu **Đã ghim**, tối đa 3 chip nhãn (+`+N`), làm mờ phiên `dropped`.
  - `SessionDetail.tsx`: thêm nút `⋯` ở header + hàng meta gọn (Ghim, pill Lifecycle, chip Nhãn) và **Session Actions Bottom Sheet** (Ghim/Bỏ ghim, Đổi tên chặn IME `compositionstart`/`compositionend` + gửi rỗng reset tên gốc, chọn 4 Lifecycle + đặt mặc định, danh sách gán tối đa 10 Nhãn + tạo nhanh nhãn mới, Chuyển Dự án hiện lỗi `409` rõ ràng, và Xóa phiên xác nhận 2 bước ngay trong sheet rồi tự lùi về Inbox).
  - `SettingsSheet.tsx`: thêm phần **Quản lý Nhãn** (hiển thị số phiên dùng, tạo/sửa tên + 8 bảng màu, xác nhận xóa 2 bước nội bộ).
  - `styles.css`: style Mobile-First touch target `>= 44px`, chip nhãn 8 màu chuẩn, bottom-sheet & inline confirm gọn đẹp trong bảng màu tối.

- [ ] **Step 3: Build & Typecheck frontend tái tạo `web/dist/`**

  Run:
  ```bash
  npm --prefix web run typecheck
  npm --prefix web run build
  ```
  Expected: PASS (0 TS error, Vite build sinh mới `web/dist/`).

- [ ] **Step 4: Chạy đủ 4 cổng kiểm tra `AGENTS.md` + xác nhận không thêm dependency**

  Run:
  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo build --bin agent-desk
  git diff -- Cargo.toml Cargo.lock crates/*/Cargo.toml web/package.json
  ```
  Expected: 4 cổng đều PASS (0 error, 0 warning), diff dependency trống.

- [ ] **Step 5: Commit Task 6**

  ```bash
  git add web/
  git commit -m "feat(web): add mobile session metadata controls, labels manager, and Vietnamese search"
  ```
