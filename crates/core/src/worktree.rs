use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::gitforge::models::{GitProvider, redact_token};
use crate::models::CoreError;

/// Directory under a repository root where isolated Agent Desk worktrees live.
pub const WORKTREE_DIR_NAME: &str = ".worktrees";

/// Prefix applied to all worktree directories and step branches managed by Agent Desk.
pub const WORKTREE_PREFIX: &str = "ad-";

/// Prefix applied to standalone session worktree directories so DAG cleanup skips them.
pub const SESSION_WORKTREE_PREFIX: &str = "ad-session-";

/// Prefix applied to temporary detached PR/MR review worktree directories so DAG cleanup skips them.
pub const PR_REVIEW_WORKTREE_PREFIX: &str = "ad-pr-review-";

static SESSION_WT_SEQ: AtomicU64 = AtomicU64::new(0);

const BINARY_PROBE_BYTES: usize = 8192;

/// Handle describing a prepared git worktree directory and its checked-out branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeHandle {
    pub path: PathBuf,
    pub branch: String,
}

/// Summary of unmerged files produced by a conflicting git merge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictSummary {
    pub files: Vec<String>,
    pub has_binary: bool,
    pub has_delete_modify: bool,
}

impl ConflictSummary {
    /// Returns `true` when the conflict touches 1–3 text files with no binary or delete/modify conflicts.
    pub fn is_minor(&self) -> bool {
        !self.files.is_empty()
            && self.files.len() <= 3
            && !self.has_binary
            && !self.has_delete_modify
    }
}

/// Result of attempting to merge a step branch or feature branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeOutcome {
    Merged,
    Conflict(ConflictSummary),
}

/// Validates a path/branch segment so it contains only `[a-zA-Z0-9_-]` and cannot traverse directories.
pub fn sanitize_segment(raw: &str) -> Result<String, CoreError> {
    if raw.is_empty() {
        return Err(CoreError::Git("worktree segment must not be empty".into()));
    }
    if raw.contains("..")
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(CoreError::Git(format!(
            "invalid worktree segment '{raw}': only [a-zA-Z0-9_-] is allowed"
        )));
    }
    Ok(raw.to_string())
}

/// Returns `(current_branch, is_dirty)` for `repo_root`.
///
/// Untracked entries for the internal `.worktrees` directory are ignored so managed worktrees
/// do not falsely mark the primary workspace dirty.
pub fn current_branch_and_dirty(repo_root: &Path) -> Result<(String, bool), CoreError> {
    let branch_out = match run_git_checked(repo_root, &["rev-parse", "--abbrev-ref", "HEAD"]) {
        Ok(output) => output,
        Err(err) => {
            if is_unborn_head(repo_root) {
                return Err(CoreError::Git(
                    "repository has no commits yet (HEAD is unborn); create an initial commit (e.g. `git commit -m \"initial commit\"`) before using worktrees".into(),
                ));
            }
            return Err(err);
        }
    };
    let branch = stdout_trimmed(&branch_out);
    if branch.is_empty() {
        return Err(CoreError::Git("failed to determine current branch".into()));
    }

    let status_out = run_git_checked(repo_root, &["status", "--porcelain"])?;
    let dirty = String::from_utf8_lossy(&status_out.stdout)
        .lines()
        .any(|line| !is_ignored_worktrees_status_line(line));
    Ok((branch, dirty))
}

fn is_unborn_head(repo_root: &Path) -> bool {
    let inside_work_tree = run_git(repo_root, &["rev-parse", "--is-inside-work-tree"])
        .map(|out| out.status.success())
        .unwrap_or(false);
    if !inside_work_tree {
        return false;
    }
    let has_symbolic_head = run_git(repo_root, &["symbolic-ref", "--quiet", "HEAD"])
        .map(|out| out.status.success())
        .unwrap_or(false);
    let has_head_commit = run_git(repo_root, &["rev-parse", "--verify", "--quiet", "HEAD"])
        .map(|out| out.status.success())
        .unwrap_or(false);
    has_symbolic_head && !has_head_commit
}

/// Ensures `feature_branch` exists at `HEAD` without switching the checked-out branch of `repo_root`.
pub fn ensure_feature_branch(repo_root: &Path, feature_branch: &str) -> Result<(), CoreError> {
    let branch = validate_branch_name(feature_branch)?;
    if !branch_exists(repo_root, branch)? {
        run_git_checked(repo_root, &["branch", branch, "HEAD"])?;
    }
    Ok(())
}

/// Prepares the integration worktree for `run_id` checked out on `feature_branch`.
pub fn prepare_integration_worktree(
    repo_root: &Path,
    run_id: &str,
    feature_branch: &str,
) -> Result<WorktreeHandle, CoreError> {
    let run_seg = sanitize_segment(run_id)?;
    let branch = validate_branch_name(feature_branch)?;
    ensure_feature_branch(repo_root, branch)?;

    let worktrees_dir = repo_root.join(WORKTREE_DIR_NAME);
    fs::create_dir_all(&worktrees_dir)?;

    let path = worktrees_dir.join(format!("{WORKTREE_PREFIX}{run_seg}-integration"));
    let path_str = path.to_string_lossy();
    run_git_checked(repo_root, &["worktree", "add", path_str.as_ref(), branch])?;

    Ok(WorktreeHandle {
        path,
        branch: branch.to_string(),
    })
}

/// Prepares an isolated step worktree branched from `feature_branch`.
pub fn prepare_step_worktree(
    repo_root: &Path,
    run_id: &str,
    step_id: &str,
    feature_branch: &str,
) -> Result<WorktreeHandle, CoreError> {
    let run_seg = sanitize_segment(run_id)?;
    let step_seg = sanitize_segment(step_id)?;
    let base_branch = validate_branch_name(feature_branch)?;
    ensure_feature_branch(repo_root, base_branch)?;

    let worktrees_dir = repo_root.join(WORKTREE_DIR_NAME);
    fs::create_dir_all(&worktrees_dir)?;

    let path = worktrees_dir.join(format!("{WORKTREE_PREFIX}{run_seg}-{step_seg}"));
    let step_branch = format!("{WORKTREE_PREFIX}{run_seg}/{step_seg}");
    let path_str = path.to_string_lossy();

    if branch_exists(repo_root, &step_branch)? {
        run_git_checked(
            repo_root,
            &["worktree", "add", path_str.as_ref(), &step_branch],
        )?;
    } else {
        run_git_checked(
            repo_root,
            &[
                "worktree",
                "add",
                "-b",
                &step_branch,
                path_str.as_ref(),
                base_branch,
            ],
        )?;
    }

    Ok(WorktreeHandle {
        path,
        branch: step_branch,
    })
}

