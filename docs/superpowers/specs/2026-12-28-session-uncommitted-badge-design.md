# Design: Hiển thị badge file chưa commit theo session trong Inbox

- **Ngày:** 2026-12-28
- **Quy mô:** Thay đổi nhỏ (small change)
- **Trạng thái:** Chờ duyệt

## 1. Mục tiêu & lý do

Khi làm việc song song nhiều session, người dùng khó nhận biết session nào có sinh/sửa file nhưng **chưa commit**.
Hiện repo đã có sẵn nền tảng theo từng session nhưng chỉ chạy lười khi user mở xem 1 session cụ thể:
- `collect_session_diff_scope()` (`crates/core/src/gitdiff/parse.rs`) trích xuất tập file session đã chạm vào (`TaskDiffScope.paths`) từ `transcript.jsonl` / lịch sử tin nhắn.
- `compute_workspace_diff_summary()` (`crates/core/src/gitdiff/repo.rs`) giao tập file đó với `git status --porcelain=v1 -z -uall` và gắn cờ `touched_by_task` trên từng file (`DiffSource::WorkingTree` khi working tree còn dirty).

## 2. Phạm vi

### Trong phạm vi (Goals)
- Quét nền (background) danh sách file chưa commit theo từng **repo** (chỉ gọi `git status` 1 lần cho mỗi `repo_root` duy nhất, không lặp theo từng session).
- Với mỗi session có `workspace_path` thuộc repo dirty, giao với `TaskDiffScope.paths` để đếm đúng số file **session đó** đã sinh/sửa mà chưa commit (`uncommitted_count`).
- Hiển thị badge gọn trên card session (`render_session_card_v2` trong `crates/app/src/inbox_view.rs`), ví dụ icon git/file + số file (`3 uncommitted` hoặc `3` kèm tooltip rõ ràng), màu amber để nổi bật vừa đủ mà không tranh chỗ với trạng thái `Running`/`WaitingPermission`.
- Tự động làm mới trạng thái khi:
  - Danh sách session tải xong / có session mới hoặc `updated_at_ms` thay đổi.
  - User thực hiện commit / stage / discard / stash trong Git Workbench.
  - User đang chọn session và `diff_by_session` vừa cập nhật kết quả mới.

### Ngoài phạm vi (Non-goals)
- Không sửa schema SQLite (`metadata.rs`) để lưu `base_commit_sha` hay danh sách file cứng.
- Không hiển thị lịch sử commit cũ hay số dòng `+/-` trên card session.
- Không đụng tới `web/` (PWA) ở bước này.
- Không làm bộ lọc (filter) "Uncommitted" ở header inbox nếu người dùng chưa yêu cầu thêm (có thể tách thành bước sau rất dễ vì state đã sẵn).

### Ràng buộc & Anti-goals
- **Không làm đơ UI:** Mọi lệnh `git status` và đọc transcript phải chạy trên background executor, không bao giờ chạy trên luồng render GPUI.
- **Không báo giả khi nhiều session chung repo:** Session cùng repo nhưng `TaskDiffScope.paths` không giao với file dirty thì **không** hiển thị badge.
- **Không quét tràn lan:** Giới hạn quét các session gần đây / đang hiển thị (mặc định tối đa ~50 session mới nhất theo `updated_at_ms`) và bỏ qua session không có git repo.

## 3. Các hướng đã cân nhắc (Approaches)

1. **Hướng 1 — Quét nền `git status` theo `repo_root` + giao `TaskDiffScope` của từng session (Đã chọn)**
   - Tận dụng lại `collect_session_diff_scope()` và helper git status có sẵn trong `crates/core/src/gitdiff/`.
   - Không đổi schema DB, chính xác ngay cả khi nhiều session chạy chung 1 workspace/branch.
   - Đánh đổi: Cần cache theo `(session_id, updated_at_ms)` và gom nhóm theo `repo_root` để giữ hiệu năng tốt.
2. **Hướng 2 — Chỉ đánh dấu theo workspace dirty (không giao `TaskDiffScope`)**
   - Rất đơn giản nhưng báo giả hàng loạt khi nhiều session dùng chung 1 repo.
3. **Hướng 3 — Lưu `base_commit_sha` / `touched_files` vào SQLite**
   - Nặng, phải đổi schema và vẫn cần đối chiếu lại `git status` khi user commit ngoài terminal; không hồi tố được session cũ.

## 4. Kiến trúc đề xuất

1. **`crates/core/src/gitdiff/repo.rs`:**
   - Thêm helper thuần, read-only nhận danh sách `(session_id, workspace_path, TaskDiffScope)` và trả về `HashMap<String, usize>` (số file chưa commit thuộc `TaskDiffScope` của từng session):
     - Gom theo `repo_root` (dùng `resolve_git_repo_root`).
     - Chạy `git status --porcelain=v1 -z -uall` **1 lần** cho mỗi `repo_root`.
     - Với repo clean, gán `0` cho mọi session thuộc repo đó.
     - Với repo dirty, chuẩn hóa đường dẫn dirty và giao với `normalize_touched_paths(&repo_root, &scope.paths)`.
   - Tái sử dụng `normalize_touched_paths`, `parse_git_status_z`, `run_git_with_timeout` sẵn có.
2. **`crates/app/src/state.rs`:**
   - Thêm state thuần lưu cache `session_uncommitted_files: HashMap<String, usize>` (kèm dấu vết `updated_at_ms` hoặc generation để tránh kết quả cũ ghi đè kết quả mới).
   - Khi `apply_diff_summary_result()` chạy cho session đang chọn, đồng bộ luôn count cho session đó từ `summary.files` (đếm `source == WorkingTree && touched_by_task`).
   - Helper `uncommitted_file_count(&self, session_id: &str) -> usize`.
3. **`crates/app/src/view.rs`:**
   - Thêm hàm trigger quét nền `refresh_session_uncommitted_counts()` (debounce/coalesce để không spam git), chạy trên `background_executor()`.
   - Gọi khi refresh session list (chỉ với session cần quét lại), khi session chuyển từ `Running` → `Idle`, và sau thao tác Git Workbench (commit/stash/discard).
4. **`crates/app/src/inbox_view.rs`:**
   - Trong `render_session_card_v2()`, nếu `count > 0`, hiển thị chip nhỏ trong `meta_left` (màu `accent_amber_surface` / `accent_amber_ink`, tooltip `"<count> file(s) generated/modified in this session not yet committed"`).

## 5. Điểm để builder quyết định khi lập kế hoạch

- Giới hạn cụ thể số session quét mỗi lượt (đề xuất: 50 session mới nhất / đang hiển thị trong inbox).
- Thời gian debounce khi có nhiều event liên tiếp (đề xuất: 300–500ms).
- Định dạng chữ ngắn trên chip (`3` + icon hay `3 dirty` / `3 uncommitted` tùy độ rộng card).
