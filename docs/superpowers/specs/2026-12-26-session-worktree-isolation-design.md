# Session Worktree Isolation (MVP) — Design Spec

- **Ngày:** 2026-12-26
- **Trạng thái:** Draft (chờ duyệt)
- **Phạm vi:** Phương án B — MVP (tách worktree tùy chọn khi tạo session + gợi ý thông minh + badge hiển thị)

---

## 1. Mục tiêu & Lý do

Hiện tại khi tạo một session thường trong Agent Desk (từ desktop GPUI hoặc PWA qua `POST /api/sessions`), mọi session trên cùng một project đều thao tác trực tiếp lên cùng `workspace_path`. Khi làm nhiều việc song song hoặc việc phức tạp, các session dễ ghi đè file hoặc làm hỏng working tree của nhau.

Trong khi đó, `crates/core/src/worktree.rs` đã có sẵn bộ helper quản lý git worktree (`current_branch_and_dirty`, `ensure_feature_branch`, `sanitize_segment`, `remove_worktree_and_branch`, ...), nhưng hiện mới chỉ phục vụ Feature / Workflow DAG engine.

**Nguyên tắc cốt lõi (theo yêu cầu người dùng):**
- **Tùy thuộc công việc:** việc nhỏ/nhanh tiếp tục chạy trực tiếp trên `workspace_path` như hiện tại để tránh tốn ổ cứng, build lại từ đầu hay phải merge thủ công.
- **Chủ động chọn + gợi ý thông minh:** người dùng luôn là người quyết định bật/tắt tách worktree (không để AI tự ý tách ngầm), nhưng ứng dụng sẽ gợi ý khi phát hiện tín hiệu khách quan (đã có session khác đang chạy cùng workspace hoặc working tree hiện tại đang dirty).

---

## 2. Goals, Non-goals & Anti-goals

### Goals
1. Cho phép chọn chế độ **Tách worktree** (`isolateWorktree: true`) khi tạo session mới trên Desktop và API `POST /api/sessions`.
2. Tự động tạo branch riêng và git worktree cô lập trong `<repo_root>/.worktrees/ad-session-<id>` khi bật tùy chọn này, tái sử dụng `crates/core/src/worktree.rs`.
3. Lưu metadata worktree của session (`repo_root`, `worktree_path`, `worktree_branch`, `base_branch`) vào `state.db` thông qua `BUCKET_SESSION_WORKTREE` theo đúng mẫu hiện có của `crates/core/src/metadata.rs`.
4. Giữ `project_name` trỏ về project gốc để session vẫn hiển thị đúng nhóm trong sidebar, kèm **badge tên branch** ở session item/header để người dùng biết rõ session nào đang chạy trên branch nào.
5. Cung cấp **gợi ý thông minh** ở form tạo session khi cùng `workspace_path` đã có session khác đang hoạt động hoặc repo đang dirty.

### Non-goals (chuyển sang chặng sau nếu cần)
- **Không** xây UI merge / rebase / resolve conflict trong app ở vòng MVP này (người dùng merge/PR và dọn bằng Git CLI hoặc GitForge hiện có).
- **Không** tự động dọn/xóa worktree hoặc branch khi kết thúc hoặc xóa session (tránh mất code chưa commit/chưa merge).
- **Không** chia sẻ/cấu hình tự động `CARGO_TARGET_DIR`, copy `.env`, hay cấp phát port riêng trong MVP.
- **Không** thay đổi cơ chế worktree hiện có của Feature / Workflow DAG engine.

### Anti-goals
- Không bao giờ âm thầm tạo worktree khi người dùng không bật tùy chọn.
- Không phá vỡ luồng tạo session trực tiếp (Direct mode) hiện tại — mặc định vẫn là `false`.
- Không tạo worktree nếu thư mục không phải git repo hoặc segment/branch không hợp lệ (fail nhanh với lỗi rõ ràng thay vì fallback ngầm).

---

## 3. Ràng buộc kiến trúc

- Tuân thủ ranh giới dependency trong `AGENTS.md`:
  - `crates/core`: logic tạo worktree cho session, model `SessionWorktreeInfo`, lưu/đọc KV bucket `session_worktree` trong `state.db`. Không phụ thuộc `gpui` hay `axum`.
  - `crates/server`: mở rộng `CreateSessionRequest` và handler `create_session`, expose thông tin worktree trong `Session` JSON, thêm endpoint nhẹ kiểm tra trạng thái gợi ý (nếu cần).
  - `crates/app`: toggle **Tách worktree** + banner gợi ý nhẹ trong composer tạo session mới + badge hiển thị `worktree_branch` ở session item/header.