/// Generates an 8-character lowercase hex key guaranteed to pass [`sanitize_segment`].
pub fn generate_session_worktree_key() -> String {
    let seq = SESSION_WT_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let mixed = (nanos.rotate_left(13) ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15)) & 0xFFFF_FFFF;
    format!("{mixed:08x}")
}

/// Prepares an isolated worktree for a regular session branched from the current `HEAD` branch
/// without switching the checked-out branch of `repo_root`.
///
/// Returns `(handle, base_branch)`. Rejects non-git directories, detached `HEAD`, invalid
/// segment/branch names, and already-existing target branches.
pub fn prepare_session_worktree(
    repo_root: &Path,
    session_key: &str,
    branch_name: Option<&str>,
) -> Result<(WorktreeHandle, String), CoreError> {
    let key_seg = sanitize_segment(session_key)?;
    let (base_branch, _dirty) = current_branch_and_dirty(repo_root)?;
    if base_branch == "HEAD" {
        return Err(CoreError::Git(
            "cannot isolate worktree from detached HEAD; checkout a branch first".into(),
        ));
    }

    let target_branch = match branch_name.map(str::trim).filter(|s| !s.is_empty()) {
        Some(custom) => validate_branch_name(custom)?.to_string(),
        None => format!("ad/session-{key_seg}"),
    };
    if branch_exists(repo_root, &target_branch)? {
        return Err(CoreError::Git(format!(
            "branch '{target_branch}' already exists"
        )));
    }

    let worktrees_dir = repo_root.join(WORKTREE_DIR_NAME);
    fs::create_dir_all(&worktrees_dir)?;

    let path = worktrees_dir.join(format!("{SESSION_WORKTREE_PREFIX}{key_seg}"));
    let path_str = path.to_string_lossy();
    run_git_checked(
        repo_root,
        &[
            "worktree",
            "add",
            "-b",
            &target_branch,
            path_str.as_ref(),
            "HEAD",
        ],
    )?;

    Ok((
        WorktreeHandle {
            path,
            branch: target_branch,
        },
        base_branch,
    ))
}

/// Stages and commits all changes in `worktree_path` if it has uncommitted modifications.
/// Returns `Ok(true)` when a commit was created and `Ok(false)` when already clean.
pub fn commit_all_if_dirty(worktree_path: &Path, message: &str) -> Result<bool, CoreError> {
    let status_out = run_git_checked(worktree_path, &["status", "--porcelain"])?;
    if stdout_trimmed(&status_out).is_empty() {
        return Ok(false);
    }
    run_git_checked(worktree_path, &["add", "-A"])?;
    run_git_checked(worktree_path, &["commit", "-m", message])?;
    Ok(true)
}

/// Merges `step_branch` into the integration worktree using `--no-ff --no-edit`.
pub fn merge_step_into_integration(
    integration_path: &Path,
    step_branch: &str,
) -> Result<MergeOutcome, CoreError> {
    let branch = validate_branch_name(step_branch)?;
    let output = run_git(integration_path, &["merge", "--no-ff", "--no-edit", branch])?;
    if output.status.success() {
        return Ok(MergeOutcome::Merged);
    }

    let summary = collect_conflict_summary(integration_path)?;
    if !summary.files.is_empty() {
        return Ok(MergeOutcome::Conflict(summary));
    }

    Err(git_failure("merge", &output))
}

/// Aborts an in-progress merge inside `integration_path`.
pub fn abort_merge(integration_path: &Path) -> Result<(), CoreError> {
    run_git_checked(integration_path, &["merge", "--abort"])?;
    Ok(())
}

/// Removes the worktree referenced by `handle`, prunes stale metadata, and optionally deletes its branch.
pub fn remove_worktree_and_branch(
    repo_root: &Path,
    handle: &WorktreeHandle,
    delete_branch: bool,
) -> Result<(), CoreError> {
    let path_str = handle.path.to_string_lossy();
    run_git_checked(
        repo_root,
        &["worktree", "remove", "--force", path_str.as_ref()],
    )?;
    let _ = run_git(repo_root, &["worktree", "prune"]);

    if delete_branch && branch_exists(repo_root, &handle.branch)? {
        run_git_checked(repo_root, &["branch", "-D", &handle.branch])?;
    }
    Ok(())
}

/// Merges `feature_branch` into `base_branch` in `repo_root`.
///
/// Rejects dirty primary workspaces and automatically aborts on conflict.
pub fn merge_feature_into_base(
    repo_root: &Path,
    base_branch: &str,
    feature_branch: &str,
) -> Result<MergeOutcome, CoreError> {
    let base = validate_branch_name(base_branch)?;
    let feature = validate_branch_name(feature_branch)?;

    let (current_branch, dirty) = current_branch_and_dirty(repo_root)?;
    if dirty {
        return Err(CoreError::Git(
            "working tree is dirty; commit or stash changes before merging".into(),
        ));
    }

    if current_branch != base {
        run_git_checked(repo_root, &["checkout", base])?;
    }

    let output = run_git(repo_root, &["merge", "--no-ff", "--no-edit", feature])?;
    if output.status.success() {
        return Ok(MergeOutcome::Merged);
    }

    let summary = collect_conflict_summary(repo_root)?;
    if !summary.files.is_empty() {
        abort_merge(repo_root)?;
        return Ok(MergeOutcome::Conflict(summary));
    }

    Err(git_failure("merge", &output))
}

