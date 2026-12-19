# Thiết kế Chặng 5B — Tích hợp GitHub & GitLab PR/MR (GitForge)

- **Ngày:** 2026-12-19
- **Repo đích:** `agent-desk-with-rust`
- **Dự án tham chiếu:** `../agent-manager/internal/gitforge/`, `../agent-manager/internal/protocol/gitforge.go`, `../agent-manager/internal/store/gitforge.go`, `../agent-manager/internal/hub/gitforge.go`, `../agent-manager/web/src/screens/PullRequestsScreen.tsx`, `../agent-manager/web/src/screens/PullRequestDetailScreen.tsx`
- **Phạm vi:** Nhịp **5B** — Hoàn thiện trọn bộ tính năng **GitHub & GitLab PR/MR** ngang bằng `agent-manager` (đa tài khoản PAT, watched repos + gợi ý từ repo local, poller nền có ETag + Web Push, danh sách & chi tiết PR/MR, diff từng file, comment/approve/request-changes/merge, GitLab Cherry-pick + tự rollback + liên kết cha–con parent–child lineage, và nối chọn tài khoản PAT vào luồng Clone của Chặng 5A) trên cả 4 tầng `core`, `server`, `web` (Mobile PWA) và `app` (Desktop GPUI).

---

## 1. Mục tiêu & Lý do (Intent & Why)

Sau Chặng 5A, `agent-desk` đã có thể duyệt/tạo/clone dự án local và mở nhanh trong Finder/Editor, đồng thời đã chừa sẵn `Project.git_account_id` và `Project.remote_full_name`. Tuy nhiên người dùng vẫn chưa thể theo dõi, duyệt, review code, merge hoặc cherry-pick Pull Request (GitHub) / Merge Request (GitLab) ngay trong ứng dụng Desktop GPUI và Mobile PWA, cũng chưa thể dùng lại tài khoản PAT đã lưu khi clone repo riêng tư.

Chặng **5B** đưa toàn bộ hệ sinh thái **GitForge** vào `agent-desk-with-rust` với ranh giới kiến trúc chặt chẽ của `AGENTS.md`:
- Không kéo `reqwest`, `tokio`, `axum` hay `gpui` vào `crates/core`.
- Không bao giờ ghi vào `~/.agent-manager/hub.db` (đọc read-only để tương thích dữ liệu cũ, ghi overlay 100% vào `~/.agent-desk/state.db`).
- Tuyệt đối không lộ Personal Access Token (PAT) ra API response, WebSocket state, UI state hay thông báo lỗi.

---

## 2. Các hướng tiếp cận đã cân nhắc (Approaches)

| Hướng tiếp cận | Mô tả | Đánh đổi |
| :--- | :--- | :--- |
| **Cách 1 (Đã chọn):** Lõi `gitforge` thuần trong `crates/core` dùng trait `GitForgeHttpTransport` + triển khai `reqwest` & poller nền ở `crates/server`, dùng chung trực tiếp ở `crates/app` | Toàn bộ domain model, SQLite overlay (`hub.db` read-only + `state.db` read-write), GitHub REST v3 / GitLab REST v4 provider, thuật toán cherry-pick rollback & liên kết cha–con, cache & `GitForgeManager` nằm trong `crates/core::gitforge` phụ thuộc trait `GitForgeHttpTransport`. `crates/server` cung cấp `ReqwestGitForgeTransport` (chặn cross-origin redirect), vòng polling nền + Web Push + REST `/api/git/*`, và `EmbeddedServerHandle` chia sẻ trực tiếp `Arc<GitForgeManager>` cho Desktop GPUI. | Tách ranh giới hoàn hảo theo `AGENTS.md` (0 dependency mới cho `core`), toàn bộ provider/manager test unit 100% deterministic không cần TCP socket hay mạng thật, Desktop GPUI gọi thẳng không qua loopback HTTP. |
| **Cách 2:** Đưa thẳng `reqwest` vào `crates/core` | Gọi trực tiếp `reqwest::blocking` trong `crates/core`. | Kéo stack HTTP/TLS/hyper vào `core`, vi phạm định hướng giữ `core` nhẹ và không phụ thuộc HTTP framework; khó mock unit test sạch. |
| **Cách 3:** Tách 5B-1 (cốt lõi) và 5B-2 (GitLab Cherry-pick + lineage) thành 2 đợt | Chỉ làm xem/comment/approve/merge trước rồi sửa lại schema & UI cho cherry-pick sau. | Phải sửa trùng 2 lần trên `PullRequestSummary`, `PullRequestDetail`, `state.db`, REST API và cả 2 giao diện PWA + GPUI. |

