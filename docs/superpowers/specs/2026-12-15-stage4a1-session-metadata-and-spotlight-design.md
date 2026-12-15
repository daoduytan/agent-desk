# Thiết kế Chặng 4A-1 — Quản lý Session 2 chiều & Spotlight Search (`Cmd+K`)

- **Ngày:** 2026-12-15
- **Repo đích:** `agent-desk-with-rust`
- **Dự án tham chiếu (chỉ đọc):**
  - `../agent-manager/internal/store/{sqlite.go,labels.go}`
  - `../agent-manager/internal/hub/{server.go,labels.go}`
  - `../agent-manager/web/src/lib/spotlightSearch.ts`
  - `../agent-manager/web/src/components/spotlight/SpotlightModal.tsx`
  - `../agent-manager/web/src/components/{SessionActionsMenu.tsx,SessionContextMenu.tsx,SessionLabelPicker.tsx,SessionLifecyclePicker.tsx}`
- **Phạm vi:** Nhịp **4A-1** — Quản lý metadata phiên 2 chiều (**đổi tên, ghim/bỏ ghim, lifecycle, CRUD & gán nhãn, đổi dự án, ẩn/xóa phiên**) đồng bộ giữa **Desktop GPUI** và **Mobile PWA**, kèm **Spotlight Search (`Cmd+K`)** trên Desktop GPUI; lưu bền qua lớp override/tombstone trong `~/.agent-desk/state.db` và giữ `~/.agent-manager/hub.db` **100% read-only**.

---

## 1. Mục tiêu & Lý do (Intent & Why)

Sau Chặng 1–3 và Nhịp 2D, `agent-desk` đã hiển thị được 3 cột Desktop GPUI, chat với Antigravity qua ACP + Hooks, Mobile PWA nhúng tĩnh + Web Push VAPID, và Auto-Approve + Question Wizard. Tuy nhiên toàn bộ metadata tổ chức phiên (**tiêu đề tùy chỉnh, ghim, lifecycle `active`/`on_hold`/`complete`/`dropped`, danh sách nhãn & nhãn gắn trên phiên, gán dự án, xóa/ẩn phiên**) mới chỉ đọc **read-only** từ `hub.db`, và chưa có lối tắt nhảy nhanh giữa các dự án/phiên.

Chặng **4A-1** giải quyết trực tiếp 2 nút thắt để dùng `agent-desk` thay thế hoàn toàn server Go trong thao tác hằng ngày:
1. **Chỉnh sửa metadata phiên 2 chiều & đồng bộ Desktop ↔ Mobile:** Cho phép đổi tên, ghim/bỏ ghim, đổi trạng thái lifecycle, tạo/sửa/xóa nhãn, gán nhãn cho phiên, chuyển dự án và xóa/ẩn phiên từ cả GPUI lẫn Mobile PWA mà vẫn bảo toàn nguyên tắc không ghi đè `hub.db` hay xóa dữ liệu Antigravity gốc trên đĩa.
2. **Spotlight Search (`Cmd+K`) trên macOS GPUI:** Cho phép mở bảng tìm kiếm nhanh mọi lúc bằng `Cmd+K` (hỗ trợ gõ tiếng Việt bỏ dấu, khớp mờ) để nhảy tới Phiên / Dự án / Nhãn hoặc chạy lệnh nhanh, kèm nút ghim/bỏ ghim trực tiếp.

---

## 2. Goals, Non-Goals & Anti-Goals

### Goals
- **0 dependency ngoài mới:** Không thêm crate hoặc npm package mới trong `Cargo.toml`, `crates/{core,server,app}/Cargo.toml`, và `web/package.json`.
- **Bảo toàn tuyệt đối dữ liệu ngoài:** `~/.agent-manager/hub.db` luôn mở ở chế độ read-only (`SQLITE_OPEN_READ_ONLY`); dữ liệu hội thoại gốc của Antigravity dưới `~/.gemini/antigravity/` không bị sửa hay xóa.
- **CRUD metadata đầy đủ qua lớp override/tombstone ở `~/.agent-desk/state.db`:**
  - Đổi tên phiên (tối đa 200 ký tự Unicode; lưu rỗng để xóa tiêu đề tùy chỉnh và khôi phục tiêu đề gốc).
  - Ghim / bỏ ghim phiên (hỗ trợ bỏ ghim cả các phiên đang được ghim sẵn trong `hub.db`).
  - Đổi Lifecycle (`active` / `on_hold` / `complete` / `dropped`, hoặc đặt lại mặc định `active`).
  - CRUD Nhãn (`Work`/`Bug`/`Research`/`Feature` mặc định khi chưa có nhãn nào; 8 màu chuẩn; tên tối đa 32 ký tự không trùng hoa/thường; xóa nhãn tự động gỡ khỏi mọi phiên trong cùng transaction) và gán tối đa 10 nhãn/phiên.
  - Đổi dự án cho phiên (khớp danh sách dự án hiển thị và thư mục tồn tại trên đĩa; chặn `409` khi phiên đang chạy hoặc còn hàng đợi).
  - Ẩn/xóa phiên qua tombstone `deleted_session` (dọn sạch override nội bộ + session auto-approve + synthetic session; chặn `409` khi phiên đang chạy/chờ duyệt).
