# GitForge Fixes & Create Repo Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Fix real-world GitHub/GitLab PR/MR listing bugs (`null` JSON fields & swallowed `poll_all` errors), improve account linking UX on desktop (re-verify, inline edit, optional `gh`/`glab` CLI token import), and add remote repository creation (user/org/group + optional auto-watch) across `core`, `server`, `app`, and `web`.

**Architecture:** All Git forge protocol logic lives in `crates/core/src/gitforge/` using the existing pluggable `GitForgeHttpTransport` and `crate::models::deserialize_null_default`. `crates/server/src/gitforge_routes.rs` exposes two new `/api/git/*` routes backed by `GitForgeManager`. Desktop (`crates/app/src/gitforge_{state,view}.rs`) keeps pure state separate from GPUI `Render` and is the only layer allowed to run local `gh`/`glab` CLI commands on explicit button click. Web (`web/src/`) adds API helpers and the "Tạo repo mới" form without running local CLI commands.

**Tech Stack:** Rust 2024, serde / serde_json, axum, tokio, GPUI, React + TypeScript.

**Spec:** [docs/superpowers/specs/2026-12-24-gitforge-fixes-and-create-repo-design.md](../specs/2026-12-24-gitforge-fixes-and-create-repo-design.md)

## Global Constraints

- Dependency boundaries (`AGENTS.md`): `crates/core` must not depend on `gpui`, `axum`, `hyper`, or `reqwest`; `crates/server` must not depend on `gpui`.
- Reuse `crate::models::deserialize_null_default` directly in `github.rs` and `gitlab.rs` (do not duplicate it).
- Never leak PAT tokens in logs, error messages, API responses, or leftover UI draft fields after submit/close.
- Preserve full support for GitHub Enterprise and GitLab self-hosted base URLs.
- No SQLite schema changes in this plan.
- No OAuth Device Flow / Web OAuth and no local `git init` / clone automation in this plan.
- Follow TDD (`RED → GREEN → REFACTOR`) and finish with `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `cargo build --bin agent-desk` all green.

## Review Focus

- Open PR/MR payloads containing explicit JSON `null` values (`merge_commit_sha: null`, `body: null`, `avatar_url: null`, `conclusion: null`, `default_branch: null`, `squash_commit_sha: null`, `description: null`) must deserialize to empty defaults instead of failing.
- Calling `list_prs(None, "open", true)` when all watched repos fail to poll and open cache is empty must return the first scrubbed error rather than an empty list; when partial repos succeed or cache is non-empty, keep available PRs.
- `create_remote_repo` with invalid names (empty, whitespace, `..`, leading/trailing `/`) must return `GitForgeError::InvalidInput` without calling upstream.
- Upstream errors during `create_remote_repo` or `list_account_namespaces` must scrub the account PAT (`[REDACTED]`).
- Desktop `gh`/`glab` CLI token import must pass `--hostname <host>` for non-default Enterprise/self-hosted hosts and return a friendly Vietnamese error if the CLI is missing or unauthenticated.

---

### Task 1: Null-safe JSON Deserialization for GitHub & GitLab DTOs

**Files:**
- Modify: `crates/core/src/gitforge/github.rs`
- Modify: `crates/core/src/gitforge/gitlab.rs`

**Interfaces:**
- Consumes: `crate::models::deserialize_null_default`
- Produces: Existing `GitHubProvider` and `GitLabProvider` methods safely parsing real API payloads containing JSON `null` fields.

- [ ] **Step 1: Write failing tests with real-world `null` payloads**
  - In `crates/core/src/gitforge/github.rs` `mod tests`, add `github_list_open_prs_and_detail_handle_null_fields()` returning JSON with `"merge_commit_sha": null`, `"body": null`, `"avatar_url": null`, `"default_branch": null`, `"mergeable_state": null`, `"conclusion": null`, `"patch": null`, `"previous_filename": null`. Assert `list_open_prs` and `get_pr_detail` succeed with empty strings for those fields.
  - In `crates/core/src/gitforge/gitlab.rs` `mod tests`, add `gitlab_list_open_prs_and_detail_handle_null_fields()` returning JSON with `"merge_commit_sha": null`, `"squash_commit_sha": null`, `"description": null`, `"avatar_url": null`, `"default_branch": null`, `"detailed_merge_status": null`, `"merge_status": null`, `"message": null`, `"diff": null`. Assert `list_open_prs` and `get_pr_detail` succeed with empty strings for those fields.

- [ ] **Step 2: Run tests to verify RED**
  - Run: `cargo test -p agent-desk-core handle_null_fields`
  - Expected: FAIL with `invalid type: null, expected a string`.

- [ ] **Step 3: Add `deserialize_with = "deserialize_null_default"` to upstream DTOs**
  - Import `crate::models::deserialize_null_default` in `github.rs` and `gitlab.rs`.
  - Apply `#[serde(default, deserialize_with = "deserialize_null_default")]` to all non-`Option` `String`, `Vec<_>`, and `bool` fields across:
    - `github.rs`: `GhUser`, `GhRepo`, `GhBranchRef`, `GhPullRequest`, `GhWorkflowRun`, `GhCommit`, `GhCommitInner`, `GhCommitPerson`, `GhPRFile`, `GhIssueComment`, `GhReview`, `GhCheckRun`, `GhStatusItem`, `GhMergeResponse`, `GhErrorResponse`, `GhErrorItem`.
    - `gitlab.rs`: `GlUser`, `GlProject`, `GlDiffRefs`, `GlPipeline`, `GlPipelineJob`, `GlMergeRequest`, `GlCommit`, `GlDiffFile`, `GlNote`, `GlBranch`, `GlCherryPickCommitResponse`.
  - Keep intentional `Option<T>` fields (`merged_at`, `mergeable`, `allow_*_merge`, `head_pipeline`, `pipeline`, `diff_refs`, `author`, `repo`) as `Option<T>`.

