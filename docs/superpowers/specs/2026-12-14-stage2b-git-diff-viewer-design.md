# Thiết kế Nhịp 2B — Git Diff Viewer (`Chat | Diff`)

- **Ngày:** 2026-12-14
- **Repo đích:** `agent-desk-with-rust`
- **Dự án tham chiếu:** `../agent-manager/internal/node/gitdiff.go`, `../agent-manager/internal/node/antigravity/touched.go`, `../agent-manager/web/src/components/chat/{ChatModeBar,DiffPanel,DiffFileCard}.tsx`
- **Phạm vi:** Nhịp **2B** trong 4 nhịp của Chặng 2 (`2A Antigravity ACP + Composer` ✓ → **`2B Git Diff`** → `2C Đa Agent + Queue + Model/Skill` → `2D Hooks + Question Wizard + Auto-Approve`).

---

## 1. Mục tiêu & Lý do (Intent & Why)

Sau Nhịp 2A, người dùng đã chat, nhận stream realtime và duyệt lệnh trực tiếp với Antigravity trong `agent-desk`. Tuy nhiên để đánh giá chất lượng code mà agent vừa sửa mà không phải chuyển sang Terminal hay IDE khác, người dùng cần **xem Git Diff ngay trong Cột 3** song song với khung Chat:
- Chuyển nhanh giữa **`Chat`** và **`Diff (N)`** ngay trên header Cột 3, vẫn giữ thanh **Composer** ở đáy để vừa soi diff vừa nhắn agent chỉnh tiếp.
- Mở rộng từng tệp (lazy-load patch trên background thread) để xem unified diff đầy đủ số dòng cũ/mới, màu `+`/`-`, hỗ trợ tệp mới (`Untracked`), đổi tên (`Renamed`), xóa (`Deleted`), phát hiện tệp nhị phân (`Binary`), và cắt ngưỡng an toàn cho tệp lớn.
- Tự trích các tệp mà phiên vừa chỉnh sửa để xếp lên đầu, hỗ trợ bộ lọc **`Phiên này (k)` | `Toàn repo (n)`**, và tự động fallback sang diff **Committed** của phiên khi working tree đã được commit sạch.

---

## 2. Goals, Non-Goals & Anti-Goals

