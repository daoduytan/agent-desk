# Kế hoạch triển khai Chặng 4A-2b — Runtime Subagents

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Theo dõi **Runtime Subagents** do Antigravity sinh ra chạy nền dưới phiên gốc, xem transcript tiến độ (chỉ đọc), gom quyền duyệt Hook/ACP về phiên cha kèm tag nhận diện & nhảy nhanh, và dừng thực sự từng subagent qua Antigravity Language Server (`CancelCascadeInvocation` / `CancelCascadeSteps`) — đồng bộ giữa **Desktop GPUI** và **Mobile PWA**.

**Architecture:**
- **`crates/core`:** Bổ sung `SubagentInfo`, `CoreError::Ls(String)`, `Session.{subagents, waiting_subagents}` (`models.rs`) và `PendingPermissionInfo.{parent_session_id, subagent_name}` (`acp/wire.rs`); tách SQL top-level khỏi subagents và hỗ trợ lineage/hints/transcript subagent trong `antigravity.rs`; giữ `base_statuses` + `waiting_subagents_hints` qua `WorkspaceSnapshotWithMeta` và chuẩn hóa `apply_live_subagent_overlay` (`workspace.rs`); tạo `antigravity_ls.rs` (0 dependency mới, dùng `/usr/bin/curl` stdin `--config -` vào loopback); và gắn `SubagentParentResolver` trong `acp/manager.rs`.
- **`crates/server`:** Gắn `SubagentParentResolver` trong `runtime.rs::start_inner`; cập nhật `hook_bridge.rs` và `live.rs` (`stopped_subagents` + `belongs_to_session`); mở 2 PIN-protected routes (`GET .../subagents/{subId}/messages`, `POST .../subagents/{subId}/stop`), định tuyến Hook `PreToolUse` / `Stop` / Web Push về phiên gốc, hạ cấp sạch `base_status` & gỡ `409 session_active` khi dừng subagent cuối cùng, và phối hợp `stop_session_coordinated` (hủy subagent cascades, không LS-cancel phiên cha).
- **`crates/app`:** Mở rộng pure state (`ChatViewMode::Subagent`, `WorkspaceSnapshotWithMeta` overlay, rollup status/permissions, guards, conditional polling predicate) trong `state.rs`; gắn `SubagentParentResolver` ở `main.rs`; dựng giao diện Inbox badge/dòng subagent, `SubagentsCard`, tag `Subagent` + `Xem subagent` trên permission cards, khung xem read-only `ChatViewMode::Subagent`, `Esc` thoát, nút Dừng, và conditional `3s` polling trong `view.rs`.
- **`web/` & `web/dist/`:** Cập nhật `types.ts`, `api.ts`, `App.tsx`, `SessionInbox.tsx`, `QuestionWizardCard.tsx`, `SessionDetail.tsx`, tạo `SubagentDetail.tsx` (+ tách/re-export `PermissionCard` dùng chung), cập nhật `styles.css` và tái tạo `web/dist/`.

**Tech Stack:** Rust `2024`, GPUI `0.2.2`, `rusqlite 0.32`, `tokio 1`, `axum 0.8`, React 19, TypeScript 5, Vite 6 (**0 dependency mới trên toàn workspace**).

**Spec:** [2026-12-15-stage4a2b-runtime-subagents-design.md](../specs/2026-12-15-stage4a2b-runtime-subagents-design.md)

## Global Constraints
- **0 dependency ngoài mới:** Không sửa phiên bản hay thêm crate/package vào `Cargo.toml`, `Cargo.lock`, `crates/{core,server,app}/Cargo.toml`, hoặc `web/package.json`.
- **Biên phụ thuộc (`AGENTS.md`):** `crates/core` chỉ dùng `std`, `rusqlite`, `serde`, `serde_json` (cấm `regex`, `reqwest`, `hyper`, `tokio`, `axum`, `gpui`); `crates/server` cấm `gpui`.
- **Bảo toàn dữ liệu gốc:** `~/.agent-manager/hub.db`, `~/.gemini/antigravity/conversation_summaries.db`, và `~/.gemini/antigravity/brain/` luôn mở/truy cập chỉ đọc (read-only).
- **Tương thích ngược chữ ký & wire DTO:** Giữ nguyên `load_conversation_summaries`, `load_workspace_snapshot`, `load_workspace_snapshot_with_store`, `derive_summary_status`, `parse_transcript`, `load_session_messages`, `load_session_messages_with_store`; mọi trường JSON mới dùng `#[serde(default, skip_serializing_if = ...)]` và **không** thêm field `#[serde(skip)]` vào `Session` để không làm gãy `PartialEq` tests.
- **Bảo mật & an toàn vận hành:** `/usr/bin/curl` chỉ gọi tới loopback đã validate (`127.0.0.1:<port>`, `localhost:<port>`, `[::1]:<port>`) với danh sách tĩnh 4 RPC methods và luôn pipe header/CSRF + payload qua stdin `--config -` (cấm đưa CSRF vào `argv`); mọi route subagent kiểm tra `is_safe_brain_dir_component` + quan hệ sở hữu (`404 subagent_not_found`); dừng subagent khi LS không chạy trả `200 OK { ok: true, subagentId, lsCancelled: false, warning? }` kèm `8_000` ms `stop_guard`.
- **Thứ tự khóa & an toàn sản phẩm:** Trong `AcpManager`, thứ tự khóa là `subagent_resolver` → `auto_approve` → `init_mu` → `inner.state` → `subscribers`; không giữ khóa `state.live` hay `AcpManager::state` khi đọc SQLite hoặc chạy `/usr/bin/curl`. Không `unwrap()`/`expect()` trong code sản phẩm; dùng `saturating_*`; cắt chuỗi UTF-8 an toàn theo biên `char`; giữ đủ IME guard trên GPUI và Web; Mobile PWA cấm `window.confirm()` / `window.prompt()`; chỉ poll khi có subagent active hoặc đang xem subagent.
- **Cổng macOS & Quality Gates:** Dùng `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` khi chạy `cargo` và `git`. Đạt 0 lỗi / 0 warning qua `cargo fmt`, `cargo clippy -- -D warnings`, `cargo test`, `cargo build --bin agent-desk`, và `npm --prefix web run typecheck && npm --prefix web run build`.