- Không dùng migration schema SQL mới — tái sử dụng bảng `kv_records` trong `state.db` như `BUCKET_SESSION_BRANCH` và `BUCKET_SESSION_PARENT`.
- Tách logic state thuần ra struct state (`crates/app/src/*_state.rs`) để unit test không cần GPU.

---

## 4. Các phương án đã cân nhắc

| Phương án | Mô tả | Đánh đổi |
|-----------|-------|----------|
| **A — Trọn vòng đời** | Tách worktree khi tạo + UI merge về branch gốc + dọn worktree trong app | Trọn vẹn nhưng chạm rộng vào cả 3 crate và phải xử lý UI conflict merge ngay vòng đầu |
| **B — MVP (đã chọn)** | Tách worktree tùy chọn khi tạo + gợi ý thông minh + badge hiển thị; merge/dọn bằng Git CLI hoặc GitForge | Gọn, đúng nhịp "đi chậm, chắc", giải quyết ngay vấn đề không đè code; thiếu nút merge tự động trong app |
| **C — Chỉ cập nhật `AGENTS.md`** | Không sửa code app, chỉ thêm quy tắc để AI tự nhắc tạo branch/worktree | Làm nhanh nhưng phụ thuộc kỷ luật từng lần chat, UI app không biết session đang ở branch nào |

**Lựa chọn:** **Phương án B (MVP)** — giải quyết dứt điểm tình trạng trùng file/conflict khi làm song song mà vẫn giữ phạm vi thay đổi nhỏ, an toàn, dễ nâng cấp lên A sau này.

---

## 5. Thiết kế chi tiết (MVP)

### 5.1. Data Model & Persistence (`crates/core`)

Thêm struct tùy chọn vào `crates/core/src/models.rs`:

```rust
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionWorktreeInfo {
    pub repo_root: String,
    pub worktree_path: String,
    pub worktree_branch: String,
    pub base_branch: String,
}
```

Gắn field tùy chọn vào `Session`:

```rust
#[serde(default, skip_serializing_if = "Option::is_none")]
pub worktree: Option<SessionWorktreeInfo>,
```

Trong `crates/core/src/metadata.rs`:
- Thêm `const BUCKET_SESSION_WORKTREE: &str = "session_worktree";`
- Thêm helper đọc/ghi/xóa `SessionWorktreeInfo` theo `session_id` trong `state.db`.
- Khi merge snapshot (`read_hub_data` / overlay session), điền `session.worktree` từ bucket này.

*(Đề xuất kỹ thuật của tôi)*: Dùng một struct `SessionWorktreeInfo` lồng thay vì 4 field phẳng trên `Session` để dễ serialize/skip khi session chạy Direct mode (`None`), không làm phình JSON của session thường.

### 5.2. Worktree Helper (`crates/core/src/worktree.rs`)

Tái sử dụng `sanitize_segment`, `current_branch_and_dirty`, `validate_branch_name`, `branch_exists`, `run_git_checked`:

Thêm hàm chuyên biệt cho session thường:
- `prepare_session_worktree(repo_root: &Path, session_key: &str, branch_name: Option<&str>) -> Result<(WorktreeHandle, String), CoreError>`
  - Trả về `(handle, base_branch)`.
  - `base_branch` lấy từ `current_branch_and_dirty(repo_root)` (nếu đang ở detached `HEAD`, trả lỗi rõ ràng hoặc dùng commit SHA — *đề xuất của tôi: lấy branch hiện tại, nếu `HEAD` thì trả lỗi yêu cầu checkout một branch trước*).
  - Tên branch mặc định nếu không truyền: `ad/session-<short_key>` (đảm bảo duy nhất, không trùng tên branch có sẵn).
  - Đường dẫn worktree: `<repo_root>/.worktrees/ad-session-<sanitized_key>`.
  - Tạo branch từ `HEAD` của `repo_root` mà **không** chuyển branch đang checkout ở `repo_root`.

### 5.3. Server API (`crates/server`)

Mở rộng `CreateSessionRequest` trong `crates/server/src/routes.rs`:

```rust
#[serde(default)]
isolate_worktree: bool,
#[serde(default)]
worktree_branch: Option<String>, // tùy chọn, nếu bỏ trống server tự sinh ad/session-<key>
```