- [ ] **Step 4: Run tests to verify GREEN**
  - Run: `cargo test -p agent-desk-core gitforge::`
  - Expected: PASS.

- [ ] **Step 5: Commit**
  ```bash
  git add crates/core/src/gitforge/github.rs crates/core/src/gitforge/gitlab.rs
  git commit -m "fix(gitforge): handle null fields in GitHub and GitLab API DTOs"
  ```

---

### Task 2: Surface Errors from `poll_all()` on Open PR Listing

**Files:**
- Modify: `crates/core/src/gitforge/manager.rs`

**Interfaces:**
- Consumes: `GitForgeManager::poll_repo`
- Produces: `pub fn poll_all(&self, bypass_etag: bool)` (unchanged signature for callers) and `pub fn poll_all_with_errors(&self, bypass_etag: bool) -> Vec<(String, GitForgeError)>`.

- [ ] **Step 1: Write failing unit tests in `crates/core/src/gitforge/manager.rs`**
  - Add `list_open_prs_all_repos_returns_error_when_all_polls_fail_and_cache_empty()`: two watched repos, transport always returns HTTP 500 containing the PAT token; assert `mgr.list_prs(None, "open", true)` returns `Err` and the message contains `[REDACTED]` (not the raw PAT).
  - Add `list_open_prs_all_repos_keeps_results_when_only_one_repo_fails()`: one repo succeeds with 1 PR, second repo returns HTTP 500; assert `mgr.list_prs(None, "open", true)` returns `Ok` with that 1 PR.

- [ ] **Step 2: Run tests to verify RED**
  - Run: `cargo test -p agent-desk-core list_open_prs_all_repos_`
  - Expected: FAIL because `list_prs(None, "open", true)` currently swallows errors and returns `Ok(vec![])`.

- [ ] **Step 3: Implement `poll_all_with_errors` and wire `list_open_prs_raw(None, true)`**
  - `poll_all_with_errors(&self, bypass_etag: bool) -> Vec<(String, GitForgeError)>` loops through all watched repos, collects `(repo.id, err)` on failures without aborting remaining repos.
  - `poll_all(&self, bypass_etag: bool)` delegates to `let _ = self.poll_all_with_errors(bypass_etag);`.
  - In `list_open_prs_raw(None, true)`, if `out.is_empty()` and `!errors.is_empty()`, return `Err(errors.remove(0).1)`.

- [ ] **Step 4: Run tests to verify GREEN**
  - Run: `cargo test -p agent-desk-core gitforge::manager`
  - Expected: PASS.

- [ ] **Step 5: Commit**
  ```bash
  git add crates/core/src/gitforge/manager.rs
  git commit -m "fix(gitforge): surface error when all repos fail to poll open PRs"
  ```

---

### Task 3: Add `list_namespaces` and `create_repo` in `agent-desk-core`

**Files:**
- Modify: `crates/core/src/gitforge/models.rs`
- Modify: `crates/core/src/gitforge/mod.rs`
- Modify: `crates/core/src/gitforge/github.rs`
- Modify: `crates/core/src/gitforge/gitlab.rs`
- Modify: `crates/core/src/gitforge/manager.rs`

**Interfaces:**
- Produces (re-exported from `agent_desk_core::gitforge`):
  - `GitNamespace { id, name, full_path, kind }`
  - `CreateRemoteRepoInput { name, description, private, namespace, auto_init, watch }`
  - `CreatedRemoteRepo { full_name, default_branch, web_url, clone_url, private, watched_repo }`
  - `GitForgeManager::list_account_namespaces(&self, account_id: &str) -> Result<Vec<GitNamespace>, GitForgeError>`
  - `GitForgeManager::create_remote_repo(&self, account_id: &str, input: &CreateRemoteRepoInput) -> Result<CreatedRemoteRepo, GitForgeError>`