## Review Focus
1. **Không làm đói `LIMIT 300` top-level & làm phẳng subagent nhiều tầng / chống chu trình:** >300 bản ghi subagent mới hơn không được đẩy các phiên top-level ra khỏi `LIMIT`; subagent lồng 2+ cấp tự gộp về root tối đa 10 hop có chống chu trình; subagent mồ côi của phiên cha bị xóa/ẩn bị bỏ qua → ghim test ở **Task 1**.
2. **Hạ cấp `base_status` chính xác & gỡ `409 session_active` khi dừng subagent cuối cùng:** Dừng subagent cuối cùng hạ `parent.status` về `Idle` (kể cả khi DB còn `CASCADE_RUN_STATUS_IDLE + not_fully_idle` lẫn subagent rollup) và gỡ `409 session_active`, nhưng vẫn giữ `Running` nếu chính phiên cha là `CASCADE_RUN_STATUS_RUNNING` hoặc đang chạy turn ACP; đồng bộ `active_stopped_subagents()` từ Server sang Desktop GPUI → ghim test ở **Task 1, Task 3 & Task 4**.
3. **An toàn SSRF / CSRF stdin trong `antigravity_ls.rs`, fallback `CancelCascadeSteps` & khóa `AcpManager`:** Chặn địa chỉ non-loopback và CSRF chứa `\r`/`\n`/`"`/`\0`; chỉ pipe CSRF qua `--config -` stdin; fallback đúng `CancelCascadeInvocation` → `GetCascadeTrajectory` + `GetCascadeTrajectorySteps` (`<= 50` trang) + `CancelCascadeSteps`; `AcpManager` gọi `subagent_resolver` ngoài lock, không auto-cancel quyền subagent khi phiên cha có active turn, và thừa kế `AutoApprove` phiên cha → ghim test ở **Task 2**.
4. **Chống IDOR, ranh giới `is_acp_direct` vs `is_acp_parent` & phạm vi Dừng Phiên Cha:** `GET .../subagents/{subId}/messages` và `POST .../subagents/{subId}/stop` từ chối `..`/`/` hoặc subagent thuộc phiên khác (`404 subagent_not_found`); `PreToolUse` `run_command` từ subagent dưới phiên ACP (`is_acp_direct == false`, `is_acp_parent == true`) vẫn được chặn + thừa kế `AutoApprove` + kiểm tra deleted tombstone trên cả `raw_sid` và `effective_sid` + push URL `/#/session/{parent}/subagent/{sub}`; `POST /api/sessions/{id}/stop` thu hồi hook permissions & dừng LS best-effort các subagent active nhưng **không** gọi `cancel_cascade_direct` lên chính phiên cha → ghim test ở **Task 3**.
5. **Chế độ xem Subagent chỉ đọc, bảo vệ `Esc` + IME & Polling có điều kiện:** Màn hình subagent ẩn Composer và nút `Rẽ nhánh`, hiển thị tin nhắn nhiệm vụ `role == "system"` theo phân trang chuẩn, chỉ thoát bằng `Esc` khi không mở modal/popover/inline-rename/IME; Inbox & Parent Chat gom quyền subagent với tag `"Subagent: <tên>"` + `"Xem subagent"`; dừng polling khi nhàn rỗi (`has_any_active_subagent_for_poll() == false`); Mobile PWA không dùng `window.confirm`/`window.prompt` → ghim test ở **Task 4, Task 5 & Task 6**.

## Tổng quan cấu trúc file & 6 Task

| Task | Crate / Thư mục | Trọng tâm & File chính |
| :--- | :--- | :--- |
| **Task 1** | `crates/core` (+ literal struct nhỏ ở `server`/`app`) | `models.rs` (`CoreError::Ls`, `SubagentInfo`, `Session` rollup helpers), `acp/wire.rs` (`PendingPermissionInfo` attribution), `antigravity.rs` (top-level SQL + subagent bundle + hints + subagent transcript), `workspace.rs` (`WorkspaceSnapshotWithMeta`, `apply_live_subagent_overlay`, `load_subagent_messages_for_parent`, `resolve_subagent_parent_with_name`). |
| **Task 2** | `crates/core` | Tạo `antigravity_ls.rs` (loopback/CSRF validation, process/log/lsof discovery cache, `/usr/bin/curl` stdin RPC, `cancel_cascade_direct`) + `lib.rs` + `acp/mod.rs` + `acp/manager.rs` (`SubagentParentResolver`, parent `AutoApprove`, parent cancel cleanup). |
| **Task 3** | `crates/server` | `hook_bridge.rs`, `live.rs` (`stopped_subagents`), `routes.rs` (2 endpoints subagent, `stop_session_coordinated`, `handle_pre_tool_use_hook` subagent + Push URL, `handle_hook` Resync, `is_session_active`), `runtime.rs` (`start_inner` resolver wiring, `EmbeddedServerHandle` subagent/session stop + `active_stopped_subagents`), `lib.rs`, `tests/http_ws_api.rs`. |
| **Task 4** | `crates/app` | `state.rs` (`ChatViewMode::Subagent`, `WorkspaceSnapshotWithMeta` sync, `effective_session_status`, `pending_permissions_for_active`, `open_subagent`/`close_subagent`, `has_any_active_subagent_for_poll`, `is_session_active_for_mutation`, `build_chat_rows`) + cập nhật borrow nhỏ ở `view.rs` để workspace compile sạch. |
| **Task 5** | `crates/app` | `main.rs` (`set_subagent_resolver`), `view.rs` (Inbox `"Chờ subagent"` + active subagents line, `render_subagents_card`, badge + `Xem subagent` trên permission cards, `ChatViewMode::Subagent` viewer, nút Dừng subagent & parent, `Esc` thoát guarded, conditional `3s` poll, `active_stopped_subagents` reload sync). |
| **Task 6** | `web/` & `web/dist/` | `types.ts`, `api.ts`, `App.tsx`, `SessionInbox.tsx`, `QuestionWizardCard.tsx`, `SessionDetail.tsx`, tạo `SubagentDetail.tsx` (dùng chung `PermissionCard`), `styles.css`, tái tạo `web/dist/`, chạy đủ toàn bộ Verification Gates. |

---

### Task 1: `crates/core` — `SubagentInfo`, `CoreError::Ls`, Discovery/Hints/Transcript & `WorkspaceSnapshotWithMeta`

**Files:**
- Modify: `crates/core/src/models.rs`
- Modify: `crates/core/src/acp/wire.rs`
- Modify: `crates/core/src/antigravity.rs`
- Modify: `crates/core/src/workspace.rs`
- Modify (chỉ bổ sung field mặc định `parent_session_id: None, subagent_name: None` trên các `PendingPermissionInfo { .. }` struct literal có sẵn để `--workspace` compile): `crates/core/src/acp/manager.rs`, `crates/server/src/hook_bridge.rs`, `crates/server/src/live.rs`, `crates/app/src/state.rs`

**Interfaces:**
- **Produces (`models.rs`):**
  - `CoreError::Ls(String)` (`Display`: `"Language Server error: {msg}"`)
  - `pub struct SubagentInfo { pub id: String, pub parent_id: String, pub name: String, pub role: String, pub status: SessionStatus, pub summary: String, pub activity: String, pub nesting_depth: usize, pub has_pending_permission: bool, pub updated_at_ms: i64 }` (`#[serde(rename_all = "camelCase", default)]`, `updatedAt` alias `updatedAtMs`/`updated_at_ms`, `skip_serializing_if` cho optional/empty/zero/false).
  - `Session.subagents: Vec<SubagentInfo>`, `Session.waiting_subagents: bool` (dùng `skip_serializing_if` + `deserialize_null_default`).
  - `Session::has_active_subagent(&self) -> bool` và `Session::is_status_or_subagent_active(&self) -> bool`.
