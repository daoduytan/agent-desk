# Session Uncommitted Files Badge Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Show a small amber uncommitted-files badge on each Inbox session card that has generated/modified files not yet committed, by running one `git status` per unique `repo_root` and intersecting with each session's `TaskDiffScope.paths`.

**Architecture:** Add a pure read-only batch helper in `agent-desk-core::gitdiff::repo` that groups sessions by resolved `repo_root` and counts dirty files belonging to each session's `TaskDiffScope`. Store the results and generation guard in pure `AgentDeskState` (`crates/app/src/state.rs`), keep it in sync with `apply_diff_summary_result()`, trigger background refreshes from `AgentDeskView` (`crates/app/src/view.rs`), and render the badge in `render_session_card_v2()` (`crates/app/src/inbox_view.rs`).

**Tech Stack:** Rust (Edition 2024), GPUI, `git status --porcelain=v1 -z -uall`, existing `agent_desk_core::gitdiff` helpers.

**Spec:** [2026-12-28-session-uncommitted-badge-design.md](../specs/2026-12-28-session-uncommitted-badge-design.md)

## Global Constraints

- Follow dependency boundaries: `agent-desk-core` must not depend on `gpui` or HTTP frameworks.
- Keep pure state & logic outside GPUI `Render` structs so unit tests run without GPU.
- Run all `git status` and transcript reads on background executor — never on the UI render thread.
- Do not modify SQLite schema (`metadata.rs`).
- Use `saturating_add` for generations/counters; avoid `unwrap()`/`expect()` in production code.
- Final verification gate: `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo build --bin agent-desk` (0 errors, 0 warnings).

## Review Focus

- **Multiple sessions sharing one repo:** Only the session whose `TaskDiffScope.paths` overlaps a dirty file gets a non-zero count; sibling sessions on the same repo stay `0`.
- **Renamed/deleted dirty files (`old_path` + `path`):** Both the old path and new path in `GitStatusEntry` match a session's `TaskDiffScope.paths` so renames/moves are not missed.
- **Session outside any git repo or missing workspace path:** Returns `0` cleanly without failing the whole batch.
- **Stale background scan result:** A scan started with an older generation must not overwrite newer results (e.g., after a commit or newer `apply_diff_summary_result()`).
- **Clean working tree after commit:** Existing non-zero cached counts for sessions in that repo drop back to `0` on the next scan and the badge disappears.

---

### Task 1: Batch uncommitted-file counter in `agent-desk-core::gitdiff`

