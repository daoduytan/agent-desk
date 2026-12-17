# Thiết kế Chặng 2E-1 — Prompt Attachments (Ảnh/Tệp) & `@` Mention File Workspace

- **Ngày:** 2026-12-17
- **Repo đích:** `agent-desk-with-rust`
- **Dự án tham chiếu (chỉ đọc):**
  - `../agent-manager/internal/protocol/attachments.go`
  - `../agent-manager/internal/store/attachments.go`
  - `../agent-manager/internal/node/workspace_files.go`
  - `../agent-manager/internal/node/markdown.go` (`isSecretWorkspaceFile`, `knownBinaryExtensions`)
  - `../agent-manager/internal/node/antigravity/acp.go` (`BuildACPPromptText`, `BuildACPPromptBlocks`)
  - `../agent-manager/internal/hub/attachments.go`
  - `../agent-manager/web/src/lib/{attachments.ts,promptMentions.ts}`
  - `../agent-manager/web/src/components/chat/{ComposerAttachmentStrip.tsx,ImageLightboxModal.tsx}`
- **Phạm vi:** Nhịp **2E-1** (nửa đầu của **Cách 1** đã chọn) — Xây dựng hoàn chỉnh **Prompt Attachments (ảnh/tệp)** và **`@` mention file workspace** từ tầng lõi lưu trữ/bảo mật/ACP multi-block (`crates/core`), REST API & lifecycle (`crates/server`), đến giao diện đồng bộ **Desktop GPUI (`crates/app`)** và **Mobile PWA (`web/`)** cho các luồng **Chat Composer, Message Queue, New Session, Branching, và Chat Stream (thumbnails + Lightbox)**.
- **Ghi chú tách nhịp & đồng bộ lộ trình:** Nhịp **2E-2** ngay sau đây sẽ nối đính kèm ảnh/tệp vào **Workflow Templates / Runs / Chain Steps** (`WorkflowStepSpec.attachments`, `BindAttachmentsToWorkflowRun`, `WorkflowAttachBar`). Khi hoàn tất 2E-1 sẽ chuẩn hóa lại nhãn 2E (Prompt Attachments + `@` mention) / 2F (Đa Coding Agent) trong tài liệu lộ trình và `README.md` cho đồng nhất (hiện một số tài liệu 4C/4D ghi nhầm 2E là Đa Coding Agent).

---

## 1. Mục tiêu & Lý do (Intent & Why)

Sau Chặng 1–4D, `agent-desk` đã điều phối được Antigravity qua ACP, có hàng đợi tin nhắn, rẽ nhánh hội thoại, workflows và lịch tự động, nhưng người dùng vẫn chỉ gửi được **văn bản thuần**. Hai nhu cầu sử dụng thực tế quan trọng nhất còn thiếu là:
1. **Đính kèm ảnh và tệp vào prompt trên cả Desktop macOS lẫn Mobile:** cho phép dán ảnh chụp màn hình (`Cmd+V`), kéo-thả tệp từ Finder, chọn ảnh/tệp qua hộp thoại hệ thống hoặc chọn ảnh từ điện thoại, rồi gửi xuống **Antigravity ACP** dưới dạng `session/prompt` multi-block chuẩn (`text` + `image` base64 + `resource`), đồng thời khôi phục (rehydrate) chip & thumbnail ảnh vào lịch sử tin nhắn khi tải lại `transcript.jsonl`.
2. **Nhắc tên tệp workspace nhanh bằng `@`:** khi gõ `@` trong ô nhập prompt (Chat, Tạo phiên mới, Rẽ nhánh), hiển thị danh sách tệp trong dự án có xếp hạng fuzzy theo tên và đường dẫn tương đối (`git ls-files` kết hợp fallback quét thư mục), tự gắn tham chiếu tệp workspace mà không sao chép thừa nội dung và luôn bảo vệ tuyệt đối chống rò rỉ tệp nhạy cảm hay thoát khỏi thư mục gốc workspace.

---

## 2. Goals, Non-Goals & Anti-Goals

### Goals (Phạm vi 2E-1)
- **Không kéo crate ngoài mới & không thêm npm package mới:**
  - `base64 = "0.22"` và `rand = "0.8"` đã khóa sẵn trong `[workspace.dependencies]` và `Cargo.lock` — chỉ cần thêm `base64.workspace = true` và `rand.workspace = true` vào `crates/core/Cargo.toml`.
  - Parser `multipart/form-data` chuẩn RFC 7578 viết thuần Rust trong `crates/server/src/attachments.rs` (không thêm `multer` hay `axum/multipart`).
  - GPUI `0.2.2` dùng trực tiếp các API có sẵn: `cx.prompt_for_paths`, `ClipboardEntry::Image`, `ExternalPaths`, `gpui::img`.
- **Bảo toàn `~/.agent-manager/hub.db` và `~/.agent-manager/attachments/` 100% read-only:**
  - Mọi tệp upload mới lưu vào `~/.agent-desk/attachments/<id>/<safeName>` (`0o600` trên Unix) và metadata lưu vào `~/.agent-desk/state.db` (`attachment`, `session_msg_attachments`).
  - Đọc fallback **chỉ-đọc** sang `hub.db` + `~/.agent-manager/attachments/` khi phục vụ nội dung và rehydrate tin nhắn cho các phiên cũ đã tạo bằng `agent-manager`.
- **Đầy đủ nghiệp vụ lõi (`crates/core`):**
  - `settings_store.rs`, `attachments.rs`, `workspace_files.rs`, `workspace.rs`, `hub_reader.rs`, `metadata.rs`, và `acp/{wire.rs, manager.rs}` hỗ trợ upload/draft/bind/cleanup/rehydrate, tìm kiếm file workspace an toàn, và gửi ACP multi-block (`text` + `image` + `resource`).
- **Đầy đủ Server API & lifecycle (`crates/server`):**
  - Các endpoint PIN-protected `/api/attachments`, `/api/attachments/{id}`, `/api/attachments/{id}/content`, `/api/workspace-files`, `/api/workspace-files/content`; mở rộng `POST /api/sessions` (tạo mới & rẽ nhánh) và `POST /api/sessions/{id}/prompt` (kèm `/messages`); đồng bộ `ServerStreamingTurn.attachments`; dọn orphan draft nền + dọn attachment khi xóa phiên.
- **Đồng bộ trải nghiệm Desktop GPUI (`crates/app`) & Mobile PWA (`web/` + rebuild `web/dist/`):**
  - Hỗ trợ đủ 4 cách gắn đính kèm: nút chọn file, dán ảnh (`Cmd+V` / `onPaste`), kéo-thả file, và gõ `@` chọn file workspace.
  - Áp dụng cho **Chat Composer, Message Queue, New Session, Branching**, kèm **Thumbnail + Image Lightbox** trong khung soạn và luồng Chat Stream.

### Non-Goals *(tách sang nhịp sau hoặc chặng khác)*
- **Nhịp 2E-2 (Workflows Attachments):** Gắn ảnh/file vào `WorkflowStepSpec`, `WorkflowTemplateSheet`, `WorkflowRunSheet`, `WorkflowAttachBar`, `BindAttachmentsToWorkflowRun`, `ReleaseWorkflowAttachments`, `DeleteUnboundWorkflowAttachments`. *(Ở 2E-1 vẫn giữ nguyên trường `attachments: Vec<PromptAttachment>` trên `WorkflowStepSpec` để decode/round-trip template/run từ `hub.db` và `state.db` không bị mất dữ liệu.)*
- **Chặng 2F (Đa Coding Agent):** Chuyển đổi và gửi đính kèm sang OpenCode / Codex / Cline / Grok Build / Devin.
- **Loại tệp không hỗ trợ:** Không hỗ trợ PDF, Office (`.doc`/`.docx`/`.xls`/`.xlsx`/`.ppt`/`.pptx`), file nén, âm thanh, video, font, binary thực thi, `.ico`, `.bmp`, `.tiff`, `.avif`, `.heic`. Không phục vụ `.svg` dưới dạng ảnh raster inline (`.svg` luôn xử lý như văn bản UTF-8 để chống XSS).
- **Phạm vi `@` mention:** Trong 2E-1, popup `@` chỉ gợi ý file workspace (không ghép chung agent/workflow/skill vào `@`; giữ nguyên `/ Skill` picker hiện có).

### Anti-Goals
- **Không kéo `gpui`, `axum`, `tokio`, `reqwest` vào `crates/core`; không kéo `gpui` vào `crates/server`.**
- **Không sửa, ghi hay xóa bất kỳ bản ghi hoặc tệp nào trong `~/.agent-manager/hub.db` và `~/.agent-manager/attachments/`.**
- **Không sử dụng `.unwrap()` / `.expect()` trong code sản phẩm; không dùng `window.confirm()` / `window.alert()` trong `web/`.**
- **Không làm hỏng bộ gõ tiếng Việt IME (Telex/VNI) trên `ComposerView` hoặc mất text khi người dùng thao tác `@` mention.**
- **Không tạo phiên mới hay chiếm `active_turns` nếu file đính kèm bị thiếu/hỏng/vi phạm giới hạn:** phải validate và dựng ACP blocks thành công trước khi spawn phiên hoặc gửi turn.

---

## 3. Các hướng tiếp cận đã cân nhắc (Approaches)