- **Produces (`acp/wire.rs`):**
  - `PendingPermissionInfo.parent_session_id: Option<String>`, `PendingPermissionInfo.subagent_name: Option<String>` (`skip_serializing_if = "Option::is_none"`).
  - `PendingPermissionInfo::effective_session_id(&self) -> &str`
  - `PendingPermissionInfo::belongs_to_session(&self, session_id: &str) -> bool`
- **Produces (`antigravity.rs`):**
  - `pub const DEFAULT_SUBAGENT_SUMMARY_LIMIT: usize = 1000;`
  - `ConversationSummary.{raw_status_running: bool, waiting_subagents_hint: bool}`
  - `pub struct RawSubagentSummary { pub conversation_id: String, pub parent_conversation_id: String, pub nesting_depth: usize, pub title: String, pub status: String, pub updated_at_ms: i64, pub derived_status: SessionStatus, pub not_fully_idle: bool }`
  - `pub struct AntigravitySummariesBundle { pub top_level: Vec<ConversationSummary>, pub subagents: Vec<RawSubagentSummary> }`
  - `pub struct SubagentLineage { pub root_parent_id: String, pub parent_id: String, pub nesting_depth: usize, pub summary_title: String }`
  - `pub struct SubagentHint { pub name: String, pub role: String }`
  - `pub struct SubagentTranscriptDetails { pub messages: Vec<ChatMessage>, pub summary: String, pub activity: String }`
  - `pub fn load_conversation_summaries_and_subagents(db_path: &Path, top_level_limit: usize, subagent_limit: usize, now_ms: i64) -> Result<AntigravitySummariesBundle, CoreError>`
  - `pub fn resolve_root_parent_id(start_id: &str, parent_links: &HashMap<String, String>, top_level_ids: &HashSet<String>) -> Option<String>` (tối đa `10` hop, chống chu trình).
  - `pub fn resolve_subagent_lineage(db_path: &Path, conversation_id: &str) -> Result<Option<SubagentLineage>, CoreError>`
  - `pub fn extract_parent_subagent_hints(transcript_path: &Path, parent_session_id: &str) -> HashMap<String, SubagentHint>`
  - `pub fn resolve_subagent_display_name(subagent_id: &str, summary_title: &str, hints: Option<&HashMap<String, SubagentHint>>) -> (String, String)`
  - `pub fn parse_subagent_transcript(transcript_path: &Path, subagent_id: &str) -> Result<Vec<ChatMessage>, CoreError>`
  - `pub fn parse_subagent_transcript_details(transcript_path: &Path, subagent_id: &str) -> Result<SubagentTranscriptDetails, CoreError>`
- **Produces (`workspace.rs`):**
  - `pub const MAX_IDLE_SUBAGENTS_PER_SESSION: usize = 10;`
  - `pub const SUBAGENT_STOP_GUARD_MS: i64 = 8_000;`
  - `pub struct WorkspaceSnapshotWithMeta { pub snapshot: WorkspaceSnapshot, pub base_statuses: HashMap<String, SessionStatus>, pub waiting_subagents_hints: HashSet<String> }`
  - `pub fn load_workspace_snapshot_with_meta(paths: &WorkspacePaths, store: Option<&SettingsStore>, now_ms: i64) -> Result<WorkspaceSnapshotWithMeta, CoreError>`
  - `pub fn subagent_transcript_path(paths: &WorkspacePaths, subagent_id: &str) -> Option<PathBuf>`
  - `pub fn sort_and_cap_subagents(subagents: &mut Vec<SubagentInfo>)`
  - `pub fn reconcile_parent_subagent_rollup(sess: &mut Session, base_status: SessionStatus, has_waiting_hint: bool, had_recently_stopped_subagent: bool)`
  - `pub fn apply_live_subagent_overlay(session: &mut Session, base_status: SessionStatus, has_waiting_hint: bool, pending_permissions: &[&PendingPermissionInfo], stopped_subagents: &HashMap<String, i64>, now_ms: i64)`
  - `pub fn load_subagent_messages_for_parent(paths: &WorkspacePaths, parent_session: &Session, subagent_id: &str, now_ms: i64) -> Result<Option<(SubagentInfo, Vec<ChatMessage>)>, CoreError>`
  - `pub fn resolve_subagent_parent_with_name(paths: &WorkspacePaths, conversation_id: &str) -> Result<Option<(String, String)>, CoreError>`

- [ ] **Step 1: Viết unit tests FAIL trong `models.rs`, `acp/wire.rs`, `antigravity.rs`, và `workspace.rs`**

  - `models.rs` & `acp/wire.rs`:
    - `subagent_info_and_session_subagents_serde_roundtrip_and_omit_defaults`: kiểm tra `Session.subagents: []` và `waiting_subagents: false` không xuất hiện trong JSON; `SubagentInfo` deserialize được cả `updatedAt` / `updatedAtMs`; `CoreError::Ls("boom".into()).to_string()` chứa `"Language Server error: boom"`; `has_active_subagent` và `is_status_or_subagent_active` trả đúng kết quả.
    - `pending_permission_info_routes_effective_session_and_ownership`: `parent_session_id: Some("root")` -> `effective_session_id() == "root"`, `belongs_to_session("sub")` & `belongs_to_session("root")` đều `true`, `belongs_to_session("other") == false`.
  - `antigravity.rs`:
    - `load_conversation_summaries_top_level_not_starved_by_newer_subagents`: chèn >`limit` (ví dụ 5) bản ghi subagent mới hơn 2 bản ghi top-level với `limit = 2`, xác nhận `load_conversation_summaries` vẫn trả đủ cả 2 phiên top-level trên cả modern và legacy schema.
    - `load_bundle_resolves_nested_lineage_cycles_and_parent_hints`: subagent 2 cấp và 3 cấp đều trỏ về `root`, chu trình `a -> b -> a` và chuỗi `> 10` cấp trả `None` không treo; `extract_parent_subagent_hints` bắt được cả `invoke_subagent` (`Role`/`TypeName`) và `swarm` (`action: "add"`) gắn FIFO với `conversationId`/UUID ở step `GENERIC`/`SYSTEM`, giữ thứ tự ưu tiên **Hint → `summary.title` (khi khác ID) → `Subagent #<8 chars>`**.
    - `parse_subagent_transcript_details_keeps_first_system_task_and_recovers_full`: giữ bước `<SYSTEM_MESSAGE>` đầu tiên làm `role = "system"` cắt an toàn tối đa `800` chars UTF-8 (tiếng Việt có dấu), bỏ bước `<SYSTEM_MESSAGE>` thứ 2, phục hồi từ `transcript_full.jsonl`, điền `activity` và `summary`.
  - `workspace.rs`:
    - `snapshot_with_meta_enriches_active_subagents_caps_idle_at_10_and_isolates_orphans`: gộp 12 subagent idle + 1 running + 1 waiting về phiên gốc (cap còn 10 idle + 2 active), bỏ qua subagent thuộc phiên cha đã xóa/ẩn, chỉ đọc transcript của subagent active, giữ `waiting_subagents_hints` tách khỏi `base_statuses` (`Idle` khi `CASCADE_RUN_STATUS_IDLE + not_fully_idle`, `Running` khi `CASCADE_RUN_STATUS_RUNNING`).
    - `apply_live_subagent_overlay_demotes_parent_when_last_subagent_stopped_within_8s`: khi subagent trong `stopped_subagents` còn hạn `< 8_000` ms, subagent về `Idle` (`"Đã dừng bởi người dùng"`), `parent` có `base_status == Idle` + `has_waiting_hint == true` tự hạ về `Idle` (`waiting_subagents == false`), còn `parent` có `base_status == Running` vẫn giữ `Running`; đồng thời `pending_permissions` mang `parent_session_id` nâng đúng subagent và cha lên `WaitingPermission` kể cả khi DB chưa kịp ghi nhận.
    - `load_subagent_messages_for_parent_enforces_ownership_and_handles_missing_transcript`: chặn IDOR (subagent của phiên khác hoặc chứa `../`) trả `Ok(None)`, cho phép subagent idle ngoài top-10 nhờ `resolve_subagent_lineage`, và trả `Ok(Some((info, vec![])))` khi chưa có `transcript.jsonl`.