### Goals
- **`crates/core/src/gitdiff.rs` — Lõi Git Diff chỉ đọc (`std`-only, 0 dependency ngoài mới):**
  - Chạy lệnh `git -c core.quotepath=false ...` qua `std::process::Command` với timeout mặc định **5 giây** (chủ động kill process con nếu quá hạn, không để treo).
  - Bảo vệ đường dẫn an toàn: chuẩn hóa `repo_root` (`git rev-parse --show-toplevel`), kiểm tra `validate_repo_file_path` chặn path traversal (`..`, đường dẫn tuyệt đối, byte NUL) và symlink thoát ra ngoài `repo_root`; hỗ trợ tham số tùy chọn `allowed_roots: Option<&[PathBuf]>` sẵn sàng cho HTTP server ở Chặng 3.
  - Trích danh sách tệp phiên đã chỉnh sửa (`TaskDiffScope { paths, first_edit_ms, last_step_ms }`) khớp `touched.go`:
    - `extract_touched_files_from_transcript(transcript_path)` đọc toàn bộ `tool_calls` trên mọi step của `transcript.jsonl` + khôi phục `truncated_fields` từ `transcript_full.jsonl` (để không bỏ sót khi 1 step gọi nhiều `edit_file`/`write_file` song song).
    - `extract_touched_files_from_messages(msgs)` đọc từ `ChatMessage` (`tool_name`, `tool_args`, `created_at_ms`) cho các agent khác hoặc fallback khi không có transcript.
    - Nhận diện đủ 13 tool sửa file của Go (`edit_file`, `write_file`, `replace_file_content`, `multi_replace_file_content`, `write_to_file`, `write`, `create`, `edit`, `patch`, `apply_patch`, `multiedit`, `file_change`, `editor`) và đủ các khóa đường dẫn (`Path`, `TargetFile`, `path`, `file_path`, `filePath`, `file`, `target_file`, `filename`, `file_name`, `old_path`, `new_path`, `oldPath`, `newPath`, `changes[].path/movePath`, `paths`/`files`, `content`, `grantRoot`).
  - `compute_workspace_diff_summary(...) -> Result<SessionDiffSummary, CoreError>`:
    - Xử lý thư mục không phải Git repo (`is_git_repo = false`), repo chưa có commit nào (`unborn HEAD` dùng `git diff --cached`), working tree thường (`git status --porcelain=v1 -z -uall` + `git diff --numstat -z -M HEAD`), và tệp `Untracked` (đếm dòng + sniff 8 KiB phát hiện NUL byte binary).
    - Gắn cờ `touched_by_task` cho mọi tệp khớp `TaskDiffScope`, xếp tệp của phiên lên trước rồi theo thứ tự alphabet `path`, bật `has_task_filter = true` nếu có ít nhất 1 tệp khớp.
    - **Committed fallback:** nếu working tree không có thay đổi nào khớp `TaskDiffScope` (hoặc working tree sạch) nhưng `scope.paths` không rỗng và repo đã có `HEAD`, dò dải commit `(base_ref, end_ref)` bằng `git log -n 200 --format=%H%x00%ct HEAD -- <paths>` lọc theo cửa sổ `[first_edit - 2s, last_step + 120s]` (fallback sang `>= first_edit - 2s` nếu người dùng commit thủ công sau khi phiên xong, và dùng empty tree `4b825dc642cb6eb9a060e54bf8d69288fbee4904` cho root commit), trả về `source = DiffSource::Committed` kèm `committed_range = Some(DiffCommitRange { base_ref, end_ref })`.
    - Giới hạn an toàn: `MAX_DIFF_SUMMARY_FILES = 500` (gắn `truncated = true` nếu vượt).
  - `compute_workspace_file_diff(...) -> Result<SessionFileDiff, CoreError>`:
    - Lazy-load unified diff cho 1 `rel_path` (hỗ trợ cả chế độ `WorkingTree` lẫn `Committed(base_ref, end_ref)`).
    - Với tệp `Untracked` (hoặc `Added` trên unborn HEAD), tự tổng hợp 1 hunk `@@ -0,0 +1,N @@` với các dòng `Add`, kiểm tra binary 8 KiB.
    - Với tệp tracked / renamed, chạy `git diff --no-ext-diff --no-color -M ... -- [old_path] path`, parse stream thành `Vec<DiffHunk>` + `Vec<DiffLine>` (`Context`/`Add`/`Del`, số dòng `old_line`/`new_line`), dừng và cắt tiến trình `git` ngay khi đạt ngưỡng `MAX_DIFF_FILE_BYTES = 200 KiB` hoặc `MAX_DIFF_FILE_LINES = 1500` hoặc gặp `Binary files` / `GIT binary patch`.
- **`crates/app` — State & Giao diện GPUI (`Chat | Diff`):**
  - Mở rộng `WorkspaceState` (`crates/app/src/state.rs`) bằng trạng thái thuần Rust (unit-tested không cần GPU):
    - `ChatViewMode` (`Chat`, `Diff`), `DiffFilter` (`Task`, `All`), `SessionDiffState` lưu per-session (cache `summary`, `loading`, `error`, `filter`, `expanded_files`, `file_loading`, `file_patches`, `file_errors`, `request_generation` để loại bỏ kết quả async cũ khi người dùng chuyển phiên nhanh!).
    - Helper phẳng hóa `DiffRow` (`SummaryBar`, `InlineError`, `TruncatedSummary`, `FilterBar`, `EmptyState`, `FileHeader`, `FileStatus`, `HunkHeader`, `DiffLine`, `FileTruncated`) cho `gpui::list` ảo hóa (gắn `.min_w(px(0.0))` để dòng code dài không làm vỡ layout cột) — đảm bảo cuộn 120Hz mượt ngay cả khi mở tệp dài 1500 dòng!
  - Mở rộng `AgentDeskView` (`crates/app/src/view.rs`):
    - Header Cột 3 thêm cụm chuyển chế độ **`Chat | Diff`** (hiển thị badge số tệp thay đổi nếu đã nạp summary cho phiên đang mở) và nút **`Làm mới`** khi ở chế độ `Diff` (chế độ nháp `+ Mới` ẩn cụm `Chat | Diff`).
    - Khi người dùng chuyển sang `Diff` (hoặc bấm `Làm mới` trong `Diff`, hoặc nhận `TurnCompleted` khi đang đứng ở tab `Diff`), chạy `compute_workspace_diff_summary` trên `cx.background_executor().spawn(...)` (tuyệt đối không block UI thread!).
    - Khi bấm mở 1 `DiffFileCard`, bật trạng thái mở + nạp `compute_workspace_file_diff` trên background thread (bỏ qua nếu đã có trong cache `file_patches` hoặc `file.is_binary`), cập nhật `diff_list` mượt bằng `sync_diff_list`.
    - Hiển thị đầy đủ các trạng thái: đang tải, lỗi (kèm nút **`Thử lại`**), không phải Git repo, chưa có thay đổi, chip nhánh + chip `Committed` + thống kê `+add -del`, chip lọc **`Phiên này (k)` | `Toàn repo (n)`**, và bảng diff monospace với 4 cột (`old`, `new`, dấu `+`/`-`/` `, nội dung).
    - Giữ thanh **Composer** (và **Permission Card** nếu có) ở đáy Cột 3 khi xem `Diff`.