| Hướng tiếp cận | Mô tả | Đánh đổi |
| :--- | :--- | :--- |
| **Cách 1 (Đã chọn):** Chia 2 nhịp theo phạm vi (`2E-1` trước, `2E-2` sau) | **2E-1:** Xây trọn vẹn lõi lưu trữ/bảo mật/ACP multi-block, Server REST API và UI đồng bộ Desktop GPUI + Mobile PWA cho Chat Composer, Queue, New Session, Branching, `@` mention và Lightbox. **2E-2:** Nối tiếp vào Workflows. | Dùng được ngay trọn bộ trải nghiệm Chat & Mobile trong một đợt gọn gàng, kiểm thử sâu lớp bảo mật tệp & ACP trước khi mở rộng sang `WorkflowEngine`. |
| **Cách 2:** Làm trọn cả Chặng 2E (kể cả Workflows) trong 1 nhịp | Gộp toàn bộ Cách 1 cộng thêm UI & vòng đời ràng buộc tệp cho Workflow Templates, Runs và Chain Steps. | Xong 100% điểm chạm attachment một lượt, nhưng diff trải quá rộng qua toàn bộ engine workflow, tăng rủi ro và thời gian review. |
| **Cách 3:** Chia theo nền tảng (Desktop GPUI trước, Mobile PWA sau) | Hoàn thành lõi + GPUI ở nhịp đầu rồi mới làm PWA ở nhịp sau. | Nhịp đầu ít việc hơn chút nhưng Mobile vốn là nơi cần gửi ảnh nhiều nhất và gây lệch tính năng giữa hai giao diện. |

**Lựa chọn của bạn:** **Cách 1** — ưu tiên đồng bộ đầy đủ giữa Desktop và Mobile cho luồng Chat/New Session/Branching ở **2E-1**, tách phần Workflows sang **2E-2** để giữ nhịp phát triển chắc chắn.

---

## 4. Thiết kế chi tiết `crates/core`

### 4.1. Mở rộng `SettingsStore` (`crates/core/src/settings_store.rs`)
- Lưu thêm `db_path: PathBuf` trong struct `SettingsStore` khi gọi `SettingsStore::open(db_path)`.
- Bổ sung hai method công khai:
  - `pub fn db_path(&self) -> &Path`: trả về đường dẫn `state.db`.
  - `pub fn attachments_dir(&self) -> PathBuf`: trả về `db_path.parent().join("attachments")` (tức `~/.agent-desk/attachments/` khi chạy bình thường; fallback `PathBuf::from("attachments")` nếu `parent()` rỗng hoặc `None`).

### 4.2. Kho lưu trữ, kiểm định & rehydrate đính kèm (`crates/core/src/attachments.rs`)
Tạo module `crates/core/src/attachments.rs` và export `pub mod attachments;` từ `crates/core/src/lib.rs`.

#### Hằng số chuẩn (khớp `agent-manager/internal/protocol/attachments.go` & `store/attachments.go`)
- `pub const ATTACHMENT_KIND_UPLOAD: &str = "upload";`
- `pub const ATTACHMENT_KIND_WORKSPACE: &str = "workspace";`
- `pub const MAX_PROMPT_ATTACHMENTS: usize = 10;`
- `pub const MAX_IMAGE_ATTACHMENT_BYTES: usize = 10 * 1024 * 1024;` *(10 MiB)*
- `pub const MAX_TEXT_ATTACHMENT_BYTES: usize = 2 * 1024 * 1024;` *(2 MiB)*
- `pub const MAX_ATTACHMENT_FILENAME_CHARS: usize = 120;`
- `pub const EMPTY_ATTACHMENT_PROMPT_FALLBACK: &str = "Please inspect the attached file(s).";`
- `pub const ATTACHMENT_ORPHAN_MAX_AGE_MS: i64 = 24 * 60 * 60 * 1000;` *(24 giờ)*
- `pub const BUCKET_ATTACHMENT: &str = "attachment";`
- `pub const BUCKET_SESSION_MSG_ATTACHMENTS: &str = "session_msg_attachments";`

#### Kiểu lỗi & Domain Structs
- `pub enum AttachmentError`:
  - `NotFound { code: &'static str, message: String }` → code `"attachment_not_found"`
  - `Invalid { code: &'static str, message: String }` → code `"invalid_attachment"` hoặc `"unsupported_attachment_type"`
  - `TooLarge { code: &'static str, message: String }` → code `"attachment_too_large"`
  - `Forbidden { code: &'static str, message: String }` → code `"attachment_forbidden"`
  - `Conflict { code: &'static str, message: String }` → code `"attachment_bound"`
  - `Storage(CoreError)`
- `pub enum AttachmentStatus` (`#[serde(rename_all = "snake_case")]`): `Draft` (default), `Bound`.
- `pub struct AttachmentRecord` (`#[serde(rename_all = "camelCase", default)]`):
  - `pub attachment: PromptAttachment`
  - `pub disk_path: String`
  - `pub status: AttachmentStatus`
  - `pub session_id: String`
  - `pub workflow_run_id: String`
  - `#[serde(rename = "createdAt", alias = "createdAtMs", alias = "created_at_ms", deserialize_with = "deserialize_timestamp_ms")] pub created_at_ms: i64` *(tương thích ngược cả RFC3339 từ `hub.db` lẫn epoch ms)*
- `pub struct ResolvedPromptAttachment`:
  - `pub attachment: PromptAttachment`
  - `pub abs_path: PathBuf`
- `pub struct MessageAttachmentBinding` (`#[serde(rename_all = "camelCase", default)]`):
  - `pub id: String`
  - `pub session_id: String`
  - `pub clean_content: String`
  - `pub dispatched_content: String`
  - `pub normalized_match_keys: Vec<String>`
  - `pub baseline_user_count: usize`
  - `pub attachments: Vec<PromptAttachment>`
  - `#[serde(rename = "createdAt", alias = "createdAtMs", alias = "created_at_ms", deserialize_with = "deserialize_timestamp_ms")] pub created_at_ms: i64`

#### Phân loại & Kiểm tra tệp Upload
- `pub fn normalize_mime_base(mime_type: &str) -> String`: cắt sau dấu `;`, `trim().to_ascii_lowercase()`.
- `pub fn is_supported_raster_image_mime(mime_type: &str) -> bool`: chỉ chấp nhận `image/png`, `image/jpeg`, `image/webp`, `image/gif`.
- `pub fn detect_raster_image_mime(data: &[u8]) -> Option<&'static str>`: kiểm tra magic bytes thực tế (không dựa vào tên file hay header):
  - PNG: tiền tố `[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]`
  - JPEG: tiền tố `[0xFF, 0xD8, 0xFF]`
  - GIF: tiền tố `b"GIF87a"` hoặc `b"GIF89a"`
  - WebP: độ dài ≥ 12, `&data[0..4] == b"RIFF"` và `&data[8..12] == b"WEBP"`