- [ ] **Step 1: Add models & re-exports in `models.rs` and `mod.rs`**
  - Derive `Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize` with `#[serde(rename_all = "camelCase")]` and `deserialize_null_default` on string fields.
  - Export all three structs from `crates/core/src/gitforge/mod.rs`.

- [ ] **Step 2: Write failing provider & manager unit tests**
  - `github.rs`: `github_list_namespaces_and_create_repo_user_and_org()` verifying `GET /user`, `GET /user/orgs?per_page=100`, `POST /user/repos` (empty or matching username namespace), `POST /orgs/{org}/repos` (org namespace), and `clone_url` parsing.
  - `gitlab.rs`: `gitlab_list_namespaces_and_create_repo_personal_and_group()` verifying `GET /namespaces?per_page=100`, `POST /projects` with `visibility: "private" | "public"`, optional `namespace_id`, `initialize_with_readme`, and `http_url_to_repo` parsing.
  - `manager.rs`:
    - `create_remote_repo_rejects_invalid_names()` (empty, spaces, `a..b`, `a/b`) returning `InvalidInput`.
    - `create_remote_repo_auto_watches_and_scrubs_errors()` verifying `watch: true` populates `watched_repo` and upstream errors redact PAT.

- [ ] **Step 3: Run tests to verify RED**
  - Run: `cargo test -p agent-desk-core create_repo`
  - Expected: FAIL (methods not defined).

- [ ] **Step 4: Implement `list_namespaces` and `create_repo` in `github.rs`, `gitlab.rs`, and `manager.rs`**
  - Add `clone_url` (GitHub `GhRepo`) and `http_url_to_repo` (GitLab `GlProject`) with `deserialize_null_default`.
  - Validate `name` in `manager.rs::validate_new_repo_name(name: &str) -> Result<String, GitForgeError>`.
  - After successful creation, if `input.watch`, best-effort call `self.add_watched_repo(account_id, &created.full_name, true)` and attach `watched_repo`. Always call `self.notifier.on_state_changed()`.

- [ ] **Step 5: Run tests to verify GREEN**
  - Run: `cargo test -p agent-desk-core gitforge::`
  - Expected: PASS.

- [ ] **Step 6: Commit**
  ```bash
  git add crates/core/src/gitforge/
  git commit -m "feat(gitforge): support listing namespaces and creating remote repos"
  ```

---

### Task 4: Expose Namespace & Create Repo API Routes in `agent-desk-server`

**Files:**
- Modify: `crates/server/src/gitforge_routes.rs`
- Test: `crates/server/tests/gitforge_api.rs`

**Interfaces:**
- Consumes: `GitForgeManager::list_account_namespaces`, `GitForgeManager::create_remote_repo`, `CreateRemoteRepoInput`
- Produces:
  - `GET /api/git/accounts/{id}/namespaces` → `200 OK` `{ "namespaces": [...] }`
  - `POST /api/git/accounts/{id}/repos` → `201 Created` `CreatedRemoteRepo`

- [ ] **Step 1: Write failing integration tests in `crates/server/tests/gitforge_api.rs`**
  - Test `GET /api/git/accounts/{id}/namespaces` returns user + org namespaces.
  - Test `POST /api/git/accounts/{id}/repos` returns `201` with `fullName`, `webUrl`, `cloneUrl`, and `watchedRepo` when `watch: true`, and `400` on invalid repo name.

- [ ] **Step 2: Run integration tests to verify RED**
  - Run: `cargo test -p agent-desk-server --test gitforge_api namespaces_and_create_repo`
  - Expected: FAIL (404 route not found).

- [ ] **Step 3: Implement routes and handlers in `crates/server/src/gitforge_routes.rs`**
  - Register `/api/git/accounts/{id}/namespaces` (GET) and `/api/git/accounts/{id}/repos` (POST) in `build_gitforge_router()`.
  - Use `tokio::task::spawn_blocking` and `GitApiError::from_gitforge` matching existing handlers.

- [ ] **Step 4: Run integration tests to verify GREEN**
  - Run: `cargo test -p agent-desk-server --test gitforge_api`
  - Expected: PASS.

- [ ] **Step 5: Commit**
  ```bash
  git add crates/server/src/gitforge_routes.rs crates/server/tests/gitforge_api.rs
  git commit -m "feat(server): add git namespaces and create repo HTTP endpoints"
  ```

---

### Task 5: Desktop UI — Account Re-verify / Edit, CLI Token Import & Create Repo Form