- **Đồng bộ 2 chiều gọn qua `Resync`:** Mọi thay đổi ở server phát `WsServerMessage::Resync` + `ServerUiEvent::WorkspaceMetadataChanged`; mọi thay đổi ở Desktop gọi `broadcast_resync()` về toàn bộ Mobile client.
- **Desktop GPUI (`Cmd+K` + nút Header/Sidebar/Inbox):** Modal 1 cột cho `Cmd+K` tìm không phân biệt dấu tiếng Việt (`đ/Đ -> d`, hỗ trợ cả chuỗi NFC và NFD macOS), chỉnh tiêu đề inline, popover Lifecycle/Nhãn, modal Quản lý Nhãn, modal Đổi dự án và Xác nhận xóa phiên — giữ nguyên IME Telex/VNI trong `ComposerView`.
- **Mobile PWA (`web/`):** Lọc Inbox theo Lifecycle & Nhãn, badge ghim & chip nhãn trên thẻ phiên, thanh meta & bottom-sheet thao tác phiên đầy đủ trong `SessionDetail.tsx`, mục Quản lý Nhãn trong `SettingsSheet.tsx`, và rebuild `web/dist/`.

### Non-Goals *(tách sang Chặng 4A-2 hoặc Chặng 5)*
- **Session Groups** (`session_group_def` / `session_group`), **Sub-conversations 1 cấp** (`session_parent`), **Branching** (`session_branch`), và **Runtime Subagents**.
- **Spotlight 2 cột** (preview + pane Actions phụ chuyển `Tab`/`→`/`←` như Go Web Desktop) và từng WS diff event chi tiết cho mỗi trường metadata.
- **CRUD Project** (duyệt thư mục, tạo/import/clone/ẩn/xóa project — thuộc Chặng 5), **Split Panes**, **Quote Reply**, **tùy biến keybinding**.

### Anti-Goals
- Tuyệt đối không mở ghi `~/.agent-manager/hub.db` dưới mọi hình thức.
- Tuyệt đối không nuốt sự kiện phím `Enter`/`Esc`/`↑`/`↓` khi `ComposerView` đang ở giữa tổ hợp IME tiếng Việt (`is_composing_ime()`).
- Tuyệt đối không giữ khóa `AcpManager`, `AutoApproveManager` hoặc `ServerLiveState` trong lúc chạy I/O SQLite hay `spawn_blocking`.
- Không dùng `window.confirm()` / `window.prompt()` trong Mobile PWA (dùng xác nhận 2 bước ngay trong sheet/modal để ổn định trên iOS Safari PWA).

---

## 3. Ràng buộc kỹ thuật (Constraints)

- **Biên phụ thuộc (`AGENTS.md`):**
  - `crates/core` chỉ dùng `std`, `rusqlite`, `serde`, `serde_json` — cấm phụ thuộc `gpui`, `tokio`, `axum`, `rand`, hoặc crate chuẩn hóa Unicode ngoài.
  - `crates/server` cấm phụ thuộc `gpui`.
- **Tương thích ngược các API & test sẵn có:**
  - Giữ nguyên 3 trường hiện tại của `WorkspacePaths` (`hub_db`, `antigravity_summaries_db`, `antigravity_brain_dir`) và giữ chữ ký `load_workspace_snapshot(paths, now_ms)` (ủy quyền sang `load_workspace_snapshot_with_store(paths, None, now_ms)`) để không làm gãy bất kỳ unit test hay integration test nào hiện có.
  - Giữ nguyên cấu trúc `models::SessionLabel { id, name, color }` (lưu thêm `createdAt` trong JSON payload của `state.db` nếu cần kiểm tra, nhưng không phá struct literal hiện tại trong toàn workspace).
- **An toàn bộ nhớ & panic-free:** Không dùng `unwrap()` / `expect()` trong code sản phẩm; mọi phép đếm/chỉ số dùng `saturating_*`; cắt chuỗi an toàn theo biên `char`.
- **Dữ liệu nguồn dùng chung:** Desktop GPUI và Axum server dùng chung một `Arc<SettingsStore>` trỏ tới `~/.agent-desk/state.db` (đã bật WAL + `busy_timeout = 2000`).

---

## 4. Các phương án đã cân nhắc (Approaches)

| Phương án | Mô tả | Đánh đổi |
| :--- | :--- | :--- |
| **Cách 1 *(Đã chọn)*** | Lớp override/tombstone ở `state.db` + REST API chuẩn Go + đồng bộ qua 1 sự kiện `WsServerMessage::Resync` / `ServerUiEvent::WorkspaceMetadataChanged` + Spotlight 1 cột trên GPUI + trọn bộ UI Mobile PWA trong 1 nhịp `4A-1`. | Gọn, tránh lệch trạng thái giữa 2 đầu và dữ liệu nền Antigravity; Spotlight chưa có cột thứ 2 preview như bản web Go. |
| **Cách 2** | Spotlight 2 cột giống hệt Go Web Desktop (`Tab`/`→`/`←` chuyển focus sang Actions pane) + phát WS patch chi tiết từng trường (`SessionTitleChanged`, `LabelsChanged`...). | Giống bản web Go nhất và ít tải lại snapshot hơn, nhưng quản lý focus 2 pane bằng GPUI thuần phức tạp và dễ lệch đồng bộ khi song song có sync Antigravity. |
| **Cách 3** | Thiết kế như Cách 1 nhưng tách thành 2 nhịp tuần tự (`4A-1a` Core+Server+Desktop trước, `4A-1b` Mobile PWA sau). | Mỗi PR/nhánh nhỏ hơn, nhưng khi xong nửa đầu thì Mobile chưa chỉnh được metadata. |

