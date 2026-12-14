# Stage 2B — Git Diff Viewer (`Chat | Diff`) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add a read-only, non-blocking Git Diff Viewer (`Chat | Diff`) inside Column 3 of `agent-desk`, supporting working-tree diffs, untracked/renamed/deleted/binary detection, task-touched file filtering (`Phiên này` | `Toàn repo`), committed fallback when working tree is clean, and smooth virtualized `gpui::list` scrolling with zero new external dependencies.

**Architecture:** Stage 2B splits into **Phase 2B-Core (`crates/core/src/gitdiff/`, Tasks 1–2)** and **Phase 2B-App (`crates/app/src/`, Tasks 3–5)**. `crates/core` adds `CoreError::Git(String)` and a `std`-only `gitdiff` module (`parse.rs` for domain types, NUL-delimited status/numstat/name-status parsers, streaming unified diff parser, and transcript/message touched-file extraction; `repo.rs` for path-safe repo resolution, timeout-bounded `git` execution, mid-stream truncation kill, working-tree summary, committed fallback, and lazy file diffs). `crates/app` extends `WorkspaceState` with pure-Rust `SessionDiffState` & flattened `DiffRow` rows, wires `Chat | Diff` + virtualized `gpui::list` + background `cx.background_executor()` diff loaders into `AgentDeskView`, and verifies end-to-end against a real temp Git repository.

**Tech Stack:** Rust (`rustc 1.95+`, edition `2024`), existing workspace crates only (`std`, `serde`, `serde_json`, `rusqlite`, `gpui = "0.2.2"`), macOS system `git` CLI.