- `pub fn sanitize_attachment_filename(original_name: &str) -> String`:
  - Đổi `\` → `/`, lấy phần tử cuối (`rsplit('/').next()`).
  - Loại bỏ ký tự điều khiển (`c < ' ' || c == '\x7f'`), `/` và `\`. Nếu rỗng, `"."` hoặc `".."` → trả `"attachment"`.
  - Giới hạn tối đa `120` Unicode scalar values; giữ nguyên phần mở rộng ở cuối nếu phần mở rộng ≤ 16 chars và cắt phần stem theo ranh giới `char`.
- `pub fn classify_uploaded_attachment(safe_name: &str, data: &[u8]) -> Result<(String, bool), AttachmentError>`:
  1. Nếu `detect_raster_image_mime(data)` trả `Some(mime)`: kiểm tra `data.len() <= MAX_IMAGE_ATTACHMENT_BYTES` (10 MiB), nếu vượt trả `TooLarge`; trả `(mime.to_string(), true)`.
  2. Nếu không phải 4 ảnh raster:
     - Chặn magic bytes nhị phân phổ biến: PDF (`%PDF-`), ZIP/Office (`PK\x03\x04`), GZIP (`\x1F\x8B`), RAR (`Rar!`), 7z (`7z\xBC\xAF\x27\x1C`), WASM (`\x00asm`), SQLite (`SQLite format 3\0`), ELF (`\x7FELF`), PE/DOS (`MZ`), Mach-O (`\xCF\xFA\xED\xFE` / `\xFE\xED\xFA\xCF` / `\xCE\xFA\xED\xFE` / `\xCA\xFE\xBA\xBE`), TIFF (`II*\0` / `MM\0*`), BMP (`BM`), ICO (`\x00\x00\x01\x00`), MP3/ID3 (`ID3`), OGG (`OggS`), FLAC (`fLaC`).
     - Chặn phần mở rộng cấm trên `safe_name`: `.png`, `.jpg`, `.jpeg`, `.gif`, `.webp` (trường hợp file giả đuôi ảnh nhưng sai magic bytes!), `.ico`, `.bmp`, `.tiff`, `.tif`, `.avif`, `.heic`, `.pdf`, `.zip`, `.tar`, `.gz`, `.tgz`, `.bz2`, `.xz`, `.7z`, `.rar`, `.doc`, `.docx`, `.xls`, `.xlsx`, `.ppt`, `.pptx`, `.wasm`, `.exe`, `.dll`, `.so`, `.dylib`, `.bin`, `.o`, `.a`, `.class`, `.jar`, `.pyc`, `.pyo`, `.db`, `.sqlite`, `.sqlite3`, `.woff`, `.woff2`, `.ttf`, `.otf`, `.eot`, `.mp3`, `.mp4`, `.mov`, `.avi`, `.mkv`, `.wav`, `.flac`, `.ogg`, `.webm`, và tên `.ds_store`.
     - Kiểm tra `data.len() <= MAX_TEXT_ATTACHMENT_BYTES` (2 MiB), không chứa byte `0x00`, và hợp lệ `std::str::from_utf8(data)`.
     - Nếu `.svg` vượt qua kiểm tra UTF-8 trên: trả `("text/plain; charset=utf-8".to_string(), false)`. Mọi file text khác cũng trả `("text/plain; charset=utf-8".to_string(), false)`.

#### Thao tác lưu trữ & Containment (`SettingsStore` + `~/.agent-desk/attachments/`)
- `pub fn save_uploaded_attachment(store: &SettingsStore, original_name: &str, data: &[u8], now_ms: i64) -> Result<AttachmentRecord, AttachmentError>`:
  - Kiểm tra `sanitize_attachment_filename` + `classify_uploaded_attachment`.
  - Tạo ID `att-<24hex>` bằng `rand::rngs::OsRng` (`fill_bytes(&mut [u8; 12])`, kiểm tra chưa trùng trong `state.db`).
  - Tạo thư mục `<attachments_dir>/<id>`, ghi file `<attachments_dir>/<id>/<safe_name>` (quyền `0o600` trên Unix qua `OpenOptionsExt::mode(0o600)`), lưu `AttachmentRecord { status: Draft, created_at_ms: now_ms, .. }` vào `BUCKET_ATTACHMENT`. Nếu ghi SQLite thất bại → xóa sạch thư mục `<attachments_dir>/<id>`.
- `pub fn read_verified_upload_attachment(attachments_dir: &Path, rec: &AttachmentRecord) -> Result<Vec<u8>, AttachmentError>`:
  - `canonicalize(attachments_dir)` và `canonicalize(&rec.disk_path)`:
    - Nếu thiếu `attachments_dir` hoặc `rec.disk_path` → `NotFound`.
    - Kiểm tra `eval_disk != eval_base && eval_disk.starts_with(&eval_base)` → nếu vi phạm trả `Forbidden`.
    - Kiểm tra `metadata.is_file()` (nếu không phải regular file → `Invalid`).
    - Giới hạn đọc `max_bytes = if rec.attachment.is_image { MAX_IMAGE_ATTACHMENT_BYTES } else { MAX_TEXT_ATTACHMENT_BYTES }`: đọc tối đa `max_bytes + 1` bytes, vượt ngưỡng trả `TooLarge`.
- `pub fn get_attachment_record(store: &SettingsStore, id: &str) -> Result<Option<AttachmentRecord>, AttachmentError>`
- `pub fn get_attachment_record_with_hub_fallback(store_opt: Option<&SettingsStore>, hub_db: &Path, id: &str) -> Result<Option<(AttachmentRecord, PathBuf)>, AttachmentError>`:
  - Tìm trong `state.db` trước (kèm `store.attachments_dir()`). Nếu chưa có, mở `hub_db` read-only đọc `kv_records` `(bucket = 'attachment', id = id)` kèm `<hub_db.parent()>/attachments` — tuyệt đối không ghi vào `hub.db` hay xóa/sửa thư mục của `agent-manager`.
- `pub fn bind_attachments_to_session(store: &SettingsStore, session_id: &str, ids: &[String]) -> Result<(), AttachmentError>`:
  - Atomic trong `store.with_transaction(...)`:
    - Từ chối nếu `session_id` rỗng hoặc đã nằm trong `deleted_session` (`NotFound`).
    - Với từng `id` (dedupe): đọc từ `BUCKET_ATTACHMENT`; nếu thiếu → `NotFound`; nếu `status == Bound && rec.session_id != sid` → `Conflict("attachment_bound")`; cập nhật `status = Bound`, `session_id = sid` vào `BUCKET_ATTACHMENT`.
- `pub fn delete_draft_attachment(store: &SettingsStore, id: &str) -> Result<(), AttachmentError>`:
  - Nếu thiếu → `NotFound`; nếu `status == Bound` → `Conflict("attachment_bound")`; xóa bản ghi khỏi `BUCKET_ATTACHMENT` trong transaction rồi xóa thư mục `<attachments_dir>/<id>` (an toàn containment, không thoát ra ngoài `attachments_dir`).
- `pub fn cleanup_orphan_draft_attachments(store: &SettingsStore, max_age_ms: i64, now_ms: i64, protected_ids: &HashSet<String>) -> Result<usize, AttachmentError>`:
  - Duyệt `BUCKET_ATTACHMENT`, chọn bản ghi có `status == Draft`, `!protected_ids.contains(&rec.attachment.id)` *(bảo vệ các tệp đang chờ trong `QueuedPrompt` hoặc đang soạn ở Composer)*, và `(created_at_ms == 0 || now_ms.saturating_sub(created_at_ms) >= max_age_ms.max(0))`.
  - Xóa khỏi `state.db` trong transaction (cẩn trọng chỉ xóa những bản ghi vẫn đang `Draft`), sau đó xóa thư mục `<attachments_dir>/<id>` trên đĩa.
- `pub fn record_message_attachment_binding(store: &SettingsStore, binding: MessageAttachmentBinding) -> Result<String, AttachmentError>` và `pub fn remove_message_attachment_binding(store: &SettingsStore, session_id: &str, binding_id: &str) -> Result<(), AttachmentError>`:
  - Lưu danh sách `Vec<MessageAttachmentBinding>` theo `id = session_id` trong bucket `BUCKET_SESSION_MSG_ATTACHMENTS` (atomic via `with_transaction`), tự tính `normalized_match_keys` (gồm `clean_content`, `dispatched_content`, và bất kỳ key bổ sung nào đã qua `normalize_message_content`). Trả về `binding_id` để caller rollback khi dispatch đồng bộ lỗi.
- `pub fn rehydrate_message_attachments(messages: &mut [ChatMessage], bindings: &[MessageAttachmentBinding])`:
  - Khớp các tin nhắn có `role == "user"` và **`!msg.is_branch_context`** (không để bản sao tin nhắn nhánh ở bước âm làm lệch `baseline_user_count`).
  - Với mỗi `binding`: so sánh `normalize_message_content` của `msg.content` (thêm cả bản đã `strip_handoff_context`) với tập key của `binding`, bỏ qua các lượt khớp trước `binding.baseline_user_count` hoặc bước đã gán attachment.
  - Khi khớp: gán `msg.attachments = binding.attachments.clone()`, và nếu nội dung hiện tại khác bản chuẩn hóa của `binding.clean_content` (hoặc `clean_content` rỗng vì gửi mỗi ảnh mà transcript bị chèn fallback text / `Attached workspace file(s):`) thì khôi phục `msg.content = binding.clean_content.clone()`.

#### Tích hợp đọc & xóa vào `hub_reader.rs`, `workspace.rs`, `metadata.rs`
- `hub_reader.rs`: thêm helper read-only `load_hub_message_attachment_bindings(db_path: &Path, session_id: &str) -> Result<Vec<MessageAttachmentBinding>, CoreError>` và `load_hub_attachment_record(db_path: &Path, id: &str) -> Result<Option<AttachmentRecord>, CoreError>` (chỉ đọc từ `hub.db` bằng `open_sqlite_readonly`).
- `workspace.rs` (`load_session_messages_with_store`):
  - Sau khi tải danh sách `ChatMessage` (cả nhánh Antigravity `transcript.jsonl` + branch snapshots lẫn nhánh `hub.db`), đọc `session_msg_attachments` của `sid` từ `state.db` (nếu rỗng thì fallback đọc chỉ-đọc từ `hub.db`) và gọi `rehydrate_message_attachments(&mut messages, &bindings)`.
  - Lưu ý: kiểm tra luôn đường dẫn fallback khi `load_session_messages_with_store` merge `state_snaps` + `tx_msgs` để đảm bảo tin nhắn thật của phiên mới vẫn được rehydrate sau khi snapshot nhánh đứng ở đầu.
- `metadata.rs` (`delete_session`):
  - Trong `store.with_transaction(...)`: ngoài 8 bucket hiện có, xóa `BUCKET_SESSION_MSG_ATTACHMENTS` tại key `sid`, và quét `BUCKET_ATTACHMENT` để xóa những `AttachmentRecord` có `session_id == sid && workflow_run_id.trim().is_empty()` *(chỉ giữ record còn gắn workflow run cho tới 2E-2)*.
  - Sau khi transaction commit thành công: xóa các thư mục đĩa `<store.attachments_dir()>/<att_id>` tương ứng của những record vừa xóa (không chạm tới `~/.agent-manager/attachments/`).

### 4.3. Tìm kiếm & kiểm định tệp Workspace (`crates/core/src/workspace_files.rs`)
Tạo module `crates/core/src/workspace_files.rs` và export `pub mod workspace_files;` từ `crates/core/src/lib.rs`.

- **Hằng số & Structs:**
  - `MAX_WORKSPACE_DISCOVERED_FILES: usize = 20_000`
  - `DEFAULT_WORKSPACE_FILES_LIMIT: usize = 50`
  - `MAX_WORKSPACE_FILES_LIMIT: usize = 500`
  - `WORKSPACE_FILES_CACHE_TTL: Duration = Duration::from_secs(10)`
  - `pub struct WorkspaceFileEntry` (`#[serde(rename_all = "camelCase")]`): `rel_path: String`, `name: String`, `mime_type: String`, `size_bytes: i64`, `is_image: bool`.
  - `pub struct WorkspaceFilesResponse` (`#[serde(rename_all = "camelCase")]`): `files: Vec<WorkspaceFileEntry>`, `truncated: bool`.
  - `pub struct WorkspaceFileCache`: bọc `Mutex<HashMap<PathBuf, WorkspaceFileCacheEntry>>`, tự loại bỏ entry hết hạn TTL `10s`.

- **Kiểm tra an toàn thư mục gốc (`validate_attachment_workspace_root`):**
  - Tham số: `(workspace_path: &str, allowed_roots: Option<&[PathBuf]>, home_dir: Option<&Path>) -> Result<PathBuf, AttachmentError>`.
  - Từ chối chuỗi rỗng, chứa `\0`, không tồn tại hoặc không phải thư mục sau `canonicalize()`.
  - Nếu `allowed_roots` được cấu hình: đích `canonical` phải nằm trong ít nhất 1 root đã `canonicalize()`.
  - Chặn thư mục hệ thống rộng & thư mục gốc nhạy cảm (cả đường dẫn raw và canonicalized): `/`, `/etc`, `/private/etc`, `/var`, `/private/var`, `/usr`, `/System`, `/Library`, chính `$HOME`, và các thư mục nhạy cảm dưới `$HOME`: `.ssh`, `.gnupg`, `.aws`, `.config`, `.gemini`, `.agent-manager`, `.agent-desk`.