**Lý do chọn Cách 1:** Đủ tính năng 2 chiều đồng thời trên cả macOS Desktop lẫn Mobile PWA với độ rủi ro và độ phức tạp vừa tầm.

---

## 5. Thiết kế chi tiết theo tầng

### 5.1. `crates/core` — `settings_store.rs`, `metadata.rs`, `workspace.rs`, `spotlight.rs`

#### 5.1.1. Mở rộng giao dịch SQLite trong `crates/core/src/settings_store.rs`
- Thêm phương thức công khai trên `SettingsStore`:
  ```rust
  pub fn with_transaction<T, F>(&self, f: F) -> Result<T, CoreError>
  where
      F: FnOnce(&SettingsTx<'_>) -> Result<T, CoreError>,
  ```
  *(trong đó `SettingsTx<'a>` bọc `&'a rusqlite::Transaction<'a>` với các hàm `get_kv`, `set_kv`, `delete_kv`, `list_bucket` hoạt động trên transaction đang mở; giữ lock `self.lock_conn()` suốt vòng đời `unchecked_transaction()` và `commit()` khi `Ok`)*.
- Giúp các thao tác đa bản ghi (`delete_label`, `delete_session`, `ensure_default_labels_seeded`) đảm bảo nguyên tử, không bị nửa chừng nếu lỗi đĩa.

#### 5.1.2. Schema `state.db` (`kv_records`) & Logic CRUD trong `crates/core/src/metadata.rs`
Mọi bản ghi writable lưu trong `~/.agent-desk/state.db` với cấu trúc tombstone/override tách biệt hoàn toàn khỏi `hub.db`:

1. **`session_title`** (`id = session_id`):
   - Payload: `{"title": String}` (đặt tên mới) hoặc `{"cleared": true}` (xóa override để khôi phục tên gốc, triệt tiêu luôn override từ `hub.db`).
   - Validate: `title.trim()` không chứa `\0`, `chars().count() <= 200` (nếu vượt -> `InvalidInput`). Chuỗi rỗng hoặc toàn khoảng trắng ghi `{"cleared": true}`.
2. **`session_pin`** (`id = session_id`):
   - Payload: `{"pinnedAt": Option<i64>}` (`Some(now_ms)` khi ghim; `None` khi bỏ ghim để đè mất trạng thái ghim nếu phiên từng được ghim bên `hub.db`).
   - Tính bất biến idempotent: nếu phiên đã đang ghim (`effective_pinned_at == Some(ts)`), gọi ghim lần nữa giữ nguyên `ts` cũ thay vì đẩy lại lên đầu.
3. **`session_lifecycle`** (`id = session_id`):
   - Payload: `{"state": Option<SessionLifecycleState>}`.
   - Nhận `"active" | "on_hold" | "complete" | "dropped"` hoặc `""` (ghi `{"state": null}` đặt lại `Active`, đè mọi lifecycle bên `hub.db`). Chuỗi khác rỗng ngoài 4 giá trị này trả `InvalidInput ("invalid_lifecycle")`.
4. **`session_label_def`** (`id = label_id`) & **`deleted_label`** (`id = label_id`):
   - `VALID_LABEL_COLORS`: `["blue", "red", "purple", "amber", "green", "teal", "pink", "slate"]`.
   - Payload `session_label_def`: `{"id": String, "name": String, "color": String, "createdAt": i64}`.
   - Payload `deleted_label`: `{"deletedAt": i64}` (tombstone ẩn nhãn có nguồn gốc từ `hub.db`).
   - Seed nhãn mặc định (`ensure_default_labels_seeded(store, paths, now_ms)`): chạy trong `with_transaction`; kiểm tra `kv("setting", "labels_seeded") == Some("true")`. Nếu chưa, kiểm tra danh sách nhãn hợp nhất (`hub_data.labels` + `state.db session_label_def` trừ `deleted_label`). Nếu đang rỗng, chèn 4 nhãn chuẩn (`Work`/`blue`, `Bug`/`red`, `Research`/`purple`, `Feature`/`green`) rồi đặt `setting/labels_seeded = "true"` (nếu đã có sẵn nhãn từ `hub.db` cũng đánh dấu `"true"` mà không chèn đè).
   - Tạo nhãn (`create_label`): validate tên (trim, 1..=32 chars, không `\0`), kiểm tra không trùng tên không phân biệt hoa/thường trong tập nhãn hiệu lực (`Conflict "duplicate_label"`). Nếu `color` bỏ trống/`None`, tự chọn màu ít dùng nhất trong `VALID_LABEL_COLORS` (ưu tiên theo thứ tự mảng nếu bằng nhau); nếu truyền màu lạ -> `InvalidInput`. Sinh ID `lbl_<12hex>` bằng `std` (`SystemTime` nanos + `process::id()` + `AtomicU64` + SplitMix64), lặp nếu trùng key.
   - Sửa nhãn (`update_label`): cho phép sửa cả nhãn gốc `hub.db` lẫn `state.db` (ghi định nghĩa mới vào `state.db session_label_def` theo đúng `id`); kiểm tra `id` phải tồn tại trong tập nhãn hiệu lực (`NotFound "label_not_found"`), không trùng tên nhãn khác (`Conflict "duplicate_label"`), màu hợp lệ.
   - Xóa nhãn (`delete_label`): chạy trong `with_transaction`; xác nhận nhãn tồn tại (`NotFound`), xóa `session_label_def/{id}` (nếu có), ghi tombstone `deleted_label/{id}`, rồi quét mọi dòng trong `state.db session_labels` để lọc bỏ `{id}` ra khỏi mảng `labelIds` (giữ nguyên key với `[]` để tiếp tục che nhãn nếu phiên từng mang từ `hub.db`).