### Non-Goals (Nhịp 2B)
- Không sửa/ghi vào repo Git (không stage/unstage, không revert/discard, không commit/checkout — toàn bộ Git Diff là **chỉ đọc 100%**).
- Chưa có nút "Open in Editor" (VS Code/Cursor) hay "Files / Markdown Review" tab (để sau để giữ 2B gọn).
- Chưa có side-by-side split diff hay syntax highlighting theo ngôn ngữ (dùng unified diff monospace màu nền/chữ `+`/`-` giống `DiffFileCard.tsx` bản Go).
- Chưa hỗ trợ subagent transcript path lookup nâng cao ngoài transcript chính của phiên & `ChatMessage` (để sau khi triển khai Sub-conversations ở Chặng 4).

### Anti-Goals
- **Không thêm dependency ngoài mới** (không `git2`, không `similar`, không `tokio` — dùng `git` CLI qua `std::process::Command` đã cài sẵn trên macOS).
- **Không chạy `git` trên GPUI UI thread:** mọi lệnh `git` (summary & từng file diff) phải chạy trên `cx.background_executor()` kèm `generation` / `session_id` check để tránh ghi đè trạng thái khi người dùng đổi phiên.
- **Không dùng `overflow_y_scroll()` render hàng nghìn dòng diff một lúc:** phẳng hóa thành `Vec<DiffRow>` và render bằng `gpui::list` ảo hóa để giữ độ mượt cuộn như Inbox và Chat.

---

## 3. Ràng buộc kỹ thuật & Dependencies

- **0 dependency ngoài mới:** giữ nguyên `Cargo.toml` và `Cargo.lock`.
- **Chiều phụ thuộc `AGENTS.md`:** `crates/core/src/gitdiff.rs` không phụ thuộc `gpui`; `crates/server` giữ nguyên; `~/.agent-manager/hub.db` tiếp tục read-only 100%.
- **An toàn & Không panic:** không `unwrap()`/`expect()` trong code sản phẩm; cắt chuỗi an toàn theo biên ký tự UTF-8; xử lý mọi tiến trình `git` bị timeout bằng `child.kill()` + `child.wait()`.
- **Kiểm thử thật bằng temp Git repo:** unit test của `crates/core/src/gitdiff.rs` tạo repo Git tạm trong `std::env::temp_dir()` để kiểm thử thật mọi trạng thái (`modified`, `added`, `deleted`, `renamed`, `untracked`, `binary`, `unborn HEAD`, Unicode filename, symlink escape, truncation, và committed fallback).
- **4 cổng `AGENTS.md`:** `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk` đều 0 error, 0 warning.

---

## 4. Các hướng tiếp cận đã cân nhắc (Approaches)

| Hướng tiếp cận | Mô tả | Đánh đổi |
| :--- | :--- | :--- |
| **Cách 1 — Đầy đủ gần sát bản Go (Đã chọn)** | `git status` + `git diff` + lazy-load patch từng file + trích file phiên đã sửa (`Phiên này` \| `Toàn repo`) + fallback `Committed` + giữ Composer ở đáy. | Đáp ứng trọn vẹn nhu cầu review code thật cho cả phiên đang sửa lẫn phiên đã commit; code gọn trong ~1 module `core/src/gitdiff.rs` + mở rộng `state.rs`/`view.rs`. |
| **Cách 2 — Working-tree Diff tối giản** | Chỉ hiện thay đổi chưa commit (`git status` + `git diff HEAD`), không lọc theo phiên và không fallback `Committed`. | Nhỏ hơn ~35–40% nhưng với phiên Antigravity đã commit xong thì tab Diff trống trơn. |

