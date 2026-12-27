use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use crate::gitdiff::parse::{DiffHunk, DiffLineType};

use super::{GitOpsError, exec};

/// Stages a single repository-relative file path.
pub fn stage_file(repo_root: &Path, rel_path: &str) -> Result<(), GitOpsError> {
    let (clean_rel, _) = exec::validate_repo_path(repo_root, rel_path)?;
    exec::run_git(repo_root, &["add", "--", &clean_rel])?;
    Ok(())
}

/// Unstages a single repository-relative file path without discarding working-tree changes.
pub fn unstage_file(repo_root: &Path, rel_path: &str) -> Result<(), GitOpsError> {
    let (clean_rel, _) = exec::validate_repo_path(repo_root, rel_path)?;
    if exec::has_head(repo_root)? {
        exec::run_git(repo_root, &["restore", "--staged", "--", &clean_rel])?;
    } else {
        exec::run_git(
            repo_root,
            &[
                "rm",
                "--cached",
                "--force",
                "--ignore-unmatch",
                "--",
                &clean_rel,
            ],
        )?;
    }
    Ok(())
}

/// Stages all tracked modifications, deletions, and untracked files in the repository.
pub fn stage_all(repo_root: &Path) -> Result<(), GitOpsError> {
    exec::run_git(repo_root, &["add", "-A"])?;
    Ok(())
}

/// Unstages all staged changes without discarding working-tree edits.
pub fn unstage_all(repo_root: &Path) -> Result<(), GitOpsError> {
    if exec::has_head(repo_root)? {
        exec::run_git(repo_root, &["reset", "HEAD", "--"])?;
    } else {
        exec::run_git(
            repo_root,
            &["rm", "-r", "--cached", "--force", "--ignore-unmatch", "."],
        )?;
    }
    Ok(())
}