**Lựa chọn:** **Cách 1** — triển khai trọn bộ 5B sạch sẽ trong một kiến trúc thống nhất, giữ 0 dependency mới cho toàn workspace.

---

## 3. Goals, Non-Goals & Anti-Goals

### Goals
- **`crates/core/src/gitforge/`:**
  - **Models & Validation (`models.rs`):** `GitProvider` (`github` | `gitlab`), `GitAccountRecord`, `GitAccountPublic` (không có `token`), `WatchedRepo`, `SeenPRState`, `RemoteRepoCandidate`, `PullRequestStage`, `PullRequestSummary`, `PRCherryPickLink`, `PullRequestCommit`, `PullRequestComment`, `PullRequestCheck`, `PullRequestDetail`, `PRReviewInput`, `PRMergeInput`, `PRMergeResult`, `RepoBranch`, `PRCherryPickInput`, `PRCherryPickResult`, `LocalRemote`, `GitForgePushAlert`. Các hàm chuẩn hóa `normalize_git_base_url`, `parse_git_remote_repo`, `redact_token`, `resolve_same_origin_url`.
  - **SQLite Overlay (`store.rs`):** đọc tương thích read-only từ `hub.db` (4 bucket `git_account`, `git_repo`, `git_pr_seen`, `git_pr_links`) và đọc/ghi vào `state.db` kèm tombstones `deleted_git_account`, `deleted_git_repo` để xóa bản ghi kế thừa từ `hub.db` mà không ghi vào `hub.db`. Cascade transaction khi xóa tài khoản hoặc watched repo.
  - **Transport & Providers (`transport.rs`, `github.rs`, `gitlab.rs`):**
    - Trait `GitForgeHttpTransport` + kiểu lỗi phân loại rõ (`Unauthorized`, `Forbidden`, `NotFound`, `Conflict`, `RateLimited { retry_after, message }`, `NotSupported`, `InvalidInput`, `Upstream`, `Storage`).
    - **GitHub REST API v3:** `VerifyAccount`, `ListRemoteRepos` (có pagination `Link: rel="next"` tối đa 5 trang + chặn cross-origin), `ListOpenPRs` (hỗ trợ `If-None-Match` ETag + workflow runs status), `ListMergedPRs` (20 PR gần nhất), `GetPRSummary`, `GetPRDetail` (PR metadata, commits, files với `parse_unified_diff_stream`, issue comments, reviews, check runs + combined status, repo allowed merge methods), `PostComment`, `SubmitReview` (`approve`/`request_changes`/`comment`), `MergePR` (`merge`/`squash`/`rebase` + `headSha` + tùy chọn xóa source branch nếu cùng repo).
    - **GitLab REST API v4:** `VerifyAccount`, `ListRemoteRepos` (pagination `X-Next-Page` + `Link` đồng bộ origin cho self-hosted proxy), `ListOpenPRs` (hỗ trợ ETag, pipeline + stages), `ListMergedPRs`, `GetPRSummary`, `GetPRDetail` (MR metadata, commits, diffs parse hunk, notes, approvals, pipeline jobs/stages), `PostComment`, `SubmitReview` (`approve`, `request_changes` dùng prefix `**[Changes requested]**\n\n`, `comment`), `MergePR` (`merge`/`squash`, `should_remove_source_branch`, `sha`), `ListBranches`, `CherryPickPR` (chọn commit SHA từ `merge_commit_sha` / `squash_commit_sha` / single-commit fast-forward, tạo nhánh tạm `cherry-pick-<shortSha8>`, cherry-pick, tạo MR, tự động `DELETE` nhánh tạm khi lỗi).
  - **Cherry-Pick Lineage (`lineage.rs`):** trích xuất parent từ description/title/branch SHA, lưu & đọc `git_pr_links`, chống chu trình và chuẩn hóa độ sâu tối đa 1 cấp (`C -> B -> A` gom về `A`), lắp ghép nhóm cha–con nhất quán cho 3 tab `open` (kèm `isContextParent: true` khi cha đã merged nhưng còn con open), `merged`, và `all`, cũng như `parentPr` / `siblingCherryPicks` trên `PullRequestDetail`.
  - **Manager (`manager.rs`):** quản lý cache in-memory (`open_prs`, `merged_prs` TTL 60s, `pr_summary_cache`, `etags`, `diff_cache` TTL 30s, `backoff_until`, `auth_failed`), poller `poll_all` / `poll_repo` (bỏ qua `ETag` khi `refresh=true`, khóa theo repo tránh poll chồng, không spam Web Push khi mới thêm repo hoặc khi PR đang Draft, tự lưu `git_pr_seen`, đánh dấu `last_error` trên account khi lỗi xác thực), gợi ý repo local từ `git remote get-url origin` (`detect_local_git_remotes`).