/// Prepares an isolated detached worktree for reviewing a PR/MR at `.worktrees/ad-pr-review-{review_id}`.
///
/// Fetches `refs/pull/{pr_number}/head` (GitHub) or `refs/merge-requests/{pr_number}/head` (GitLab)
/// from `origin` with `GIT_TERMINAL_PROMPT=0` without altering `repo_root`'s branch or index.
/// Any `secret_to_redact` value is redacted from git stderr/stdout error output.
pub fn prepare_pr_review_worktree(
    repo_root: &Path,
    review_id: &str,
    provider: GitProvider,
    pr_number: i64,
    secret_to_redact: Option<&str>,
) -> Result<PathBuf, CoreError> {
    let review_seg = sanitize_segment(review_id)?;
    if pr_number <= 0 {
        return Err(CoreError::Git(format!(
            "PR/MR number must be positive, got {pr_number}"
        )));
    }

    let remote_ref = pr_review_remote_ref(provider, pr_number);
    run_git_non_interactive_checked(
        repo_root,
        &["fetch", "--no-tags", "origin", &remote_ref],
        secret_to_redact,
    )?;

    let worktrees_dir = repo_root.join(WORKTREE_DIR_NAME);
    fs::create_dir_all(&worktrees_dir)?;

    let path = worktrees_dir.join(format!("{PR_REVIEW_WORKTREE_PREFIX}{review_seg}"));
    let path_str = path.to_string_lossy();
    run_git_non_interactive_checked(
        repo_root,
        &[
            "worktree",
            "add",
            "--detach",
            path_str.as_ref(),
            "FETCH_HEAD",
        ],
        secret_to_redact,
    )?;

    Ok(path)
}

/// Force-removes a detached PR review worktree under `.worktrees/ad-pr-review-*` and prunes git
/// worktree metadata. Falls back to `remove_dir_all` only for validated paths inside
/// `.worktrees/ad-pr-review-*` (never following symlinks).
pub fn remove_pr_review_worktree(repo_root: &Path, worktree_path: &Path) -> Result<(), CoreError> {
    let target = validate_pr_review_worktree_path(repo_root, worktree_path)?;
    remove_worktree_entry(repo_root, &target)?;
    let _ = run_git_non_interactive(repo_root, &["worktree", "prune"]);
    Ok(())
}

/// Sweeps leftover `.worktrees/ad-pr-review-*` directories and prunes git worktree metadata
/// without touching session (`ad-session-*`) or workflow worktrees.
pub fn sweep_stale_pr_review_worktrees(repo_root: &Path) -> Result<usize, CoreError> {
    let worktrees_dir = repo_root.join(WORKTREE_DIR_NAME);
    if !worktrees_dir.exists() {
        return Ok(0);
    }

    let mut removed = 0usize;
    for entry in fs::read_dir(&worktrees_dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with(PR_REVIEW_WORKTREE_PREFIX) {
            continue;
        }
        remove_worktree_entry(repo_root, &entry.path())?;
        removed = removed.saturating_add(1);
    }

    let _ = run_git_non_interactive(repo_root, &["worktree", "prune"]);
    Ok(removed)
}

/// Removes `.worktrees/ad-*` entries that do not belong to any run ID in `active_run_ids`.
///
/// Standalone session (`ad-session-*`) and PR review (`ad-pr-review-*`) worktrees are preserved.
pub fn cleanup_orphan_worktrees(
    repo_root: &Path,
    active_run_ids: &HashSet<String>,
) -> Result<usize, CoreError> {
    let worktrees_dir = repo_root.join(WORKTREE_DIR_NAME);
    if !worktrees_dir.exists() {
        return Ok(0);
    }

    let active_segments: Vec<String> = active_run_ids
        .iter()
        .filter_map(|id| sanitize_segment(id).ok())
        .collect();

    let mut removed = 0usize;
    for entry in fs::read_dir(&worktrees_dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with(WORKTREE_PREFIX)
            || name.starts_with(SESSION_WORKTREE_PREFIX)
            || name.starts_with(PR_REVIEW_WORKTREE_PREFIX)
        {
            continue;
        }
        let is_active = active_segments.iter().any(|seg| {
            let exact = format!("{WORKTREE_PREFIX}{seg}");
            let with_dash = format!("{exact}-");
            name == exact || name.starts_with(&with_dash)
        });
        if is_active {
            continue;
        }

        let path = entry.path();
        let path_str = path.to_string_lossy();
        let _ = run_git(
            repo_root,
            &["worktree", "remove", "--force", path_str.as_ref()],
        );
        if path.exists() {
            if path.is_dir() {
                fs::remove_dir_all(&path)?;
            } else {
                fs::remove_file(&path)?;
            }
        }
        removed = removed.saturating_add(1);
    }

    if removed > 0 {
        let _ = run_git(repo_root, &["worktree", "prune"]);
    }
    Ok(removed)
}

fn validate_branch_name(raw: &str) -> Result<&str, CoreError> {
    if raw.is_empty()
        || raw.starts_with('-')
        || raw.ends_with('/')
        || raw.ends_with(".lock")
        || raw.contains("..")
        || raw.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(CoreError::Git(format!("invalid git branch name '{raw}'")));
    }
    Ok(raw)
}

pub(crate) fn is_ignored_worktrees_status_line(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("?? ") else {
        return false;
    };
    let trimmed = rest.trim();
    trimmed == WORKTREE_DIR_NAME || trimmed == format!("{WORKTREE_DIR_NAME}/")
}

fn branch_exists(repo_root: &Path, branch: &str) -> Result<bool, CoreError> {
    let full_ref = format!("refs/heads/{branch}");
    let output = run_git(repo_root, &["show-ref", "--verify", "--quiet", &full_ref])?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(git_failure("show-ref", &output)),
    }
}