5. **`session_labels`** (`id = session_id`):
   - Payload: `{"labelIds": Vec<String>}`.
   - Thay thế toàn bộ danh sách nhãn (`PUT`), lọc trùng giữ nguyên thứ tự, tối đa `10` nhãn/phiên (`InvalidInput "too_many_labels"`), mọi ID phải nằm trong tập nhãn hiệu lực (`InvalidInput "unknown_label"`). Mảng rỗng `[]` vẫn được ghi nguyên vẹn để che dữ liệu `hub.db`.
6. **`session_project`** (`id = session_id`):
   - Payload: `{"workspacePath": String, "projectName": String}`.
   - Không chạy khi `is_active == true` (`Conflict "session_active"`) hoặc `has_queue == true` (`Conflict "session_has_queue"`).
   - Phân giải target dựa trên danh sách `snapshot.projects` đang hiển thị (khớp `proj.id` hoặc đường dẫn chuẩn hóa không phân biệt hoa/thường bỏ `/` cuối) và xác nhận `Path::new(&proj.path).is_dir()` (`InvalidInput "invalid_project"` nếu thư mục không tồn tại trên đĩa hoặc không khớp project nào).
7. **`deleted_session`** (`id = session_id`):
   - Payload: `{"deletedAt": i64}`.
   - Chặn `Conflict "session_active"` khi `is_active == true`.
   - Chạy trong `with_transaction`: ghi `deleted_session/{id}`, xóa sạch các override của `id` trong `state.db` (`session_title`, `session_pin`, `session_lifecycle`, `session_labels`, `session_project`). Không chạm vào `hub.db` hay dữ liệu Antigravity.

- **Kiểu lỗi `MetadataError`:**
  - `InvalidInput { code: &'static str, message: String }`
  - `NotFound { code: &'static str, message: String }`
  - `Conflict { code: &'static str, message: String }`
  - `Core(CoreError)`

#### 5.1.3. Trộn lớp `state.db` trong `crates/core/src/workspace.rs`
- Đưa ra `StateOverrides` + hàm công khai:
  - `load_workspace_snapshot_with_store(paths: &WorkspacePaths, store: Option<&SettingsStore>, now_ms: i64) -> Result<WorkspaceSnapshot, CoreError>`
  - `read_state_overrides(store: &SettingsStore) -> Result<(StateOverrides, Vec<String>), CoreError>`
  - `apply_state_overrides_to_session(sess: &mut Session, base_title: &str, overrides: &StateOverrides, valid_label_ids: &HashSet<String>)` — dùng cho cả phiên đọc từ đĩa lẫn `synthetic_sessions` trong `live.rs`/`state.rs` (kèm helper `is_deleted_in_state_overrides`).
- Thứ tự hợp nhất trong `load_workspace_snapshot_with_store`:
  1. Đọc `hub_data` (read-only) và `local_overrides` từ `store` (nếu một dòng JSON trong `state.db` bị hỏng thì đẩy cảnh báo vào `warnings`, bỏ qua dòng lỗi thay vì sập app).
  2. Loại bỏ phiên có ID nằm trong `hub_data.deleted_sessions`, `local_overrides.deleted_sessions`, hoặc `hub_data.peer_owner`.
  3. Hợp nhất `labels`: `hub_data.labels` -> ghi đè bằng `local_overrides.labels` -> trừ `local_overrides.deleted_labels` -> sắp xếp `compare_name_then_id`.
  4. Với từng phiên: xác định `base_title` trước khi `hub_data.session_titles` đè lên (ưu tiên tiêu đề gốc từ `conversation_summaries.db` hoặc raw `hub.db` `session` bucket), áp `hub_data` overlay, sau đó áp `local_overrides` (`Cleared` khôi phục `base_title` rồi fallback `"Session #<short8>"`; `project` xóa thêm `group_id`; `pin = None` xóa `pinned_at_ms`; `lifecycle = None` về `Active`; cuối cùng lọc `sess.label_ids` chỉ giữ ID nằm trong tập nhãn hiệu lực và loại trùng).
  5. Cập nhật lại `sess.parent_session_id` nếu trỏ tới phiên nằm trong `local_overrides.deleted_sessions`.
  6. Lưu ý: `load_workspace_snapshot_with_store` là hàm đọc thuần túy (không ghi DB ẩn); việc seed 4 nhãn mặc định thực hiện lúc khởi động app (`main.rs` + `runtime.rs`) và trong thao tác ghi nhãn nếu chưa seed.