- **Chính sách chặn tệp nhạy cảm & nhị phân (`is_secret_workspace_file`, `is_excluded_workspace_binary_file`):**
  - **Chặn bí mật** (kiểm tra trên cả đường dẫn chuẩn hóa trước symlink lẫn đường dẫn thực sau `canonicalize()`):
    - Bất kỳ đoạn path nào là `.git` (không phân biệt hoa thường).
    - `.env` và `.env.*`, **ngoại trừ** `.env.example`, `.env.sample`, `.env.template`.
    - `.npmrc`, `.netrc`, `.pypirc`.
    - `id_rsa*`, `id_dsa*`, `id_ecdsa*`, `id_ed25519*`.
    - Phần mở rộng: `.pem`, `.key`, `.p12`, `.pfx`, `.jks`, `.keystore`, `.kdbx`.
  - **Chặn nhị phân loại trừ:**
    - 4 ảnh raster (`.png`, `.jpg`, `.jpeg`, `.webp`, `.gif`) **không** bị loại trừ (cho phép gợi ý trong `@` mention).
    - Loại trừ `.ds_store` và toàn bộ đuôi nhị phân cấm (giống `attachments.rs`).

- **Giải quyết & xác thực tệp (`resolve_workspace_regular_file`):**
  - Chuẩn hóa đường dẫn tương đối (`\` → `/`), từ chối rỗng, NUL, đường dẫn tuyệt đối, `.` hoặc thoát ra `..`.
  - Xác thực `is_secret_workspace_file(cleaned_rel)`.
  - Ghép `resolved_root.join(cleaned_rel)`, `symlink_metadata()` để phát hiện `NotFound`/`ENOTDIR`, sau đó `canonicalize()` để xác nhận `resolved_abs.starts_with(&resolved_root)` (chặn symlink escape ra ngoài repo!), kiểm tra `is_secret_workspace_file(resolved_rel)` lần nữa, và xác nhận `metadata.is_file()`.

- **Tìm kiếm & Xếp hạng (`list_workspace_files`):**
  1. Validate `workspace_path` bằng `validate_attachment_workspace_root`.
  2. Lấy danh sách ứng viên từ `WorkspaceFileCache` (hit trong `10s`) hoặc quét mới:
     - Thử `git -C <resolved_root> rev-parse --is-inside-work-tree`: nếu là git repo, chạy `git -C <resolved_root> ls-files --cached --others --exclude-standard -z` (tôn trọng `.gitignore`, lọc secret & binary, giới hạn `20_000` mục).
     - Nếu không phải git repo (hoặc git CLI lỗi), fallback `walk_workspace_files`: đệ quy bỏ qua các thư mục `.git`, `node_modules`, `.worktrees`, `dist`, `build`, `.next`, `.pnpm-store`, `vendor`, `.cache`, `target`, bỏ qua named pipe/socket/device/symlink ngoài regular file, giới hạn `20_000` mục.
  3. Xếp hạng khớp `query` (theo đúng bảng điểm tăng dần của `agent-manager/internal/node/workspace_files.go`):
     - `query` rỗng → `depth * 10_000 + rel_path.len()`
     - `lower_rel == lower_query` → `0`
     - `lower_name == lower_query` → `100 + lower_rel.len()`
     - `lower_name.starts_with(&lower_query)` → `1_000 + stem_bonus (-50 nếu stem == lower_query) + lower_name.len() * 4 + lower_rel.len()`
     - `lower_name.contains(&lower_query)` → `10_000 + idx * 8 + lower_name.len() * 4 + lower_rel.len()`
     - `lower_rel.contains(&lower_query)` → `100_000 + idx * 4 + lower_rel.len()`
     - `fuzzy_subsequence_score(lower_query, lower_name)` → `500_000 + penalty * 4 + lower_rel.len()`
     - `fuzzy_subsequence_score(lower_query, lower_rel)` → `1_000_000 + penalty * 4 + lower_rel.len()`
     - Tie-break theo `rel_path` tăng dần (`a.rel_path.cmp(&b.rel_path)`).
  4. Duyệt từ đầu danh sách đã sắp xếp, chỉ gọi `resolve_workspace_regular_file` (stat + check symlink) cho đủ `limit` mục (mặc định `50`, tối đa `500`) để giữ tốc độ tức thì cho repo lớn.

- **Đọc ảnh workspace & Resolve toàn bộ đính kèm:**
  - `pub fn read_workspace_image_file(workspace_path: &str, rel_path: &str, allowed_roots: Option<&[PathBuf]>, home_dir: Option<&Path>) -> Result<(Vec<u8>, String, String), AttachmentError>`:
    - Chặn `.svg` ở cả đường dẫn yêu cầu lẫn đường dẫn sau giải symlink.
    - Yêu cầu đuôi thuộc 4 ảnh raster, dung lượng ≤ 10 MiB, đọc bounded, xác minh lại `detect_raster_image_mime(&data)`.
  - `pub fn resolve_prompt_attachments(store_opt: Option<&SettingsStore>, hub_db: Option<&Path>, workspace_path: Option<&str>, attachments: &[PromptAttachment], allowed_roots: Option<&[PathBuf]>, home_dir: Option<&Path>, target_session_id: Option<&str>) -> Result<Vec<ResolvedPromptAttachment>, AttachmentError>`:
    - Kiểm tra `attachments.len() <= MAX_PROMPT_ATTACHMENTS` (10).
    - Nếu `kind == "upload"`: buộc `id` không rỗng, tra trong `SettingsStore` (`NotFound` nếu thiếu), không cho bind chéo nếu `rec.status == Bound` và `(target_session_id.is_none() || target_session_id != Some(rec.session_id.as_str()))` (`Conflict`), xác minh `rec.disk_path` nằm trong `store.attachments_dir()` và tồn tại/đúng kích thước; dùng **metadata tin cậy** từ `rec.attachment`.
    - Nếu `kind == "workspace"`: buộc `workspace_path` không rỗng và hợp lệ, gọi `resolve_workspace_regular_file(root, &att.rel_path)`, xác thực nội dung (ảnh raster ≤ 10 MiB qua sniffing 512 bytes đầu bằng `detect_raster_image_mime`; text ≤ 2 MiB đọc toàn bộ, kiểm tra không NUL & hợp lệ UTF-8), trả `PromptAttachment` đã chuẩn hóa `name`, `rel_path`, `mime_type`, `size_bytes`, `is_image`.
    - Loại khác → `Invalid`.

### 4.4. Mở rộng Antigravity ACP (`crates/core/src/acp/{wire.rs, manager.rs}`)
- **`crates/core/src/acp/wire.rs`:**
  - `pub fn build_acp_prompt_text(prompt: &str, attachments: &[ResolvedPromptAttachment]) -> String`:
    - Nếu `prompt.trim().is_empty() && !attachments.is_empty()` → khởi đầu bằng `EMPTY_ATTACHMENT_PROMPT_FALLBACK`.
    - Lấy `visible_prompt = strip_handoff_context(&text)`.
    - Gom các đính kèm `kind == "workspace" && !is_image` có `rel_path` (duy nhất, chưa xuất hiện trong `visible_prompt`), nối vào cuối:
      `\n\nAttached workspace file(s):\n- <rel_path>`.
  - `pub fn build_acp_prompt_blocks(prompt: &str, attachments: &[ResolvedPromptAttachment]) -> Result<Vec<Value>, CoreError>`:
    - Block đầu tiên luôn là `{ "type": "text", "text": build_acp_prompt_text(prompt, attachments) }`.
    - Với từng `item` trong `attachments`:
      - Nếu `item.attachment.is_image`: đọc bounded ≤ 10 MiB từ `item.abs_path`, xác minh lại `detect_raster_image_mime(&bytes)`, encode base64 chuẩn (`base64::engine::general_purpose::STANDARD`), thêm `{ "type": "image", "data": b64, "mimeType": mime }`.
      - Nếu `item.attachment.kind == "upload"` và `!item.attachment.is_image`: đọc bounded ≤ 2 MiB từ `item.abs_path`, xác thực không NUL & hợp lệ UTF-8, thêm `{ "type": "resource", "resource": { "uri": format!("file://{}", item.abs_path.display()), "mimeType": "text/plain; charset=utf-8", "text": content } }`.
      - Nếu `item.attachment.kind == "workspace"` và `!item.attachment.is_image`: không tạo block `resource` để tránh nhồi trùng nội dung file mà agent đọc trực tiếp được từ workspace.
  - Giữ nguyên `build_session_prompt_params(session_id, prompt)` cho caller/test cũ, thêm `pub fn build_session_prompt_params_with_blocks(session_id: &str, blocks: Vec<Value>) -> Value`.
- **`crates/core/src/acp/manager.rs`:**
  - `StartSessionOptions` & `SendPromptOptions`: thêm `pub attachments: Vec<ResolvedPromptAttachment>` (mặc định `Vec::new()`).
  - `AcpEvent::SessionCreated` và `AcpEvent::TurnStarted`: thêm `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub attachments: Vec<PromptAttachment>`.
  - Điều kiện đầu vào tại `start_session_with_options` và `send_prompt_with_options`: cho phép `prompt.trim().is_empty()` miễn là `!options.attachments.is_empty()` (từ chối nếu cả hai cùng rỗng).
  - Tính `effective_prompt = options.dispatched_prompt.as_deref().unwrap_or(&prompt)` và gọi `build_acp_prompt_blocks(effective_prompt, &options.attachments)` **đồng bộ trước khi** gọi `session/new` hay chèn `active_turns` — đảm bảo fail-fast sạch sẽ nếu file vừa bị xóa/hỏng trước lúc gửi. Dùng trực tiếp `Vec<Value>` đã dựng này khi gửi `session/prompt`.

---

## 5. Thiết kế chi tiết `crates/server`

### 5.1. Module Multipart & Attachment Helpers (`crates/server/src/attachments.rs`)
- **Parser `multipart/form-data` thuần Rust (RFC 7578):**
  - `pub(crate) fn parse_multipart_file(content_type: &str, body: &[u8]) -> Result<(String, Vec<u8>), ApiError>`:
    - Tách `boundary=` từ header `Content-Type` (hỗ trợ có/không dấu ngoặc kép, không phân biệt hoa thường tên thuộc tính).
    - Quét các boundary `--<boundary>` trong `body`, phân tách header part (tách bởi `\r\n\r\n` hoặc `\n\n`) và thân dữ liệu part (cắt `\r\n` hoặc `\n` ngay trước `--<boundary>` tiếp theo).
    - Tìm part đầu tiên có `Content-Disposition` chứa `name="file"`, đọc `filename` (hỗ trợ cả `filename="..."` lẫn `filename*=UTF-8''...` có percent-decoding để không vỡ tên tệp tiếng Việt từ Safari/iOS).
    - Trả `400` rõ ràng nếu thiếu `multipart/form-data`, thiếu boundary, format hỏng hoặc thiếu trường `file`.
- **Header `Content-Disposition` an toàn (`format_content_disposition`):**
  - Lọc `\r`, `\n`, escape dấu `"` trong tên fallback ASCII, bổ sung `filename*=UTF-8''...` khi có ký tự ngoài ASCII để iOS/macOS tải xuống đúng tên gốc.
- **Mapping lỗi:** chuyển `AttachmentError` sang HTTP status & JSON `{ "error": ..., "code": ... }`:
  - `NotFound` → `404` (`attachment_not_found`)
  - `Conflict` → `409` (`attachment_bound`)
  - `Forbidden` → `403` (`attachment_forbidden`)
  - `TooLarge` → `413` (`attachment_too_large`)
  - `Invalid` → `400` (`unsupported_attachment_type` / `invalid_attachment`)
  - `Storage` → `500`

### 5.2. Các REST Endpoint mới (`routes.rs`, đều nằm sau `require_auth`)
- **`POST /api/attachments`** (đặt trong sub-router có `DefaultBodyLimit::max(MAX_IMAGE_ATTACHMENT_BYTES + 256 * 1024)` để nhận ảnh tới 10 MiB cộng overhead multipart mà vẫn chặn upload quá khổ sớm):
  - Bắt `BytesRejection` nếu body vượt limit → trả `413` (`attachment_too_large`).
  - Parse field `file` từ multipart body, chạy `save_uploaded_attachment(&store, &filename, &bytes, now_epoch_ms())` trong `spawn_blocking`.
  - Trả về `201 Created` JSON `PromptAttachment`.
- **`DELETE /api/attachments/{id}`**:
  - Chạy `delete_draft_attachment(&store, &id)` trong `spawn_blocking`. Trả `200 { "ok": true }`, `404` nếu không tồn tại, `409` nếu đã gắn vào phiên.
- **`GET /api/attachments/{id}/content`**:
  - Gọi `get_attachment_record_with_hub_fallback(state.settings_store.as_deref(), &state.paths.hub_db, &id)` trong `spawn_blocking`, rồi `read_verified_upload_attachment(&attachments_dir, &rec)`.
  - Nếu `rec.attachment.is_image`: xác minh lại `detect_raster_image_mime(&bytes)`; nếu hợp lệ thì đặt `Content-Type` theo MIME phát hiện và `Content-Disposition: inline`.
  - Nếu không phải ảnh raster (kể cả `.svg`): ép `Content-Type: text/plain; charset=utf-8` và `Content-Disposition: attachment`.
  - Luôn gắn header `X-Content-Type-Options: nosniff` và `Cache-Control: private, max-age=86400`.
- **`GET /api/workspace-files?workspacePath=&sessionId=&q=&limit=`**:
  - Xác định `workspacePath` (ưu tiên `workspacePath`; nếu trống thì tra `sessionId` qua `resolve_session` kể cả peer owner).
  - Chạy `list_workspace_files(&state.workspace_file_cache, &ws, &q, limit, allowed_roots, home_dir)` trong `spawn_blocking`.
  - Trả `200 WorkspaceFilesResponse` (`{ "files": [...], "truncated": bool }`).
- **`GET /api/workspace-files/content?workspacePath=&sessionId=&relPath=`**:
  - Xác định `workspacePath`, kiểm tra `relPath` không rỗng (`400` nếu thiếu).
  - Chạy `read_workspace_image_file(&ws, &rel_path, allowed_roots, home_dir)` trong `spawn_blocking`.
  - Trả `200` với `Content-Type` ảnh raster, `Content-Disposition: inline`, `X-Content-Type-Options: nosniff`, `Cache-Control: private, no-cache`.

### 5.3. Mở rộng các route Session, Live State & Runtime
- **`CreateSessionRequest` (`POST /api/sessions` — cả tạo mới & rẽ nhánh):**
  - Thêm `#[serde(default)] attachments: Vec<PromptAttachment>`.
  - Cho phép `body.prompt.trim().is_empty()` miễn là `!body.attachments.is_empty()` (`400` nếu cả hai rỗng).
  - Validate & resolve `body.attachments` bằng `resolve_prompt_attachments` trước khi gọi `acp.start_session_with_options`.
  - **Phiên mới chuẩn:** `display_prompt` giữ nguyên `body.prompt` sạch; trong `on_created(new_sid)` gọi `bind_attachments_to_session(&store, new_sid, &upload_ids)` và `record_message_attachment_binding` (`baseline_user_count = 0`, `clean_content = body.prompt`, `dispatched_content = build_acp_prompt_text(...)`). *(Lưu ý mở `require_settings_store` cho `POST /api/sessions` khi `!resolved_attachments.is_empty()` dù không có `parent_session_id`/`group_id`.)*
  - **Phiên rẽ nhánh (`branchFromSessionId`):** dùng `effective_prompt = if body.prompt.trim().is_empty() { EMPTY_ATTACHMENT_PROMPT_FALLBACK } else { &body.prompt }` khi build `build_branch_handoff_prompt(AgentType::Antigravity, &snapshot_msgs, effective_prompt)`, giữ `display_prompt = body.prompt`. Trong `on_created(new_sid)`: sau `save_session_branch_and_parent`, gọi `bind_attachments_to_session` và `record_message_attachment_binding` (`baseline_user_count = 0`).
- **`SendPromptRequest` (`POST /api/sessions/{id}/prompt` & `POST /api/sessions/{id}/messages`):**
  - Thêm `#[serde(default)] attachments: Vec<PromptAttachment>`.
  - Cho phép `body.prompt.trim().is_empty()` khi `!body.attachments.is_empty()`.
  - Resolve attachments với `target_session_id = Some(&session.id)`.
  - Đếm `baseline_user_count` = số tin nhắn hiện tại của phiên có `role == "user" && !is_branch_context`.
  - Nếu `!resolved.is_empty()` và có `SettingsStore`: ghi trước `record_message_attachment_binding` để `MessageAttachmentBinding` sẵn sàng ngay cả khi turn kết thúc siêu nhanh; nếu `acp.send_prompt_with_options` trả lỗi đồng bộ thì gọi `remove_message_attachment_binding` để rollback. Sau khi `acp` chấp nhận, gọi `bind_attachments_to_session` best-effort.
- **`live.rs` (`ServerStreamingTurn` & `ServerLiveState`):**
  - Thêm `#[serde(default, skip_serializing_if = "Vec::is_empty")] pub attachments: Vec<PromptAttachment>` vào `ServerStreamingTurn`.
  - Trong `apply_acp_event` cho `SessionCreated` và `TurnStarted`: lưu `attachments.clone()` vào `ServerStreamingTurn`.
  - Khi `prompt.trim().is_empty()` ở `SessionCreated`: sinh `synthetic.title` từ tên đính kèm đầu tiên (ví dụ `"spec.png"` hoặc `"spec.png (+2)"`) thay vì `"Phiên mới"` chung chung.
- **`runtime.rs` (`AppServerState`, `EmbeddedServerHandle` & Vòng dọn orphan draft):**
  - Thêm `pub workspace_file_cache: Arc<WorkspaceFileCache>` và `pub protected_attachment_ids: Arc<RwLock<HashSet<String>>>` vào `AppServerState`.
  - Thêm `EmbeddedServerHandle::set_protected_attachment_ids(&self, ids: HashSet<String>)` (đối xứng với `set_queued_sessions`) để Desktop GPUI đồng bộ tập `upload` ID đang nằm trong `QueuedPrompt` hoặc `draft_attachments_by_key`.
  - Khởi chạy tác vụ nền trên runtime Tokio hiện có của server: chạy `cleanup_orphan_draft_attachments(store, ATTACHMENT_ORPHAN_MAX_AGE_MS, now_epoch_ms(), &protected_ids)` lúc khởi động và lặp mỗi **6 giờ**, thoát sạch khi `shutdown_rx` đổi sang `true`.

---

## 6. Thiết kế chi tiết `crates/app` (Desktop GPUI)

### 6.1. Pure State Module `crates/app/src/attachment_state.rs` *(100% GPU-free unit test)*
Tách toàn bộ logic trạng thái đính kèm và `@` mention khỏi GPUI view vào `crates/app/src/attachment_state.rs`:
- **Draft attachments theo ngữ cảnh:**
  - `pub enum ComposerAttachmentStatus { Ready, Error }`
  - `pub struct ComposerAttachmentItem { pub client_id: u64, pub status: ComposerAttachmentStatus, pub attachment: Option<PromptAttachment>, pub local_path: Option<PathBuf>, pub error_message: Option<String>, pub name: String, pub is_image: bool, pub size_bytes: i64 }`
  - Lưu theo key ngữ cảnh (`draft_attachments_by_key: HashMap<String, Vec<ComposerAttachmentItem>>`) với 4 khóa phân biệt rõ:
    - Tạo phiên mới chuẩn/nhóm (`branch_source.is_none() && parent_session_id.is_none()`) → `"new"`
    - Tạo phiên con (`branch_source.is_none() && parent_session_id.is_some()`) → `"sub:<parent_session_id>"`
    - Rẽ nhánh (`branch_source.is_some()`) → `"branch:<source_session_id>:<source_step_index>"`
    - Chat phiên hiện có → `"session:<session_id>"`
    nhằm chuyển qua lại các phiên hoặc chế độ nháp mà không bị mất hay trộn lẫn đính kèm đang soạn.
  - Theo dõi `last_new_draft_workspace_path: Option<String>`: khi `begin_new_session_draft()` mở `"new"` với `workspace_path` khác trước, tự động lọc bỏ các item `kind == "workspace"` cũ khỏi `"new"` (giữ lại `upload` items), khớp hành vi `NewSessionSheet` trên Mobile PWA.
  - Tự động giới hạn tối đa `10` mục trên một tin nhắn; helper `dedupe_workspace_attachment(items, &entry)` không thêm trùng cùng `rel_path`; helper `merge_queued_attachments(existing, queued)` hợp nhất (dedupe theo `upload.id` hoặc `workspace.rel_path`) và trả lỗi nếu tổng số mục duy nhất vượt `MAX_PROMPT_ATTACHMENTS` (10) để **Edit** không âm thầm cắt bỏ tệp.
  - Helper `can_submit_composer(prompt: &str, items: &[ComposerAttachmentItem], has_workflow_attach: bool) -> bool`:
    - Trả `false` nếu còn item `Error`.
    - Trả `false` nếu `has_workflow_attach && !items.is_empty()` *(chặn kết hợp đính kèm Composer với `WorkflowAttachBar` trong 2E-1 để không bao giờ âm thầm làm rơi đính kèm khi chạy chuỗi workflow — phần đính kèm workflow thuộc 2E-2)*.
    - Ngược lại cho phép gửi khi `!prompt.trim().is_empty() || !items.is_empty() || has_workflow_attach`.
- **Parser & Matcher cho `@` Mention (`extract_active_at_mention_query` & `apply_at_mention_selection`):**
  - `pub struct ActiveAtMentionQuery { pub start_byte: usize, pub end_byte: usize, pub query: String }`
  - `extract_active_at_mention_query(text: &str, cursor_byte: usize) -> Option<ActiveAtMentionQuery>`:
    - Xác thực `cursor_byte` trên ranh giới ký tự UTF-8 (kẹp bằng helper `clamp_char_boundary` an toàn tiếng Việt có dấu).
    - Không kích hoạt nếu ngay sau con trỏ là ký tự định danh đang sửa giữa từ (chữ/số/`_`/`.`/`-` theo quy tắc giống `promptMentions.ts`), hoặc nếu ký tự ngay trước con trỏ là `.` cuối câu.
    - Cho phép chữ cái/số Unicode (`char::is_alphanumeric()`), `_`, `:`, `.`, `/`, `-` trong truy vấn sau `@`.
    - Kiểm tra ranh giới hợp lệ ngay trước `@`: đầu chuỗi, khoảng trắng, hoặc dấu câu mở `(`, `[`, `{`, `"`, `'`, `“`, `‘`, `—`, `–`, `-`, `,`, `;`, `:` (chặn email như `dev@company.com`).
    - Bỏ qua các vùng nằm bên trong inline code `` `...` `` hoặc fenced code block ```` ```...``` ````.
  - `apply_at_mention_selection(text: &str, query: &ActiveAtMentionQuery, rel_path: &str) -> (String, usize)`:
    - Thay thế dải byte `query.start_byte..query.end_byte` bằng `@<rel_path> ` (kèm khoảng trắng sau nếu phía sau chưa có khoảng trắng) và trả vị trí con trỏ byte mới ngay sau phần chèn.
- **`AtMentionPopupState`:**
  - Theo dõi `query: Option<ActiveAtMentionQuery>`, `items: Vec<WorkspaceFileEntry>`, `truncated: bool`, `loading: bool`, `selected_index: usize`, `error: Option<String>`, `request_seq: u64`.
  - Helper `move_selection(delta: i32)`, `selected_entry(&self) -> Option<&WorkspaceFileEntry>`, `dismiss()`, `should_capture_keys() -> bool` (`query.is_some()`).

### 6.2. Mở rộng `ComposerView` (`crates/app/src/composer.rs`)
- Bổ sung trên `ComposerState` / `ComposerView`:
  - `pub fn cursor_offset(&self) -> usize` (trả về `self.state.selected_range().end` đã clamp).
  - `pub fn replace_byte_range(&mut self, range: Range<usize>, replacement: &str, new_cursor: Option<usize>, cx: &mut Context<Self>)` để thay thế `@query` → `@relPath ` mượt mà, xóa `marked_range`, và cập nhật vị trí con trỏ mà không reset scroll/focus.
  - `pub fn set_on_paste_image(&mut self, cb: impl Fn(gpui::Image, &mut Window, &mut App) + 'static)`: trong `on_key_down` nhánh `"v" | "V"` (`cmd_only`), giữ nguyên ưu tiên dán văn bản nếu `cx.read_from_clipboard()` có `text()`; nếu không có text mà tìm thấy `ClipboardEntry::Image(image)` trong `item.entries()`, gọi `on_paste_image(image, window, cx)`.
  - `pub fn set_allow_empty_submit(&mut self, allow: bool)` đã có sẵn trên `ComposerView` — đồng bộ `true` mỗi khi draft hiện tại có ít nhất 1 đính kèm hợp lệ (`Ready`) và không có item lỗi.
  - **Bắt phím popup `@` Mention:** bổ sung `popup_capture: bool` (`set_popup_capture(active: bool)`) và `on_popup_confirm: Option<Rc<dyn Fn(&mut Window, &mut App) + 'static>>`: khi `popup_capture == true` và không đang `is_composing_ime()`:
    - `up` / `down` → gọi `on_navigate(-1)` / `on_navigate(1)` (chuyển item chọn trong popup `@` thay vì di chuyển dòng trong composer).
    - `escape` → gọi `on_escape` (đóng popup `@`).
    - `enter` / `tab` (không modifier) → gọi `on_popup_confirm` (chọn file đang highlight) và `cx.stop_propagation()`, **không** submit prompt!

### 6.3. Tích hợp vào `state.rs` & `view.rs`
- **`state.rs`:**
  - `QueuedPrompt` thêm `#[allow(dead_code)]` bỏ qua và thêm `pub attachments: Vec<PromptAttachment>`.
  - `StreamingTurn` thêm `pub attachments: Vec<PromptAttachment>` (lưu từ `AcpEvent::SessionCreated` và `AcpEvent::TurnStarted`).
  - `ActiveModal` thêm biến thể `ImageLightbox { path: PathBuf, name: String }`.
  - `WorkspaceState` thêm `pub attachments: AttachmentUiState` (chứa `draft_attachments_by_key`, `at_mention: AtMentionPopupState`, `next_client_id`).
- **`view.rs` — Các thao tác đính kèm & `@` mention:**
  - `AgentDeskView` giữ thêm `workspace_file_cache: Arc<WorkspaceFileCache>`.
  - **Nút trên Composer Toolbar (`render_composer_bar`) & Khóa chéo với `WorkflowAttachBar`:**
    - Trong 2E-1, Composer attachments và `WorkflowAttachBar` (`＋ Chain steps`) **không dùng đồng thời**: khi `state.workflows.attach.is_some()` thì vô hiệu hóa nút `＋ Tệp`, `@ File`, dán ảnh `Cmd+V`, kéo-thả và popup `@` mention (kèm tooltip `"Chưa hỗ trợ đính kèm tệp khi đang gắn chuỗi bước (sẽ có ở nhịp 2E-2)."`). Ngược lại khi draft hiện tại có ít nhất 1 đính kèm, vô hiệu hóa nút `＋ Chain steps` (cùng tooltip) và từ chối chạy workflow nếu đồng thời còn đính kèm.
    - Nút **`＋ Tệp`**: gọi `cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: true, prompt: Some("Chọn ảnh hoặc tệp đính kèm".into()) })`, đọc từng tệp qua `cx.background_executor()` và lưu bằng `save_uploaded_attachment` (từ chối nếu vượt 10 mục hoặc file lỗi, gắn item lỗi hoặc banner lỗi rõ ràng).
    - Nút **`@ File`**: chèn `@` tại con trỏ hiện tại trong `self.composer` (thêm khoảng trắng phía trước nếu ký tự trước cần tách biên) để mở ngay popup tìm kiếm file workspace.
  - **Kéo-thả file (Finder → GPUI):** gắn `.on_drop::<ExternalPaths>(...)` lên khung chat / composer Cột 3; khi thả các đường dẫn tệp hợp lệ sẽ đọc trên background executor và lưu qua `save_uploaded_attachment` (bỏ qua nếu `workflows.attach.is_some()`).
  - **Dán ảnh (`Cmd+V`):** nhận `gpui::Image` từ `on_paste_image`; ánh xạ `ImageFormat::{Png, Jpeg, Webp, Gif}` sang tên `clipboard-image.<ext>` và gọi `save_uploaded_attachment` trên background executor; nếu clipboard mang `ImageFormat` khác (như TIFF/SVG) thì báo lỗi rõ ràng qua `attachment_error` / banner.
  - **Popup `@` Mention:** dùng `cx.observe(&self.composer, ...)` theo dõi thay đổi nội dung & con trỏ; nếu đang ở ngữ cảnh có `workspace_path` hợp lệ (Chat hoặc New Session hoặc Sub-session hoặc Branching) và không gắn workflow, trích `ActiveAtMentionQuery`, tăng `request_seq` và truy vấn `list_workspace_files` trên background executor (khi query rỗng ngay sau gõ `@` vẫn tải top 50 file gần nhất). Render danh sách nổi ngay phía trên Composer (`[Ảnh]/[Tệp]`, tên file đậm, `relPath` mờ); bấm chuột hoặc `Enter` chèn `@relPath ` và thêm `PromptAttachment { kind: "workspace", .. }` vào strip (không trùng `rel_path`).
  - **Strip đính kèm trên Composer (`render_composer_attachment_strip`):** hiển thị trước hàng nút/nhập liệu cho cả **Chat**, **New Session**, **Sub-session** và **Branching**:
    - Ảnh: ô thumbnail `48×48` bo góc dùng `gpui::img(local_path).object_fit(ObjectFit::Cover)` (bấm mở `ActiveModal::ImageLightbox`), góc trên phải có nút `×`.
    - File text / workspace: chip gọn hiển thị `[Tệp]` hoặc `@relPath` + dung lượng (`format_attachment_size`) + nút `×`.
    - Khi bấm `×` xóa item `kind == "upload"`: xóa ngay trên UI, cập nhật `protected_attachment_ids` và gọi `delete_draft_attachment` trên background executor nếu không còn nơi nào khác tham chiếu.
    - Khi người dùng bấm **Hủy (`handle_cancel_new_session_draft`)** ở New Session / Sub-session / Branching: xóa ngữ cảnh nháp tương ứng khỏi `draft_attachments_by_key` và gọi `delete_draft_attachment` cho các `upload` items của nháp đó.
  - **Gửi prompt, New Session, Branching & Queue:**
    - `submit_prompt`: thu thập các `PromptAttachment` hợp lệ của ngữ cảnh hiện tại; kiểm tra `can_submit_composer` (không còn item `Error`, không xung đột `workflows.attach`); resolve qua `resolve_prompt_attachments` trên background executor trước khi gọi `start_session_with_options` (New / Sub / Branch) hoặc `send_prompt_with_options` (Chat) và ghi `MessageAttachmentBinding` + `bind_attachments_to_session`.
    - **Hàng đợi (`QueuedPrompt` & vòng đời `Draft`):**
      - Vì `QueuedPrompt` chỉ sống trong bộ nhớ Desktop (mất nếu thoát app), **giữ nguyên trạng thái `AttachmentStatus::Draft`** cho các `upload` đang chờ trong hàng đợi và đồng bộ tập ID đang chờ + đang soạn vào `server_handle.set_protected_attachment_ids(...)` để vòng quét 24h không xóa nhầm. Chỉ gọi `bind_attachments_to_session` khi lượt chờ thực sự được gửi đi ACP!
      - **Chỉnh sửa (`handle_edit_queued_prompt`):** dùng `merge_queued_attachments` đưa `queued.attachments` trở lại Composer; nếu tổng số mục vượt 10 thì giữ nguyên item trong queue và báo lỗi rõ ràng. Vì upload vẫn ở `Draft`, bấm `×` sau khi Edit sẽ xóa sạch file nháp qua `delete_draft_attachment`.
      - **Xóa mục / Xóa tất cả (`handle_remove_queued_prompt`, `handle_clear_queued_prompts`):** cập nhật `protected_attachment_ids` và xóa các `upload` ID không còn được `QueuedPrompt` hay composer draft khác tham chiếu qua `delete_draft_attachment` trên background executor.
      - **Tự gửi / Gửi ngay (`dispatch_queued_prompt_to_acp`, `handle_send_queued_now`):** đánh dấu `dispatching_queued_sessions` chống gửi trùng, resolve `queued.attachments` + dựng ACP blocks trên background executor trước khi gọi `acp.send_prompt_with_options`, ghi `MessageAttachmentBinding` và `bind_attachments_to_session`. Nếu `resolve_prompt_attachments` hoặc `build_acp_prompt_blocks` lỗi vĩnh viễn (`NotFound` / `Forbidden` / `Invalid` / `TooLarge` / `Conflict`, ví dụ file workspace đã bị xóa), **không** gọi `requeue_prompt_front` (tránh lặp lỗi vô hạn), dọn draft upload mồ côi của mục đó và ghi lỗi rõ ràng vào `state.session_errors`.
      - **Queue Strip:** hiển thị badge `📎 N` cạnh mỗi mục có đính kèm.
    - Xóa phiên (`delete_session`): sau khi xóa thành công trên `state.db`, xóa thêm nháp đính kèm `session:<sid>` (và mọi `"sub:<sid>"` / `"branch:<sid>:*"` liên quan nếu không dùng nữa) trong `state.attachments` và đồng bộ `protected_attachment_ids`.
  - **Chat Stream Thumbnails & Lightbox (`render_message_bubble` & `render_streaming_turn`):**
    - Khi hiển thị `msg.attachments` và `streaming_turn.attachments`:
      - Với `att.is_image`: giải đường dẫn đĩa cục bộ theo thứ tự `state.db` → fallback read-only `hub.db` (nếu `upload`), hoặc kiểm tra containment `workspace_path` (nếu `workspace`); nếu tệp tồn tại, render thumbnail `96×96` (`gpui::img(path).object_fit(ObjectFit::Cover)`) bấm mở `ActiveModal::ImageLightbox { path, name }`; nếu tệp đã bị xóa khỏi đĩa, rơi về chip `[Ảnh] name`.
      - Với tệp thường (`!att.is_image`): render chip `[Tệp] name` (hoặc `@relPath`).
    - Modal `ActiveModal::ImageLightbox`: phủ tối toàn cửa sổ (`rgba(0x000000, 0.86)`), header hiển thị tên tệp + nút `Đóng`, khung ảnh căn giữa dùng `gpui::img(path).object_fit(ObjectFit::Contain)` giới hạn `max_w(px(1100.0)).max_h(px(760.0))`, bấm `Esc` hoặc click nền ngoài để đóng.

---

## 7. Thiết kế chi tiết `web/` (Mobile PWA)

### 7.1. Types & API Client (`web/src/types.ts`, `web/src/api.ts`)
- **`web/src/types.ts`:**
  - Bổ sung `WorkspaceFileEntry { relPath: string; name: string; mimeType?: string; sizeBytes?: number; isImage?: boolean }` và `WorkspaceFilesResponse { files: WorkspaceFileEntry[]; truncated?: boolean }`.
  - Bổ sung `attachments?: PromptAttachment[]` trên `CreateSessionInput`, `SendPromptInput`, và `ServerStreamingTurn`.
- **`web/src/api.ts`:**
  - `uploadAttachment(file: File): Promise<PromptAttachment>`: tạo `FormData`, `formData.append("file", file)`, gửi `POST /api/attachments` với `credentials: "same-origin"` (**không** đặt thủ công `Content-Type` để trình duyệt tự gắn boundary).
  - `deleteAttachment(id: string): Promise<OkResponse>`: `DELETE /api/attachments/${encodeURIComponent(id)}`.
  - `listWorkspaceFiles(params: { workspacePath?: string; sessionId?: string; q?: string; limit?: number }): Promise<WorkspaceFilesResponse>`: `GET /api/workspace-files?...`.
  - `buildAttachmentContentUrl(att: PromptAttachment, opts?: { workspacePath?: string; sessionId?: string }): string | null`:
    - `kind === "upload"` và có `id` → `/api/attachments/${encodeURIComponent(att.id)}/content`.
    - `kind === "workspace"` và `att.isImage` và có `relPath` + (`sessionId` hoặc `workspacePath`) → `/api/workspace-files/content?...`.
    - Không nhúng PIN vào query string (tận dụng cookie `agent_desk_token` HttpOnly `same-origin` sẵn có).
  - Mở rộng `ERROR_CODE_MESSAGES` với 6 mã lỗi attachment tiếng Việt: `attachment_not_found`, `attachment_bound`, `attachment_forbidden`, `attachment_too_large`, `unsupported_attachment_type`, `invalid_attachment`.

### 7.2. Pure Helpers & Unit Tests (`web/src/lib/attachments.ts`, `web/src/lib/promptMentions.ts`, `web/tests/attachments.test.ts`)
- **`web/src/lib/attachments.ts`:**
  - Hằng số `MAX_PROMPT_ATTACHMENTS = 10`, `MAX_IMAGE_ATTACHMENT_BYTES = 10 * 1024 * 1024`, `MAX_TEXT_ATTACHMENT_BYTES = 2 * 1024 * 1024`, `COMPOSER_FILE_ACCEPT`, `ComposerAttachmentItem`.
  - `validateDeviceFile(file)`: kiểm tra dung lượng, `.ds_store`, nhánh `.svg` luôn coi là text UTF-8 (≤ 2 MiB), xử lý browser quirk `.ts`/`.mts`/`.cts` nhận nhầm `video/mp2t`, chặn binary/audio/video/font/PDF/Office/TIFF/HEIC.
  - `extractClipboardFiles(clipboardData)` (không trùng lặp giữa `items` và `files`), `formatAttachmentSize(bytes)`, `getAttachmentDisplayName(file)`.
- **`web/src/lib/promptMentions.ts`:**
  - `extractActiveFileMentionQuery(text, cursorPos)` & `applyFileMentionSelection(text, query, relPath)` dùng chung cho cả Chat Composer, Branch Sheet, và New Session Sheet; hành vi ranh giới, code block, trailing dot, email khớp 100% logic Rust phía Desktop.
- **`web/tests/attachments.test.ts`:**
  - Chạy trực tiếp bằng `node --test web/tests/attachments.test.ts` (Node native TypeScript test runner giống `automations.test.ts`).

### 7.3. Components (`web/src/components/`) & CSS (`web/src/styles.css`)
- **`AttachmentStrip.tsx`:**
  - Thanh cuộn ngang gọn gàng trên mobile, chạm mở Lightbox với ảnh `ready`, badge `@` cho file workspace, spinner khi `uploading`, nút `Thử lại` + thông báo ngắn khi `error`, nút `×` xóa (vùng chạm `≥ 44×44px`).
- **`FileMentionPicker.tsx`:**
  - Popover nổi ngay phía trên ô nhập, hiển thị tên tệp + `relPath` + icon ảnh/tệp + trạng thái loading/lỗi/trống, hỗ trợ chạm chọn trên mobile và bàn phím `↑/↓/Enter/Esc`.
- **`ImageLightboxModal.tsx`:**
  - Overlay toàn màn hình nền tối, ảnh `object-fit: contain`, nút đóng `×` kích thước `44×44px`, hỗ trợ bấm nền ngoài hoặc phím `Esc`.
- **Tích hợp màn hình & rebuild `web/dist/`:**
  - `SessionDetail.tsx` (Chat Composer): nút `＋ Ảnh/Tệp` (input file ẩn `multiple accept={COMPOSER_FILE_ACCEPT}`), nút `@ File`, `onPaste` dán ảnh, kéo-thả `onDrop`, `FileMentionPicker` gắn theo con trỏ `textarea`, nút Gửi sáng khi có prompt hoặc có ≥ 1 attachment `ready` (và khóa khi còn item đang `uploading`/`error` hoặc khi đồng thời có `attachDraft` và attachment), gửi `attachments` trong `sendSessionPrompt`. Khóa chéo nút đính kèm/paste/drop khi `attachDraft !== null` và khóa nút `＋ Chain steps` khi đang có đính kèm (kèm tooltip giải thích tính năng gắn tệp workflow thuộc 2E-2) để không làm rơi đính kèm khi chạy workflow. Dọn `objectURL` preview an toàn và gọi `deleteAttachment` best-effort nếu người dùng xóa draft upload.
  - `SessionDetail.tsx` (Chat Stream): nâng cấp hiển thị `msg.attachments` và `streamingTurn.attachments` thành thumbnail ảnh bấm mở `ImageLightboxModal` + chip file đẹp mắt (fallback chip `[ảnh]` nếu tải ảnh lỗi `onError`).
  - `SessionDetail.tsx` (Branch Sheet) & `NewSessionSheet.tsx`: tích hợp chọn ảnh/tệp, dán ảnh, `@` mention picker, `AttachmentStrip`, dọn các chip `workspace` khi người dùng đổi `workspacePath` trong `NewSessionSheet`, hỗ trợ tạo phiên/rẽ nhánh khi chỉ gửi ảnh/tệp mà để trống prompt.
  - Rebuild `web/dist/` sạch bằng `npm --prefix web run typecheck && node --test web/tests/attachments.test.ts && npm --prefix web run build`.

---

## 8. Chiến lược kiểm thử & Cổng nghiệm thu

1. **`crates/core` (Unit & Integration Tests):**
   - `attachments.rs`: magic bytes 4 ảnh raster, từ chối giả đuôi PNG bằng bytes rác, `.svg` luôn đi nhánh text (`is_image == false`), chặn binary/PDF/ZIP/TIFF/HEIC/NUL/invalid UTF-8, `sanitize_attachment_filename` với `../`, backslash và Unicode > 120 chars, `save_uploaded_attachment` → `bind_attachments_to_session` → chặn `delete_draft_attachment` (409) & chặn bind chéo phiên (409), `cleanup_orphan_draft_attachments` (bỏ qua `protected_ids`, xóa bản ghi quá hạn & dọn đĩa), `rehydrate_message_attachments` (bỏ qua `is_branch_context`, khớp đúng `baseline_user_count`, khôi phục `clean_content`), `delete_session` dọn metadata & thư mục `~/.agent-desk/attachments/<id>` nhưng giữ nguyên `~/.agent-manager/`.
   - `workspace_files.rs`: chặn symlink escape ra ngoài repo, chặn `.git/`, `.env`, `.env.local`, `.key`, `id_rsa` (kể cả qua symlink), **cho phép** `.env.example`/`.env.sample`/`.env.template`, chặn thư mục hệ thống & `$HOME` / `~/.ssh`, test `git ls-files` và fallback `walk_workspace_files`, test fuzzy ranking & TTL cache, `read_workspace_image_file` từ chối `.svg`.
   - `acp/wire.rs` & `acp/manager.rs`: `build_acp_prompt_text` & `build_acp_prompt_blocks` (`text` + `image` base64 + `resource` upload + dedupe workspace ref + `strip_handoff_context`), gửi turn chỉ có ảnh (prompt rỗng) & fail-fast trước khi tạo phiên/turn nếu tệp không tồn tại.
2. **`crates/server/tests/http_ws_api.rs`:**
   - Upload multipart (`201` ảnh & text, `400` file sai định dạng/binary/UTF-8, `413` vượt giới hạn), `DELETE /api/attachments/{id}` (`200` draft vs `409` bound), `GET /api/attachments/{id}/content` (`nosniff`, SVG ép `text/plain` + `attachment`, raster `inline`, fallback đọc từ `hub.db` + `~/.agent-manager/attachments/`), `GET /api/workspace-files` & `/content` (tìm fuzzy, chặn `..`/secret/SVG), `POST /api/sessions` (tạo mới & rẽ nhánh có đính kèm), `POST /api/sessions/{id}/prompt` (kèm prompt rỗng chỉ có ảnh), kiểm tra `GET /api/sessions/{id}/messages` trả lại `attachments` đã rehydrate, và `DELETE /api/sessions/{id}` dọn tệp đính kèm của phiên.
3. **`crates/app`:**
   - Unit test thuần cho `attachment_state.rs` (tách biệt 4 khóa `"new"` / `"sub:<parent>"` / `"branch:<sid>:<step>"` / `"session:<sid>"`, lọc chip `workspace` khi đổi `workspace_path` ở `"new"`, `merge_queued_attachments` và giới hạn 10 mục khi Edit, dedupe, `can_submit_composer` gồm chặn kết hợp `has_workflow_attach` + attachments, `extract_active_at_mention_query` với tiếng Việt NFC, email, code block, trailing dot, `apply_at_mention_selection`), test queue cleanup/error-non-requeue cho `QueuedPrompt`, và `composer.rs` (`cursor_offset`, `replace_byte_range`, popup key capture `Up`/`Down`/`Enter`/`Esc` không làm mất IME hoặc submit nhầm).
4. **`web/`:**
   - `web/tests/attachments.test.ts` (chạy bằng `node --test`) + `npm --prefix web run typecheck && npm --prefix web run build`.
5. **Cổng bắt buộc `AGENTS.md` (0 error, 0 warning):**
   ```bash
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace
   cargo build --bin agent-desk
   ```

---

## 9. Phần để ngỏ cho người triển khai & Các quyết định mặc định

### Các quyết định mặc định đã chốt trong thiết kế (Calls Made)
1. **Không thêm dependency bên thứ ba:** dùng `base64 = "0.22"` và `rand = "0.8"` đã có sẵn trong `Cargo.lock`; tự cài parser `multipart/form-data` chuẩn RFC 7578 trong `crates/server/src/attachments.rs`.
2. **Định vị lưu trữ an toàn cho tệp đính kèm:** toàn bộ tệp upload mới và bảng bindings lưu riêng ở `~/.agent-desk/attachments/` và `~/.agent-desk/state.db`, chỉ fallback đọc read-only sang `~/.agent-manager/hub.db` + `~/.agent-manager/attachments/` để hiển thị các phiên cũ.
3. **Định dạng ảnh dán từ clipboard macOS (`Cmd+V`):** hỗ trợ trực tiếp 4 định dạng raster GPUI cung cấp (`Png`, `Jpeg`, `Webp`, `Gif`); nếu clipboard chỉ có định dạng khác (như TIFF) sẽ báo thông báo lỗi dễ hiểu thay vì kéo thêm thư viện chuyển đổi ảnh.
4. **Vòng đời bản nháp upload & hàng đợi:** xóa ngay tệp nháp trên đĩa & `state.db` khi người dùng bấm `×` gỡ chip chưa gửi hoặc bấm **Hủy** trên New/Sub/Branch draft, kết hợp quét nền xóa draft mồ côi quá `24 giờ` (cả lúc khởi động và định kỳ mỗi `6 giờ`). Các `upload` trong `QueuedPrompt` giữ trạng thái `Draft` (được bảo vệ qua `protected_attachment_ids` khỏi vòng quét 24h) cho tới khi thực sự gửi đi ACP, nhờ vậy **Edit**, **Remove**, và **Clear All** trên hàng đợi đều khôi phục hoặc dọn tệp sạch sẽ mà không vướng lỗi `409 attachment_bound` hay rò rỉ tệp khi đóng app.
5. **Khóa chéo Composer Attachments & `WorkflowAttachBar` ở 2E-1:** không cho dùng đồng thời trong lúc phần đính kèm cho Workflow tách sang **2E-2** (vô hiệu hóa nút còn lại + chặn submit nếu đồng thời tồn tại cả hai) nhằm tránh âm thầm làm rơi tệp/ảnh của người dùng khi chạy chuỗi bước.
6. **Phân tách khóa nháp Desktop (`"new"`, `"sub:<parent_id>"`, `"branch:<sid>:<step>"`, `"session:<sid>"`):** tách riêng nháp phiên con với phiên mới độc lập và tự lọc chip `workspace` khi mở `"new"` sang workspace khác, đồng bộ với `NewSessionSheet` trên Mobile PWA.
7. **Hiển thị ảnh an toàn trên cả 2 giao diện:** Desktop GPUI đọc trực tiếp đường dẫn cục bộ đã qua xác minh containment bằng `gpui::img(PathBuf)`, còn Mobile PWA tải qua `/api/attachments/{id}/content` và `/api/workspace-files/content` sử dụng cookie xác thực hiện tại (không gắn PIN trên URL).

### Phần để ngỏ cho người triển khai (Left to the Builder)
- Màu sắc, padding chi tiết và icon text của `AttachmentStrip`, `FileMentionPicker`, và `ImageLightbox` trên Desktop GPUI (`view.rs`) & Mobile PWA (`styles.css`) miễn đồng bộ với hệ màu tối `#09090b` / `#18181b` / `#27272a` / `#3b82f6` hiện tại của `agent-desk`.
- Cách tổ chức helper nội bộ phân tách trong `crates/core/src/attachments.rs` và `crates/server/src/routes.rs` miễn giữ đúng chữ ký công khai, giới hạn khóa (`Mutex` / transaction SQLite) và không lặp logic.