/// Discards working-tree changes for a single repository-relative file path.
///
/// - Tracked files are restored from the index via `git restore --worktree -- <path>`,
///   preserving any staged hunks.
/// - Untracked files (and symlinks resolving within the repository) are deleted from disk.
pub fn discard_file(repo_root: &Path, rel_path: &str) -> Result<(), GitOpsError> {
    let (clean_rel, abs_path) = exec::validate_repo_path(repo_root, rel_path)?;
    let is_tracked = exec::try_run_git_text(
        repo_root,
        &["ls-files", "--error-unmatch", "--", &clean_rel],
    )?
    .is_some();

    if is_tracked {
        exec::run_git(repo_root, &["restore", "--worktree", "--", &clean_rel])?;
        return Ok(());
    }

    match fs::symlink_metadata(&abs_path) {
        Ok(meta) => {
            let file_type = meta.file_type();
            if file_type.is_file() || file_type.is_symlink() {
                fs::remove_file(&abs_path).map_err(|err| GitOpsError::Io(err.to_string()))?;
                Ok(())
            } else {
                Err(GitOpsError::InvalidPath(format!(
                    "cannot discard non-file untracked path: {clean_rel}"
                )))
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(GitOpsError::Io(err.to_string())),
    }
}

/// Constructs a valid unified diff patch targeting a single [`DiffHunk`] of `rel_path`.
pub fn build_hunk_patch(rel_path: &str, hunk: &DiffHunk) -> Result<String, GitOpsError> {
    if hunk.lines.is_empty() {
        return Err(GitOpsError::Parse(
            "cannot build patch from empty hunk".to_string(),
        ));
    }

    let (old_start, new_start, suffix) = parse_hunk_header_positions(&hunk.header)?;
    let mut old_count: usize = 0;
    let mut new_count: usize = 0;
    for line in &hunk.lines {
        match line.line_type {
            DiffLineType::Context => {
                old_count = old_count.saturating_add(1);
                new_count = new_count.saturating_add(1);
            }
            DiffLineType::Del => {
                old_count = old_count.saturating_add(1);
            }
            DiffLineType::Add => {
                new_count = new_count.saturating_add(1);
            }
        }
    }

    let mut patch = String::new();
    patch.push_str(&format!("diff --git a/{rel_path} b/{rel_path}\n"));
    patch.push_str(&format!("--- a/{rel_path}\n"));
    patch.push_str(&format!("+++ b/{rel_path}\n"));
    patch.push_str(&format!(
        "@@ -{old_start},{old_count} +{new_start},{new_count} @@{suffix}\n"
    ));

    for line in &hunk.lines {
        let prefix = match line.line_type {
            DiffLineType::Context => ' ',
            DiffLineType::Add => '+',
            DiffLineType::Del => '-',
        };
        patch.push(prefix);
        patch.push_str(&line.content);
        patch.push('\n');
    }

    Ok(patch)
}

/// Stages only the targeted hunk into the Git index via `git apply --cached`.
pub fn stage_hunk(repo_root: &Path, rel_path: &str, hunk: &DiffHunk) -> Result<(), GitOpsError> {
    let (clean_rel, _) = exec::validate_repo_path(repo_root, rel_path)?;
    let patch = build_hunk_patch(&clean_rel, hunk)?;
    exec::run_git_with_stdin(
        repo_root,
        &["apply", "--cached", "--unidiff-zero", "-"],
        patch.as_bytes(),
    )?;
    Ok(())
}

/// Unstages only the targeted hunk from the Git index via `git apply --cached --reverse`.
pub fn unstage_hunk(repo_root: &Path, rel_path: &str, hunk: &DiffHunk) -> Result<(), GitOpsError> {
    let (clean_rel, _) = exec::validate_repo_path(repo_root, rel_path)?;
    let patch = build_hunk_patch(&clean_rel, hunk)?;
    exec::run_git_with_stdin(
        repo_root,
        &["apply", "--cached", "--reverse", "--unidiff-zero", "-"],
        patch.as_bytes(),
    )?;
    Ok(())
}

/// Discards only the targeted hunk from the working tree via `git apply --reverse`.
pub fn discard_hunk(repo_root: &Path, rel_path: &str, hunk: &DiffHunk) -> Result<(), GitOpsError> {
    let (clean_rel, _) = exec::validate_repo_path(repo_root, rel_path)?;
    let patch = build_hunk_patch(&clean_rel, hunk)?;
    exec::run_git_with_stdin(
        repo_root,
        &["apply", "--reverse", "--unidiff-zero", "-"],
        patch.as_bytes(),
    )?;
    Ok(())
}

fn parse_hunk_header_positions(header: &str) -> Result<(u32, u32, &str), GitOpsError> {
    let rest = header.strip_prefix("@@ ").ok_or_else(|| {
        GitOpsError::Parse(format!("invalid hunk header (missing '@@ '): {header:?}"))
    })?;
    let (ranges, suffix) = rest.split_once(" @@").ok_or_else(|| {
        GitOpsError::Parse(format!("invalid hunk header (missing ' @@'): {header:?}"))
    })?;
    let mut parts = ranges.split_whitespace();
    let (Some(old_part), Some(new_part)) = (parts.next(), parts.next()) else {
        return Err(GitOpsError::Parse(format!(
            "invalid hunk header ranges: {header:?}"
        )));
    };
    let old_start = parse_range_start(old_part, '-', header)?;
    let new_start = parse_range_start(new_part, '+', header)?;
    Ok((old_start, new_start, suffix))
}

fn parse_range_start(part: &str, prefix: char, header: &str) -> Result<u32, GitOpsError> {
    let body = part.strip_prefix(prefix).ok_or_else(|| {
        GitOpsError::Parse(format!("invalid hunk range {part:?} in header {header:?}"))
    })?;
    let start_str = body.split(',').next().unwrap_or(body);
    start_str.parse::<u32>().map_err(|_| {
        GitOpsError::Parse(format!(
            "invalid hunk line number {start_str:?} in header {header:?}"
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gitdiff::parse::parse_unified_diff_stream;
    use std::io::Cursor;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    static STAGING_TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(prefix: &str) -> Self {
            let id = STAGING_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "agent-desk-gitops-staging-{prefix}-{}-{id}",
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
            .expect("spawn test git");
        assert!(
            output.status.success(),
            "git {:?} failed: stdout={} stderr={}",
            args,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout)
            .trim_end()
            .to_string()
    }

    fn init_repo(dir: &Path) {
        fs::create_dir_all(dir).expect("create repo dir");
        git_in(dir, &["init", "-b", "main"]);
    }

    fn write_file(dir: &Path, rel: &str, contents: &str) {
        let full = dir.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(full, contents).expect("write test file");
    }

    fn commit_all(dir: &Path, msg: &str) {
        git_in(dir, &["add", "-A"]);
        git_in(dir, &["commit", "-m", msg]);
    }

    fn two_hunk_content(top_line: &str, bottom_line: &str) -> String {
        let mut lines = Vec::new();
        lines.push(top_line.to_string());
        for i in 2..=19 {
            lines.push(format!("line {i}"));
        }
        lines.push(bottom_line.to_string());
        format!("{}\n", lines.join("\n"))
    }

    fn diff_hunks(repo: &Path, cached: bool, rel_path: &str) -> Vec<DiffHunk> {
        let args = if cached {
            vec!["diff", "--cached", "--", rel_path]
        } else {
            vec!["diff", "--", rel_path]
        };
        let raw = exec::run_git(repo, &args).expect("run diff");
        parse_unified_diff_stream(Cursor::new(raw)).hunks
    }

    #[test]
    fn path_validation_rejects_traversal_absolute_and_symlink_escapes() {
        let temp = TempDir::new("validation");
        let repo = temp.path().join("repo");
        let outside = temp.path().join("outside");
        init_repo(&repo);
        fs::create_dir_all(&outside).expect("create outside dir");
        write_file(&outside, "secret.txt", "secret\n");
        write_file(&repo, "tracked.txt", "hello\n");
        commit_all(&repo, "initial");

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.join("secret.txt"), repo.join("escape.txt"))
                .expect("create symlink escape");
            assert!(matches!(
                stage_file(&repo, "escape.txt"),
                Err(GitOpsError::InvalidPath(_))
            ));
            assert!(matches!(
                unstage_file(&repo, "escape.txt"),
                Err(GitOpsError::InvalidPath(_))
            ));
            assert!(matches!(
                discard_file(&repo, "escape.txt"),
                Err(GitOpsError::InvalidPath(_))
            ));
        }

        for bad in ["../outside/secret.txt", "/etc/passwd", "a/../../b", ""] {
            assert!(
                matches!(stage_file(&repo, bad), Err(GitOpsError::InvalidPath(_))),
                "stage_file should reject {bad:?}"
            );
            assert!(
                matches!(unstage_file(&repo, bad), Err(GitOpsError::InvalidPath(_))),
                "unstage_file should reject {bad:?}"
            );
            assert!(
                matches!(discard_file(&repo, bad), Err(GitOpsError::InvalidPath(_))),
                "discard_file should reject {bad:?}"
            );
        }

        // Outside file remains untouched.
        assert_eq!(
            fs::read_to_string(outside.join("secret.txt")).expect("read secret"),
            "secret\n"
        );
    }

    #[test]
    fn stage_unstage_file_and_all_round_trip() {
        let temp = TempDir::new("file-ops");
        let repo = temp.path().join("repo");
        init_repo(&repo);
        write_file(&repo, "a.txt", "one\n");
        write_file(&repo, "b.txt", "two\n");
        commit_all(&repo, "initial");

        write_file(&repo, "a.txt", "one-mod\n");
        write_file(&repo, "b.txt", "two-mod\n");
        write_file(&repo, "c.txt", "three-new\n");

        stage_file(&repo, "a.txt").expect("stage a");
        assert_eq!(git_in(&repo, &["diff", "--cached", "--name-only"]), "a.txt");

        unstage_file(&repo, "a.txt").expect("unstage a");
        assert_eq!(git_in(&repo, &["diff", "--cached", "--name-only"]), "");

        stage_all(&repo).expect("stage all");
        let mut staged: Vec<String> = git_in(&repo, &["diff", "--cached", "--name-only"])
            .lines()
            .map(ToOwned::to_owned)
            .collect();
        staged.sort();
        assert_eq!(staged, vec!["a.txt", "b.txt", "c.txt"]);

        unstage_all(&repo).expect("unstage all");
        assert_eq!(git_in(&repo, &["diff", "--cached", "--name-only"]), "");
        // Working tree edits are preserved.
        assert_eq!(fs::read_to_string(repo.join("a.txt")).unwrap(), "one-mod\n");
        assert_eq!(
            fs::read_to_string(repo.join("c.txt")).unwrap(),
            "three-new\n"
        );
    }

    #[test]
    fn unstage_file_and_all_handle_unborn_head() {
        let temp = TempDir::new("unborn");
        let repo = temp.path().join("repo");
        init_repo(&repo);
        write_file(&repo, "first.txt", "hello\n");
        write_file(&repo, "second.txt", "world\n");

        stage_file(&repo, "first.txt").expect("stage first");
        assert_eq!(git_in(&repo, &["ls-files"]), "first.txt");

        unstage_file(&repo, "first.txt").expect("unstage first on unborn head");
        assert_eq!(git_in(&repo, &["ls-files"]), "");
        assert!(repo.join("first.txt").exists());

        stage_all(&repo).expect("stage all on unborn head");
        assert_eq!(git_in(&repo, &["ls-files"]), "first.txt\nsecond.txt");

        unstage_all(&repo).expect("unstage all on unborn head");
        assert_eq!(git_in(&repo, &["ls-files"]), "");
        assert!(repo.join("first.txt").exists());
        assert!(repo.join("second.txt").exists());
    }

    #[test]
    fn discard_file_restores_tracked_and_deletes_untracked() {
        let temp = TempDir::new("discard");
        let repo = temp.path().join("repo");
        init_repo(&repo);
        write_file(&repo, "tracked.txt", "original\n");
        commit_all(&repo, "initial");

        write_file(&repo, "tracked.txt", "dirty\n");
        write_file(&repo, "untracked.txt", "temp\n");

        discard_file(&repo, "tracked.txt").expect("discard tracked");
        assert_eq!(
            fs::read_to_string(repo.join("tracked.txt")).unwrap(),
            "original\n"
        );

        discard_file(&repo, "untracked.txt").expect("discard untracked");
        assert!(!repo.join("untracked.txt").exists());

        // Calling discard on an already-deleted untracked path is a no-op.
        discard_file(&repo, "untracked.txt").expect("discard missing untracked");
    }

    #[test]
    fn discard_file_preserves_staged_changes_on_tracked_file() {
        let temp = TempDir::new("discard-preserve-staged");
        let repo = temp.path().join("repo");
        init_repo(&repo);
        write_file(&repo, "notes.txt", "v1\n");
        commit_all(&repo, "initial");

        write_file(&repo, "notes.txt", "v2-staged\n");
        stage_file(&repo, "notes.txt").expect("stage v2");
        write_file(&repo, "notes.txt", "v3-unstaged\n");

        discard_file(&repo, "notes.txt").expect("discard unstaged worktree changes");
        assert_eq!(
            fs::read_to_string(repo.join("notes.txt")).unwrap(),
            "v2-staged\n"
        );
        assert_eq!(git_in(&repo, &["diff", "--", "notes.txt"]), "");
    }

    #[test]
    fn build_hunk_patch_recomputes_line_counts_and_rejects_invalid_hunks() {
        let temp = TempDir::new("patch");
        let repo = temp.path().join("repo");
        init_repo(&repo);
        write_file(&repo, "f.txt", "a\nb\nc\n");
        commit_all(&repo, "initial");
        write_file(&repo, "f.txt", "a\nB\nB2\nc\n");

        let hunks = diff_hunks(&repo, false, "f.txt");
        assert_eq!(hunks.len(), 1);
        let patch = build_hunk_patch("f.txt", &hunks[0]).expect("build patch");
        assert!(patch.starts_with("diff --git a/f.txt b/f.txt\n--- a/f.txt\n+++ b/f.txt\n"));
        assert!(patch.contains("@@ -1,3 +1,4 @@"));

        let empty = DiffHunk {
            header: "@@ -1,1 +1,1 @@".to_string(),
            lines: Vec::new(),
        };
        assert!(matches!(
            build_hunk_patch("f.txt", &empty),
            Err(GitOpsError::Parse(_))
        ));
    }

    #[test]
    fn stage_unstage_and_discard_hunk_affect_only_targeted_hunk() {
        let temp = TempDir::new("hunk-ops");
        let repo = temp.path().join("repo");
        init_repo(&repo);
        write_file(&repo, "multi.txt", &two_hunk_content("line 1", "line 20"));
        commit_all(&repo, "initial");

        write_file(
            &repo,
            "multi.txt",
            &two_hunk_content("line 1 MOD", "line 20 MOD"),
        );
        let hunks = diff_hunks(&repo, false, "multi.txt");
        assert_eq!(hunks.len(), 2, "expected two distinct hunks");

        // Stage only the first hunk.
        stage_hunk(&repo, "multi.txt", &hunks[0]).expect("stage hunk 0");
        let staged_after = diff_hunks(&repo, true, "multi.txt");
        let unstaged_after = diff_hunks(&repo, false, "multi.txt");
        assert_eq!(staged_after.len(), 1);
        assert_eq!(unstaged_after.len(), 1);
        let staged_text = git_in(&repo, &["diff", "--cached", "--", "multi.txt"]);
        assert!(staged_text.contains("+line 1 MOD"));
        assert!(!staged_text.contains("+line 20 MOD"));

        // Unstage that hunk back to working tree.
        unstage_hunk(&repo, "multi.txt", &staged_after[0]).expect("unstage hunk 0");
        assert_eq!(diff_hunks(&repo, true, "multi.txt").len(), 0);
        assert_eq!(diff_hunks(&repo, false, "multi.txt").len(), 2);

        // Discard only the second hunk.
        let hunks_again = diff_hunks(&repo, false, "multi.txt");
        discard_hunk(&repo, "multi.txt", &hunks_again[1]).expect("discard hunk 1");
        let content = fs::read_to_string(repo.join("multi.txt")).unwrap();
        assert!(content.contains("line 1 MOD"));
        assert!(!content.contains("line 20 MOD"));
        assert!(content.contains("line 20"));
    }
}