#### 5.1.4. Tìm kiếm bỏ dấu tiếng Việt `crates/core/src/spotlight.rs`
- `normalize_search_text(input: &str) -> String`: chuyển chữ thường, đổi toàn bộ nguyên âm tiếng Việt dựng sẵn (`àáảãạăằắẳẵặâầấẩẫậ` -> `a`, `èéẻẽẹêềếểễệ` -> `e`, `ìíỉĩị` -> `i`, `òóỏõọôồốổỗộơờớởỡợ` -> `o`, `ùúủũụưừứửữự` -> `u`, `ỳýỷỹỵ` -> `y`), đổi `đ`/`Đ` -> `d`, bỏ mọi dấu kết hợp Unicode (`'\u{0300}'..='\u{036F}'` để khớp chuẩn cả chuỗi NFD của macOS filesystem/HFS+!). Không dùng crate ngoài.
- `score_spotlight_match(query: &str, primary: &str, secondaries: &[&str]) -> Option<u32>`:
  - Tách từ khóa theo khoảng trắng; bắt buộc **mọi token** đều phải khớp ít nhất một trường (primary hoặc secondary).
  - Điểm khớp mỗi token trên trường chính: khớp chính xác `1000`, prefix `820`, khớp đầu từ (`word-boundary`) `700`, chứa bên trong `560`, khớp dãy ký tự theo thứ tự (subsequence fuzzy) `320..400` (thưởng mật độ ngắn).
  - Trên trường phụ (`secondaries`): chỉ xét exact/prefix/word-boundary/substring với trọng số `1/4` (`0.25x`), không fuzzy tránh nhiễu.
  - Cộng điểm thưởng khớp cả cụm query đầy đủ trên trường chính (`+400` exact / `+200` prefix / `+80` substring).

#### 5.1.5. Vô hiệu hóa cache phiên rảnh trong `crates/core/src/acp/manager.rs` *(Quyết định kỹ thuật bổ sung sau Builder Check)*
- Bổ sung `pub fn invalidate_idle_session(&self, session_id: &str) -> Result<(), CoreError>`:
  - Khóa `inner.state`: nếu phiên đang có `active_turns` hoặc `pending_permissions`, trả lỗi bận (`CoreError::Acp`); nếu phiên đang rảnh, xóa `session_id` khỏi `loaded_sessions`, `session_models`, `session_projects`, lấy tham chiếu `Arc<AcpProcess>` đang sống (nếu phiên từng được load `was_loaded`), và **nhả khóa `state` ngay**.
  - Nếu `was_loaded` và subprocess đang sống, gọi best-effort `proc.call_with_cancel("session/close", json!({ "sessionId": sid }), &AtomicBool::new(false), ACP_SESSION_CLOSE_TIMEOUT)` (timeout ngắn ~2s, bỏ qua lỗi nếu tiến trình vừa thoát hoặc chưa hỗ trợ RPC này).
  - Mục đích: sau khi **Đổi dự án** hoặc **Xóa phiên**, lượt prompt tiếp theo không dùng lại `cwd` cũ đang cache trong tiến trình `agy acp` và `session_projects` luôn khớp cho Auto-Approve.

---

### 5.2. `crates/server` — REST API, `StateResponse`, WS & `EmbeddedServerHandle`

