use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::{AheadBehind, GitOpsError, exec, is_protected_branch, read_repo_status};

const GIT_WRITE_TIMEOUT: Duration = Duration::from_secs(60);
const BRANCH_FORMAT: &str = "%(refname:short)%00%(refname)%00%(HEAD)%00%(upstream:short)%00%(upstream:track)%00%(objectname)%00%(contents:subject)%1e";
const RECORD_SEPARATOR: u8 = 0x1e;

/// Metadata for a local or remote Git branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BranchInfo {
    pub name: String,
    pub is_current: bool,
    pub is_remote: bool,
    pub upstream: Option<String>,
    pub ahead_behind: AheadBehind,
    pub last_commit_oid: String,
    pub last_commit_subject: String,
    pub is_protected: bool,
}

/// Summary of uncommitted changes blocking a branch switch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirtyWorkingTree {
    pub current_branch: Option<String>,
    pub target_branch: String,
    pub staged_count: usize,
    pub unstaged_count: usize,
    pub untracked_count: usize,
    pub conflicted_count: usize,
}

/// Structured outcome returned by [`switch_branch`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum SwitchBranchOutcome {
    Switched {
        branch: String,
        previous_branch: Option<String>,
    },
    DirtyTree(DirtyWorkingTree),
}

/// Lists local and remote branches sorted with the current branch first,
/// followed by local branches and then remote branches alphabetically.
pub fn list_branches(
    workspace_path: &Path,
    allowed_roots: Option<&[PathBuf]>,
) -> Result<Vec<BranchInfo>, GitOpsError> {
    let repo_root = exec::resolve_repo_root(workspace_path, allowed_roots)?;
    let arg = format!("--format={BRANCH_FORMAT}");
    let out = exec::run_git(
        &repo_root,
        &["for-each-ref", &arg, "refs/heads", "refs/remotes"],
    )?;

    let mut branches = parse_branch_list(&out);
    branches.sort_by(|a, b| match (a.is_current, b.is_current) {
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        _ => match (a.is_remote, b.is_remote) {
            (false, true) => Ordering::Less,
            (true, false) => Ordering::Greater,
            _ => a.name.cmp(&b.name),
        },
    });
    Ok(branches)
}

/// Validates and creates a new local branch at `start_point` (or `HEAD` when omitted).
pub fn create_branch(
    workspace_path: &Path,
    allowed_roots: Option<&[PathBuf]>,
    name: &str,
    start_point: Option<&str>,
) -> Result<BranchInfo, GitOpsError> {
    let repo_root = exec::resolve_repo_root(workspace_path, allowed_roots)?;
    let branch_name = validate_branch_name(&repo_root, name)?;

    let start_clean = match start_point {
        Some(raw) if !raw.trim().is_empty() => Some(exec::validate_ref(raw)?),
        _ => None,
    };

    if start_clean.is_none() && !exec::has_head(&repo_root)? {
        return Err(GitOpsError::CommandFailed(
            "cannot create a branch before the initial commit".to_string(),
        ));
    }

    let mut args = vec!["branch", "--", branch_name.as_str()];
    if let Some(ref start) = start_clean {
        args.push(start.as_str());
    }
    exec::run_git_timeout(&repo_root, &args, GIT_WRITE_TIMEOUT)?;

    let branches = list_branches(&repo_root, None)?;
    branches
        .into_iter()
        .find(|b| !b.is_remote && b.name == branch_name)
        .ok_or_else(|| {
            GitOpsError::CommandFailed(format!(
                "branch {branch_name:?} was created but could not be read back"
            ))
        })
}

/// Renames the local branch `old_name` to `new_name`.
///
/// Both names are validated before running `git branch -m`, so invalid names return
/// [`GitOpsError::InvalidRef`] without touching the repository.
pub fn rename_branch(
    workspace_path: &Path,
    allowed_roots: Option<&[PathBuf]>,
    old_name: &str,
    new_name: &str,
) -> Result<BranchInfo, GitOpsError> {
    let repo_root = exec::resolve_repo_root(workspace_path, allowed_roots)?;
    let old_branch = validate_branch_name(&repo_root, old_name)?;
    let new_branch = validate_branch_name(&repo_root, new_name)?;

    exec::run_git_timeout(
        &repo_root,
        &[
            "branch",
            "-m",
            "--",
            old_branch.as_str(),
            new_branch.as_str(),
        ],
        GIT_WRITE_TIMEOUT,
    )?;

    let branches = list_branches(&repo_root, None)?;
    branches
        .into_iter()
        .find(|b| !b.is_remote && b.name == new_branch)
        .ok_or_else(|| {
            GitOpsError::CommandFailed(format!(
                "branch {old_branch:?} was renamed to {new_branch:?} but could not be read back"
            ))
        })
}