**Files:**
- Modify: `crates/core/src/gitdiff/repo.rs`
- Test: `crates/core/src/gitdiff/repo.rs` (`#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: `resolve_git_repo_root`, `normalize_touched_paths`, `parse_git_status_z`, `run_git_with_timeout`, `GIT_COMMAND_TIMEOUT`, `TaskDiffScope`
- Produces:
  ```rust
  /// Input item for [`count_uncommitted_session_files`].
  #[derive(Debug, Clone)]
  pub struct SessionUncommittedInput {
      pub session_id: String,
      pub workspace_path: PathBuf,
      pub scope: TaskDiffScope,
  }

  /// Counts uncommitted working-tree files intersecting each session's `TaskDiffScope`,
  /// running `git status` at most once per unique resolved `repo_root`.
  pub fn count_uncommitted_session_files(
      inputs: &[SessionUncommittedInput],
      allowed_roots: Option<&[PathBuf]>,
  ) -> HashMap<String, usize>
  ```

- [ ] **Step 1: Write failing unit tests in `crates/core/src/gitdiff/repo.rs`**

Add tests covering:
- `count_uncommitted_session_files_distinguishes_sessions_sharing_one_repo`: Two sessions share the same temp git repo; file `a.txt` is modified (uncommitted), file `b.txt` is clean. Session A touched `a.txt` -> `1`; Session B touched `b.txt` -> `0`; Session C has empty scope -> `0`.
- `count_uncommitted_session_files_matches_renamed_old_and_new_paths`: A staged rename `old.txt -> new.txt` matches a session whose `TaskDiffScope.paths` only contains `old.txt` (returns `1`).
- `count_uncommitted_session_files_skips_non_git_and_missing_dirs_and_clears_when_clean`: Mixes a valid clean repo session, a non-git directory session, and a nonexistent path session; all return `0` without panicking.

- [ ] **Step 2: Run the new tests to verify they fail**

Run: `cargo test -p agent-desk-core count_uncommitted_session_files`
Expected: FAIL (compile error: `SessionUncommittedInput` / `count_uncommitted_session_files` not found).

- [ ] **Step 3: Implement `SessionUncommittedInput` and `count_uncommitted_session_files` in `crates/core/src/gitdiff/repo.rs`**

- Group valid inputs by resolved `repo_root` (`BTreeMap<PathBuf, Vec<&SessionUncommittedInput>>` or `HashMap<PathBuf, Vec<&SessionUncommittedInput>>`); initialize every input's `session_id` to `0` in the result map.
- For each unique `repo_root`, run `git status --porcelain=v1 -z -uall` once with `run_git_with_timeout(..., GIT_COMMAND_TIMEOUT)`. If the git call fails, keep `0` for that repo's sessions and continue.
- Parse with `parse_git_status_z(&status_out)`. If empty, leave all sessions in that repo at `0`.
- Otherwise, for each session in that repo with non-empty `scope.paths`, compute `touched = normalize_touched_paths(&repo_root, &input.scope.paths)` and count dirty entries where `touched.contains(&entry.path)` or (`!entry.old_path.is_empty()` && `touched.contains(&entry.old_path)`).

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cargo test -p agent-desk-core count_uncommitted_session_files`
Expected: PASS (3/3).

- [ ] **Step 5: Commit**

```bash
git add crates/core/src/gitdiff/repo.rs
git commit -m "feat(core): batch-count uncommitted files per session repo"
```

---

### Task 2: Pure cache & generation state in `AgentDeskState`

**Files:**
- Modify: `crates/app/src/state.rs`
- Test: `crates/app/src/state.rs` (`#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: `SessionDiffSummary`, `DiffSource`
- Produces on `AgentDeskState`:
  - `pub session_uncommitted_files: HashMap<String, usize>`
  - `pub session_uncommitted_scan_generation: u64`
  - `pub session_uncommitted_scan_in_flight: bool`
  - `pub fn begin_uncommitted_files_scan(&mut self) -> u64`
  - `pub fn apply_uncommitted_files_scan(&mut self, generation: u64, counts: HashMap<String, usize>) -> bool`
  - `pub fn uncommitted_file_count(&self, session_id: &str) -> usize`
- Behavior on `apply_diff_summary_result()`:
  - On `Ok(summary)`: compute `count = if summary.source == DiffSource::WorkingTree { summary.files.iter().filter(|f| f.touched_by_task).count() } else { 0 };` and update `session_uncommitted_files` (insert if `count > 0`, remove if `count == 0`).

- [ ] **Step 1: Write failing unit tests in `crates/app/src/state.rs`**

Add tests covering:
- `uncommitted_files_scan_rejects_stale_generation_and_clears_zero_entries`: Starting scan 1, then scan 2, applying scan 1 returns `false` and does not overwrite; applying scan 2 returns `true`, sets counts > 0, removes entries with count `0`, and clears `in_flight`.
- `apply_diff_summary_result_syncs_uncommitted_file_count`: Applying a `DiffSource::WorkingTree` summary with 2 `touched_by_task` files and 1 unrelated file sets `uncommitted_file_count` to `2`; applying a `DiffSource::Committed` or clean summary resets it to `0`.

- [ ] **Step 2: Run the new tests to verify they fail**

Run: `cargo test -p agent-desk-app uncommitted_file`
Expected: FAIL (compile error: fields/methods not found).

- [ ] **Step 3: Add fields and methods to `AgentDeskState` and update `apply_diff_summary_result`**

- Initialize the 3 fields in `AgentDeskState::new()` / `Default`.
- `begin_uncommitted_files_scan`: increment `session_uncommitted_scan_generation` with `saturating_add(1)`, set `in_flight = true`, return generation.
- `apply_uncommitted_files_scan`: if `generation != self.session_uncommitted_scan_generation`, return `false`. Set `in_flight = false`. For each `(sid, count)` in `counts`, insert if `count > 0`, else remove `sid`. Return `true`.
- `uncommitted_file_count`: return `self.session_uncommitted_files.get(session_id).copied().unwrap_or(0)`.
- Sync inside `apply_diff_summary_result()` right before `diff.summary = Some(summary);`.

- [ ] **Step 4: Run the tests to verify they pass**

Run: `cargo test -p agent-desk-app uncommitted_file`
Expected: PASS (2/2).

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/state.rs
git commit -m "feat(app): track per-session uncommitted file counts in state"
```

---

### Task 3: Background refresh hook in `AgentDeskView`

**Files:**
- Modify: `crates/app/src/view.rs`

**Interfaces:**
- Consumes: `count_uncommitted_session_files`, `SessionUncommittedInput`, `collect_session_diff_scope`, `AgentDeskState::begin_uncommitted_files_scan`, `AgentDeskState::apply_uncommitted_files_scan`
- Produces on `AgentDeskView`:
  - `pub(crate) fn request_uncommitted_files_refresh(&mut self, cx: &mut Context<Self>)`
  - Constant `MAX_UNCOMMITTED_SCAN_SESSIONS: usize = 50`

- [ ] **Step 1: Add `request_uncommitted_files_refresh` in `crates/app/src/view.rs`**

- Select up to `MAX_UNCOMMITTED_SCAN_SESSIONS` most recent sessions (sorted by `updated_at_ms` descending) that have a non-empty `workspace_path`.
- Snapshot `(session.clone(), cached_messages)` and call `let generation = self.state.begin_uncommitted_files_scan();`.
- On `cx.background_executor().spawn(...)`, build `Vec<SessionUncommittedInput>` using `collect_session_diff_scope(&paths, &session, cached_messages.as_deref())`, then call `count_uncommitted_session_files(&inputs, None)`.
- On completion in `this.update(cx, ...)`, call `if view.state.apply_uncommitted_files_scan(generation, counts) { cx.notify(); }`.

- [ ] **Step 2: Call `request_uncommitted_files_refresh(cx)` at the key lifecycle triggers**

Wire it in (only where state already refreshes — no tight polling loop):
- When sessions finish loading / refreshing in `view.rs`.
- When a session transitions from `Running` -> `Idle` (or finishes diff summary load on another trigger).
- After Git Workbench mutating actions succeed (commit / commit & push / stash pop / discard).

- [ ] **Step 3: Check compilation of `agent-desk-app`**

Run: `cargo check -p agent-desk-app`
Expected: PASS with 0 errors.

- [ ] **Step 4: Commit**

```bash
git add crates/app/src/view.rs
git commit -m "feat(app): refresh session uncommitted counts in background"
```

---

### Task 4: Render uncommitted badge on Inbox session cards

**Files:**
- Modify: `crates/app/src/inbox_view.rs`

**Interfaces:**
- Consumes: `self.state.uncommitted_file_count(&sess.id)`
- Pure helper (unit-testable): `fn format_uncommitted_badge_label(count: usize) -> String` (e.g., `1` -> `"1 uncommitted"`, `3` -> `"3 uncommitted"` — or compact `"{count}"` if badge space is tight; let's use `format!("{count} dirty")` or `format!("{count} uncommitted")` with tooltip `format!("{count} file(s) modified/generated in this session not yet committed")`).

- [ ] **Step 1: Add pure helper `format_uncommitted_badge_label` and tooltip formatter + unit test in `crates/app/src/inbox_view.rs`**

Add test `format_uncommitted_badge_text_singular_and_plural` checking count `1` vs `3`.

- [ ] **Step 2: Run the unit test to verify it fails**

Run: `cargo test -p agent-desk-app format_uncommitted_badge`
Expected: FAIL (helper not found).

- [ ] **Step 3: Implement helper and render the amber badge in `render_session_card_v2()`**

Inside `render_session_card_v2()` in `crates/app/src/inbox_view.rs`, in the `meta_left` row (alongside agent logo / pin / project chip):
- If `let count = self.state.uncommitted_file_count(&sess.id); count > 0`, append a compact pill chip with:
  - Background `p.accent_amber_surface`, border `p.accent_amber_border` (or hairline), text `p.accent_amber_ink`.
  - Small git/file icon (`IconName::GitBranch` or `IconName::FileDiff`, whichever exists in `icons.rs`) + compact count label.
  - Tooltip via `ui_kit::with_tooltip(...)` explaining `"<count> file(s) generated/modified in this session not yet committed"`.

- [ ] **Step 4: Run targeted tests and full verification gate**

Run:
```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --bin agent-desk
```
Expected: All pass with 0 errors, 0 warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/app/src/inbox_view.rs
git commit -m "feat(app): show uncommitted files badge on inbox session cards"
```