Khi `isolate_worktree == true`:
1. Kiểm tra `workspace_path` là git repo hợp lệ; nếu không, trả HTTP `400` với error code `git_worktree_unavailable` (không fallback ngầm về Direct).
2. Gọi `prepare_session_worktree(&repo_root, &session_key, body.worktree_branch.as_deref())`.
3. Khởi chạy agent với `workspace_path` là `handle.path` (thư mục worktree mới).
4. Sau khi có `session_id` thật từ runner, lưu `SessionWorktreeInfo` vào `state.db` (`BUCKET_SESSION_WORKTREE`) và giữ nguyên `project_name` gốc (`session_project` override nếu cần để sidebar gom đúng project).
5. Nếu bước khởi chạy session sau khi đã tạo worktree thất bại: gọi cleanup remove worktree/branch vừa tạo để không để lại thư mục rác mồ côi.

### 5.4. Gợi ý thông minh (Smart Nudge)

Không gọi AI để đoán độ phức tạp. Thay vào đó, tính toán nhanh dựa trên tín hiệu khách quan cho `workspace_path` đang chọn:
- **Trùng session đang chạy:** Có ít nhất 1 session khác trên cùng `repo_root`/`workspace_path` đang ở trạng thái chạy/hoạt động (`Running` / `Thinking` / `Waiting`...).
- **Working tree dirty:** `current_branch_and_dirty(repo_root)` trả về `dirty == true`.

*(Đề xuất kỹ thuật của tôi)*: Ở desktop app (`crates/app`), tính trực tiếp tín hiệu trùng session từ `state.sessions` (không cần gọi API); tín hiệu `dirty` lấy bằng helper `current_branch_and_dirty` khi đổi project hoặc mở composer tạo session mới. Nếu có ít nhất 1 tín hiệu, hiện 1 dòng gợi ý gọn kèm nút bật nhanh **Tách worktree** — **không tự ý bật toggle**.

### 5.5. Giao diện Desktop (`crates/app`)

1. **Composer tạo session mới:**
   - Thêm toggle nhỏ **Tách worktree** (mặc định tắt — Direct mode).
   - Khi bật: hiển thị mô tả ngắn rằng session sẽ chạy trên branch mới trong `.worktrees/ad-session-...` (có thể cho sửa tên branch tùy chọn hoặc để trống tự sinh).
   - Khi có gợi ý thông minh mà toggle đang tắt: hiện banner/chip gợi ý 1 dòng (ví dụ: *"Đang có session khác chạy trên project này — nên tách worktree"* kèm nút bật).
2. **Sidebar / Session Header:**
   - Nếu `session.worktree` là `Some(info)`, hiển thị badge nhỏ icon git branch + tên `info.worktree_branch` (tooltip hoặc subtext hiện `base_branch` và `worktree_path`).
   - Session Direct mode (`None`) giữ nguyên giao diện như hiện tại.

### 5.6. Kiểm thử (TDD)

- **Core:**
  - Unit test `prepare_session_worktree` trên git temp repo: tạo đúng branch + thư mục `.worktrees/ad-session-...`, không đổi branch của `repo_root`, từ chối path không phải git repo, từ chối segment/branch không hợp lệ.
  - Unit test lưu/đọc/xóa `SessionWorktreeInfo` trong `state.db` (`BUCKET_SESSION_WORKTREE`) và serialize/deserialize `Session` (backward-compatible khi thiếu field).
- **Server:**
  - Test `POST /api/sessions` với `isolateWorktree: false` giữ hành vi cũ.
  - Test `POST /api/sessions` với `isolateWorktree: true` trên non-git repo trả lỗi rõ ràng `git_worktree_unavailable`.
  - Test rollback xóa worktree khi launch session thất bại.
- **App:**
  - Unit test state thuần cho điều kiện gợi ý thông minh (không trùng + clean → không gợi ý; có session active cùng workspace → gợi ý; git dirty → gợi ý).
  - Unit test toggle state và request payload.

---

## 6. Những điểm để builder tự quyết trong phạm vi nhỏ

- Vị trí đặt chính xác toggle **Tách worktree** trong layout composer (giữ gọn, đồng bộ với style `ui_kit.rs` hiện có).
- Cách rút gọn `session_key` (ví dụ 8 ký tự hex ngẫu nhiên hoặc timestamp ngắn) đảm bảo pass `sanitize_segment` và không đụng tên.
- Có làm thêm UI toggle cho PWA (`web/`) trong cùng đợt hay tách thành PR kế tiếp sau khi desktop chạy ổn (*đề xuất: ưu tiên `core` + `server` + `app` desktop trước, rồi mới tới `web/` nếu bạn dùng PWA nhiều*).