**Lựa chọn của bạn:** **Cách 1**.

---

## 5. Thiết kế chi tiết

### 5.1. `crates/core/src/gitdiff.rs`

1. **Hằng số & Lỗi:**
   - `MAX_DIFF_SUMMARY_FILES = 500`, `MAX_DIFF_FILE_BYTES = 200 * 1024`, `MAX_DIFF_FILE_LINES = 1500`, `BINARY_SNIFF_BYTES = 8192`, `GIT_COMMAND_TIMEOUT = Duration::from_secs(5)`, `GIT_EMPTY_TREE_HASH = "4b825dc642cb6eb9a060e54bf8d69288fbee4904"`.
   - Thêm variant `CoreError::Git(String)` vào `crates/core/src/models.rs` (hoặc tái dùng thông điệp rõ ràng — thêm `CoreError::Git(String)` nhất quán với `CoreError::Sqlite` và `CoreError::Acp`!).
   - Helper `run_git_with_timeout(dir: &Path, args: &[&str], timeout: Duration) -> Result<Vec<u8>, CoreError>` cho các lệnh nhẹ (`rev-parse`, `status`, `numstat`, `log`, `name-status`): spawn `git -c core.quotepath=false ...`, đọc stdout/stderr trên 2 reader thread nhỏ (tránh pipe buffer deadlock), poll `child.try_wait()` đến khi xong hoặc hết `timeout` thì `child.kill()` + `child.wait()` và trả lỗi timeout.
   - Helper streaming `run_and_parse_unified_diff(dir: &Path, args: &[&str], timeout: Duration) -> Result<ParsedUnifiedDiff, CoreError>` dùng riêng cho `git diff` nội dung tệp: spawn với `Stdio::piped()`, gắn watchdog timeout 5s, truyền `stdout` thẳng vào `parse_unified_diff_stream`, và ngay khi chạm ngưỡng `200 KiB` / `1500` dòng hoặc phát hiện `Binary` thì dừng đọc, đóng stdout và gọi `child.kill()` + `child.wait()` lập tức (không đệm toàn bộ patch lớn vào RAM).
2. **Kiểm tra đường dẫn & Repo Root:**
   - `resolve_git_repo_root(workspace_path: &Path, allowed_roots: Option<&[PathBuf]>) -> Result<Option<PathBuf>, CoreError>`
   - `validate_repo_file_path(repo_root: &Path, rel_path: &str) -> Result<(String, PathBuf), CoreError>` (chuẩn hóa slash, cấm `..`, cấm đường dẫn tuyệt đối & NUL byte, kiểm tra symlink đích hoặc thư mục tổ tiên gần nhất còn tồn tại phải nằm trong `repo_root`).
3. **Trích `TaskDiffScope` (`touched.go` parity):**
   - `extract_touched_files_from_transcript(transcript_path: &Path) -> TaskDiffScope` (đọc `transcript.jsonl` + khôi phục các `step_index` có `"tool_calls"` trong `truncated_fields` hoặc parse lỗi từ `transcript_full.jsonl`).
   - `extract_touched_files_from_messages(msgs: &[ChatMessage]) -> TaskDiffScope`.
   - `collect_session_diff_scope(paths: &WorkspacePaths, session: &Session, cached_messages: Option<&[ChatMessage]>) -> TaskDiffScope`: với phiên `Antigravity` ưu tiên `transcript.jsonl` (của `session.id`), rồi gộp thêm từ `cached_messages` (hoặc `load_session_messages` nếu cần) khi rỗng hoặc `session.is_multi_agent`.
