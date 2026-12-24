# GitForge: Sửa lỗi lấy PR/MR, cải thiện liên kết tài khoản & tạo repository mới

**Ngày:** 2026-12-24  
**Trạng thái:** Chờ duyệt thiết kế  
**Phạm vi:** `crates/core/src/gitforge/`, `crates/server/src/gitforge_routes.rs`, `crates/app/src/gitforge_state.rs`, `crates/app/src/gitforge_view.rs`, `web/src/`

---

## 1. Mục đích & Vấn đề

1. **Lấy danh sách PR/MR đang bị lỗi với API thật:**
   - Các DTO deserialization trong `crates/core/src/gitforge/github.rs` và `gitlab.rs` (ví dụ `GhPullRequest`, `GhRepo`, `GhUser`, `GhCheckRun`, `GlMergeRequest`, `GlProject`, `GlUser`, `GlCommit`, `GlDiffFile`, `GlNote`, …) chỉ dùng `#[serde(default)]` mà không có `deserialize_with = "deserialize_null_default"`.
   - `#[serde(default)]` chỉ xử lý khi *thiếu* key trong JSON, không xử lý khi API thật trả `null` (rất phổ biến với `merge_commit_sha: null`, `squash_commit_sha: null`, `body: null`, `description: null`, `avatar_url: null`, `conclusion: null`, `default_branch: null`...). Hệ quả là `serde_json` fail với lỗi `invalid type: null, expected a string`.
   - Ngoài ra, `GitForgeManager::poll_all()` bỏ qua lỗi của từng repo (`let _ = self.poll_repo(...)`), khiến màn hình "Tất cả repo" hiện danh sách trống thay vì thông báo lỗi khi gọi API thất bại.
2. **Liên kết tài khoản GitHub/GitLab còn bất tiện:**
   - Chỉ có thể dán PAT thủ công.
   - App desktop (`gitforge_view.rs`) chưa có thao tác sửa / đổi token / kiểm tra lại kết nối cho tài khoản đã lưu (trong khi backend và Web UI đã có `PATCH /api/git/accounts/{id}`).
3. **Chưa hỗ trợ tạo repo mới:**
   - Hiện chỉ mới hỗ trợ tìm kiếm và theo dõi (watch) repo đã tồn tại trên GitHub/GitLab.

---

## 2. Mục tiêu, Non-goals & Anti-goals

### Goals
- Sửa triệt để lỗi parse JSON `null` trên toàn bộ DTO GitHub/GitLab (và bổ sung unit test với payload thật có `null`).
- Hiển thị lỗi rõ ràng khi refresh/poll PR/MR thất bại (cả single repo và tất cả repo).
- Bổ sung thao tác **Sửa / Kiểm tra lại** tài khoản trên Desktop UI.
- Bổ sung nút tuỳ chọn **Lấy token từ CLI** (`gh` / `glab`) trong form thêm tài khoản (chỉ chạy khi người dùng chủ động bấm, không tự quét ngầm).
- Hỗ trợ **tạo repository mới** trên GitHub (user hoặc org) và GitLab (personal namespace hoặc group), kèm tùy chọn `private/public`, `description`, và **tự theo dõi (watch)** ngay sau khi tạo.

### Non-goals
- Chưa làm OAuth Device Flow / Web OAuth (đòi hỏi đăng ký và quản lý OAuth App / Client ID).
- Chưa tự động tạo thư mục local / `git init` / push commit đầu tiên trong đợt này (giữ phạm vi gọn; clone local dùng lại luồng Stage 5A hiện có nếu user cần).
- Chưa thay đổi schema SQLite hiện tại (các tính năng mới không cần bảng mới).

### Anti-goals
- Không được lộ PAT trong log, error message, response API, hay giữ lại trong draft input sau khi submit/đóng modal.
- Không được phá vỡ hỗ trợ GitHub Enterprise hoặc GitLab self-hosted.
- Không được làm vỡ ranh giới kiến trúc trong `AGENTS.md` (`crates/core` không phụ thuộc `gpui` hay `axum`/`reqwest`).

---

## 3. Các hướng tiếp cận đã cân nhắc

| Hướng | Mô tả | Đánh đổi | Quyết định |
| --- | --- | --- | --- |
| **Cách 1** | Giữ PAT làm chuẩn + sửa triệt để bug JSON `null` & lỗi `poll_all` + sửa/re-verify trên desktop + nút đọc nhanh từ `gh`/`glab` CLI + tạo repo (user/org/group) | Không cần OAuth App, dùng tốt với self-hosted, ít rủi ro bảo mật | **Đã chọn** |
| Cách 2 | Chỉ sửa bug PR/MR + tạo repo cá nhân tối giản | Nhanh nhưng thiếu chọn org/group và chưa cải thiện liên kết tài khoản | Loại |
| Cách 3 | Tích hợp thêm OAuth Device Flow | Trải nghiệm GitHub.com mượt hơn nhưng cần quản lý OAuth App, phức tạp, không tự dùng được cho self-hosted | Loại |