- [ ] **Step 2: Chạy test xác nhận FAIL**

  Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-core`
  Expected: FAIL do chưa có `CoreError::Ls`, `SubagentInfo`, các field mới trên `PendingPermissionInfo`, và các hàm mới ở `antigravity.rs`/`workspace.rs`.

- [ ] **Step 3: Triển khai các thay đổi ở `models.rs`, `acp/wire.rs`, `antigravity.rs`, `workspace.rs` và bổ sung field mặc định trên literal ở `manager.rs`/`server`/`app`**

  - Cập nhật `models.rs` và `acp/wire.rs`; cập nhật các literal `PendingPermissionInfo { .. }` hiện có trong `acp/manager.rs`, `crates/server/src/{hook_bridge.rs, live.rs}`, và `crates/app/src/state.rs` với `parent_session_id: None, subagent_name: None`.
  - Trong `antigravity.rs`: tách SQL top-level (`WHERE COALESCE(TRIM(parent_conversation_id), '') = '' AND COALESCE(nesting_depth, 0) <= 0`) & subagent (`WHERE COALESCE(TRIM(parent_conversation_id), '') != '' OR COALESCE(nesting_depth, 0) > 0`), viết hàm thuần `std` quét UUID `8-4-4-4-12` (không dùng `regex`), trích `extract_system_message_task` theo biên UTF-8 `800` chars, xuất bản các hàm public mới.
  - Trong `workspace.rs`: giữ `load_workspace_snapshot_with_store` ủy quyền `load_workspace_snapshot_with_meta(...).map(|m| m.snapshot)`, tính `base_statuses` & `waiting_subagents_hints`, triển khai `sort_and_cap_subagents`, `reconcile_parent_subagent_rollup`, `apply_live_subagent_overlay`, `load_subagent_messages_for_parent`, và `resolve_subagent_parent_with_name`.

- [ ] **Step 4: Chạy fmt, clippy và unit test toàn workspace**

  Run:
  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-core
  ```
  Expected: PASS (0 error, 0 warning).