- **`routes.rs`:**
  - Mở rộng `ApiError` thêm `code: Option<&'static str>` để khi `code` là `Some(...)` trả JSON `{"error": "...", "code": "..."}` (giữ nguyên dạng `{"error": "..."}` cho các endpoint cũ).
  - Bổ sung `pub labels: Vec<SessionLabel>` vào `StateResponse` (gọi `load_workspace_snapshot_with_store`, áp thêm `apply_state_overrides_to_session` / lọc `deleted_sessions` lên `live.synthetic_sessions`).
  - Bổ sung `pub queued_sessions: Arc<RwLock<HashSet<String>>>` vào `AppServerState` *(quyết định kỹ thuật bổ sung sau Builder Check)* để đồng bộ tập session ID đang có prompt tạm dừng trong hàng đợi Desktop xuống server.
  - Thay mọi chỗ gọi `load_workspace_snapshot` trong `routes.rs` (`get_state`, `resolve_session`, `get_skills`, `set_auto_approve`) bằng `load_workspace_snapshot_with_store(&paths, state.settings_store.as_deref(), now_ms)` và tái sử dụng cùng logic đọc + merge cho các handler mới.
  - Bổ sung 10 route mới nằm dưới lớp middleware `require_auth` (yêu cầu Bearer/PIN hợp lệ):
    - `GET /api/labels` -> `200 {"labels": Vec<SessionLabel>}`
    - `POST /api/labels` (body `{ name, color? }`) -> `201 SessionLabel`
    - `PUT /api/labels/{id}` (body `{ name, color }`) -> `200 SessionLabel`
    - `DELETE /api/labels/{id}` -> `200 {"ok": true}`
    - `PUT /api/sessions/{id}/title` (body `{ title }`) -> `200 Session`
    - `PUT /api/sessions/{id}/pin` (body `{ pinned }`) -> `200 Session`
    - `PUT /api/sessions/{id}/lifecycle` (body `{ state }`) -> `200 Session`
    - `PUT /api/sessions/{id}/labels` (body `{ labelIds }`) -> `200 Session`
    - `PUT /api/sessions/{id}/project` (body `{ projectId?, workspacePath? }`) -> `200 Session` (kiểm tra `is_session_active` và `has_queue = read_unpoisoned(&state.queued_sessions).contains(id)` trước khi cho chuyển; sau khi ghi xong gọi best-effort `acp.invalidate_idle_session(&id)` trên `spawn_blocking`)
    - `DELETE /api/sessions/{id}` -> `200 {"ok": true, "deletedSessionId": id}`
  - Điều kiện `is_session_active` trên server: `true` khi `live.streaming_turns.contains_key(id)`, hoặc `session.status` là `Running`/`WaitingPermission`, hoặc có pending permission thuộc `id` trong `live.pending_permissions` / `hook_bridge`.
  - Khi `DELETE /api/sessions/{id}` thành công:
    1. Xóa `id` khỏi `live.synthetic_sessions` và `live.session_errors`.
    2. Gọi best-effort `acp.invalidate_idle_session(&id)` trên `spawn_blocking`.
    3. Nếu `auto_approve.snapshot().sessions.contains_key(id)`: tắt quyền tự duyệt của phiên đó qua `auto_approve.set_scope_persisted(Session, id, false, store)` và phát thêm `WsServerMessage::AutoApproveChanged` + `ServerUiEvent::AutoApproveChanged`.
  - Sau mọi mutation thành công ở 9 API ghi (`POST/PUT/DELETE`): gửi `WsServerMessage::Resync` qua `state.ws_tx` và gửi `ServerUiEvent::WorkspaceMetadataChanged` qua `state.ui_event_tx`.
  - Mở rộng `ServerUiEvent` thêm biến thể `WorkspaceMetadataChanged`.
- **`runtime.rs`:**
  - Khi khởi động `start_embedded_server`, gọi `ensure_default_labels_seeded` (nếu có `settings_store`) để đảm bảo kể cả chạy server/headless hay qua API đầu tiên đều có đủ 4 nhãn mặc định.
  - Thêm trên `EmbeddedServerHandle`:
    - `pub fn broadcast_resync(&self)`
    - `pub fn prune_deleted_session(&self, session_id: &str)` (gỡ khỏi `live.synthetic_sessions` và `live.session_errors`)
    - `pub fn set_queued_sessions(&self, session_ids: HashSet<String>)` (cập nhật `AppServerState::queued_sessions`).

---

### 5.3. `crates/app` — `ComposerView`, `WorkspaceState`, Spotlight `Cmd+K` & Điều khiển GPUI

#### 5.3.1. Mở rộng `ComposerView` (`crates/app/src/composer.rs`)
- Bổ sung `"k"` vào `should_propagate_global_shortcut` (`"q" | "w" | "r" | "b" | "k"`).
- Bổ sung API trên `ComposerView` (mặc định giữ nguyên hành vi cũ):
  - `set_single_line(&mut self, single_line: bool)`: chặn `Shift+Enter` xuống dòng, chuyển `\r`/`\n` thành dấu cách khi paste, render gọn một dòng (`min_h(px(30.0)).max_h(px(34.0))`).
  - `set_on_escape(&mut self, cb: impl Fn(&mut Window, &mut App) + 'static)`
  - `set_on_navigate(&mut self, cb: impl Fn(i32, &mut Window, &mut App) + 'static)` (gọi với `-1` khi nhấn `up`, `+1` khi nhấn `down`).
  - `select_all(&mut self, cx: &mut Context<Self>)` (tái sử dụng khi mở modal đổi tên hoặc lặp Spotlight).
- Bất biến IME: `on_escape`, `on_navigate`, và `enter` chỉ chạy khi `!self.state.is_composing_ime()`.

