use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::models::CoreError;

pub mod branches;
pub mod commit;
pub(crate) mod exec;
pub mod graph;
pub mod staging;
pub mod stash;

pub use graph::{
    CommitGraphEntry, CommitGraphRow, CommitRefBadge, CommitRefKind, GraphEdge,
    compute_commit_graph_layout, parse_ref_decorations, parse_ref_decorations_with_remotes,
};
pub use staging::{
    build_hunk_patch, discard_file, discard_hunk, stage_all, stage_file, stage_hunk, unstage_all,
    unstage_file, unstage_hunk,
};

/// Branches treated as protected by default when preparing commits or pushing.
pub const PROTECTED_BRANCHES: &[&str] = &["main", "master"];

/// Number of commits a local branch is ahead of and behind its upstream branch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AheadBehind {
    pub ahead: u32,
    pub behind: u32,
}

/// Snapshot of a repository's branch, upstream tracking, and working-tree state.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitRepoStatus {
    pub repo_root: String,
    pub branch: Option<String>,
    pub detached_head: bool,
    pub head_oid: String,
    pub upstream: Option<String>,
    pub ahead_behind: AheadBehind,
    pub is_dirty: bool,
    pub staged_count: usize,
    pub unstaged_count: usize,
    pub untracked_count: usize,
    pub conflicted_count: usize,
    pub is_protected_branch: bool,
}

/// Errors returned by Git operations in `agent-desk-core`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitOpsError {
    NotGitRepo(String),
    InvalidPath(String),
    InvalidRef(String),
    Timeout(String),
    CommandFailed(String),
    SpawnFailed(String),
    Parse(String),
    Io(String),
    EmptyCommitMessage(String),
    NothingToCommit(String),
    NoUpstream(String),
    NonFastForward(String),
}