- [ ] **Step 5: Commit Task 1**

  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git add crates/core/src/models.rs crates/core/src/acp/wire.rs crates/core/src/acp/manager.rs crates/core/src/antigravity.rs crates/core/src/workspace.rs crates/server/src/hook_bridge.rs crates/server/src/live.rs crates/app/src/state.rs
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git commit -m "feat(core): add subagent models, discovery, hints, transcript parser, and base-status overlay"
  ```

---

### Task 2: `crates/core` — Module `antigravity_ls.rs` (Dừng LS an toàn) & `AcpManager` Subagent Resolver

**Files:**
- Create: `crates/core/src/antigravity_ls.rs`
- Modify: `crates/core/src/lib.rs` (`pub mod antigravity_ls;`)
- Modify: `crates/core/src/acp/mod.rs` (re-export `ResolvedSubagentParent`, `SubagentParentResolver`)
- Modify: `crates/core/src/acp/manager.rs`

**Interfaces:**
- **Consumes:** Task 1 (`CoreError::Ls`, `PendingPermissionInfo.{parent_session_id, subagent_name}`, `workspace::SUBAGENT_STOP_GUARD_MS`).
- **Produces (`antigravity_ls.rs`):**
  - Re-export `pub use crate::workspace::SUBAGENT_STOP_GUARD_MS;`
  - Hằng số: `LS_POSITIVE_CACHE_TTL_MS = 8_000`, `LS_NEGATIVE_CACHE_TTL_MS = 10_000`, `LS_MAX_LOG_TAIL_BYTES = 256 * 1024`, `LS_RPC_TIMEOUT_SECS = 2`, `LS_DISCOVERY_TIMEOUT_MS = 1_500`, `LS_MAX_TRAJECTORY_PAGES = 50`.
  - `pub struct LsClientConfig { pub address: String, pub csrf_token: String, pub use_https: bool }`
  - `pub enum LsCancelOutcome { CancelledViaInvocation { address: String }, CancelledViaSteps { address: String, step_count: usize } }`
  - `pub fn validate_loopback_address(raw: &str) -> Result<String, CoreError>`
  - `pub fn validate_csrf_token(raw: &str) -> Result<String, CoreError>`
  - `pub fn parse_ls_process_and_log_output(ps_output: &str, log_output: &str) -> Vec<LsClientConfig>`
  - `pub fn parse_lsof_listening_ports(lsof_output: &str) -> Vec<String>`
  - `pub fn order_ls_candidates(ps_output: &str, log_output: &str, lsof_output: &str) -> Vec<LsClientConfig>`
  - `pub fn build_curl_stdin_config(url: &str, csrf_token: &str, body_json: &str) -> Result<String, CoreError>`
  - `pub fn discover_language_servers() -> Vec<LsClientConfig>` & `pub fn invalidate_ls_discovery_cache()`
  - `pub fn cancel_cascade_with_rpc<F>(conversation_id: &str, servers: &[LsClientConfig], call_rpc: F) -> Result<LsCancelOutcome, CoreError> where F: FnMut(&LsClientConfig, &str, &Value) -> Result<Value, CoreError>`
  - `pub fn cancel_cascade_direct(conversation_id: &str) -> Result<LsCancelOutcome, CoreError>`
- **Produces (`acp/manager.rs`):**
  - `pub struct ResolvedSubagentParent { pub parent_session_id: String, pub subagent_name: String }`
  - `pub type SubagentParentResolver = Arc<dyn Fn(&str) -> Option<ResolvedSubagentParent> + Send + Sync>;`
  - `AcpManager::set_subagent_resolver(&self, resolver: SubagentParentResolver)`

- [ ] **Step 1: Viết unit tests FAIL trong `antigravity_ls.rs` và `acp/manager.rs`**

  - Trong `antigravity_ls.rs`:
    - `validate_loopback_and_csrf_rejects_ssrf_and_header_injection`: chấp nhận `127.0.0.1:42000`, `localhost:8443`, `[::1]:9000`; từ chối `192.168.1.10:80`, `example.com:443`, `127.0.0.1:0`, chứa `@`/`/`/`\r`/`\n`/`\0`; `validate_csrf_token` từ chối rỗng, `\r`, `\n`, `"`, `\0`.
    - `order_ls_candidates_prefers_live_lsof_log_ports_newest_first_then_fallback`: kiểm chứng thứ tự ưu tiên (cổng log khớp `lsof` mới nhất → cổng log còn lại → cổng `lsof` ghép CSRF; bỏ qua cổng raw LSP TCP).
    - `build_curl_stdin_config_escapes_body_and_keeps_csrf_out_of_argv`: xác nhận header CSRF + URL + JSON body nằm hoàn toàn trong stdin config, escape `\` và `"`.
    - `cancel_cascade_with_rpc_tries_invocation_then_paged_steps_and_rejects_invalid_ids`: từ chối rỗng và `"agy-123"`; `CancelCascadeInvocation` 2xx → `CancelledViaInvocation`; fallback khi `Invocation` lỗi → gọi `GetCascadeTrajectory` + phân trang `GetCascadeTrajectorySteps` (giới hạn `LS_MAX_TRAJECTORY_PAGES`) → `CancelCascadeSteps` chỉ cho step `RUNNING`/`WAITING`/`PENDING` (hoặc `[last]` nếu không có active) → `CancelledViaSteps`.
  - Trong `acp/manager.rs`:
    - `subagent_permission_inherits_parent_turn_liveness_auto_approve_and_parent_cancel`: dùng fake ACP subprocess + `set_subagent_resolver` ánh xạ `sub-1 -> (sess-root, "Code Auditor")`:
      1. Khi `sess-root` đang có active turn và subagent gửi `session/request_permission` (Manual) → **không** bị auto-cancel, `AcpEvent::PermissionRequested` mang `session_id = "sub-1"`, `parent_session_id = Some("sess-root")`, `subagent_name = Some("Code Auditor")`, đồng thời cho phép bấm `decide_permission`.
      2. Khi `AutoApprove` bật ở scope `Session` cho `sess-root` (dù bật trước hay gọi `sweep_auto_approve_pending` sau) → tự duyệt ngay quyền của `sub-1`.
      3. Khi `cancel_session("sess-root")` được gọi → thu hồi & emit `PermissionResolved` cho cả permission treo của `sub-1`.

- [ ] **Step 2: Chạy test xác nhận FAIL**

  Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-core`
  Expected: FAIL do chưa có `antigravity_ls.rs` và `SubagentParentResolver`.

- [ ] **Step 3: Tạo `antigravity_ls.rs`, khai báo trong `lib.rs`, và cập nhật `acp/mod.rs` + `acp/manager.rs`**

  - Viết `antigravity_ls.rs` thuần `std` + `serde_json`: parse process `ps ax -o command=`, đọc đuôi `256 KiB` của `~/Library/Logs/Antigravity/language_server.log` và `~/Library/Logs/Antigravity IDE/language_server.log`, parse `lsof -nP -iTCP -sTCP:LISTEN -c language_`, discovery cache với `Mutex`, static allowlist 4 RPC methods, gọi `/usr/bin/curl --config -` (`-k` chỉ cho scheme `https` trên địa chỉ loopback đã validate), invalidates cache khi `!had_http_response`.
  - Cập nhật `acp/manager.rs`: `subagent_resolver: Mutex<Option<SubagentParentResolver>>` trên `ManagerInner`, bảo đảm `handle_server_request` gọi resolver **trước** `auto_approve.snapshot()` và **ngoài** `inner.state`, cập nhật `PendingPermission`, `sweep_auto_approve_pending`, và `cancel_session`.

- [ ] **Step 4: Chạy fmt, clippy và unit test**

  Run:
  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-core
  ```
  Expected: PASS (0 error, 0 warning).