---

## 4. Thiết kế chi tiết

### Phần A — Sửa lỗi lấy danh sách PR/MR (`crates/core/src/gitforge/`)

1. **Null-safe deserialization:**
   - Import `crate::models::deserialize_null_default` vào `github.rs` và `gitlab.rs`.
   - Gắn `#[serde(default, deserialize_with = "deserialize_null_default")]` cho các trường `String`, `Vec<_>`, `bool` trên mọi struct phản hồi từ GitHub/GitLab API có thể trả `null` (ưu tiên toàn bộ `GhUser`, `GhRepo`, `GhBranchRef`, `GhPullRequest`, `GhWorkflowRun`, `GhCommit`, `GhCommitInner`, `GhCommitPerson`, `GhPRFile`, `GhIssueComment`, `GhReview`, `GhCheckRun`, `GhStatusItem`, `GhMergeResponse`, `GhErrorResponse`, `GlUser`, `GlProject`, `GlDiffRefs`, `GlPipeline`, `GlPipelineJob`, `GlMergeRequest`, `GlCommit`, `GlDiffFile`, `GlNote`, `GlBranch`, `GlCherryPickCommitResponse`).
   - Lưu ý: giữ nguyên `Option<T>` cho các trường vốn cần phân biệt `null` vs giá trị thật như `merged_at: Option<String>`, `mergeable: Option<bool>`, `head_pipeline: Option<GlPipeline>`.
   - Viết unit test mô phỏng JSON thật của GitHub & GitLab có chứa `"merge_commit_sha": null`, `"body": null`, `"description": null`, `"avatar_url": null`, `"conclusion": null`, `"default_branch": null`, `"squash_commit_sha": null` và xác nhận parse thành công.

2. **Không nuốt lỗi khi poll tất cả repo:**
   - Trong `GitForgeManager::poll_all(bypass_etag)`, thu thập danh sách lỗi theo repo (vẫn chạy hết các repo còn lại). Có thể thêm hàm `poll_all_with_errors` hoặc trả `Vec<(String, GitForgeError)>` để giữ tương thích nội bộ.
   - Trong `list_open_prs_raw(None, true)`:
     - Nếu **tất cả** repo đều lỗi (và cache open PRs trống), trả về lỗi đầu tiên đã scrub PAT để UI hiển thị banner lỗi thay vì màn hình trống.
     - Nếu chỉ một phần repo lỗi (hoặc còn dữ liệu cache), giữ danh sách hiện có (tránh xóa UX khi 1 repo tạm mất mạng) nhưng ghi log/cập nhật trạng thái lỗi tài khoản nếu là lỗi xác thực 401.

---

### Phần B — Cải thiện liên kết tài khoản

1. **Sửa / Kiểm tra lại tài khoản trên Desktop UI (`crates/app/src/gitforge_view.rs`, `gitforge_state.rs`):**
   - Tận dụng `GitForgeManager::update_account(id, label, token)` đã có sẵn ở backend.
   - Trong modal **Tài khoản Git**, mỗi tài khoản có thêm:
     - Nút **Kiểm tra lại** (gọi `update_account(id, None, None)` để re-verify `/user` và xóa trạng thái `auth_failed`/`last_error` nếu token vẫn hợp lệ).
     - Nút **Sửa** (form inline sửa `label` và/hoặc nhập `PAT` mới; luôn xóa draft token sau khi submit hoặc đóng modal).

2. **Nút gợi ý lấy token từ CLI (`gh` / `glab`):**
   - Khi người dùng bấm **"Lấy từ gh CLI"** (GitHub) hoặc **"Lấy từ glab CLI"** (GitLab) ở form thêm tài khoản:
     - Chạy lệnh cục bộ có timeout ngắn, không block UI:
       - GitHub: `gh auth token` (truyền `--hostname <host>` nếu `base_url` là GitHub Enterprise).
       - GitLab: `glab auth token` (truyền `--hostname <host>` nếu `base_url` khác `gitlab.com`).
     - Chỉ điền vào input PAT (không tự lưu, không tự log ra đâu). Nếu CLI chưa cài hoặc chưa đăng nhập thì hiện thông báo tiếng Việt dễ hiểu.
   - Trên Web UI (`GitSettingsSection.tsx`), không chạy CLI qua API mặc định để tránh mở rộng bề mặt nhạy cảm không cần thiết; nút này dành cho Desktop app (chạy local trên máy Mac).

---

### Phần C — Tạo repository mới trên GitHub & GitLab