- **`crates/server`:**
  - `gitforge_bridge.rs`: `ReqwestGitForgeTransport` dùng `reqwest` sẵn có (chặn redirect đổi scheme hoặc đổi host để không rò rỉ header `Authorization`/`PRIVATE-TOKEN`, giới hạn body 32 MiB, tôn trọng timeout từng yêu cầu) + `ServerGitForgeNotifier` phát Web Push (`url: "/#/prs/{repoId}/{number}"`), `WsServerMessage::GitForgeUpdated`, và `ServerUiEvent::GitForgeUpdated`.
  - Vòng polling nền 60s trong `runtime.rs` (tự dừng sạch qua `shutdown_rx` khi server tắt) + API công khai trên `EmbeddedServerHandle` cho Desktop GPUI gọi trực tiếp.
  - 16 REST endpoints `/api/git/*` (tất cả yêu cầu auth, giới hạn body 1 MiB, che PAT trong mọi phản hồi lỗi, trả `Retry-After` khi 429):
    - `GET/POST /api/git/accounts`, `PATCH/DELETE /api/git/accounts/{id}`, `GET /api/git/accounts/{id}/remote-repos`
    - `GET/POST /api/git/repos`, `PATCH/DELETE /api/git/repos/{id}`, `GET /api/git/repos/{id}/branches`
    - `GET /api/git/prs` (`?repoId=&state=open|merged|all&refresh=1`)
    - `GET /api/git/prs/{repoId}/{number}`, `GET /api/git/prs/{repoId}/{number}/diff?path=...`
    - `POST /api/git/prs/{repoId}/{number}/comment`, `/review`, `/merge`, `/cherry-pick`
  - Mở rộng `StateResponse` với `openPrCount`, `gitAccounts`, `watchedRepos`.
  - Nối `gitAccountId` (và tự sinh `remoteFullName`) vào `POST /api/projects/clone`: khi người dùng chọn tài khoản đã lưu, server đọc PAT nội bộ cho `GIT_ASKPASS` và không bao giờ trả PAT ra client.
