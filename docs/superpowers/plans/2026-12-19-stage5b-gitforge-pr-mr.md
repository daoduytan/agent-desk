# Kế hoạch Triển khai Chặng 5B — GitHub & GitLab PR/MR (GitForge)

- **Ngày:** 2026-12-19
- **Spec:** `docs/superpowers/specs/2026-12-19-stage5b-gitforge-pr-mr-design.md`
- **Nhánh Git:** `feat/stage5b-gitforge-pr-mr`

---

## Giai đoạn 1 — Lõi `crates/core/src/gitforge/` (TDD)

1. **Models & Helpers (`crates/core/src/gitforge/models.rs`):**
   - Định nghĩa toàn bộ struct/enum `GitProvider`, `GitAccountRecord`, `GitAccountPublic`, `WatchedRepo`, `SeenPRState`, `RemoteRepoCandidate`, `PullRequestStage`, `PullRequestSummary`, `PRCherryPickLink`, `PullRequestCommit`, `PullRequestComment`, `PullRequestCheck`, `PullRequestDetail`, `PRReviewInput`, `PRMergeInput`, `PRMergeResult`, `RepoBranch`, `PRCherryPickInput`, `PRCherryPickResult`, `LocalRemote`, `GitForgePushAlert`, `OpenPRsResult`, `PRDetailBundle`.
   - Triển khai & test: `normalize_git_base_url`, `parse_git_remote_repo`, `redact_token`, `resolve_same_origin_url`, `split_repo_full_name`, `detect_local_git_remotes`.
2. **SQLite Overlay Store (`crates/core/src/gitforge/store.rs`):**
   - Khai báo 6 bucket (`git_account`, `git_repo`, `git_pr_seen`, `git_pr_links`, `deleted_git_account`, `deleted_git_repo`).
   - Đọc kết hợp `hub.db` (read-only) + `state.db` (read-write) với tombstone để xóa an toàn bản ghi kế thừa mà không sửa `hub.db`.
   - Các thao tác atomic: `list_git_accounts`, `get_git_account`, `upsert_git_account`, `delete_git_account` (cascade xóa repos/seen/links), `list_watched_repos`, `get_watched_repo`, `upsert_watched_repo`, `delete_watched_repo`, `get_seen_prs`, `save_seen_prs`, `get_pr_cherry_pick_links`, `upsert_pr_cherry_pick_link`.
   - Unit test đầy đủ cho kế thừa `hub.db`, ghi đè `state.db`, cascade delete, và `ToPublic` không chứa token.
3. **Transport & Error (`crates/core/src/gitforge/transport.rs`):**
   - `GitForgeError` với phân loại HTTP rõ ràng + `scrub_secret`.
   - `GitForgeHttpRequest`, `GitForgeHttpResponse`, trait `GitForgeHttpTransport`.
4. **Providers (`crates/core/src/gitforge/github.rs`, `gitlab.rs`):**
   - `GitHubProvider` & `GitLabProvider` (tái sử dụng `gitdiff::parse_unified_diff_stream` để parse patch thành `DiffHunk`/`DiffLine` và tính `additions`/`deletions`).
   - GitHub: verify, remote repos + pagination, open/merged PRs + ETag + workflow runs, summary, detail (commits/files/comments/reviews/checks/merge methods), comment, review, merge (+ delete branch cùng repo).
   - GitLab: verify, remote repos + `X-Next-Page` & same-origin `Link`, open/merged MRs + ETag + pipelines/stages, summary, detail (commits/diffs/notes/approvals/jobs), comment, review (`approve` / `request_changes` / `comment`), merge, branches, cherry-pick + rollback nhánh tạm khi lỗi.
   - Unit test với mock `GitForgeHttpTransport` cho toàn bộ nhánh thành công, lỗi 401/403/404/409/429, ETag 304, cross-origin rejection, và GitLab cherry-pick rollback.
5. **Cherry-pick Lineage & Manager (`crates/core/src/gitforge/lineage.rs`, `manager.rs`, `mod.rs`):**
   - `extract_cherry_pick_parent_number`, `extract_cherry_pick_branch_sha`, `resolve_root_parent_number`, `build_repo_parent_links`, `assemble_grouped_prs` (3 chế độ `open` / `merged` / `all`, chống trùng & chống đếm sai `openPrCount`).
   - `GitForgeManager`: CRUD accounts/repos, local remote matching, `poll_all` / `poll_repo` (per-repo lock, ETag bypass on refresh, rate-limit backoff, auth-failed pause, seen-PR Web Push dedup), `list_prs`, `get_pr_detail`, `get_pr_file_diff`, `comment_pr`, `review_pr`, `merge_pr`, `list_repo_branches`, `cherry_pick_pr` (lưu `git_pr_links` + refresh open PRs).
   - Unit test cho polling, no-spam seed, Web Push on ready PR, ETag bypass on refresh, lineage grouping và detail parent/siblings.

---

## Giai đoạn 2 — Tích hợp `crates/server`

1. **`crates/server/src/gitforge_bridge.rs`:**
   - `ReqwestGitForgeTransport` dùng `reqwest::Client` + `redirect::Policy::custom` chặn đổi host/scheme, giới hạn body 32 MiB.
   - `ServerGitForgeNotifier` gửi `PushPayload` (`kind: "git_pr"`, `url: "/#/prs/{repoId}/{number}"`), broadcast `WsServerMessage::GitForgeUpdated`, và phát `ServerUiEvent::GitForgeUpdated`.