- [ ] **Step 5: Commit Task 2**

  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git add crates/core/src/antigravity_ls.rs crates/core/src/lib.rs crates/core/src/acp/mod.rs crates/core/src/acp/manager.rs
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git commit -m "feat(core): add macOS Antigravity Language Server cancel client and ACP subagent resolver"
  ```

---

### Task 3: `crates/server` — Subagent REST APIs, Hook Routing, Coordinated Stop & Integration Tests

**Files:**
- Modify: `crates/server/src/hook_bridge.rs`
- Modify: `crates/server/src/live.rs`
- Modify: `crates/server/src/routes.rs`
- Modify: `crates/server/src/runtime.rs`
- Modify: `crates/server/src/lib.rs`
- Modify: `crates/server/tests/http_ws_api.rs`

**Interfaces:**
- **Consumes:** Task 1 & Task 2 (`SubagentInfo`, `WorkspaceSnapshotWithMeta`, `load_workspace_snapshot_with_meta`, `apply_live_subagent_overlay`, `load_subagent_messages_for_parent`, `resolve_subagent_parent_with_name`, `antigravity_ls::cancel_cascade_direct`, `AcpManager::set_subagent_resolver`, `SUBAGENT_STOP_GUARD_MS`).
- **Produces (`hook_bridge.rs`):**
  - `register_permission(..., parent_session_id: Option<String>, subagent_name: Option<String>, ...)`
  - `pub fn deny_all_for_session(&self, session_id: &str, reason: &str) -> Vec<PendingPermissionInfo>`
  - `has_pending_for_session` & `sweep_auto_approve_pending` sử dụng `belongs_to_session` & `effective_session_id()`.
- **Produces (`live.rs`):**
  - `ServerLiveState.stopped_subagents: HashMap<String, i64>`
  - `record_subagent_stopped(&mut self, subagent_id: &str, now_ms: i64)`
  - `active_stopped_subagents(&mut self, now_ms: i64) -> HashMap<String, i64>`
  - `effective_status` dùng `perm.belongs_to_session(&session.id)`.
- **Produces (`routes.rs`, `runtime.rs`, `lib.rs`):**
  - `GET /api/sessions/{id}/subagents/{subagent_id}/messages` → `200 { parentSession, subagent, messages, hasMore, nextBeforeStep }` (`404 session_not_found` / `subagent_not_found`).
  - `POST /api/sessions/{id}/subagents/{subagent_id}/stop` → `200 StopSubagentOutcome { ok, subagentId, lsCancelled, warning? }` (`404`).
  - `POST /api/sessions/{id}/stop` (`stop_session_coordinated`): hủy ACP parent + từ chối hook permissions (`belongs_to_session`) + `stopped_subagents` + best-effort `cancel_cascade_direct` lên các subagent Antigravity active (KHÔNG gọi lên chính parent).
  - `pub struct StopSubagentOutcome` (re-export từ `lib.rs`).
  - `EmbeddedServerHandle::{stop_subagent, stop_session, active_stopped_subagents}`.
  - `start_inner` gọi `acp.set_subagent_resolver(...)`.

- [ ] **Step 1: Viết unit & integration tests FAIL trong `hook_bridge.rs`, `live.rs`, và `tests/http_ws_api.rs`**

  - `hook_bridge.rs` & `live.rs`: `deny_all_for_session` từ chối mọi quyền khớp `belongs_to_session`; `sweep_auto_approve_pending` duyệt quyền subagent theo `parent_session_id`; `active_stopped_subagents` tự loại bỏ entry quá `8_000` ms.
  - `tests/http_ws_api.rs`:
    1. `subagent_state_and_messages_api_enforces_auth_ownership_and_pagination`: `GET /api/state` trả `sessions[].subagents` + `waitingSubagents`; `GET .../subagents/{sub}/messages` (`401` khi thiếu PIN, `404 subagent_not_found` với `../` hoặc subagent thuộc phiên khác, `200` với pagination & tin nhắn `role: "system"`).
    2. `stop_subagent_api_denies_hook_permission_demotes_parent_and_clears_409_conflict`: tạo subagent đang chờ `PreToolUse` hook permission (`409 session_active` khi thử `DELETE` / `PUT project` phiên cha) → gọi `POST .../subagents/{sub}/stop` → kiểm tra `200 { ok: true, subagentId, lsCancelled }` + WS `Resync` + hook nhận `{"decision":"deny",...}` + ngay sau đó `DELETE /api/sessions/{parent}` thành công `200` (không còn `409 session_active`), còn phiên cha đang `CASCADE_RUN_STATUS_RUNNING` vẫn giữ `Running`.
    3. `stop_parent_session_api_cancels_child_hooks_and_subagents_without_ls_cancelling_parent`: kiểm chứng dừng phiên cha qua `POST /api/sessions/{id}/stop` từ chối hook permission của subagent con, bật guard & dừng subagent best-effort, và không gọi LS cancel vào chính `parent_id` (test với fake LS HTTP server đếm `cascadeId` nhận được).
    4. `pre_tool_use_subagent_hook_inherits_parent_auto_approve_checks_deleted_and_deep_links_push`: hook `run_command` mang `conversation_id = sub_id` (không nằm trong `streaming_turns` nhưng phiên cha đang trong `streaming_turns` hoặc bật `remote_intercept`) vẫn bị chặn khi chưa Auto-Approve (kể cả phân biệt đúng `is_acp_direct` vs `is_acp_parent`), gắn `parentSessionId` & `subagentName`, ghi `build_permission_push_payload` với URL `/#/session/{parent}/subagent/{sub}`, thừa kế Auto-Approve khi bật ở phiên cha, và trả `ask` ngay khi phiên cha bị `deleted_session` tombstone; các hook `Stop`/`PostToolUse`/`SessionStart` phát `Resync`.

- [ ] **Step 2: Chạy test xác nhận FAIL**

  Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-server`
  Expected: FAIL do chưa có routes subagent, `stopped_subagents`, `stop_session_coordinated`, và hook routing.

- [ ] **Step 3: Triển khai `hook_bridge.rs`, `live.rs`, `routes.rs`, `runtime.rs`, `lib.rs`**

  - Cập nhật `hook_bridge.rs` và `live.rs`.
  - Cập nhật `routes.rs`: `load_merged_snapshot` dùng `load_workspace_snapshot_with_meta` + `apply_live_subagent_overlay`; cập nhật `is_session_active`; triển khai `get_subagent_messages` (chỉ rõ đồng bộ trạng thái `subagent` trả về theo `live.pending_permissions` và `live.stopped_subagents` ngay cả khi fallback lineage ngoài top-10), `stop_subagent_coordinated`, `stop_session_coordinated`; cập nhật `handle_pre_tool_use_hook`, `handle_hook`, `build_permission_push_payload`, và phát `Resync` khi quyền subagent được giải quyết.
  - Cập nhật `runtime.rs` & `lib.rs`: gắn `acp.set_subagent_resolver` trong `start_inner`, export `StopSubagentOutcome` và các method `stop_subagent`, `stop_session`, `active_stopped_subagents` trên `EmbeddedServerHandle`.

- [ ] **Step 4: Chạy fmt, clippy và test workspace**

  Run:
  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-server
  ```
  Expected: PASS (0 error, 0 warning).