- **`web/` (Mobile PWA):**
  - Cập nhật `types.ts`, `api.ts`, `styles.css`.
  - Tab/màn hình **PR / MR** (`PullRequestsView.tsx` + `PullRequestDetailView.tsx`) truy cập từ thanh tab chính trên `SessionInbox` (kèm badge `openPrCount`) và deep-link hash `/#/prs/<repoId>/<number>` từ Web Push:
    - Bộ lọc trạng thái (`Đang mở` / `Đã merge` / `Tất cả`), bộ lọc repo, nút Làm mới (stale-while-revalidate, tự làm mới khi mở màn hình / quay lại tab có cooldown).
    - Thẻ PR/MR hiển thị provider, repo, nhánh `source -> target`, tác giả, CI/pipeline stages, quick actions (`Approve`, `Merge`, `Cherry-pick` cho GitLab merged, `Mở gốc`), và hàng con lồng 1 cấp cho cherry-pick lineage.
    - Chi tiết PR/MR: tóm tắt, lineage cha/con/anh em, trạng thái duyệt & CI/pipeline, các tab Tổng quan & Bình luận / Commits / Thay đổi file (tải diff on-demand dùng chung format `DiffHunk`), form bình luận, nút Approve / Yêu cầu sửa / Merge (modal xác nhận chọn kiểu merge + xóa nhánh nguồn + cảnh báo CI) / Cherry-pick (modal chọn nhánh đích + tạo MR mới).
  - Quản lý **Tài khoản Git (GitHub / GitLab)** và **Repo theo dõi** (tìm remote repo + nhãn `Có trên Mac`, bật/tắt Web Push từng repo, thêm/sửa/xóa) trong `SettingsSheet.tsx` (và lối tắt từ màn hình PR/MR).
  - Cập nhật `ProjectsSheet.tsx` (tab Clone Git): thêm bộ chọn tài khoản PAT đã lưu (tự điền auth phía server hoặc chọn nhập PAT dùng 1 lần).
- **`crates/app` (Desktop GPUI):**
  - Tách state thuần (`gitforge_state.rs` kèm unit test không cần GPU) khỏi view (`gitforge_view.rs`).
  - Nút chuyển sang không gian **PR / MR** ngay trên Sidebar (cùng vị trí Workflows / Schedules, kèm badge số PR đang mở).
  - Màn hình PR/MR 2 cột trên Desktop: cột danh sách PR/MR (filter `Đang mở` / `Đã merge` / `Tất cả`, filter repo, nút Làm mới, nút `Tài khoản & Repo`, thẻ PR/MR gọn kèm quick actions & hàng con cherry-pick) và cột chi tiết PR/MR (thông tin, lineage, pipeline/CI, tabs Bình luận & Review / Commits / Diff từng file tải on-demand, khung nhập bình luận/yêu cầu sửa, modal Merge & Cherry-pick, modal Quản lý Tài khoản PAT & Watched Repos).
  - Nối bộ chọn tài khoản PAT đã lưu vào tab **Clone Git** của `ProjectManager` modal (`project_manager_state.rs` & `project_manager_view.rs`).
  - Thêm các lệnh Spotlight `Cmd+K`: Mở danh sách PR/MR, Quản lý tài khoản GitHub/GitLab & Repo theo dõi, Làm mới danh sách PR/MR.

### Non-Goals
- Không thực hiện thao tác ghi Git local (`commit`, `push`, tạo PR mới từ working tree).
- Không bình luận inline theo từng dòng code trên PR diff.
- Không tích hợp OAuth app hay webhook công khai.
- Không triển khai cherry-pick cho GitHub (chỉ GitLab API v4; auto-detect lineage vẫn chạy cho cả GitHub và GitLab).

### Anti-Goals
- Không bao giờ ghi vào `~/.agent-manager/hub.db`.
- Không thêm dependency mới vào `Cargo.toml` hay `web/package.json`.
- Không lộ PAT ra bất kỳ JSON payload, WS message, log hay thông báo lỗi nào.
- Không gửi request thật ra `api.github.com` / `gitlab.com` trong unit/integration test.
- Không double-count `isContextParent` trong `openPrCount`.

---

## 4. Cổng kiểm tra hoàn thành
- `cd web && npx tsc --noEmit && npm run build` (0 error, cập nhật `web/dist/`).
- `cargo fmt --all -- --check` (0 diff).
- `cargo clippy --workspace --all-targets -- -D warnings` (0 warning, 0 error).
- `cargo test --workspace` (100% pass).
- `cargo build --bin agent-desk` (0 warning, 0 error).
- Cập nhật trạng thái hoàn thành **GitHub & GitLab PR/MR** trong `docs/superpowers/specs/2026-12-04-workspace-init-and-roadmap-design.md`.