2. **`crates/server/src/live.rs`, `routes.rs`, `runtime.rs`:**
   - Thêm `WsServerMessage::GitForgeUpdated`, `ServerUiEvent::GitForgeUpdated`.
   - Thêm `git_forge: Arc<GitForgeManager>` vào `AppServerState` và `EmbeddedServerHandle`; khởi chạy poller nền 60s dừng theo `shutdown_rx`.
   - Thêm 16 route `/api/git/*` với auth, body limit 1 MiB, PAT redaction, `Retry-After` cho 429.
   - Mở rộng `StateResponse` với `openPrCount`, `gitAccounts`, `watchedRepos`.
   - Nối `gitAccountId` vào `POST /api/projects/clone` (lấy PAT nội bộ từ `GitForgeManager`, lưu `git_account_id` và `remote_full_name` lên `Project`).
   - Thêm public helper trên `EmbeddedServerHandle` (`git_forge()`, `start_clone_with_account(...)`, v.v.) cho `crates/app`.
   - Integration test trên Axum router cho auth, CRUD account/repo, PAT redaction, PR list/detail/diff/review/merge/cherry-pick, và clone bằng saved account.

---

## Giai đoạn 3 — Giao diện Mobile PWA (`web/`)

1. **`web/src/types.ts` & `web/src/api.ts`:**
   - Khai báo đầy đủ kiểu GitForge & 16 hàm gọi API `/api/git/*`, cập nhật `AppStateResponse`, `WsServerMessage`, `startProjectClone` (hỗ trợ `gitAccountId`).
2. **Màn hình PR/MR (`web/src/components/PullRequestsView.tsx`, `PullRequestDetailView.tsx`):**
   - `PullRequestsView`: tab `Đang mở` / `Đã merge` / `Tất cả`, bộ lọc repo, nút Làm mới & Quản lý tài khoản/repo, stale-while-revalidate + tự refresh khi quay lại tab (`visibilitychange` cooldown 8s), thẻ PR/MR gọn với pipeline stages, quick actions (`Approve`, `Merge`, `Cherry-pick`, `Mở gốc`) và hàng con cherry-pick lồng 1 cấp.
   - `PullRequestDetailView`: header + lineage cha/con/anh em + CI/pipeline + approvals + tabs Tổng quan & Bình luận / Commits / Diff từng file (tải on-demand, tái sử dụng `DiffHunk`), form comment, nút Approve / Yêu cầu sửa / Merge modal / Cherry-pick modal.
   - Hỗ trợ deep-link hash `/#/prs/<repoId>/<number>` trong `App.tsx` (tương thích Web Push notification click).
3. **Quản lý Tài khoản & Clone (`web/src/components/SettingsSheet.tsx`, `ProjectsSheet.tsx`, `SessionInbox.tsx`, `App.tsx`, `styles.css`):**
   - Nút tab `PR / MR` kèm badge `openPrCount` trên `SessionInbox`.
   - Khu vực **GitHub & GitLab** trong `SettingsSheet` để thêm/sửa/xóa tài khoản PAT và tìm/thêm/bật-tắt push/xóa watched repos (gắn nhãn `Có trên Mac`).
   - Chọn tài khoản PAT đã lưu trong tab Clone Git của `ProjectsSheet`.
   - Kiểm tra `npx tsc --noEmit && npm run build`.

---

## Giai đoạn 4 — Giao diện Desktop GPUI (`crates/app`)

1. **Pure State (`crates/app/src/gitforge_state.rs`):**
   - Struct `GitForgeViewState` (tab trạng thái `open|merged|all`, filter repo, danh sách PR/MR, PR detail đang mở, diff cache từng file đang mở, tab chi tiết `overview|commits|files`, các draft comment/review/merge/cherry-pick/account/repo, trạng thái busy/error/notice) + unit test thuần không cần GPU.
   - Mở rộng `ProjectManagerState` thêm `clone_account_id: Option<String>` + unit test.
2. **GPUI View (`crates/app/src/gitforge_view.rs`, `view.rs`, `state.rs`, `project_manager_view.rs`, `desktop_ux_view.rs`):**
   - Thêm mục **PR / MR** kèm badge `openPrCount` trong Sidebar (`WorkspaceSurface::PullRequests` hoặc tương đương theo mẫu `Workflows`/`Automations`).
   - Dựng màn hình 2 cột (danh sách PR/MR + chi tiết PR/MR) với full tương tác: đổi tab/filter, refresh, quick actions, mở chi tiết, bung diff từng file, gửi bình luận, Approve / Request Changes, modal xác nhận Merge, modal Cherry-pick chọn nhánh đích, modal Quản lý Tài khoản PAT & Watched Repos (tìm remote repo + gợi ý repo local).
   - Cập nhật `ProjectManager` tab Clone Git chọn tài khoản PAT đã lưu.
   - Cập nhật Spotlight `Cmd+K` với các lệnh PR/MR & Git accounts.

---

## Giai đoạn 5 — Xác minh & Hoàn tất

1. Chạy đầy đủ cổng kiểm tra:
   - `cd web && npx tsc --noEmit && npm run build`
   - `cargo fmt --all -- --check`
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test --workspace`
   - `cargo build --bin agent-desk`
2. Cập nhật lộ trình trong `docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md`.
3. Commit sạch sẽ trên nhánh `feat/stage5b-gitforge-pr-mr` và merge vào `main`.