4. **Tính Summary & File Diff:**
   - `parse_git_status_z(raw: &[u8]) -> Vec<GitStatusEntry>` (khớp `parseGitStatusZ`, xử lý `??`, `R`, `C`, `A`, `D`, `M`, trùng đường dẫn khi vừa xóa vừa tạo lại).
   - `parse_numstat_z(raw: &[u8]) -> HashMap<String, GitNumstat>` (khớp `parseNumstatZ`, hỗ trợ rename NUL-delimited 3 token và `-`/`-` binary).
   - `parse_name_status_z(raw: &[u8]) -> Vec<GitStatusEntry>` (cho committed range).
   - `parse_unified_diff_stream<R: Read>(reader: R) -> ParsedUnifiedDiff` (parse `@@ -old +new @@`, `+`/`-`/` `, bỏ qua `\ No newline at end of file`, nhận diện `Binary files ` / `GIT binary patch`, cắt ở `200 KiB` / `1500` dòng và không bao giờ trả hunk rỗng ở cuối).
   - `compute_workspace_diff_summary(session_id: &str, workspace_path: &Path, allowed_roots: Option<&[PathBuf]>, scope: &TaskDiffScope) -> Result<SessionDiffSummary, CoreError>`:
     - Nếu working tree có tệp thay đổi:
       - Nếu có tệp khớp `scope` → đánh dấu `touched_by_task = true`, `has_task_filter = true`, trả về `source = WorkingTree`.
       - Nếu không có tệp nào khớp `scope` nhưng `scope.paths` không rỗng → vẫn trả về `WorkingTree` nếu working tree có thay đổi **KHÁC** của repo (để người dùng thấy ngay thay đổi hiện tại trong repo) **hay** ưu tiên `Committed`?
       - **Chi tiết thiết kế rõ ràng:**
         - Nếu working tree **có ít nhất 1 tệp thay đổi**: luôn trả `WorkingTree` (với `touched_by_task` cho các tệp khớp; nếu có khớp thì `has_task_filter = true` và mặc định lọc `Phiên này`, còn nếu không có tệp nào khớp thì hiện toàn bộ thay đổi working tree).
         - Nếu working tree **hoàn toàn sạch** (`entries.is_empty()`) và `scope.paths` không rỗng và repo có `HEAD`: tự động fallback sang `compute_committed_task_summary(...)` (`source = Committed`, `committed_range = Some(...)`).
         - *(Lý do: giữ trải nghiệm trực quan — nếu repo đang có thay đổi chưa commit, tab Diff luôn phản ánh đúng thực tế working tree; nếu mọi thay đổi đã commit sạch, tab Diff tự động hiện commit của phiên thay vì màn hình trống!)*
   - `compute_workspace_file_diff(workspace_path: &Path, allowed_roots: Option<&[PathBuf]>, rel_path: &str, old_path: Option<&str>, committed_range: Option<&DiffCommitRange>) -> Result<SessionFileDiff, CoreError>`:
     - Luôn kiểm tra an toàn cả `rel_path` và `old_path` (nếu có) qua `validate_repo_file_path` để chặn traversal / symlink escape.
     - Khi `committed_range` là `Some(range)`: xác định `status` chính xác qua `git diff --name-status -z -M <base_ref> <end_ref> -- [old_path] <clean_rel>`, rồi gọi `run_and_parse_unified_diff` với `git diff --no-ext-diff --no-color -M <base_ref> <end_ref> -- [old_path] <clean_rel>`.
     - Khi `committed_range` là `None`: chạy `git status --porcelain=v1 -z -uall` không giới hạn pathspec (khớp `gitdiff.go:716`, giữ nguyên khả năng nhận diện rename `R`), xử lý `Untracked`/unborn `Added` bằng `read_file_as_added_diff`, còn lại gọi `run_and_parse_unified_diff` với `git diff --no-ext-diff --no-color -M HEAD/--cached -- [old_path] <clean_rel>`.

### 5.2. `crates/app/src/state.rs` & `crates/app/src/view.rs`

- **`crates/app/src/state.rs`:**
  - `pub enum ChatViewMode { Chat, Diff }`
  - `pub enum DiffFilter { Task, All }`
  - `pub struct SessionDiffState`:
    - `summary: Option<SessionDiffSummary>`
    - `loading: bool`
    - `error: Option<String>`
    - `filter: DiffFilter` (mặc định `DiffFilter::Task`, tự resolve về `All` khi `!summary.has_task_filter`)
    - `expanded_files: HashSet<String>`
    - `file_loading: HashSet<String>`
    - `file_patches: HashMap<String, SessionFileDiff>`
    - `file_errors: HashMap<String, String>`
    - `summary_generation: u64` (chống stale async response)
    - `file_generations: HashMap<String, u64>` (chống stale per-file response sau khi Refresh summary)
  - `pub enum DiffRow`:
    - `SummaryBar`
    - `InlineError(String)`
    - `TruncatedSummary { shown: usize, total: usize }`
    - `FilterBar { task_count: usize, all_count: usize, active_filter: DiffFilter }`
    - `EmptyState(&'static str)`
    - `FileHeader { path: String }`
    - `FileStatus { path: String, message: String, is_error: bool }`
    - `HunkHeader { path: String, header: String }`
    - `DiffLine { path: String, hunk_idx: usize, line_idx: usize }`
    - `FileTruncated { path: String }`
  - Thêm vào `WorkspaceState`:
    - `pub chat_view_mode: ChatViewMode` (reset về `Chat` khi vào `new_session_draft`, giữ nguyên hoặc theo phiên khi chuyển phiên — giữ `ChatViewMode` hiện tại khi đổi phiên giúp so sánh diff nhiều phiên liên tiếp nhanh, tự kích hoạt nạp diff của phiên mới nếu đang ở `Diff`!)
    - `pub diff_by_session: HashMap<String, SessionDiffState>`
    - Helper thuần: `active_diff_state()`, `visible_diff_files()`, `effective_diff_filter()`, `build_diff_rows() -> Vec<DiffRow>`, `begin_diff_summary_load()`, `apply_diff_summary_result()`, `toggle_diff_file()`, `begin_diff_file_load()`, `apply_diff_file_result()`, `set_diff_filter()`.