fn collect_conflict_summary(repo_root: &Path) -> Result<ConflictSummary, CoreError> {
    let files_out = run_git_checked(repo_root, &["diff", "--name-only", "--diff-filter=U"])?;
    let files: Vec<String> = String::from_utf8_lossy(&files_out.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToString::to_string)
        .collect();

    let status_out = run_git_checked(repo_root, &["status", "--porcelain"])?;
    let has_delete_modify = String::from_utf8_lossy(&status_out.stdout)
        .lines()
        .any(|line| {
            let mut chars = line.chars();
            let Some(x) = chars.next() else {
                return false;
            };
            let Some(y) = chars.next() else {
                return false;
            };
            matches!((x, y), ('D', 'U') | ('U', 'D') | ('D', 'D'))
        });

    let numstat_out = run_git_checked(repo_root, &["diff", "--numstat"])?;
    let has_binary_numstat = String::from_utf8_lossy(&numstat_out.stdout)
        .lines()
        .any(|line| line.starts_with("-\t-\t"));
    let has_binary_probe = files
        .iter()
        .any(|rel| file_contains_nul(&repo_root.join(rel)));

    Ok(ConflictSummary {
        files,
        has_binary: has_binary_numstat || has_binary_probe,
        has_delete_modify,
    })
}

fn file_contains_nul(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut buf = [0u8; BINARY_PROBE_BYTES];
    let Ok(read) = file.read(&mut buf) else {
        return false;
    };
    buf[..read].contains(&0)
}

fn run_git(cwd: &Path, args: &[&str]) -> Result<Output, CoreError> {
    Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .output()
        .map_err(CoreError::Io)
}

fn run_git_checked(cwd: &Path, args: &[&str]) -> Result<Output, CoreError> {
    let output = run_git(cwd, args)?;
    if output.status.success() {
        return Ok(output);
    }
    let op = args.first().copied().unwrap_or("git");
    Err(git_failure(op, &output))
}