**Files:**
- Modify: `crates/app/src/gitforge_state.rs`
- Modify: `crates/app/src/gitforge_view.rs`
- Modify: `crates/app/src/view.rs` (only if new text inputs need to be initialized on `AgentDeskView`)

**Interfaces:**
- Consumes: `GitForgeManager::update_account`, `list_account_namespaces`, `create_remote_repo`, `GitNamespace`, `CreateRemoteRepoInput`
- Produces:
  - Pure helper `parse_cli_token_args(provider: GitProvider, base_url: &str) -> (&'static str, Vec<String>)` in `gitforge_state.rs` (unit-testable without running `gh`/`glab`).
  - Account actions in `GitForgeAccounts` modal: **Kiểm tra lại**, **Sửa** (label/token inline edit), **Lấy từ gh/glab CLI** button.
  - **Tạo repo mới** form in the Repos tab of `GitForgeAccounts` modal with namespace selector, name, description, private, README, auto-watch checkboxes, and **Mở trên trình duyệt** action on success.

- [ ] **Step 1: Write failing unit tests in `crates/app/src/gitforge_state.rs`**
  - Test `parse_cli_token_args` for GitHub default (`["auth", "token"]`), GitHub Enterprise (`["auth", "token", "--hostname", "git.corp.com"]`), GitLab default (`["auth", "token"]`), and self-hosted GitLab (`["auth", "token", "--hostname", "gitlab.corp.local"]`).
  - Test `GitForgeUiState` create-repo draft reset & namespace selection helper.

- [ ] **Step 2: Run unit tests to verify RED**
  - Run: `cargo test -p agent-desk-app gitforge_state::`
  - Expected: FAIL (missing helpers/fields).

- [ ] **Step 3: Implement state helpers in `gitforge_state.rs` and UI handlers/rendering in `gitforge_view.rs`**
  - Always clear sensitive token drafts (`new_account_token_draft`, `edit_account_token_draft`) after submit or modal close.
  - Run `gh`/`glab` CLI only on explicit click, inside `cx.background_executor()`, capturing stdout with a short timeout and filling the token input without auto-submitting.
  - Guard external URL open via existing `open_external_url_safe`.

- [ ] **Step 4: Run unit tests & build check**
  - Run: `cargo test -p agent-desk-app gitforge_state:: && cargo check -p agent-desk-app`
  - Expected: PASS.

- [ ] **Step 5: Commit**
  ```bash
  git add crates/app/src/gitforge_state.rs crates/app/src/gitforge_view.rs crates/app/src/view.rs
  git commit -m "feat(app): add git account edit/verify, CLI token import, and create repo UI"
  ```

---

### Task 6: Web PWA — API Helpers & Create Repo Form

**Files:**
- Modify: `web/src/types.ts`
- Modify: `web/src/api.ts`
- Modify: `web/src/components/GitSettingsSection.tsx`

**Interfaces:**
- Consumes: `GET /api/git/accounts/{id}/namespaces`, `POST /api/git/accounts/{id}/repos`
- Produces: `listGitNamespaces(accountId)`, `createRemoteRepo(accountId, input)`, and the "Tạo repo mới" form inside `GitSettingsSection`.

- [ ] **Step 1: Add TypeScript types and API functions in `web/src/types.ts` and `web/src/api.ts`**
  - `GitNamespace`, `CreateRemoteRepoInput`, `CreatedRemoteRepo`.
  - `listGitNamespaces(accountId: string): Promise<GitNamespace[]>`
  - `createRemoteRepo(accountId: string, input: CreateRemoteRepoInput): Promise<CreatedRemoteRepo>`

- [ ] **Step 2: Add "Tạo repo mới" form to `web/src/components/GitSettingsSection.tsx`**
  - Reuse the selected `pickerAccountId`, auto-fetch namespaces when toggled open, allow name, description, private (default true), autoInit (default false), watch (default true).
  - Show success notice with safe `https://`/`http://` link and call `onChanged()`.

- [ ] **Step 3: Build Web frontend (if `npm` dependencies exist)**
  - Run: `cd web && npm run build`
  - Expected: Build succeeds with 0 errors.

- [ ] **Step 4: Commit**
  ```bash
  git add web/src/types.ts web/src/api.ts web/src/components/GitSettingsSection.tsx web/dist/
  git commit -m "feat(web): add create remote repo form in Git settings"
  ```

---

### Task 7: Final Verification Gate

- [ ] **Step 1: Run all mandatory workspace checks (`AGENTS.md`)**
  ```bash
  cargo fmt --all -- --check
  cargo clippy --workspace --all-targets -- -D warnings
  cargo test --workspace
  cargo build --bin agent-desk
  ```
  *(On macOS, prefix with `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` if `xcode-select` points to CommandLineTools.)*
- [ ] **Step 2: Confirm 0 errors, 0 warnings, all tests passing.**