- **`crates/app/src/view.rs`:**
  - Thêm `diff_list: ListState` (`ListAlignment::Top`) và `diff_rows: Vec<DiffRow>` (cached, đồng bộ qua `sync_diff_list_reset()`).
  - Header Cột 3: khi `new_session_draft.is_none()` và có `active_session()`, hiển thị cụm nút **`Chat | Diff`** (kèm badge số file nếu đã có summary với `total_files > 0`) + nút **`Làm mới`** (khi đang ở `Diff`).
  - Thân Cột 3:
    - Nếu `chat_view_mode == Chat` → giữ nguyên 100% `render_chat` của Nhịp 2A.
    - Nếu `chat_view_mode == Diff` → render `gpui::list(self.diff_list.clone(), ...)` từ `self.diff_rows` (mượt 120Hz, dùng font monospace `Menlo`/`SF Mono` hoặc `font_family("Menlo")` cho dòng code diff, cột số dòng cũ/mới cố định độ rộng `38px`, nền xanh mờ `rgba(0x16a34a26)` cho `+`, đỏ mờ `rgba(0xdc262626)` cho `-`, header hunk xanh dương mờ `rgba(0x1d4ed826)`).
  - Tự làm mới & vô hiệu hóa cache diff nhất quán:
    - **Khi `TurnCompleted` xảy ra cho `session_id`:** luôn xóa/vô hiệu hóa cache `diff_by_session.remove(&session_id)` (kể cả khi người dùng đang đứng ở tab `Chat`), và nếu `session_id` đang được chọn + đang ở tab `Diff` thì tự kích hoạt `request_diff_summary_load(session_id, true, cx)` ngay.
    - **Khi bấm `Cmd+R` (`ReloadWorkspace`) hoặc nút `Làm mới` thủ công:** xóa `diff_by_session.clear()`, và nếu `chat_view_mode == Diff` thì kích hoạt tải lại summary cho phiên đang mở.
    - **Khi chuyển phiên hoặc thay đổi phiên đang chọn** (`select_session`, `select_project`, `toggle_only_active`, `handle_acp_event` đổi `selected_session_id`) trong lúc `chat_view_mode == Diff`: đồng bộ `sync_diff_list_reset()` và tự gọi `request_diff_summary_load` nếu phiên mới chọn chưa có cache summary.
    - **Khi đang ở tab `Diff` mà người dùng gửi prompt từ Composer:** tự chuyển `chat_view_mode` về `Chat` để người dùng thấy ngay bong bóng streaming phản hồi của agent.

---

## 6. Phần để ngỏ cho người triển khai (Left to the Builder)

- Màu sắc chi tiết của badge trạng thái tệp (`M`: `#f59e0b`, `A`: `#22c55e`, `D`: `#ef4444`, `R`: `#3b82f6`, `?`: `#94a3b8`) và khoảng cách padding trong `DiffRow`.
- Cách cắt dài đường dẫn thư mục dài hoặc dòng code diff rất dài (cho phép cuộn ngang gọn hoặc `.truncate()` an toàn không vỡ layout cột).
- Cấu trúc helper tạo temp Git repo trong `crates/core/src/gitdiff.rs` `#[cfg(test)]` (chạy `git init`, `git config user.name/email`, `git add/commit` với `GIT_CONFIG_NOSYSTEM=1` để test luôn độc lập với cấu hình global của máy).