impl fmt::Display for GitOpsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotGitRepo(msg)
            | Self::InvalidPath(msg)
            | Self::InvalidRef(msg)
            | Self::Timeout(msg)
            | Self::CommandFailed(msg)
            | Self::SpawnFailed(msg)
            | Self::Parse(msg)
            | Self::Io(msg)
            | Self::EmptyCommitMessage(msg)
            | Self::NothingToCommit(msg)
            | Self::NoUpstream(msg)
            | Self::NonFastForward(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for GitOpsError {}

impl From<GitOpsError> for CoreError {
    fn from(err: GitOpsError) -> Self {
        CoreError::Git(err.to_string())
    }
}

impl From<CoreError> for GitOpsError {
    fn from(err: CoreError) -> Self {
        match err {
            CoreError::Io(err) => Self::Io(err.to_string()),
            CoreError::Git(msg) => Self::CommandFailed(msg),
            other => Self::CommandFailed(other.to_string()),
        }
    }
}

/// Returns `true` when `branch` is one of the protected default branches (`main` / `master`).
pub fn is_protected_branch(branch: &str) -> bool {
    PROTECTED_BRANCHES.contains(&branch.trim())
}

/// Reads ahead/behind counts for the current branch relative to its upstream.
///
/// Returns `AheadBehind::default()` when `HEAD` is unborn or detached, when no upstream is
/// configured, or when the lookup fails.
pub(crate) fn read_ahead_behind(repo_root: &Path, has_head: bool) -> AheadBehind {
    if !has_head {
        return AheadBehind::default();
    }
    let on_branch = matches!(
        exec::try_run_git_text(repo_root, &["symbolic-ref", "--quiet", "--short", "HEAD"]),
        Ok(Some(branch)) if !branch.is_empty()
    );
    if !on_branch {
        return AheadBehind::default();
    }
    let has_upstream = matches!(
        exec::try_run_git_text(
            repo_root,
            &[
                "rev-parse",
                "--abbrev-ref",
                "--symbolic-full-name",
                "@{upstream}",
            ],
        ),
        Ok(Some(name)) if !name.is_empty()
    );
    if !has_upstream {
        return AheadBehind::default();
    }
    match exec::run_git_text(
        repo_root,
        &["rev-list", "--left-right", "--count", "HEAD...@{upstream}"],
    ) {
        Ok(out) => parse_ahead_behind(&out).unwrap_or_default(),
        Err(_) => AheadBehind::default(),
    }
}

/// Reads the repository status for `workspace_path`, enforcing `allowed_roots` when supplied.
pub fn read_repo_status(
    workspace_path: &Path,
    allowed_roots: Option<&[PathBuf]>,
) -> Result<GitRepoStatus, GitOpsError> {
    let repo_root = exec::resolve_repo_root(workspace_path, allowed_roots)?;

    let branch = match exec::try_run_git_text(
        &repo_root,
        &["symbolic-ref", "--quiet", "--short", "HEAD"],
    )? {
        Some(branch) if !branch.is_empty() => Some(branch),
        _ => None,
    };

    let has_head = exec::has_head(&repo_root)?;
    let detached_head = has_head && branch.is_none();
    let head_oid = if has_head {
        exec::run_git_text(&repo_root, &["rev-parse", "--verify", "HEAD"])?
    } else {
        String::new()
    };

    let upstream = if branch.is_some() {
        match exec::try_run_git_text(
            &repo_root,
            &[
                "rev-parse",
                "--abbrev-ref",
                "--symbolic-full-name",
                "@{upstream}",
            ],
        )? {
            Some(name) if !name.is_empty() => Some(name),
            _ => None,
        }
    } else {
        None
    };

    let ahead_behind = if upstream.is_some() && has_head {
        let out = exec::run_git_text(
            &repo_root,
            &["rev-list", "--left-right", "--count", "HEAD...@{upstream}"],
        )?;
        parse_ahead_behind(&out)?
    } else {
        AheadBehind::default()
    };

    let status_out = exec::run_git(&repo_root, &["status", "--porcelain=v1", "-z", "-uall"])?;
    let counts = parse_status_counts(&status_out);
    let is_dirty =
        counts.staged > 0 || counts.unstaged > 0 || counts.untracked > 0 || counts.conflicted > 0;
    let protected = branch.as_deref().is_some_and(is_protected_branch);

    Ok(GitRepoStatus {
        repo_root: repo_root.to_string_lossy().into_owned(),
        branch,
        detached_head,
        head_oid,
        upstream,
        ahead_behind,
        is_dirty,
        staged_count: counts.staged,
        unstaged_count: counts.unstaged,
        untracked_count: counts.untracked,
        conflicted_count: counts.conflicted,
        is_protected_branch: protected,
    })
}

#[derive(Debug, Default, PartialEq, Eq)]
struct StatusCounts {
    staged: usize,
    unstaged: usize,
    untracked: usize,
    conflicted: usize,
}

fn parse_ahead_behind(raw: &str) -> Result<AheadBehind, GitOpsError> {
    let mut parts = raw.split_whitespace();
    let (Some(ahead_raw), Some(behind_raw), None) = (parts.next(), parts.next(), parts.next())
    else {
        return Err(GitOpsError::Parse(format!(
            "invalid ahead/behind output: {raw:?}"
        )));
    };
    let ahead = ahead_raw.parse::<u32>().map_err(|_| {
        GitOpsError::Parse(format!(
            "invalid ahead count in ahead/behind output: {raw:?}"
        ))
    })?;
    let behind = behind_raw.parse::<u32>().map_err(|_| {
        GitOpsError::Parse(format!(
            "invalid behind count in ahead/behind output: {raw:?}"
        ))
    })?;
    Ok(AheadBehind { ahead, behind })
}

fn parse_status_counts(raw: &[u8]) -> StatusCounts {
    let tokens: Vec<&[u8]> = raw.split(|&b| b == 0).collect();
    let mut counts = StatusCounts::default();
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i];
        i += 1;
        if tok.len() < 4 || tok[2] != b' ' {
            continue;
        }
        let x = tok[0];
        let y = tok[1];
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            // In -z mode rename/copy entries emit the source path as the next token.
            i = i.saturating_add(1);
        }
        if x == b'?' && y == b'?' {
            counts.untracked += 1;
            continue;
        }
        if x == b'!' && y == b'!' {
            continue;
        }
        if x == b'U' || y == b'U' || (x == b'A' && y == b'A') || (x == b'D' && y == b'D') {
            counts.conflicted += 1;
            continue;
        }
        if x != b' ' {
            counts.staged += 1;
        }
        if y != b' ' {
            counts.unstaged += 1;
        }
    }
    counts
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(prefix: &str) -> Self {
            let id = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "agent-desk-gitops-{prefix}-{}-{id}",
                std::process::id()
            ));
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

    fn git_in(dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-c")
            .arg("user.name=Test User")
            .arg("-c")
            .arg("user.email=test@example.com")
            .arg("-c")
            .arg("commit.gpgsign=false")
            .arg("-c")
            .arg("core.quotepath=false")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .expect("spawn test git command");
        assert!(
            output.status.success(),
            "git {:?} failed: stdout={} stderr={}",
            args,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn init_repo(dir: &Path, branch: &str) {
        fs::create_dir_all(dir).expect("create repo dir");
        git_in(dir, &["init", "-b", branch]);
    }

    fn write_file(dir: &Path, rel: &str, contents: &[u8]) {
        let full = dir.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(full, contents).expect("write test file");
    }

    fn commit_all(dir: &Path, message: &str) {
        git_in(dir, &["add", "-A"]);
        git_in(dir, &["commit", "-m", message]);
    }

    #[test]
    fn is_protected_branch_only_matches_main_and_master() {
        assert!(is_protected_branch("main"));
        assert!(is_protected_branch("master"));
        assert!(is_protected_branch("  main  "));
        assert!(!is_protected_branch("develop"));
        assert!(!is_protected_branch("feature/main"));
        assert!(!is_protected_branch("Main"));
        assert!(!is_protected_branch(""));
    }

    #[test]
    fn read_repo_status_detects_branch_and_clean_working_tree() {
        let temp = TempDir::new("clean");
        let repo = temp.path().join("repo");
        init_repo(&repo, "main");
        write_file(&repo, "README.md", b"hello\n");
        commit_all(&repo, "initial");

        let status = read_repo_status(&repo, None).expect("read repo status");
        assert_eq!(
            status.repo_root,
            fs::canonicalize(&repo)
                .expect("canonical repo root")
                .to_string_lossy()
        );
        assert_eq!(status.branch.as_deref(), Some("main"));
        assert!(!status.detached_head);
        assert!(status.is_protected_branch);
        assert_eq!(status.head_oid, git_in(&repo, &["rev-parse", "HEAD"]));
        assert_eq!(status.upstream, None);
        assert_eq!(status.ahead_behind, AheadBehind::default());
        assert!(!status.is_dirty);
        assert_eq!(status.staged_count, 0);
        assert_eq!(status.unstaged_count, 0);
        assert_eq!(status.untracked_count, 0);
        assert_eq!(status.conflicted_count, 0);
    }

    #[test]
    fn read_repo_status_handles_detached_head() {
        let temp = TempDir::new("detached");
        let repo = temp.path().join("repo");
        init_repo(&repo, "main");
        write_file(&repo, "a.txt", b"a\n");
        commit_all(&repo, "first");
        let head = git_in(&repo, &["rev-parse", "HEAD"]);
        git_in(&repo, &["checkout", "--detach", &head]);

        let status = read_repo_status(&repo, None).expect("read detached status");
        assert_eq!(status.branch, None);
        assert!(status.detached_head);
        assert_eq!(status.head_oid, head);
        assert!(!status.is_protected_branch);
        assert_eq!(status.upstream, None);
        assert_eq!(status.ahead_behind, AheadBehind::default());
        assert!(!status.is_dirty);
    }

    #[test]
    fn read_repo_status_parses_ahead_behind_against_upstream() {
        let temp = TempDir::new("ahead-behind");
        let remote = temp.path().join("remote.git");
        fs::create_dir_all(&remote).expect("create bare remote dir");
        git_in(&remote, &["init", "--bare", "-b", "main"]);

        let seed = temp.path().join("seed");
        init_repo(&seed, "main");
        write_file(&seed, "seed.txt", b"seed\n");
        commit_all(&seed, "seed");
        let remote_str = remote.to_string_lossy().into_owned();
        git_in(&seed, &["remote", "add", "origin", &remote_str]);
        git_in(&seed, &["push", "-u", "origin", "main"]);

        let work = temp.path().join("work");
        let other = temp.path().join("other");
        git_in(
            temp.path(),
            &["clone", &remote_str, &work.to_string_lossy()],
        );
        git_in(
            temp.path(),
            &["clone", &remote_str, &other.to_string_lossy()],
        );

        write_file(&work, "work.txt", b"work\n");
        commit_all(&work, "work ahead");
        let ahead_only = read_repo_status(&work, None).expect("ahead status");
        assert_eq!(ahead_only.branch.as_deref(), Some("main"));
        assert_eq!(ahead_only.upstream.as_deref(), Some("origin/main"));
        assert_eq!(
            ahead_only.ahead_behind,
            AheadBehind {
                ahead: 1,
                behind: 0
            }
        );

        git_in(&other, &["pull", "--ff-only"]);
        write_file(&other, "other.txt", b"other\n");
        commit_all(&other, "remote ahead");
        git_in(&other, &["push"]);
        git_in(&work, &["fetch"]);

        let diverged = read_repo_status(&work, None).expect("diverged status");
        assert_eq!(diverged.branch.as_deref(), Some("main"));
        assert!(diverged.is_protected_branch);
        assert_eq!(
            diverged.ahead_behind,
            AheadBehind {
                ahead: 1,
                behind: 1
            }
        );
        assert!(!diverged.is_dirty);
    }

    #[test]
    fn read_repo_status_tracks_unborn_head_and_working_tree_counts() {
        let temp = TempDir::new("counts");
        let repo = temp.path().join("repo");
        init_repo(&repo, "master");
        write_file(&repo, "untracked.txt", b"one\ntwo\n");

        let untracked = read_repo_status(&repo, None).expect("unborn status");
        assert_eq!(untracked.branch.as_deref(), Some("master"));
        assert!(untracked.is_protected_branch);
        assert!(!untracked.detached_head);
        assert_eq!(untracked.head_oid, "");
        assert!(untracked.is_dirty);
        assert_eq!(untracked.staged_count, 0);
        assert_eq!(untracked.unstaged_count, 0);
        assert_eq!(untracked.untracked_count, 1);

        git_in(&repo, &["add", "untracked.txt"]);
        let staged = read_repo_status(&repo, None).expect("staged status");
        assert_eq!(staged.staged_count, 1);
        assert_eq!(staged.untracked_count, 0);
        assert!(staged.is_dirty);

        commit_all(&repo, "initial");
        write_file(&repo, "untracked.txt", b"one\nchanged\n");
        let modified = read_repo_status(&repo, None).expect("modified status");
        assert_eq!(modified.staged_count, 0);
        assert_eq!(modified.unstaged_count, 1);
        assert!(modified.is_dirty);
        assert!(!modified.head_oid.is_empty());
    }

    #[test]
    fn read_repo_status_rejects_non_git_workspace_and_maps_to_core_git_error() {
        let temp = TempDir::new("non-git");
        let plain = temp.path().join("plain");
        fs::create_dir_all(&plain).expect("create plain dir");

        let err = read_repo_status(&plain, None).expect_err("plain dir is not a repo");
        assert!(matches!(err, GitOpsError::NotGitRepo(_)));
        let core: CoreError = err.into();
        assert!(matches!(core, CoreError::Git(_)));
    }

    #[test]
    fn read_repo_status_enforces_allowed_roots() {
        let temp = TempDir::new("allowed-roots");
        let repo = temp.path().join("repo");
        let other = temp.path().join("other");
        init_repo(&repo, "main");
        fs::create_dir_all(&other).expect("create other dir");

        let err = read_repo_status(&repo, Some(&[other])).expect_err("outside allowed roots");
        assert!(matches!(err, GitOpsError::InvalidPath(_)));
    }
}