/// Deletes the local branch `name`.
///
/// Refuses to delete the currently checked-out branch. Unless `force` is `true`, uses
/// `git branch -d` so unmerged branches are rejected; `force = true` uses `git branch -D`.
pub fn delete_branch(
    workspace_path: &Path,
    allowed_roots: Option<&[PathBuf]>,
    name: &str,
    force: bool,
) -> Result<(), GitOpsError> {
    let repo_root = exec::resolve_repo_root(workspace_path, allowed_roots)?;
    let branch = validate_branch_name(&repo_root, name)?;
    let current =
        exec::try_run_git_text(&repo_root, &["symbolic-ref", "--quiet", "--short", "HEAD"])?;

    if current.as_deref() == Some(branch.as_str()) {
        return Err(GitOpsError::CommandFailed(format!(
            "cannot delete the currently checked-out branch: {branch:?}"
        )));
    }

    let flag = if force { "-D" } else { "-d" };
    exec::run_git_timeout(
        &repo_root,
        &["branch", flag, "--", branch.as_str()],
        GIT_WRITE_TIMEOUT,
    )?;
    Ok(())
}

/// Switches `HEAD` to `target_branch`.
///
/// When the working tree has uncommitted changes (staged, unstaged, untracked, or conflicted)
/// and `target_branch` differs from the current branch, returns
/// [`SwitchBranchOutcome::DirtyTree`] without modifying the repository so callers can prompt
/// for a stash-and-switch flow.
pub fn switch_branch(
    workspace_path: &Path,
    allowed_roots: Option<&[PathBuf]>,
    target_branch: &str,
) -> Result<SwitchBranchOutcome, GitOpsError> {
    let repo_root = exec::resolve_repo_root(workspace_path, allowed_roots)?;
    let target = validate_branch_name(&repo_root, target_branch)?;
    let status = read_repo_status(&repo_root, None)?;

    if status.branch.as_deref() == Some(target.as_str()) {
        return Ok(SwitchBranchOutcome::Switched {
            branch: target,
            previous_branch: status.branch,
        });
    }

    if status.is_dirty {
        return Ok(SwitchBranchOutcome::DirtyTree(DirtyWorkingTree {
            current_branch: status.branch,
            target_branch: target,
            staged_count: status.staged_count,
            unstaged_count: status.unstaged_count,
            untracked_count: status.untracked_count,
            conflicted_count: status.conflicted_count,
        }));
    }

    exec::run_git_timeout(
        &repo_root,
        &["switch", "--", target.as_str()],
        GIT_WRITE_TIMEOUT,
    )?;

    Ok(SwitchBranchOutcome::Switched {
        branch: target,
        previous_branch: status.branch,
    })
}

fn validate_branch_name(repo_root: &Path, name: &str) -> Result<String, GitOpsError> {
    let clean = exec::validate_ref(name)?;
    if clean == "HEAD" || clean == "@" {
        return Err(GitOpsError::InvalidRef(format!(
            "invalid branch name: {name:?}"
        )));
    }
    exec::run_git(repo_root, &["check-ref-format", "--branch", &clean])
        .map_err(|_| GitOpsError::InvalidRef(format!("invalid branch name: {name:?}")))?;
    Ok(clean)
}

fn parse_branch_list(raw: &[u8]) -> Vec<BranchInfo> {
    let mut branches = Vec::new();
    for record in raw.split(|&b| b == RECORD_SEPARATOR) {
        let trimmed = trim_leading_newlines(record);
        if trimmed.is_empty() {
            continue;
        }
        let fields: Vec<&[u8]> = trimmed.split(|&b| b == 0).collect();
        if fields.len() < 7 {
            continue;
        }

        let name = String::from_utf8_lossy(fields[0]).into_owned();
        let full_ref = String::from_utf8_lossy(fields[1]);
        let is_remote = full_ref.starts_with("refs/remotes/");
        if is_remote && full_ref.ends_with("/HEAD") {
            continue;
        }

        let is_current = fields[2] == b"*";
        let upstream_raw = String::from_utf8_lossy(fields[3]);
        let upstream = if upstream_raw.is_empty() {
            None
        } else {
            Some(upstream_raw.into_owned())
        };
        let track = String::from_utf8_lossy(fields[4]);
        let ahead_behind = parse_track_ahead_behind(&track);
        let last_commit_oid = String::from_utf8_lossy(fields[5]).into_owned();
        let last_commit_subject = String::from_utf8_lossy(fields[6]).into_owned();
        let is_protected = !is_remote && is_protected_branch(&name);

        branches.push(BranchInfo {
            name,
            is_current,
            is_remote,
            upstream,
            ahead_behind,
            last_commit_oid,
            last_commit_subject,
            is_protected,
        });
    }
    branches
}