1. **Models (`crates/core/src/gitforge/models.rs`):**
   ```rust
   pub struct GitNamespace {
       pub id: String,        // GitLab numeric id dạng string, hoặc GitHub login/org name
       pub name: String,      // Tên hiển thị
       pub full_path: String, // e.g. "octocat" hoặc "acme-org"
       pub kind: String,      // "user" | "org" | "group"
   }

   pub struct CreateRemoteRepoInput {
       pub name: String,
       pub description: String,
       pub private: bool,
       pub namespace: String, // rỗng = tài khoản cá nhân mặc định
       pub auto_init: bool,   // khởi tạo README (mặc định false hoặc tuỳ user)
       pub watch: bool,       // tự thêm vào watched_repos sau khi tạo (mặc định true)
   }

   pub struct CreatedRemoteRepo {
       pub full_name: String,
       pub default_branch: String,
       pub web_url: String,
       pub clone_url: String,
       pub private: bool,
       pub watched_repo: Option<WatchedRepo>,
   }
   ```

2. **Provider APIs:**
   - **GitHub (`github.rs`):**
     - `list_namespaces`: lấy user hiện tại (`GET /user`) + danh sách orgs (`GET /user/orgs?per_page=100`).
     - `create_repo`:
       - Nếu `namespace` rỗng hoặc trùng `acc.username`: `POST /user/repos` với `{ name, description, private, auto_init }`.
       - Nếu `namespace` là org: `POST /orgs/{org}/repos` với cùng body.
       - Parse `GhRepo` (bao gồm `clone_url`, `html_url`, `full_name`, `default_branch`, `private`).
   - **GitLab (`gitlab.rs`):**
     - `list_namespaces`: `GET /namespaces?per_page=100` (hoặc lọc `kind` ∈ `user`/`group`).
     - `create_repo`: `POST /projects` với `{ name, description, visibility: "private" | "public", namespace_id?, initialize_with_readme: auto_init }`.
     - Parse `GlProject` (bao gồm `path_with_namespace`, `web_url`, `http_url_to_repo`, `default_branch`, `visibility`).

3. **Manager (`manager.rs`):**
   - `list_account_namespaces(&self, account_id: &str) -> Result<Vec<GitNamespace>, GitForgeError>`
   - `create_remote_repo(&self, account_id: &str, input: &CreateRemoteRepoInput) -> Result<CreatedRemoteRepo, GitForgeError>`
     - Validate `name` không rỗng, không chứa khoảng trắng/`..`.
     - Gọi provider tương ứng, scrub token trên mọi lỗi.
     - Nếu `input.watch == true`, best-effort gọi `self.add_watched_repo(account_id, &created.full_name, true)` và đính kèm kết quả vào `watched_repo`.
     - Gọi `self.notifier.on_state_changed()`.

4. **Server routes (`crates/server/src/gitforge_routes.rs`):**
   - `GET /api/git/accounts/{id}/namespaces` → `{ "namespaces": [...] }`
   - `POST /api/git/accounts/{id}/repos` → `201 Created` trả `CreatedRemoteRepo`

5. **UI (Desktop `gitforge_view.rs` & Web `GitSettingsSection.tsx`):**
   - Trong tab/khu vực quản lý Repo của tài khoản đã kết nối, thêm nút **"Tạo repo mới"** mở form gọn:
     - Tài khoản (GitHub/GitLab)
     - Namespace / Org / Group (tự tải từ `list_account_namespaces`, mặc định cá nhân)
     - Tên repo (bắt buộc)
     - Mô tả (tuỳ chọn)
     - Checkbox: Private (mặc định bật), Khởi tạo README (mặc định tắt), Tự theo dõi PR/MR (mặc định bật)
   - Sau khi tạo thành công: hiện thông báo + nút **Mở trên trình duyệt** (kiểm tra `http://` hoặc `https://` an toàn), và cập nhật danh sách watched repos nếu `watch == true`.

---

## 5. Điểm để builder tự quyết

- Quy tắc chi tiết đặt tên biến/helper nội bộ miễn tuân thủ `cargo fmt` và `cargo clippy --workspace --all-targets -- -D warnings`.
- Nếu `glab auth token` có cú pháp khác giữa các phiên bản cũ/mới, có thể fallback gọn gàng và báo lỗi thân thiện khi không đọc được token (để người dùng dán PAT như bình thường).
- Tái sử dụng `deserialize_null_default` trực tiếp từ `crate::models`.
- Trong unit test mới, dùng `MockTransport` sẵn có ở `github.rs` / `gitlab.rs` và test API ở `crates/server/tests/gitforge_api.rs`.

---

## 6. Kiểm tra & Tiêu chí hoàn thành

- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`
- `cargo build --bin agent-desk`
- Unit test xác nhận JSON thật chứa `null` từ GitHub & GitLab parse sạch không lỗi.
- Unit test xác nhận `list_prs(None, "open", true)` trả lỗi rõ khi tất cả repo lỗi và cache rỗng.
- Unit test xác nhận `create_repo` cho GitHub (user & org), GitLab (personal & group), và scrub token khi lỗi upstream.