**Spec:** [2026-12-14-stage2b-git-diff-viewer-design.md](file:///Users/daotan/Documents/my-project/agent-desk-with-rust/docs/superpowers/specs/2026-12-14-stage2b-git-diff-viewer-design.md)

## Global Constraints

- Platform: macOS (GPUI `0.2.2`; pass `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer` to `cargo`; never hardcode it in `.cargo/config.toml`).
- **Zero new external dependencies:** Do **not** add `git2`, `similar`, `tokio`, `gpui-component`, or any other crate to `Cargo.toml` / `Cargo.lock`.
- Dependency boundaries (`AGENTS.md`): `crates/core` must not depend on `gpui` or HTTP crates; `crates/server` stays unchanged in Stage 2B.
- **100% read-only:** Never mutate Git state (`stage`, `commit`, `checkout`, `reset`), never write to `~/.agent-manager/hub.db`, and never modify `../agent-manager`.
- **Safe path & bounded execution:** Always pass `-c core.quotepath=false` to `git`, enforce 5-second command timeouts (`child.kill()` + `child.wait()`), enforce `MAX_DIFF_SUMMARY_FILES = 500`, `MAX_DIFF_FILE_BYTES = 200 * 1024`, `MAX_DIFF_FILE_LINES = 1500`, `BINARY_SNIFF_BYTES = 8192`, kill `git diff` mid-stream when caps or binary markers hit, and validate both `rel_path` and `old_path` via `validate_repo_file_path`.
- **Non-blocking UI & virtualized rendering:** Never run `git` on GPUI's UI thread; always guard async diff completions with `session_id` + `generation` checks; flatten diff display into `Vec<DiffRow>` rendered via virtualized `gpui::list` with `.min_w(px(0.0))`.
- All 4 mandatory `AGENTS.md` gates must pass with 0 errors and 0 warnings (`cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk`).

## Review Focus

1. **Path traversal & symlink escape prevention (`crates/core/src/gitdiff/repo.rs`):** `validate_repo_file_path` must reject `..`, absolute paths, NUL bytes, symlinks escaping `repo_root`, and non-existent paths whose nearest existing ancestor resolves outside `repo_root` — for BOTH `rel_path` and `old_path` — pinned in Task 2.
2. **Mid-stream `git diff` cap & timeout termination (`crates/core/src/gitdiff/repo.rs`):** `run_and_parse_unified_diff` must stream `stdout` through `parse_unified_diff_stream` without buffering whole giant patches into RAM, and must kill & reap the `git` child immediately on `200 KiB` / `1500` lines / `Binary` / 5s timeout — pinned in Task 2.
3. **Rename detection & committed fallback fidelity (`crates/core/src/gitdiff/{parse,repo}.rs`):** Working-tree file diff must run unscoped `git status --porcelain=v1 -z -uall` (so renames stay `R`), and committed fallback must determine exact status via `git diff --name-status -z -M` and support root commits via `GIT_EMPTY_TREE_HASH` — pinned in Task 1 & Task 2.
4. **Stale async response & cache invalidation discipline (`crates/app/src/{state,view}.rs`):** Switching sessions rapidly, pressing `Cmd+R`, or receiving `TurnCompleted` (even while on `Chat`) must never apply stale async diff responses or show stale cached diffs when switching back to `Diff` — pinned in Task 3, Task 4 & Task 5.
5. **120Hz virtualized Diff UI & Composer coexistence (`crates/app/src/view.rs`):** Diff panel uses `gpui::list` over `Vec<DiffRow>` (no flat `overflow_y_scroll()` rendering 1500 lines at once), keeps Composer & Permission Card visible at the bottom, and switches back to `Chat` when submitting a new prompt — pinned in Task 4.

---

## Phase 2B-Core — `crates/core/src/gitdiff/` (`std`-only)

### Task 1: Diff Domain Types, Stream Parsers & Touched-File Extraction (`crates/core/src/gitdiff/parse.rs`)

**Files:**
- Modify: `crates/core/src/models.rs` (add `CoreError::Git(String)` with `Display` and `Error::source`)
- Modify: `crates/core/src/lib.rs` (add `pub mod gitdiff;`)
- Create: `crates/core/src/gitdiff/mod.rs`
- Create: `crates/core/src/gitdiff/parse.rs`

**Interfaces:**
- Consumes: `crate::models::{ChatMessage, CoreError, Session}`, `crate::time_parse::parse_flexible_timestamp_ms`, `crate::workspace::{WorkspacePaths, load_session_messages}`, `serde`, `serde_json`
- Produces (in `agent_desk_core::gitdiff::parse` and re-exported in `agent_desk_core::gitdiff`):
  - Constants: `MAX_DIFF_SUMMARY_FILES: usize = 500`, `MAX_DIFF_FILE_BYTES: usize = 200 * 1024`, `MAX_DIFF_FILE_LINES: usize = 1500`, `BINARY_SNIFF_BYTES: usize = 8192`, `GIT_EMPTY_TREE_HASH: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904"`
  - `pub enum DiffFileStatus { Modified, Added, Deleted, Renamed, Untracked }`
  - `pub enum DiffLineType { Context, Add, Del }`
  - `pub struct DiffLine { pub line_type: DiffLineType, pub old_line: u32, pub new_line: u32, pub content: String }`
  - `pub struct DiffHunk { pub header: String, pub lines: Vec<DiffLine> }`
  - `pub struct DiffFileSummary { pub path: String, pub old_path: String, pub status: DiffFileStatus, pub additions: usize, pub deletions: usize, pub is_binary: bool, pub touched_by_task: bool }`
  - `pub enum DiffSource { None, WorkingTree, Committed }`
  - `pub struct DiffCommitRange { pub base_ref: String, pub end_ref: String }`
  - `pub struct SessionDiffSummary { pub session_id: String, pub workspace_path: String, pub repo_root: String, pub branch: String, pub source: DiffSource, pub committed_range: Option<DiffCommitRange>, pub is_git_repo: bool, pub has_task_filter: bool, pub total_files: usize, pub truncated: bool, pub total_additions: usize, pub total_deletions: usize, pub files: Vec<DiffFileSummary> }`
  - `pub struct SessionFileDiff { pub path: String, pub old_path: String, pub status: DiffFileStatus, pub is_binary: bool, pub truncated: bool, pub additions: usize, pub deletions: usize, pub hunks: Vec<DiffHunk> }`
  - `pub struct TaskDiffScope { pub paths: Vec<String>, pub first_edit_ms: Option<i64>, pub last_step_ms: Option<i64> }`
  - Internal/pub parsers:
    - `pub struct GitStatusEntry { pub path: String, pub old_path: String, pub status: DiffFileStatus }`
    - `pub struct GitNumstat { pub additions: usize, pub deletions: usize, pub is_binary: bool }`
    - `pub struct ParsedUnifiedDiff { pub hunks: Vec<DiffHunk>, pub additions: usize, pub deletions: usize, pub is_binary: bool, pub truncated: bool }`
    - `pub fn parse_git_status_z(raw: &[u8]) -> Vec<GitStatusEntry>`
    - `pub fn parse_numstat_z(raw: &[u8]) -> HashMap<String, GitNumstat>`
    - `pub fn parse_name_status_z(raw: &[u8]) -> Vec<GitStatusEntry>`
    - `pub fn parse_hunk_header(line: &str) -> Option<(u32, u32)>`
    - `pub fn parse_unified_diff_stream<R: Read>(reader: R) -> ParsedUnifiedDiff`
  - Touched-file extraction (matching `../agent-manager/internal/node/antigravity/touched.go`):
    - `pub fn extract_touched_files_from_transcript(transcript_path: &Path) -> TaskDiffScope`
    - `pub fn extract_touched_files_from_messages(msgs: &[ChatMessage]) -> TaskDiffScope`
    - `pub fn collect_session_diff_scope(paths: &WorkspacePaths, session: &Session, cached_messages: Option<&[ChatMessage]>) -> TaskDiffScope`

- [ ] **Step 1: Write failing unit tests in `crates/core/src/gitdiff/parse.rs`, create `crates/core/src/gitdiff/mod.rs`, add `pub mod gitdiff;` in `crates/core/src/lib.rs`, and add `CoreError::Git(String)` in `crates/core/src/models.rs`**

Tests to include:
1. `parse_git_status_z_handles_all_statuses_renames_and_duplicate_paths` (`??`, `R` with old_path, `C`, `A`, `D`, `M`, staged delete + recreated untracked -> `Modified`, Unicode paths)
2. `parse_numstat_z_handles_normal_renamed_and_binary_entries` (including 3-token NUL-separated rename format `add\tdel\t\0old\0new\0` and `-\t-\tbin.png`)
3. `parse_name_status_z_handles_added_modified_deleted_and_renamed`
4. `parse_unified_diff_stream_parses_hunks_skips_no_newline_detects_binary_and_caps_lines_and_bytes` (including never returning a trailing empty hunk header on truncation)
5. `extract_touched_files_from_messages_and_transcript_recovers_truncated_steps_and_all_arg_shapes` (all 13 mutating tool names, `Path`/`TargetFile`/`file_path`/`changes[].movePath`/`paths`/`content`/`grantRoot`, `transcript_full.jsonl` recovery for truncated `tool_calls`, `first_edit_ms` & `last_step_ms` tracking)

- [ ] **Step 2: Run test to verify RED failure**

Run: `cargo test -p agent-desk-core gitdiff::parse`
Expected: FAIL with missing types/functions.

- [ ] **Step 3: Implement `crates/core/src/gitdiff/parse.rs`, `crates/core/src/gitdiff/mod.rs`, and `CoreError::Git` in `crates/core/src/models.rs`**

Match `gitdiff.go` (`parseGitStatusZ`, `parseNumstatZ`, `parseNameStatusZ`, `parseUnifiedDiffStream`, `parseHunkHeader`) and `touched.go` (`fileMutatingTools`, `pathArgKeys`, `ExtractTouchedFilesInfoFromTranscript`, `ExtractTouchedFilesInfoFromMessages`).

- [ ] **Step 4: Verify tests, fmt, and clippy pass**

Run: `cargo fmt --all -- --check && cargo clippy -p agent-desk-core --all-targets -- -D warnings && cargo test -p agent-desk-core`
Expected: PASS with 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/models.rs crates/core/src/lib.rs crates/core/src/gitdiff/mod.rs crates/core/src/gitdiff/parse.rs
git commit -m "feat(core): add Git diff domain types, parsers, and touched-file extraction"
```

---

### Task 2: Path-Safe Git Diff Runner, Summary & Lazy File Diff (`crates/core/src/gitdiff/repo.rs`)

**Files:**
- Create: `crates/core/src/gitdiff/repo.rs`
- Modify: `crates/core/src/gitdiff/mod.rs` (add `pub mod repo;` and re-export public API)

**Interfaces:**
- Consumes: `crate::models::CoreError`, `crate::gitdiff::parse::*`
- Produces (in `agent_desk_core::gitdiff::repo` and re-exported in `agent_desk_core::gitdiff`):
  - `pub const GIT_COMMAND_TIMEOUT: Duration = Duration::from_secs(5);`
  - `pub fn resolve_git_repo_root(workspace_path: &Path, allowed_roots: Option<&[PathBuf]>) -> Result<Option<PathBuf>, CoreError>`
  - `pub fn validate_repo_file_path(repo_root: &Path, rel_path: &str) -> Result<(String, PathBuf), CoreError>`
  - `pub fn compute_workspace_diff_summary(session_id: &str, workspace_path: &Path, allowed_roots: Option<&[PathBuf]>, scope: &TaskDiffScope) -> Result<SessionDiffSummary, CoreError>`
  - `pub fn compute_workspace_file_diff(workspace_path: &Path, allowed_roots: Option<&[PathBuf]>, rel_path: &str, old_path: Option<&str>, committed_range: Option<&DiffCommitRange>) -> Result<SessionFileDiff, CoreError>`

- [ ] **Step 1: Write failing unit tests in `crates/core/src/gitdiff/repo.rs` and export `pub mod repo;` in `mod.rs`**

Tests using real isolated temporary Git repositories (`GIT_CONFIG_NOSYSTEM=1`, `GIT_CONFIG_GLOBAL=/dev/null`, temp dir with `Drop` cleanup):
1. `validate_repo_file_path_rejects_traversal_absolute_nul_and_symlink_escape` (tests `../secret`, `/etc/passwd`, `a\0b`, symlink pointing outside `repo_root`, missing file under symlinked dir outside `repo_root`, valid nested path)
2. `compute_workspace_diff_summary_handles_non_git_unborn_head_and_all_working_tree_statuses` (modified, staged added, deleted, renamed, untracked text & binary, Unicode filename, `touched_by_task` sorting & `has_task_filter`, `allowed_roots` enforcement)
3. `compute_workspace_diff_summary_falls_back_to_committed_range_including_root_commit` (clean working tree with `TaskDiffScope` matching committed files -> returns `DiffSource::Committed` + `committed_range` + accurate stats, including root commit using `GIT_EMPTY_TREE_HASH`)
4. `compute_workspace_file_diff_handles_tracked_renamed_untracked_binary_committed_and_truncation` (tests working-tree modified, renamed with unscoped status detection, untracked synthesized hunk, untracked binary, committed file diff resolving exact status, and large >1500-line file truncated mid-stream with `truncated = true`)

- [ ] **Step 2: Run test to verify RED failure**

Run: `cargo test -p agent-desk-core gitdiff::repo`
Expected: FAIL with missing functions.

- [ ] **Step 3: Implement `crates/core/src/gitdiff/repo.rs` and re-exports in `crates/core/src/gitdiff/mod.rs`**

- `run_git_with_timeout`: spawns `git -c core.quotepath=false ...`, drains stdout & stderr on 2 threads to prevent pipe deadlock, polls `try_wait()` with deadline (`GIT_COMMAND_TIMEOUT`), kills + waits on timeout.
- `run_and_parse_unified_diff`: spawns `git -c core.quotepath=false ...` with piped stdout/stderr, spawns a lightweight watchdog thread (woken immediately on normal finish via `Condvar`!) that kills the child if 5s elapses, feeds `stdout` directly into `parse_unified_diff_stream`, and immediately drops `stdout` + kills + waits on child when `parsed.truncated || parsed.is_binary`.
- `compute_workspace_diff_summary`: handles non-git, unborn HEAD (`git diff --cached --numstat -z -M`), working tree (`git status --porcelain=v1 -z -uall` + `git diff --numstat -z -M HEAD` + untracked inspection), caps at `MAX_DIFF_SUMMARY_FILES = 500`, and falls back to `compute_committed_task_summary` when working tree is clean and `scope.paths` is non-empty with `HEAD`.
- `compute_workspace_file_diff`: validates both `rel_path` and `old_path` via `validate_repo_file_path`; runs unscoped `git status --porcelain=v1 -z -uall` for working-tree mode so renames stay `R`; runs `git diff --name-status -z -M` for committed mode so `Added`/`Modified`/`Deleted`/`Renamed` are exact; synthesizes added hunk for untracked/unborn added files.

- [ ] **Step 4: Verify tests, fmt, and clippy pass**

Run: `cargo fmt --all -- --check && cargo clippy -p agent-desk-core --all-targets -- -D warnings && cargo test -p agent-desk-core`
Expected: PASS with 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/gitdiff/mod.rs crates/core/src/gitdiff/repo.rs
git commit -m "feat(core): add path-safe Git diff runner, summary, and lazy file diff"
```

---

## Phase 2B-App — `crates/app` Diff State & Virtualized GPUI Diff View

### Task 3: Pure Diff UI State & Flattened `DiffRow` Model (`crates/app/src/state.rs`)

**Files:**
- Modify: `crates/app/src/state.rs`

**Interfaces:**
- Consumes: `agent_desk_core::gitdiff::{DiffFileStatus, DiffFileSummary, DiffLine, DiffLineType, DiffSource, SessionDiffSummary, SessionFileDiff}`
- Produces (in `crates/app/src/state.rs`):
  - `pub enum ChatViewMode { Chat, Diff }` (default `Chat`)
  - `pub enum DiffFilter { Task, All }` (default `Task`)
  - `pub struct SessionDiffState` (`summary`, `loading`, `error`, `filter`, `expanded_files`, `file_loading`, `file_patches`, `file_errors`, `summary_generation`, `file_generations`)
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
  - New fields on `WorkspaceState`:
    - `pub chat_view_mode: ChatViewMode`
    - `pub diff_by_session: HashMap<String, SessionDiffState>`
  - New methods on `WorkspaceState`:
    - `pub fn set_chat_view_mode(&mut self, mode: ChatViewMode)`
    - `pub fn active_diff_state(&self) -> Option<&SessionDiffState>`
    - `pub fn active_diff_file_count(&self) -> Option<usize>`
    - `pub fn effective_diff_filter(summary: &SessionDiffSummary, requested: DiffFilter) -> DiffFilter`
    - `pub fn visible_diff_files<'a>(summary: &'a SessionDiffSummary, requested: DiffFilter) -> Vec<&'a DiffFileSummary>`
    - `pub fn set_diff_filter(&mut self, filter: DiffFilter) -> bool`
    - `pub fn begin_diff_summary_load(&mut self, session_id: &str) -> u64` (bumps `summary_generation`, sets `loading = true`, clears `error` on first load, preserves existing summary during refresh)
    - `pub fn apply_diff_summary_result(&mut self, session_id: &str, generation: u64, result: Result<SessionDiffSummary, String>) -> bool` (ignores stale `generation`, clears stale `file_patches`/`file_errors`/`file_loading` and prunes `expanded_files` missing from new summary on `Ok`, bumps `file_generations` so in-flight old file diffs are ignored)
    - `pub fn toggle_diff_file(&mut self, session_id: &str, path: &str) -> bool` (returns `true` if now expanded AND needs lazy file load — i.e., not binary, not cached, not already loading)
    - `pub fn begin_diff_file_load(&mut self, session_id: &str, path: &str) -> u64`
    - `pub fn apply_diff_file_result(&mut self, session_id: &str, path: &str, generation: u64, result: Result<SessionFileDiff, String>) -> bool` (ignores stale `generation`)
    - `pub fn invalidate_session_diff(&mut self, session_id: &str)`
    - `pub fn invalidate_all_diffs(&mut self)`
    - `pub fn build_diff_rows(&self) -> Vec<DiffRow>`
  - Lifecycle updates in `WorkspaceState`:
    - `begin_new_session_draft()` resets `self.chat_view_mode = ChatViewMode::Chat`.
    - `apply_acp_event(AcpEvent::TurnCompleted { session_id, .. })` calls `self.invalidate_session_diff(&session_id)` so cached diffs never stay stale after an agent turn finishes (even while viewing `Chat`!).
    - `replace_snapshot()` preserves `chat_view_mode` and `diff_by_session` (pruning only on explicit `invalidate_all_diffs()` during manual `reload()`).

- [ ] **Step 1: Write failing unit tests in `crates/app/src/state.rs`**

Tests covering:
1. `diff_filter_and_visible_files_default_to_task_when_available_and_fallback_to_all`
2. `diff_summary_and_file_generations_ignore_stale_results_and_reset_patches_on_refresh`
3. `build_diff_rows_flattens_loading_error_non_git_empty_expanded_hunks_binary_and_truncation`
4. `turn_completed_invalidates_session_diff_cache_and_draft_resets_mode_to_chat`

- [ ] **Step 2: Run test to verify RED failure**

Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app state`
Expected: FAIL with missing types/methods.

- [ ] **Step 3: Implement Stage 2B state extensions in `crates/app/src/state.rs`**

Use targeted `#[allow(dead_code)]` ONLY on Task 3 methods not yet called by `view.rs` (to be removed cleanly in Task 4) so `cargo clippy --workspace --all-targets -- -D warnings` stays 0 warnings.

- [ ] **Step 4: Verify tests, fmt, and clippy pass**

Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check && DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings && DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace`
Expected: PASS with 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/state.rs
git commit -m "feat(app): add pure Git diff state and flattened DiffRow model to WorkspaceState"
```

---

### Task 4: Interactive `Chat | Diff` Toggle, Background Loaders & Virtualized Diff View (`crates/app/src/view.rs`)

**Files:**
- Modify: `crates/app/src/view.rs`
- Modify: `crates/app/src/state.rs` (remove temporary Task 3 `#[allow(dead_code)]` attributes)

**Interfaces:**
- Consumes: `agent_desk_core::gitdiff::*`, `crate::state::*`
- Produces:
  - Pure view helpers in `crates/app/src/view.rs`:
    - `pub fn diff_status_badge_meta(status: &DiffFileStatus) -> (&'static str, u32)` (`M` `#f59e0b`, `A` `#22c55e`, `D` `#ef4444`, `R` `#3b82f6`, `?` `#94a3b8`)
    - `pub fn split_diff_path(path: &str) -> (&str, &str)` (directory prefix + bold filename)
  - Updated `AgentDeskView`:
    - Stores `diff_list: ListState` (`ListAlignment::Top`) and `diff_rows: Vec<DiffRow>`.
    - Column 3 Header: renders segmented **`Chat | Diff`** toggle (with file count badge when `active_diff_file_count()` is `Some(n)` with `n > 0`) + **`Làm mới`** button when `chat_view_mode == Diff` (hidden during `new_session_draft`).
    - Column 3 Body: when `chat_view_mode == Diff`, renders virtualized `gpui::list(self.diff_list.clone(), ...)` over `self.diff_rows` with:
      - Summary bar (`branch` chip, optional `Committed` chip, `N tệp`, `+add -del`, refreshing indicator)
      - Inline error / standalone error with **`Thử lại`** button
      - Truncated summary banner (`Hiển thị X / Y tệp thay đổi`)
      - Filter bar chips (**`Phiên này (k)`** | **`Toàn repo (n)`**)
      - Collapsible `FileHeader` rows (status badge, `old_path -> dir/name`, optional `Phiên này` chip when viewing `Toàn repo`, `+add -del` or `Binary` badge, `▸`/`▾`)
      - Monospace `HunkHeader` (`rgba(0x1d4ed826)`) and 4-column `DiffLine` rows (`old_line`, `new_line`, `+`/`-`/` `, content with green `rgba(0x16a34a26)` / red `rgba(0xdc262626)` tint, `.min_w(px(0.0))` so long lines never break column layout)
      - File loading / binary / error-with-retry / truncated-file rows
    - Background loaders (never blocking UI thread):
      - `request_diff_summary_load(&mut self, session_id: String, force: bool, cx: &mut Context<Self>)`: checks cache when `!force`, bumps generation via `begin_diff_summary_load`, clones `paths`/`session`/cached messages, runs `collect_session_diff_scope` + `compute_workspace_diff_summary` on `cx.background_executor().spawn(...)`, applies result via `apply_diff_summary_result`, and if any expanded files remain after refresh (or auto-expanding isn't needed) reloads any currently expanded non-binary files & calls `sync_diff_list_reset()`.
      - `request_diff_file_load(&mut self, session_id: String, path: String, cx: &mut Context<Self>)`: looks up `old_path` & `committed_range` from cached `summary`, bumps file generation via `begin_diff_file_load`, runs `compute_workspace_file_diff` on `cx.background_executor().spawn(...)`, applies result via `apply_diff_file_result`, and calls `sync_diff_list_reset()`.
    - Cache invalidation & navigation hooks:
      - Manual `reload()` (`Cmd+R` / `Làm mới` button): calls `self.state.invalidate_all_diffs()`, and if `chat_view_mode == Diff` re-triggers `request_diff_summary_load` for active session.
      - `handle_acp_event` (`TurnCompleted` or `reload_workspace` changing `selected_session_id`): when `chat_view_mode == Diff`, syncs `diff_list` and triggers `request_diff_summary_load` for the active session.
      - Session/project/filter switch (`select_session`, `select_project`, `toggle_only_active`): when `chat_view_mode == Diff`, calls `sync_diff_list_reset()` and triggers `request_diff_summary_load(active_id, false, cx)`.
      - `submit_prompt(...)`: switches `chat_view_mode` back to `Chat` so the user immediately sees the live streaming turn!
      - Keeps `PermissionCard` and `ComposerBar` pinned at the bottom of Column 3 in both `Chat` and `Diff` modes.

- [ ] **Step 1: Write failing unit tests for `diff_status_badge_meta` and `split_diff_path` in `crates/app/src/view.rs`**

- [ ] **Step 2: Run test to verify RED failure**

Run: `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test -p agent-desk-app view::tests`
Expected: FAIL with missing helper functions.

- [ ] **Step 3: Implement `Chat | Diff` toggle, background loaders, and virtualized Diff view in `crates/app/src/view.rs` and remove temporary `#[allow(dead_code)]` in `crates/app/src/state.rs`**

- [ ] **Step 4: Verify all 4 mandatory `AGENTS.md` quality gates pass**

Run:
```bash
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo build --bin agent-desk
```
Expected: ALL 4 commands exit `0` with 0 errors and 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/state.rs crates/app/src/view.rs
git commit -m "feat(app): wire interactive Chat/Diff toggle and virtualized GPUI diff viewer"
```

---

### Task 5: End-to-End Git Diff Integration Test & Polish

**Files:**
- Modify: `crates/app/src/state.rs` (add end-to-end temp Git repo -> `gitdiff` -> `WorkspaceState` integration tests)
- Modify (only if integration tests reveal an edge case): `crates/core/src/gitdiff/*.rs`, `crates/app/src/{state,view}.rs`

- [ ] **Step 1: Add end-to-end `core::gitdiff` -> `app::state` integration tests in `crates/app/src/state.rs`**

Tests using a real temporary Git repository:
1. `e2e_git_diff_working_tree_task_filter_lazy_expand_and_turn_invalidation`: creates a real repo with 1 task-touched modified file + 1 unrelated untracked file, extracts `TaskDiffScope` via `extract_touched_files_from_messages`, runs `compute_workspace_diff_summary`, feeds into `WorkspaceState`, verifies default `DiffFilter::Task` shows only the task file, toggles to `DiffFilter::All` showing both, expands file -> runs `compute_workspace_file_diff` -> feeds into `apply_diff_file_result` -> verifies `build_diff_rows()` contains `HunkHeader` + `DiffLine` rows, then applies `AcpEvent::TurnCompleted` and confirms the diff cache is invalidated.
2. `e2e_git_diff_committed_fallback_loads_committed_file_patch`: commits the task-touched file so working tree is clean, verifies `compute_workspace_diff_summary` returns `DiffSource::Committed` + `committed_range`, feeds into `WorkspaceState`, expands the file, runs `compute_workspace_file_diff` with `committed_range.as_ref()`, and verifies the committed hunks render in `build_diff_rows()`.

- [ ] **Step 2: Run all 4 mandatory `AGENTS.md` quality gates**

Run:
```bash
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo fmt --all -- --check
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo clippy --workspace --all-targets -- -D warnings
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo test --workspace
DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer cargo build --bin agent-desk
```
Expected: ALL 4 commands exit `0` with 0 errors and 0 warnings.

- [ ] **Step 3: Commit**

```bash
git add crates/app/src/state.rs
git commit -m "test(app): add end-to-end Git diff to WorkspaceState integration tests"
```