fn trim_leading_newlines(mut bytes: &[u8]) -> &[u8] {
    while let Some((&first, rest)) = bytes.split_first() {
        if first == b'\n' || first == b'\r' {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

fn parse_track_ahead_behind(track: &str) -> AheadBehind {
    let inner = track
        .trim()
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or("");
    let mut ahead = 0u32;
    let mut behind = 0u32;
    for part in inner.split(',') {
        let part = part.trim();
        if let Some(num) = part.strip_prefix("ahead ") {
            ahead = num.trim().parse::<u32>().unwrap_or(0);
        } else if let Some(num) = part.strip_prefix("behind ") {
            behind = num.trim().parse::<u32>().unwrap_or(0);
        }
    }
    AheadBehind { ahead, behind }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    static BRANCH_TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(prefix: &str) -> Self {
            let id = BRANCH_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "agent-desk-gitops-branches-{prefix}-{}-{id}",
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
        fs::write(dir.join("README.md"), b"hello\n").expect("write README");
        git_in(dir, &["add", "-A"]);
        git_in(dir, &["commit", "-m", "initial commit"]);
    }

    #[test]
    fn list_branches_orders_current_local_then_remote() {
        let temp = TempDir::new("list");
        let remote = temp.path().join("remote.git");
        fs::create_dir_all(&remote).expect("create bare remote");
        git_in(&remote, &["init", "--bare", "-b", "main"]);

        let repo = temp.path().join("repo");
        init_repo(&repo, "main");
        let remote_str = remote.to_string_lossy().into_owned();
        git_in(&repo, &["remote", "add", "origin", &remote_str]);
        git_in(&repo, &["push", "-u", "origin", "main"]);
        git_in(&repo, &["branch", "alpha"]);
        git_in(&repo, &["branch", "zeta"]);

        let branches = list_branches(&repo, None).expect("list branches");
        let names: Vec<(&str, bool, bool)> = branches
            .iter()
            .map(|b| (b.name.as_str(), b.is_current, b.is_remote))
            .collect();
        assert_eq!(
            names,
            vec![
                ("main", true, false),
                ("alpha", false, false),
                ("zeta", false, false),
                ("origin/main", false, true),
            ]
        );
        assert!(branches[0].is_protected);
        assert_eq!(branches[0].upstream.as_deref(), Some("origin/main"));
        assert!(!branches[1].is_protected);
        assert!(!branches[3].is_protected);
    }

    #[test]
    fn create_branch_validates_names_and_creates_from_head_or_start_point() {
        let temp = TempDir::new("create");
        let repo = temp.path().join("repo");
        init_repo(&repo, "main");
        let first_oid = git_in(&repo, &["rev-parse", "HEAD"]);

        fs::write(repo.join("second.txt"), b"two\n").expect("write second");
        git_in(&repo, &["add", "-A"]);
        git_in(&repo, &["commit", "-m", "second commit"]);

        for bad in [
            "",
            "   ",
            "-flag",
            "--upload-pack=evil",
            "has space",
            "bad\0name",
            "a..b",
            "foo.lock",
            "HEAD",
            "@",
            "bad~1",
            "trailing/",
        ] {
            let err = create_branch(&repo, None, bad, None).expect_err("should reject invalid ref");
            assert!(
                matches!(err, GitOpsError::InvalidRef(_)),
                "expected InvalidRef for {bad:?}, got {err:?}"
            );
        }

        let created = create_branch(&repo, None, "feature/test", Some(&first_oid))
            .expect("create branch from start point");
        assert_eq!(created.name, "feature/test");
        assert!(!created.is_current);
        assert!(!created.is_remote);
        assert_eq!(created.last_commit_oid, first_oid);
        assert_eq!(created.last_commit_subject, "initial commit");
    }

    #[test]
    fn switch_branch_switches_when_clean_and_reports_dirty_tree_otherwise() {
        let temp = TempDir::new("switch");
        let repo = temp.path().join("repo");
        init_repo(&repo, "main");
        create_branch(&repo, None, "feature/ui", None).expect("create feature/ui");

        let switched = switch_branch(&repo, None, "feature/ui").expect("switch clean");
        assert_eq!(
            switched,
            SwitchBranchOutcome::Switched {
                branch: "feature/ui".to_string(),
                previous_branch: Some("main".to_string()),
            }
        );
        assert_eq!(
            git_in(&repo, &["symbolic-ref", "--short", "HEAD"]),
            "feature/ui"
        );

        // Switching to current branch is a no-op even if dirty.
        fs::write(repo.join("untracked.txt"), b"draft\n").expect("write untracked");
        let same = switch_branch(&repo, None, "feature/ui").expect("switch same branch");
        assert!(matches!(same, SwitchBranchOutcome::Switched { .. }));

        // Switching to a different branch while dirty returns DirtyTree.
        let dirty = switch_branch(&repo, None, "main").expect("switch dirty");
        assert_eq!(
            dirty,
            SwitchBranchOutcome::DirtyTree(DirtyWorkingTree {
                current_branch: Some("feature/ui".to_string()),
                target_branch: "main".to_string(),
                staged_count: 0,
                unstaged_count: 0,
                untracked_count: 1,
                conflicted_count: 0,
            })
        );
        assert_eq!(
            git_in(&repo, &["symbolic-ref", "--short", "HEAD"]),
            "feature/ui"
        );
    }

    #[test]
    fn switch_branch_rejects_invalid_branch_name() {
        let temp = TempDir::new("switch-invalid");
        let repo = temp.path().join("repo");
        init_repo(&repo, "main");

        let err = switch_branch(&repo, None, "-bad").expect_err("reject leading dash");
        assert!(matches!(err, GitOpsError::InvalidRef(_)));
    }

    #[test]
    fn rename_branch_renames_and_validates_names() {
        let temp = TempDir::new("rename");
        let repo = temp.path().join("repo");
        init_repo(&repo, "main");
        create_branch(&repo, None, "feature/old", None).expect("create feature/old");

        let renamed = rename_branch(&repo, None, "feature/old", "feature/new")
            .expect("rename non-current branch");
        assert_eq!(renamed.name, "feature/new");
        assert!(!renamed.is_current);
        assert_eq!(renamed.last_commit_subject, "initial commit");
        let names: Vec<String> = list_branches(&repo, None)
            .expect("list branches")
            .into_iter()
            .filter(|b| !b.is_remote)
            .map(|b| b.name)
            .collect();
        assert!(names.contains(&"feature/new".to_string()));
        assert!(!names.contains(&"feature/old".to_string()));

        let current_renamed =
            rename_branch(&repo, None, "main", "trunk").expect("rename current branch");
        assert_eq!(current_renamed.name, "trunk");
        assert!(current_renamed.is_current);
        assert_eq!(git_in(&repo, &["symbolic-ref", "--short", "HEAD"]), "trunk");

        for bad in [
            "",
            "-flag",
            "has space",
            "a..b",
            "HEAD",
            "@",
            "bad~1",
            "trailing/",
        ] {
            let old_err =
                rename_branch(&repo, None, bad, "valid-name").expect_err("reject invalid old name");
            assert!(
                matches!(old_err, GitOpsError::InvalidRef(_)),
                "expected InvalidRef for old {bad:?}, got {old_err:?}"
            );
            let new_err =
                rename_branch(&repo, None, "trunk", bad).expect_err("reject invalid new name");
            assert!(
                matches!(new_err, GitOpsError::InvalidRef(_)),
                "expected InvalidRef for new {bad:?}, got {new_err:?}"
            );
        }

        let missing = rename_branch(&repo, None, "does-not-exist", "renamed")
            .expect_err("reject missing source branch");
        assert!(matches!(missing, GitOpsError::CommandFailed(_)));
        assert_eq!(git_in(&repo, &["symbolic-ref", "--short", "HEAD"]), "trunk");
    }

    #[test]
    fn delete_branch_handles_merged_unmerged_force_and_current_branch() {
        let temp = TempDir::new("delete");
        let repo = temp.path().join("repo");
        init_repo(&repo, "main");

        create_branch(&repo, None, "feature/merged", None).expect("create merged branch");
        delete_branch(&repo, None, "feature/merged", false).expect("delete merged branch safely");

        create_branch(&repo, None, "feature/unmerged", None).expect("create unmerged branch");
        switch_branch(&repo, None, "feature/unmerged").expect("switch to unmerged branch");
        fs::write(repo.join("unmerged.txt"), b"work\n").expect("write unmerged file");
        git_in(&repo, &["add", "-A"]);
        git_in(&repo, &["commit", "-m", "unmerged work"]);
        switch_branch(&repo, None, "main").expect("switch back to main");

        let err = delete_branch(&repo, None, "feature/unmerged", false)
            .expect_err("refuse to delete unmerged branch without force");
        assert!(matches!(err, GitOpsError::CommandFailed(_)));
        assert!(
            git_in(&repo, &["branch", "--list", "feature/unmerged"]).contains("feature/unmerged")
        );

        delete_branch(&repo, None, "feature/unmerged", true).expect("force delete unmerged branch");
        assert!(
            !git_in(&repo, &["branch", "--list", "feature/unmerged"]).contains("feature/unmerged")
        );

        let err = delete_branch(&repo, None, "main", true)
            .expect_err("refuse to delete currently checked-out branch");
        assert!(matches!(err, GitOpsError::CommandFailed(_)));
        assert_eq!(git_in(&repo, &["symbolic-ref", "--short", "HEAD"]), "main");

        let err =
            delete_branch(&repo, None, "-bad", false).expect_err("reject invalid branch name");
        assert!(matches!(err, GitOpsError::InvalidRef(_)));
    }
}