- [ ] **Step 5: Commit Task 3**

  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git add crates/server/src/ crates/server/tests/http_ws_api.rs
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git commit -m "feat(server): add subagent APIs, coordinated stop, hook attribution, and parent resync"
  ```

---

### Task 4: `crates/app` — Pure `state.rs` Subagent State, Rollup, Guards & Minimal Compile Wiring

**Files:**
- Modify: `crates/app/src/state.rs`
- Modify: `crates/app/src/view.rs` (cập nhật tối thiểu chữ ký/borrow tại `should_refresh_diff_after_acp_event`, `should_refresh_diff_after_metadata_mutation`, `handle_set_chat_view_mode`, `render_chat`, `render_chat_header`, và các call sites test của `ChatViewMode` vì `ChatViewMode::Subagent` chứa `String` không còn `Copy`)

**Interfaces:**
- **Consumes:** Task 1 (`SubagentInfo`, `WorkspaceSnapshotWithMeta`, `apply_live_subagent_overlay`, `SUBAGENT_STOP_GUARD_MS`, `PendingPermissionInfo::{belongs_to_session, effective_session_id}`).
- **Produces (`state.rs`):**
  - `pub enum ChatViewMode { #[default] Chat, Diff, Subagent { parent_session_id: String, subagent_id: String } }` (derive `Debug, Clone, PartialEq, Eq, Default`).
  - Field trên `WorkspaceState`: `base_session_statuses`, `waiting_subagents_hints`, `subagent_messages`, `subagent_loading`, `subagent_error`, `subagent_stopping_ids`, `stopped_subagents`.
  - `WorkspaceState::replace_snapshot_with_meta(&mut self, meta: WorkspaceSnapshotWithMeta, overrides: Option<&StateOverrides>, now_ms: i64)`
  - `WorkspaceState::apply_subagent_overlays_to_snapshot(&mut self, now_ms: i64)`
  - `WorkspaceState::effective_waiting_subagents(&self, session: &Session) -> bool`
  - `WorkspaceState::open_subagent(&mut self, parent_session_id: String, subagent_id: String)` & `close_subagent(&mut self)`
  - `WorkspaceState::active_subagent_info(&self) -> Option<(&Session, Option<&SubagentInfo>)>`
  - `WorkspaceState::set_subagent_messages(&mut self, subagent_id: String, messages: Vec<ChatMessage>)`
  - `WorkspaceState::has_any_active_subagent_for_poll(&self) -> bool`
  - `WorkspaceState::is_session_active_for_mutation(&self, session_id: &str) -> bool`

- [ ] **Step 1: Viết bộ unit tests FAIL trong `crates/app/src/state.rs`**

  - `subagent_rollup_demotes_parent_on_stop_guard_and_preserves_raw_running`: xác nhận `replace_snapshot_with_meta` + `stopped_subagents` (còn `< 8_000` ms) hạ `effective_session_status` từ `Running` (`not_fully_idle`) về `Idle`, còn `base_status == Running` giữ nguyên `Running`; `effective_waiting_subagents` trả đúng giá trị kể cả khi quyền subagent vừa vào từ `HookPermissionRequested`.
  - `subagent_permission_routing_and_active_filter_between_chat_and_subagent_modes`:
    - `apply_hook_permission_requested` với `parent_session_id: Some("p1")` trả `false` (không ép reload thừa khi `p1` đã có sẵn);
    - Trong `ChatViewMode::Chat`: `pending_permissions_for_active()` trả cả quyền của `p1` lẫn `sub-1`;
    - Khi `open_subagent("p1", "sub-1")`: `pending_permissions_for_active()` chỉ trả quyền của `sub-1`, `build_chat_rows()` đọc `subagent_messages["sub-1"]` kèm `LoadMore` và **không** render `StreamingTurn` của `p1`.
  - `subagent_navigation_polling_and_mutation_guards`:
    - `close_subagent()` và `select_session("other")` thoát `ChatViewMode::Subagent` về `ChatViewMode::Chat`;
    - `has_any_active_subagent_for_poll()` trả `true` khi có subagent đang chạy/chờ duyệt hoặc đang ở `ChatViewMode::Subagent`, trả `false` khi tất cả đã rảnh ở `Chat`/`Diff`;
    - `is_session_active_for_mutation` trả `true` khi còn subagent chạy/chờ duyệt và trả `false` ngay sau khi subagent được dừng.

- [ ] **Step 2: Chạy test xác nhận FAIL**

  Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app state::tests`
  Expected: FAIL do chưa có `ChatViewMode::Subagent` và các phương thức/trường subagent trên `WorkspaceState`.

- [ ] **Step 3: Triển khai `state.rs` và chỉnh tối thiểu chỗ mượn `&ChatViewMode` trong `view.rs`**

  - Cập nhật `ChatViewMode`, `WorkspaceState`, `replace_snapshot_with_meta` (giữ `replace_snapshot_with_overrides` ủy quyền để test cũ không gãy), `apply_subagent_overlays_to_snapshot`, `effective_session_status`, `effective_waiting_subagents`, `pending_permissions_for_active`, `apply_hook_permission_requested`, `open_subagent`, `close_subagent`, `active_subagent_info`, `set_subagent_messages`, `has_any_active_subagent_for_poll`, `is_session_active_for_mutation`, `build_chat_rows`, `select_session`.
  - Cập nhật chữ ký `should_refresh_diff_after_acp_event(&ChatViewMode, ...)`, `should_refresh_diff_after_metadata_mutation(&ChatViewMode, ...)` và nhánh match/so sánh `ChatViewMode` trong `view.rs` để `--workspace` compile sạch.

- [ ] **Step 4: Chạy fmt, clippy và test `agent-desk-app`**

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
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git commit -m "feat(app): add pure subagent state, rollup, view mode, and polling/mutation guards"
  ```

---

### Task 5: `crates/app` — Wiring `main.rs` & Giao diện GPUI Runtime Subagents (`view.rs`)

**Files:**
- Modify: `crates/app/src/main.rs`
- Modify: `crates/app/src/view.rs`

**Interfaces:**
- **Consumes:** Task 1–4 (`WorkspaceSnapshotWithMeta`, `load_workspace_snapshot_with_meta`, `load_subagent_messages_for_parent`, `resolve_subagent_parent_with_name`, `antigravity_ls::cancel_cascade_direct`, `EmbeddedServerHandle::{stop_subagent, stop_session, active_stopped_subagents}`, `WorkspaceState` subagent APIs).
- **Produces (`main.rs`, `view.rs`):**
  - `main.rs`: gọi `acp_manager.set_subagent_resolver(...)` dùng `paths.clone()`.
  - `view.rs`: Inbox `"Chờ subagent"` badge + dòng tóm tắt active subagents; `render_subagents_card`; badge `"Subagent: <name>"` + nút `"Xem subagent"` trong `render_permission_card` & `render_question_wizard_card`; header & khung read-only `ChatViewMode::Subagent` (gồm card `"Nhiệm vụ giao cho Subagent"` cho `role == "system"`, ẩn nút `Rẽ nhánh` & Composer, `■ Dừng Subagent`); `Esc` thoát `ChatViewMode::Subagent` guarded; `handle_stop_subagent` & `handle_cancel_active_turn` (gọi `server_handle.stop_session` khi có); `reload` đồng bộ `active_stopped_subagents()`; `_subagent_poll_task` (`3s` chỉ chạy khi `has_any_active_subagent_for_poll()`).

- [ ] **Step 1: Viết unit tests FAIL cho helper thuần trong `crates/app/src/view.rs`**

  - `root_escape_exits_subagent_mode_only_without_modals_popovers_or_ime`: xác nhận helper quyết định hành vi `Esc` ưu tiên đóng `ActiveModal` → `inline_rename` → `ActiveHeaderPopover` → thoát `ChatViewMode::Subagent` → no-op; chặn hoàn toàn khi `focused_composing == true`.
  - `is_session_active_for_metadata_and_reload_stopped_sync_guard_active_subagents`: `is_session_active_for_metadata` trả `true` khi subagent đang chạy hoặc chờ duyệt (chặn Move/Delete modal) và trả `false` khi subagent được đánh dấu trong `active_stopped_subagents()` lúc `reload`.

- [ ] **Step 2: Chạy test xác nhận FAIL**

  Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app view::tests`
  Expected: FAIL do chưa có helper/trường UI mới ở `view.rs`.

- [ ] **Step 3: Triển khai `main.rs` và `view.rs`**

  - Trong `main.rs`: gắn `acp_manager.set_subagent_resolver(...)` (lập tức sau khi tạo `acp_manager`).
  - Trong `view.rs`:
    - Cập nhật `render_session_card` (Inbox), `render_chat` (`render_subagents_card`), `render_chat_header` (header riêng khi `ChatViewMode::Subagent`), `render_permission_card` & `render_question_wizard_card`, `render_message_item` (ẩn `Rẽ nhánh` + style card nhiệm vụ `role == "system"` trong mode `Subagent`), footer read-only thay cho composer khi xem subagent, `on_root_key_down` (thoát `Subagent` bằng `Esc` an toàn IME).
    - Cài đặt `handle_open_subagent` / `request_subagent_messages_load` (với `subagent_load_generation` chống stale response), `handle_stop_subagent`, `handle_cancel_active_turn` qua `server_handle.stop_session`, `reload` dùng `load_workspace_snapshot_with_meta` + `active_stopped_subagents`, `_subagent_poll_task` chu kỳ `3s` có điều kiện (`has_any_active_subagent_for_poll()`), và cập nhật `ServerUiEvent::WorkspaceMetadataChanged` làm mới luôn subagent đang mở.

- [ ] **Step 4: Chạy fmt, clippy, test và build binary**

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
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git add crates/app/src/main.rs crates/app/src/view.rs
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git commit -m "feat(app): add GPUI runtime subagents UI, read-only viewer, LS stop, and conditional polling"
  ```

---

### Task 6: `web/` & `web/dist/` — Mobile PWA Runtime Subagents UI, Build & Toàn bộ Cổng Kiểm Tra

**Files:**
- Modify: `web/src/types.ts`
- Modify: `web/src/api.ts`
- Modify: `web/src/App.tsx`
- Modify: `web/src/components/SessionInbox.tsx`
- Modify: `web/src/components/QuestionWizardCard.tsx`
- Modify: `web/src/components/SessionDetail.tsx`
- Create: `web/src/components/PermissionCard.tsx` (tách từ `SessionDetail.tsx` để dùng chung với `SubagentDetail.tsx`, thêm prop `onOpenSubagent?: (parentSessionId: string, subagentId: string) => void`)
- Create: `web/src/components/SubagentDetail.tsx`
- Modify: `web/src/styles.css`
- Regenerate: `web/dist/*`

**Interfaces:**
- **Consumes:** Task 3 (`GET /api/state` `subagents` + `waitingSubagents`, `PendingPermissionInfo.{parentSessionId, subagentName}`, `GET /api/sessions/{id}/subagents/{subId}/messages`, `POST /api/sessions/{id}/subagents/{subId}/stop`, `WsServerMessage::Resync`).
- **Produces:** Mobile PWA hoàn chỉnh (`>= 44px` touch targets, 0 `window.confirm`/`window.prompt`, hash route `#/session/:id/subagent/:subId`, conditional `3.5s` poll khi tab hiển thị & có subagent active hoặc đang xem subagent), và bundle tĩnh `web/dist/*` nhúng vào `agent-desk`.

- [ ] **Step 1: Cập nhật `web/src/types.ts` và `web/src/api.ts`**

  - `types.ts`: thêm `SubagentInfo`, `Session.{subagents?, waitingSubagents?}`, `PendingPermissionInfo.{parentSessionId?, subagentName?}`, `SubagentMessagesResponse`, `StopSubagentResponse`, và helpers `effectivePermissionSessionId`, `permissionBelongsToSession`, `hasActiveSubagent`.
  - `api.ts`: thêm `ERROR_CODE_MESSAGES.subagent_not_found`, `getSubagentMessages(parentId, subagentId, opts?)`, `stopSubagent(parentId, subagentId)`.

- [ ] **Step 2: Cập nhật `App.tsx`, `SessionInbox.tsx`, `QuestionWizardCard.tsx`, `SessionDetail.tsx`, tạo `SubagentDetail.tsx`, và cập nhật `styles.css`**

  - `App.tsx`: hỗ trợ parse/điều hướng hash `#/session/:id/subagent/:subId` (nếu `activeSession` không còn tồn tại thì tự về `#/`), gom `activeSessionPermissions` bằng `permissionBelongsToSession`, cập nhật WS handler (`effectivePermissionSessionId`), và chạy conditional `3500ms` poll **chỉ khi** `!document.hidden && (activeSubagentId !== null || sessions.some(hasActiveSubagent))`.
  - `SessionInbox.tsx`: nhóm quyền vào phiên gốc (`parentSessionId?.trim() || sessionId`), nâng trạng thái `waiting_permission`/`running`, hiển thị pill `"Chờ subagent"` (`.badge-subagent`) và dòng ngắn `"Subagent: <tên1>, <tên2> (+N)"` trên thẻ phiên cha.
  - `PermissionCard.tsx`, `QuestionWizardCard.tsx` & `SessionDetail.tsx`: thêm prop `onOpenSubagent?: (parentSessionId: string, subagentId: string) => void`, hiển thị pill `Subagent: <name>` + nút `Xem subagent` (chỉ khi `perm.parentSessionId` có giá trị và truyền callback); trong `SessionDetail.tsx` thêm `SubagentsCard` thu gọn/mở rộng (kèm nút mở `SubagentDetail` & nút `■ Dừng` nhanh), và kiểm tra `hasActiveSubagent(session)` ở guard Chuyển Dự án / Xóa phiên.
  - `SubagentDetail.tsx` & `styles.css`: màn hình Mobile-First read-only cho subagent (touch target `>= 44px`, header `←` về `#/session/:id`, tên + role + status + nút `■ Dừng`, cảnh báo `warning` nhẹ nếu LS không chạy, thẻ **"Nhiệm vụ được giao"** cho `role === "system"`, phân trang `beforeStep`, danh sách permission của chính `subagentId`, chân trang read-only + nút `Về phiên cha`; tuyệt đối không dùng `window.confirm`/`window.prompt`).

- [ ] **Step 3: Kiểm tra TypeScript và rebuild `web/dist/`**

  Run:
  ```bash
  npm --prefix web run typecheck
  npm --prefix web run build
  ```
  Expected: PASS (0 TS errors, tái tạo sạch `web/dist/`).

- [ ] **Step 4: Chạy toàn bộ Verification Gates & kiểm tra không thêm dependency**

  Run:
  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo build --bin agent-desk
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git diff -- Cargo.toml Cargo.lock crates/*/Cargo.toml web/package.json
  ```
  Expected: Toàn bộ PASS (0 error, 0 warning), diff dependency trống.

- [ ] **Step 5: Commit Task 6**

  ```bash
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git add web/
  DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer git commit -m "feat(web): add mobile PWA runtime subagents UI, read-only detail view, and permission routing"
  ```