fn stdout_trimmed(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn pr_review_remote_ref(provider: GitProvider, pr_number: i64) -> String {
    match provider {
        GitProvider::Github => format!("refs/pull/{pr_number}/head"),
        GitProvider::Gitlab => format!("refs/merge-requests/{pr_number}/head"),
    }
}

fn run_git_non_interactive(cwd: &Path, args: &[&str]) -> Result<Output, CoreError> {
    Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()
        .map_err(CoreError::Io)
}

fn git_failure_redacted(op: &str, output: &Output, secret_to_redact: Option<&str>) -> CoreError {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let detail = match (stderr.is_empty(), stdout.is_empty()) {
        (false, false) => format!("{stderr}\n{stdout}"),
        (false, true) => stderr,
        (true, false) => stdout,
        (true, true) => String::new(),
    };
    let raw = format!("git {op} failed: {detail}");
    match secret_to_redact.filter(|s| !s.trim().is_empty()) {
        Some(secret) => CoreError::Git(redact_token(&raw, secret)),
        None => CoreError::Git(raw),
    }
}

fn run_git_non_interactive_checked(
    cwd: &Path,
    args: &[&str],
    secret_to_redact: Option<&str>,
) -> Result<Output, CoreError> {
    let output = run_git_non_interactive(cwd, args)?;
    if output.status.success() {
        return Ok(output);
    }
    let op = args.first().copied().unwrap_or("git");
    Err(git_failure_redacted(op, &output, secret_to_redact))
}

fn canonicalize_best_effort(path: &Path) -> PathBuf {
    if let Ok(canon) = fs::canonicalize(path) {
        return canon;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name())
        && let Ok(canon_parent) = fs::canonicalize(parent)
    {
        return canon_parent.join(name);
    }
    path.to_path_buf()
}

fn validate_pr_review_worktree_path(
    repo_root: &Path,
    worktree_path: &Path,
) -> Result<PathBuf, CoreError> {
    let invalid = || {
        CoreError::Git(format!(
            "refusing to remove worktree outside {WORKTREE_DIR_NAME}/{PR_REVIEW_WORKTREE_PREFIX}*: {}",
            worktree_path.display()
        ))
    };

    let Some(Component::Normal(os_name)) = worktree_path.components().next_back() else {
        return Err(invalid());
    };
    let Some(name) = os_name.to_str() else {
        return Err(invalid());
    };
    let Some(suffix) = name.strip_prefix(PR_REVIEW_WORKTREE_PREFIX) else {
        return Err(invalid());
    };
    if suffix.is_empty() || name.contains("..") || name.contains('/') || name.contains('\\') {
        return Err(invalid());
    }

    let Some(parent) = worktree_path.parent() else {
        return Err(invalid());
    };
    let expected_parent = repo_root.join(WORKTREE_DIR_NAME);
    if canonicalize_best_effort(parent) != canonicalize_best_effort(&expected_parent) {
        return Err(invalid());
    }

    Ok(expected_parent.join(name))
}

fn remove_worktree_entry(repo_root: &Path, path: &Path) -> Result<(), CoreError> {
    let path_str = path.to_string_lossy();
    let _ = run_git_non_interactive(
        repo_root,
        &["worktree", "remove", "--force", path_str.as_ref()],
    );
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.is_dir() && !meta.file_type().is_symlink() {
            fs::remove_dir_all(path)?;
        } else {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}

fn git_failure(op: &str, output: &Output) -> CoreError {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let detail = if !stderr.is_empty() { stderr } else { stdout };
    CoreError::Git(format!("git {op} failed: {detail}"))
}

/// Returns the unified git diff comparing `base_branch` to `feature_branch` without mutating
/// the repository working tree or checking out either branch.
pub fn diff_feature_against_base(
    repo_root: &Path,
    base_branch: &str,
    feature_branch: &str,
) -> Result<String, CoreError> {
    validate_branch_name(base_branch)?;
    validate_branch_name(feature_branch)?;
    let range = format!("{base_branch}..{feature_branch}");
    let out = run_git_checked(repo_root, &["diff", &range])?;
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempGitRepo {
        path: PathBuf,
    }

    impl TempGitRepo {
        fn new(label: &str) -> Self {
            let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir_name = format!(
                "agent-desk-worktree-test-{}-{}-{seq}",
                label,
                std::process::id()
            );
            let path = std::env::temp_dir().join(dir_name);
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp repo dir");

            let repo = Self { path };
            repo.git(&["init", "-b", "main"]);
            repo.git(&["config", "user.email", "test@agent-desk.local"]);
            repo.git(&["config", "user.name", "Agent Desk Test"]);
            repo.write_file("README.md", "initial\n");
            repo.git(&["add", "README.md"]);
            repo.git(&["commit", "-m", "initial commit"]);
            repo
        }

        fn path(&self) -> &Path {
            &self.path
        }

        fn write_file(&self, rel: &str, content: &str) {
            let full = self.path.join(rel);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent).expect("create parent dir");
            }
            fs::write(full, content).expect("write file");
        }

        fn read_file(&self, rel: &str) -> String {
            fs::read_to_string(self.path.join(rel)).expect("read file")
        }

        fn git(&self, args: &[&str]) -> String {
            let output = Command::new("git")
                .arg("-C")
                .arg(&self.path)
                .args(args)
                .output()
                .expect("run git");
            assert!(
                output.status.success(),
                "git {:?} failed: stdout={} stderr={}",
                args,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        }
    }

    impl Drop for TempGitRepo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn test_sanitize_segment_blocks_path_traversal() {
        assert!(sanitize_segment("../evil").is_err());
        assert!(sanitize_segment("a/b").is_err());
        assert!(sanitize_segment("").is_err());
        assert!(sanitize_segment("foo..bar").is_err());
        assert_eq!(sanitize_segment("run_1-alpha").unwrap(), "run_1-alpha");
    }

    #[test]
    fn test_parallel_worktrees_merge_cleanly_without_touching_main() {
        let repo = TempGitRepo::new("parallel");
        let feature_branch = "feat/wave1-test";
        let run_id = "run-42";

        let integration =
            prepare_integration_worktree(repo.path(), run_id, feature_branch).unwrap();
        let step_a = prepare_step_worktree(repo.path(), run_id, "step-a", feature_branch).unwrap();
        let step_b = prepare_step_worktree(repo.path(), run_id, "step-b", feature_branch).unwrap();

        fs::write(step_a.path.join("a.txt"), "from step a\n").unwrap();
        assert!(commit_all_if_dirty(&step_a.path, "step a change").unwrap());

        fs::write(step_b.path.join("b.txt"), "from step b\n").unwrap();
        assert!(commit_all_if_dirty(&step_b.path, "step b change").unwrap());

        assert_eq!(
            merge_step_into_integration(&integration.path, &step_a.branch).unwrap(),
            MergeOutcome::Merged
        );
        assert_eq!(
            merge_step_into_integration(&integration.path, &step_b.branch).unwrap(),
            MergeOutcome::Merged
        );

        let (branch, dirty) = current_branch_and_dirty(repo.path()).unwrap();
        assert_eq!(branch, "main");
        assert!(!dirty);
        assert!(!repo.path().join("a.txt").exists());
        assert!(!repo.path().join("b.txt").exists());
        assert_eq!(
            fs::read_to_string(integration.path.join("a.txt")).unwrap(),
            "from step a\n"
        );
        assert_eq!(
            fs::read_to_string(integration.path.join("b.txt")).unwrap(),
            "from step b\n"
        );

        remove_worktree_and_branch(repo.path(), &step_a, true).unwrap();
        remove_worktree_and_branch(repo.path(), &step_b, true).unwrap();
        remove_worktree_and_branch(repo.path(), &integration, false).unwrap();

        assert_eq!(
            merge_feature_into_base(repo.path(), "main", feature_branch).unwrap(),
            MergeOutcome::Merged
        );
        assert_eq!(repo.read_file("a.txt"), "from step a\n");
        assert_eq!(repo.read_file("b.txt"), "from step b\n");
    }

    #[test]
    fn test_merge_detects_minor_conflict_on_same_line() {
        let repo = TempGitRepo::new("conflict");
        let feature_branch = "feat/conflict-test";
        let run_id = "run-99";

        let integration =
            prepare_integration_worktree(repo.path(), run_id, feature_branch).unwrap();
        let step_a = prepare_step_worktree(repo.path(), run_id, "step-a", feature_branch).unwrap();
        let step_b = prepare_step_worktree(repo.path(), run_id, "step-b", feature_branch).unwrap();

        fs::write(step_a.path.join("README.md"), "change from a\n").unwrap();
        assert!(commit_all_if_dirty(&step_a.path, "step a edits README").unwrap());

        fs::write(step_b.path.join("README.md"), "change from b\n").unwrap();
        assert!(commit_all_if_dirty(&step_b.path, "step b edits README").unwrap());

        assert_eq!(
            merge_step_into_integration(&integration.path, &step_a.branch).unwrap(),
            MergeOutcome::Merged
        );
        let outcome = merge_step_into_integration(&integration.path, &step_b.branch).unwrap();
        match outcome {
            MergeOutcome::Conflict(summary) => {
                assert!(summary.is_minor());
                assert_eq!(summary.files.len(), 1);
                assert_eq!(summary.files[0], "README.md");
                assert!(!summary.has_binary);
                assert!(!summary.has_delete_modify);
            }
            MergeOutcome::Merged => panic!("expected merge conflict"),
        }

        abort_merge(&integration.path).unwrap();
        let (_, dirty) = current_branch_and_dirty(&integration.path).unwrap();
        assert!(!dirty);
    }

    #[test]
    fn test_merge_feature_into_base_rejects_dirty_workspace() {
        let repo = TempGitRepo::new("dirty");
        let feature_branch = "feat/dirty-test";
        ensure_feature_branch(repo.path(), feature_branch).unwrap();

        repo.write_file("README.md", "uncommitted change\n");
        let result = merge_feature_into_base(repo.path(), "main", feature_branch);
        assert!(result.is_err());
    }

    #[test]
    fn test_cleanup_orphan_worktrees_only_removes_ad_prefixed_inactive_entries() {
        let repo = TempGitRepo::new("cleanup");
        let worktrees_dir = repo.path().join(WORKTREE_DIR_NAME);
        fs::create_dir_all(&worktrees_dir).unwrap();

        let active_dir = worktrees_dir.join("ad-run-active-step-1");
        let orphan_dir = worktrees_dir.join("ad-run-old-step-1");
        let foreign_dir = worktrees_dir.join("custom-user-worktree");
        fs::create_dir_all(&active_dir).unwrap();
        fs::create_dir_all(&orphan_dir).unwrap();
        fs::create_dir_all(&foreign_dir).unwrap();

        let mut active_runs = HashSet::new();
        active_runs.insert("run-active".to_string());

        let removed = cleanup_orphan_worktrees(repo.path(), &active_runs).unwrap();
        assert_eq!(removed, 1);
        assert!(active_dir.exists());
        assert!(!orphan_dir.exists());
        assert!(foreign_dir.exists());
    }

    #[test]
    fn test_diff_feature_against_base_returns_unified_diff() {
        let repo = TempGitRepo::new("diff-base");
        ensure_feature_branch(repo.path(), "feat/diff-test").unwrap();
        let integration =
            prepare_integration_worktree(repo.path(), "run-diff-1", "feat/diff-test").unwrap();
        fs::write(integration.path.join("hello.txt"), "hello world\n").unwrap();
        assert!(commit_all_if_dirty(&integration.path, "add hello").unwrap());

        let diff = diff_feature_against_base(repo.path(), "main", "feat/diff-test").unwrap();
        assert!(diff.contains("hello.txt"));
        assert!(diff.contains("+hello world"));
    }

    #[test]
    fn prepare_session_worktree_creates_branch_and_dir_without_switching_repo_head() {
        let repo = TempGitRepo::new("sess-wt-basic");
        let (handle, base_branch) =
            prepare_session_worktree(repo.path(), "abc12345", None).unwrap();
        assert_eq!(base_branch, "main");
        assert_eq!(handle.branch, "ad/session-abc12345");
        assert_eq!(
            handle.path,
            repo.path()
                .join(WORKTREE_DIR_NAME)
                .join("ad-session-abc12345")
        );
        assert!(handle.path.exists());
        let (repo_branch, dirty) = current_branch_and_dirty(repo.path()).unwrap();
        assert_eq!(repo_branch, "main");
        assert!(!dirty);
    }

    #[test]
    fn prepare_session_worktree_respects_custom_branch_name() {
        let repo = TempGitRepo::new("sess-wt-custom");
        let (handle, base_branch) =
            prepare_session_worktree(repo.path(), "k2", Some("feat/my-task")).unwrap();
        assert_eq!(base_branch, "main");
        assert_eq!(handle.branch, "feat/my-task");
        assert!(handle.path.exists());
    }

    #[test]
    fn prepare_session_worktree_rejects_non_git_dir() {
        let dir =
            std::env::temp_dir().join(format!("ad-non-git-{}", generate_session_worktree_key()));
        fs::create_dir_all(&dir).unwrap();
        let err = prepare_session_worktree(&dir, "k1", None).unwrap_err();
        let _ = fs::remove_dir_all(&dir);
        assert!(matches!(err, CoreError::Git(_)));
    }

    #[test]
    fn prepare_session_worktree_rejects_invalid_segment() {
        let repo = TempGitRepo::new("sess-wt-invalid-seg");
        let err = prepare_session_worktree(repo.path(), "../escape", None).unwrap_err();
        assert!(matches!(err, CoreError::Git(_)));
    }

    #[test]
    fn prepare_session_worktree_rejects_detached_head() {
        let repo = TempGitRepo::new("sess-wt-detached");
        run_git_checked(repo.path(), &["checkout", "--detach", "HEAD"]).unwrap();
        let err = prepare_session_worktree(repo.path(), "k1", None).unwrap_err();
        assert!(matches!(err, CoreError::Git(msg) if msg.contains("detached")));
    }

    #[test]
    fn prepare_session_worktree_rejects_existing_branch() {
        let repo = TempGitRepo::new("sess-wt-dup-branch");
        ensure_feature_branch(repo.path(), "feat/taken").unwrap();
        let err = prepare_session_worktree(repo.path(), "k1", Some("feat/taken")).unwrap_err();
        assert!(matches!(err, CoreError::Git(_)));
        assert!(
            !repo
                .path()
                .join(WORKTREE_DIR_NAME)
                .join("ad-session-k1")
                .exists()
        );
    }

    #[test]
    fn test_cleanup_orphan_worktrees_preserves_session_worktrees() {
        let repo = TempGitRepo::new("cleanup-preserves-session");
        let worktrees_dir = repo.path().join(WORKTREE_DIR_NAME);
        fs::create_dir_all(&worktrees_dir).unwrap();

        let session_dir = worktrees_dir.join("ad-session-abc12345");
        let orphan_dag_dir = worktrees_dir.join("ad-run-old-step-1");
        fs::create_dir_all(&session_dir).unwrap();
        fs::create_dir_all(&orphan_dag_dir).unwrap();

        let removed = cleanup_orphan_worktrees(repo.path(), &HashSet::new()).unwrap();
        assert_eq!(removed, 1);
        assert!(session_dir.exists());
        assert!(!orphan_dag_dir.exists());
    }

    #[test]
    fn generate_session_worktree_key_returns_unique_valid_segments() {
        let k1 = generate_session_worktree_key();
        let k2 = generate_session_worktree_key();
        assert_eq!(k1.len(), 8);
        assert_eq!(k2.len(), 8);
        assert_ne!(k1, k2);
        assert!(sanitize_segment(&k1).is_ok());
        assert!(sanitize_segment(&k2).is_ok());
    }

    #[test]
    fn current_branch_and_dirty_reports_unborn_head_clearly() {
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "agent-desk-worktree-test-unborn-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp repo dir");
        let output = Command::new("git")
            .arg("-C")
            .arg(&path)
            .args(["init", "-b", "main"])
            .output()
            .expect("git init");
        assert!(output.status.success());

        let err = current_branch_and_dirty(&path).unwrap_err();
        let _ = fs::remove_dir_all(&path);

        assert!(
            matches!(err, CoreError::Git(ref msg) if msg.contains("no commits yet") && msg.contains("initial commit")),
            "expected clear unborn HEAD message, got: {err}"
        );
    }

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "agent-desk-worktree-test-{label}-{}-{seq}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    struct TempBareRemote {
        path: PathBuf,
    }

    impl TempBareRemote {
        fn new(label: &str) -> Self {
            let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "agent-desk-bare-remote-{label}-{}-{seq}.git",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create bare remote dir");
            let output = Command::new("git")
                .arg("-C")
                .arg(&path)
                .args(["init", "--bare", "-b", "main"])
                .output()
                .expect("init bare remote");
            assert!(
                output.status.success(),
                "git init --bare failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempBareRemote {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn git_in(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {:?} failed: stdout={} stderr={}",
            args,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn setup_repo_with_pr_mr_remote(label: &str) -> (TempGitRepo, TempBareRemote, String, String) {
        let remote = TempBareRemote::new(label);
        let repo = TempGitRepo::new(label);
        let remote_str = remote.path().to_string_lossy().to_string();

        repo.git(&["remote", "add", "origin", &remote_str]);
        repo.git(&["push", "-u", "origin", "main"]);

        let seed = TempDir::new(&format!("{label}-seed"));
        let seed_str = seed.path().to_string_lossy().to_string();
        let clone_out = Command::new("git")
            .args(["clone", &remote_str, &seed_str])
            .output()
            .expect("clone bare remote");
        assert!(
            clone_out.status.success(),
            "git clone failed: {}",
            String::from_utf8_lossy(&clone_out.stderr)
        );
        git_in(
            seed.path(),
            &["config", "user.email", "seed@agent-desk.local"],
        );
        git_in(seed.path(), &["config", "user.name", "Agent Desk Seed"]);

        git_in(seed.path(), &["checkout", "-b", "pr-7"]);
        fs::write(seed.path().join("pr7.txt"), "github pr 7\n").unwrap();
        git_in(seed.path(), &["add", "pr7.txt"]);
        git_in(seed.path(), &["commit", "-m", "add pr7"]);
        let pr7_sha = git_in(seed.path(), &["rev-parse", "HEAD"]);
        git_in(seed.path(), &["push", "origin", "HEAD:refs/pull/7/head"]);

        git_in(seed.path(), &["checkout", "main"]);
        git_in(seed.path(), &["checkout", "-b", "mr-9"]);
        fs::write(seed.path().join("mr9.txt"), "gitlab mr 9\n").unwrap();
        git_in(seed.path(), &["add", "mr9.txt"]);
        git_in(seed.path(), &["commit", "-m", "add mr9"]);
        let mr9_sha = git_in(seed.path(), &["rev-parse", "HEAD"]);
        git_in(
            seed.path(),
            &["push", "origin", "HEAD:refs/merge-requests/9/head"],
        );

        (repo, remote, pr7_sha, mr9_sha)
    }

    #[test]
    fn prepare_pr_review_worktree_fetches_github_and_gitlab_refs_without_touching_primary() {
        let (repo, _remote, pr7_sha, mr9_sha) = setup_repo_with_pr_mr_remote("pr-mr-fetch");

        repo.write_file("staged.txt", "staged content\n");
        repo.git(&["add", "staged.txt"]);
        repo.write_file("README.md", "dirty local edit\n");
        repo.write_file("untracked.txt", "untracked content\n");

        let gh_path =
            prepare_pr_review_worktree(repo.path(), "gh-7", GitProvider::Github, 7, None).unwrap();
        let gl_path =
            prepare_pr_review_worktree(repo.path(), "gl-9", GitProvider::Gitlab, 9, None).unwrap();

        assert_eq!(
            gh_path,
            repo.path()
                .join(WORKTREE_DIR_NAME)
                .join(format!("{PR_REVIEW_WORKTREE_PREFIX}gh-7"))
        );
        assert_eq!(
            gl_path,
            repo.path()
                .join(WORKTREE_DIR_NAME)
                .join(format!("{PR_REVIEW_WORKTREE_PREFIX}gl-9"))
        );

        assert_eq!(
            git_in(&gh_path, &["rev-parse", "--abbrev-ref", "HEAD"]),
            "HEAD"
        );
        assert_eq!(git_in(&gh_path, &["rev-parse", "HEAD"]), pr7_sha);
        assert_eq!(
            fs::read_to_string(gh_path.join("pr7.txt")).unwrap(),
            "github pr 7\n"
        );

        assert_eq!(
            git_in(&gl_path, &["rev-parse", "--abbrev-ref", "HEAD"]),
            "HEAD"
        );
        assert_eq!(git_in(&gl_path, &["rev-parse", "HEAD"]), mr9_sha);
        assert_eq!(
            fs::read_to_string(gl_path.join("mr9.txt")).unwrap(),
            "gitlab mr 9\n"
        );

        let (branch, dirty) = current_branch_and_dirty(repo.path()).unwrap();
        assert_eq!(branch, "main");
        assert!(dirty);
        assert_eq!(repo.git(&["diff", "--cached", "--name-only"]), "staged.txt");
        assert_eq!(repo.read_file("README.md"), "dirty local edit\n");
        assert!(repo.path().join("untracked.txt").exists());
        assert!(!repo.path().join("pr7.txt").exists());
        assert!(!repo.path().join("mr9.txt").exists());

        remove_pr_review_worktree(repo.path(), &gh_path).unwrap();
        remove_pr_review_worktree(repo.path(), &gl_path).unwrap();
        assert!(!gh_path.exists());
        assert!(!gl_path.exists());

        let worktree_list = repo.git(&["worktree", "list", "--porcelain"]);
        assert!(!worktree_list.contains("ad-pr-review-gh-7"));
        assert!(!worktree_list.contains("ad-pr-review-gl-9"));
    }

    #[test]
    fn prepare_pr_review_worktree_rejects_invalid_review_id_and_non_positive_pr_number() {
        let repo = TempGitRepo::new("pr-mr-invalid");

        for bad_id in ["../escape", "a/b", "", "foo..bar"] {
            let err = prepare_pr_review_worktree(repo.path(), bad_id, GitProvider::Github, 7, None)
                .unwrap_err();
            assert!(
                matches!(err, CoreError::Git(_)),
                "expected CoreError::Git for review_id={bad_id:?}, got {err}"
            );
        }

        for bad_pr in [0, -3] {
            let err = prepare_pr_review_worktree(
                repo.path(),
                "valid-id",
                GitProvider::Gitlab,
                bad_pr,
                None,
            )
            .unwrap_err();
            assert!(
                matches!(err, CoreError::Git(_)),
                "expected CoreError::Git for pr_number={bad_pr}, got {err}"
            );
        }
    }

    #[test]
    fn prepare_pr_review_worktree_redacts_secret_from_git_errors() {
        let repo = TempGitRepo::new("pr-mr-redact");
        let secret = "ghp_secret_987654321";
        let bad_remote = format!("/nonexistent/pat-{secret}/repo.git");
        repo.git(&["remote", "add", "origin", &bad_remote]);

        let err = prepare_pr_review_worktree(
            repo.path(),
            "redact-1",
            GitProvider::Github,
            7,
            Some(secret),
        )
        .unwrap_err();
        let CoreError::Git(msg) = err else {
            panic!("expected CoreError::Git, got {err}");
        };
        assert!(!msg.contains(secret), "secret leaked in error: {msg}");
        assert!(
            msg.contains("[REDACTED]"),
            "expected redaction marker: {msg}"
        );

        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;

            let stdout_only = Output {
                status: std::process::ExitStatus::from_raw(128 << 8),
                stdout: format!("fatal stdout leak {secret}").into_bytes(),
                stderr: Vec::new(),
            };
            let CoreError::Git(msg) = git_failure_redacted("fetch", &stdout_only, Some(secret))
            else {
                panic!("expected CoreError::Git");
            };
            assert!(!msg.contains(secret), "secret leaked from stdout: {msg}");
            assert!(msg.contains("[REDACTED]"));

            let both_streams = Output {
                status: std::process::ExitStatus::from_raw(128 << 8),
                stdout: format!("stdout {secret}").into_bytes(),
                stderr: format!("stderr {secret}").into_bytes(),
            };
            let CoreError::Git(msg) = git_failure_redacted("fetch", &both_streams, Some(secret))
            else {
                panic!("expected CoreError::Git");
            };
            assert!(
                !msg.contains(secret),
                "secret leaked from combined output: {msg}"
            );
            assert!(msg.contains("stderr [REDACTED]"));
            assert!(msg.contains("stdout [REDACTED]"));
        }
    }

    #[test]
    fn remove_pr_review_worktree_handles_unregistered_fallback_and_blocks_outside_paths() {
        let repo = TempGitRepo::new("pr-mr-remove-guard");
        let worktrees_dir = repo.path().join(WORKTREE_DIR_NAME);
        let unreg = worktrees_dir.join(format!("{PR_REVIEW_WORKTREE_PREFIX}unregistered"));
        let session_dir = worktrees_dir.join(format!("{SESSION_WORKTREE_PREFIX}keep"));
        let workflow_dir = worktrees_dir.join("ad-run-1-step-1");
        fs::create_dir_all(unreg.join("nested")).unwrap();
        fs::write(unreg.join("nested/file.txt"), "stale").unwrap();
        fs::create_dir_all(&session_dir).unwrap();
        fs::create_dir_all(&workflow_dir).unwrap();

        remove_pr_review_worktree(repo.path(), &unreg).unwrap();
        assert!(!unreg.exists());

        let escaped = worktrees_dir
            .join(format!("{PR_REVIEW_WORKTREE_PREFIX}x"))
            .join("..")
            .join("..")
            .join("escape");
        for forbidden in [
            session_dir.as_path(),
            workflow_dir.as_path(),
            repo.path(),
            escaped.as_path(),
        ] {
            let err = remove_pr_review_worktree(repo.path(), forbidden).unwrap_err();
            assert!(
                matches!(err, CoreError::Git(_)),
                "expected refusal for {}, got {err}",
                forbidden.display()
            );
        }
        assert!(session_dir.exists());
        assert!(workflow_dir.exists());
        assert!(repo.path().exists());

        let missing = worktrees_dir.join(format!("{PR_REVIEW_WORKTREE_PREFIX}missing"));
        remove_pr_review_worktree(repo.path(), &missing).unwrap();
    }

    #[test]
    fn cleanup_orphan_worktrees_preserves_pr_review_and_sweep_cleans_only_pr_review() {
        let (repo, _remote, _pr7_sha, _mr9_sha) = setup_repo_with_pr_mr_remote("pr-mr-sweep");
        let worktrees_dir = repo.path().join(WORKTREE_DIR_NAME);

        let pr_wt =
            prepare_pr_review_worktree(repo.path(), "active-7", GitProvider::Github, 7, None)
                .unwrap();
        let stale_dir = worktrees_dir.join(format!("{PR_REVIEW_WORKTREE_PREFIX}stale-dir"));
        fs::create_dir_all(&stale_dir).unwrap();
        let (session_wt, _base) = prepare_session_worktree(repo.path(), "keep1234", None).unwrap();
        let orphan_dag_dir = worktrees_dir.join("ad-run-old-step-1");
        let custom_dir = worktrees_dir.join("custom");
        fs::create_dir_all(&orphan_dag_dir).unwrap();
        fs::create_dir_all(&custom_dir).unwrap();

        let removed_orphans = cleanup_orphan_worktrees(repo.path(), &HashSet::new()).unwrap();
        assert_eq!(removed_orphans, 1);
        assert!(!orphan_dag_dir.exists());
        assert!(pr_wt.exists());
        assert!(stale_dir.exists());
        assert!(session_wt.path.exists());
        assert!(custom_dir.exists());

        let keep_dag_dir = worktrees_dir.join("ad-run-keep-step-1");
        fs::create_dir_all(&keep_dag_dir).unwrap();

        let swept = sweep_stale_pr_review_worktrees(repo.path()).unwrap();
        assert_eq!(swept, 2);
        assert!(!pr_wt.exists());
        assert!(!stale_dir.exists());
        assert!(session_wt.path.exists());
        assert!(keep_dag_dir.exists());
        assert!(custom_dir.exists());

        let worktree_list = repo.git(&["worktree", "list", "--porcelain"]);
        assert!(!worktree_list.contains("ad-pr-review-active-7"));
        assert!(worktree_list.contains("ad-session-keep1234"));

        assert_eq!(sweep_stale_pr_review_worktrees(repo.path()).unwrap(), 0);
    }
}