#### 5.3.2. Phím tắt, Menu & Pure State (`crates/app/src/main.rs`, `crates/app/src/state.rs`)
- Trong `main.rs`: thêm action `ToggleSpotlight`, gán `cmd-k -> ToggleSpotlight`, bổ sung mục `"Tìm kiếm nhanh (Spotlight)"` vào menu `Agent Desk`.
- Trong `state.rs`:
  - `ActiveModal`: `None`, `Spotlight`, `LabelManager`, `MoveProject { session_id }`, `DeleteSessionConfirm { session_id }`.
  - `ActiveHeaderPopover`: `None`, `Lifecycle`, `Labels`. (Mở modal hoặc popover tự đóng picker/popover khác để không chồng chéo.)
  - `SpotlightRow` & `SpotlightItemKind`: `Session`, `Project`, `Label`, `Action`, kèm helper thuần `build_spotlight_rows(state: &WorkspaceState, keep_awake: bool, global_auto_approve: bool, query: &str) -> Vec<SpotlightRow>`:
    - Khi `query` rỗng: nhóm **`Đang hoạt động & Đã ghim`** (tối đa 6), **`Gần đây`** (tối đa 6), **`Dự án`** (tối đa 6), **`Lệnh nhanh`** (`Tạo phiên mới`, `Tải lại workspace`, `Ẩn/Hiện thanh bên`, `Bật/Tắt Giữ thức`, `Bật/Tắt Tự duyệt toàn cục`).
    - Khi `query` không rỗng: chấm điểm bằng `agent_desk_core::spotlight::score_spotlight_match` trên tất cả Phiên (tên + dự án + tên nhánh/tóm tắt + tên nhãn đang gắn + agent), Dự án, Nhãn và Lệnh nhanh, sắp xếp giảm dần theo điểm (chỉ tiêu chuẩn).
  - Thêm `InlineRenameState`, `LabelFormState` (tạo mới / sửa tên + màu / xác nhận xóa 2 bước), `metadata_error: Option<String>`.
  - Thêm `prune_deleted_session(&mut self, session_id: &str)`: dọn sạch `synthetic_sessions`, `messages_by_session`, `diff_by_session`, `queued_prompts`, `question_drafts`, `session_errors`, `selected_model_by_session`; nếu `selected_session_id` trùng phiên vừa xóa thì tự chọn phiên kế tiếp hợp lệ.
  - Khi `replace_snapshot_preserving_ui` hoặc `apply_acp_event` chạy: giữ đồng bộ `synthetic_sessions` với `StateOverrides` (chưa bị xóa) và xóa ngay nhãn khỏi `selected_label_id` nếu nhãn đang lọc bị xóa.

#### 5.3.3. Giao diện GPUI (`crates/app/src/view.rs`)
- Khởi tạo trong `AgentDeskView::new`: chạy `ensure_default_labels_seeded` một lần cho `settings_store`, và tạo sẵn 3 `Entity<ComposerView>` chế độ `single_line`:
  - `spotlight_input` (`allow_empty_submit = false`, có `on_escape` đóng Spotlight, `on_navigate` di chuyển chọn dòng, `on_submit` thực thi dòng đang chọn, `cx.observe` cập nhật kết quả theo thời gian thực).
  - `rename_input` (`allow_empty_submit = true` để nhập rỗng = reset tên gốc, `on_escape` hủy sửa, `on_submit` lưu).
  - `label_name_input` (`on_escape` hủy form/đóng modal, `on_submit` lưu nhãn).
- Gắn `.relative()` cho container gốc ở `AgentDeskView::render` để render các modal nền tối mờ bằng `.absolute().inset_0()`.
- Điểm chạm giao diện cụ thể:
  - **Sidebar Cột 1 (`render_sidebar_labels`):** thêm nút **`Quản lý`** cạnh tiêu đề nhóm `NHÃN` để mở `LabelManager`.
  - **Inbox Cột 2 (`render_inbox`, `render_session_card`):**
    - Thêm nút **`Tìm ⌘K`** ở đầu thanh Inbox.
    - Hiển thị icon ghim có thể bấm trực tiếp (bấm vào sẽ bỏ ghim kèm `cx.stop_propagation()`) trên thẻ phiên; làm mờ nhẹ (`opacity(0.65)`) phiên ở trạng thái `Dropped`.
  - **Chat Header Cột 3 (`render_chat_header`):**
    - Bên trái: thêm nút **`Sửa`** cạnh tiêu đề phiên; khi đang sửa, thay tiêu đề bằng `rename_input` + nút **`Lưu`** / **`Hủy`**.
    - Bên phải / thanh meta:
      - Nút **Ghim / Bỏ ghim**.
      - Pill **Lifecycle** bấm mở popover chọn `Đang làm` / `Tạm dừng` / `Hoàn tất` / `Đã hủy` / `Đặt mặc định`.
      - Pill **Nhãn** bấm mở popover danh sách nhãn (tích chọn/bỏ tối đa 10 nhãn, hiện lỗi nếu vượt quá, kèm nút nhanh **`Quản lý nhãn...`**).
      - Nút **`Đổi dự án`** mở modal `MoveProject` (hiện lý do chặn nếu phiên đang chạy hoặc còn hàng đợi).
      - Nút **`Xóa`** mở modal `DeleteSessionConfirm` (ghi rõ không xóa dữ liệu Antigravity ngoài ổ đĩa; khóa nếu phiên đang chạy/chờ duyệt).
  - **Spotlight Modal (`render_spotlight_modal`):** hộp thoại giữa màn hình rộng ~620px với `spotlight_input`, danh sách kết quả cuộn được có chỉ báo dòng đang chọn (`↑`/`↓`), tag loại mục, badge trạng thái/nhãn, và nút **`Ghim` / `Bỏ ghim`** nhanh ngay trên dòng Session (bấm giữ nguyên Spotlight và cập nhật danh sách tại chỗ).
- Thực thi ghi từ Desktop: chạy qua `crates/core::metadata` trên `cx.background_executor()` (với Đổi dự án / Xóa phiên gọi kèm `acp.invalidate_idle_session(&id)` ngoài lock) -> reload snapshot bằng `load_workspace_snapshot_with_store` -> gọi `server_handle.prune_deleted_session(id)` (khi xóa) + `server_handle.broadcast_resync()` (+ `broadcast_auto_approve` nếu có gỡ session auto-approve). Mỗi khi `state.queued_prompts` thay đổi (thêm/lấy/xóa hàng đợi hoặc xóa phiên), Desktop đồng bộ tập session đang có hàng đợi sang `server_handle.set_queued_sessions(...)`. Khi nhận `ServerUiEvent::WorkspaceMetadataChanged` từ Mobile/API -> gọi `reload` giữ nguyên trạng thái đang mở hợp lệ.

---

### 5.4. `web/` — Mobile PWA & Rebuild `web/dist/`

- **`web/src/types.ts` & `web/src/api.ts`:**
  - Thêm `SessionLabel`, thêm `labels: SessionLabel[]` vào `StateResponse`.
  - Thêm 10 helper API tương ứng REST endpoint ở mục 5.2, đọc và trả cả `code` lẫn `error` để hiển thị lý do xung đột `409` rõ ràng trên điện thoại.
- **`web/src/lib/search.ts`:**
  - Tách hàm `normalizeSearchText` (NFC/NFD + `đ/Đ -> d`) để thanh tìm kiếm ở `SessionInbox` tìm được tiêu đề tiếng Việt không dấu và tìm khớp luôn tên nhãn đang gắn trên phiên.
- **`web/src/App.tsx`:**
  - Lưu state `labels` từ `getState()`, truyền xuống `SessionInbox`, `SessionDetail`, `SettingsSheet`; mỗi thao tác mutation thành công tải lại `loadState()` (hoặc nhận WS `resync` tự đồng bộ khi đổi từ Desktop).
- **`web/src/components/SessionInbox.tsx`:**
  - Bổ sung chip lọc gọn theo **Lifecycle** và **Nhãn** trong bảng lọc/dưới thanh tìm kiếm.
  - Trên thẻ phiên: hiển thị huy hiệu **Đã ghim** (và phân nhóm `Đã ghim` rõ ràng), tối đa 3 chip **Nhãn** (+`+N`), làm mờ nhẹ phiên `dropped`.
- **`web/src/components/SessionDetail.tsx`:**
  - Thêm nút **`⋯`** trên header + dải meta gọn cho Mobile (Ghim, pill Lifecycle, các chip Nhãn bấm mở thẳng phần gán nhãn).
  - Tạo **Session Actions Bottom Sheet** gồm đầy đủ thao tác:
    - Ghim / Bỏ ghim phiên.
    - Đổi tên phiên (ô input có chặn IME `compositionstart`/`compositionend`, gửi rỗng để khôi phục tên gốc).
    - Chọn Lifecycle (4 trạng thái + đặt lại).
    - Danh sách tích chọn Nhãn (tối đa 10) + form tạo nhanh Nhãn mới ngay tại chỗ.
    - Chuyển Dự án (chọn từ danh sách dự án hiển thị; hiển thị lỗi chặn nếu phiên đang chạy/có queue).
    - Xóa / Ẩn phiên với xác nhận 2 bước ngay trong sheet (nếu thành công tự quay về Inbox).
- **`web/src/components/SettingsSheet.tsx`:**
  - Thêm mục **Quản lý Nhãn**: danh sách nhãn kèm số phiên đang dùng, tạo nhãn mới / sửa tên + chọn 8 bảng màu, xác nhận xóa 2 bước không dùng `window.confirm`.
- **`web/dist/`:**
  - Chạy `npm --prefix web run typecheck` và `npm --prefix web run build` để cập nhật bản build tĩnh nhúng trong `agent-desk`.

---

## 6. Phần để ngỏ cho người triển khai & Tiêu chí nghiệm thu

### Left to the Builder (chi tiết giao diện & test do người triển khai tự quyết định)
- Kích thước padding, bo góc, glyph/biểu tượng chi tiết cho modal `Cmd+K`, popover Nhãn/Lifecycle, bottom-sheet Mobile miễn nhất quán bảng màu tối `#09090b` / `#18181b` / `#27272a` hiện tại.
- Tổ chức hàm trợ giúp đọc `StateResponse` / `resolve_session` trong `crates/server/src/routes.rs` sao cho không lặp logic merge `load_workspace_snapshot_with_store` + `ServerLiveState`.
- Bộ test bổ sung ở `crates/core` (unit test metadata CRUD + tombstone đè `hub.db` + transaction rollback + `AcpManager::invalidate_idle_session` + `spotlight::score_spotlight_match`), `crates/server/tests/http_ws_api.rs` (integration test API 10 route mới + `409 session_active` & `409 session_has_queue` + WS `Resync` + UI event `WorkspaceMetadataChanged`), và `crates/app` (pure Rust state test `build_spotlight_rows` + `prune_deleted_session` + `ComposerView` single-line/Esc/Up/Down/IME).

### Tiêu chí nghiệm thu (Verification Gates)
- `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check` — **0 lỗi**
- `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings` — **0 warning**
- `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace` — **100% PASS**
- `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo build --bin agent-desk` — **PASS**
- `npm --prefix web run typecheck` và `npm --prefix web run build` — **PASS**
- `~/.agent-manager/hub.db` vẫn **100% read-only**, không phát sinh dependency mới trong Cargo/npm.
