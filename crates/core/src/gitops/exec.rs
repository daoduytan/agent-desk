use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use super::GitOpsError;
use crate::gitdiff::repo::{
    GIT_COMMAND_TIMEOUT, GitExecError, has_git_head, resolve_git_repo_root, run_git_with_timeout,
    validate_git_ref, validate_repo_file_path,
};
use crate::models::CoreError;

/// Resolves `workspace_path` to its canonical Git repository root, enforcing `allowed_roots`.
pub(crate) fn resolve_repo_root(
    workspace_path: &Path,
    allowed_roots: Option<&[PathBuf]>,
) -> Result<PathBuf, GitOpsError> {
    match resolve_git_repo_root(workspace_path, allowed_roots) {
        Ok(Some(root)) => Ok(root),
        Ok(None) => Err(GitOpsError::NotGitRepo(format!(
            "workspace is not a Git repository: {}",
            workspace_path.display()
        ))),
        Err(CoreError::Git(msg)) => Err(GitOpsError::InvalidPath(msg)),
        Err(err) => Err(map_core_error(err)),
    }
}

/// Runs `git` with `GIT_COMMAND_TIMEOUT`, returning raw stdout bytes on success.
pub(crate) fn run_git(repo_root: &Path, args: &[&str]) -> Result<Vec<u8>, GitOpsError> {
    run_git_timeout(repo_root, args, GIT_COMMAND_TIMEOUT)
}

/// Runs `git` with an explicit timeout, returning raw stdout bytes on success.
pub(crate) fn run_git_timeout(
    repo_root: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<Vec<u8>, GitOpsError> {
    run_git_with_timeout(repo_root, args, timeout).map_err(map_git_exec_error)
}

/// Runs `git` and returns trimmed UTF-8 stdout.
pub(crate) fn run_git_text(repo_root: &Path, args: &[&str]) -> Result<String, GitOpsError> {
    let out = run_git(repo_root, args)?;
    Ok(trim_stdout(&out))
}

/// Runs `git`, treating a non-zero exit as absent output while still surfacing timeout/spawn errors.
pub(crate) fn try_run_git_text(
    repo_root: &Path,
    args: &[&str],
) -> Result<Option<String>, GitOpsError> {
    match run_git_with_timeout(repo_root, args, GIT_COMMAND_TIMEOUT) {
        Ok(out) => Ok(Some(trim_stdout(&out))),
        Err(GitExecError::Failed(_)) => Ok(None),
        Err(err) => Err(map_git_exec_error(err)),
    }
}

/// Returns whether `HEAD` resolves to a commit, using the shared timeout-enforced helper.
pub(crate) fn has_head(repo_root: &Path) -> Result<bool, GitOpsError> {
    has_git_head(repo_root).map_err(map_core_error)
}

/// Runs `git` with `GIT_COMMAND_TIMEOUT`, feeding `stdin_bytes` to stdin and returning stdout.
pub(crate) fn run_git_with_stdin(
    repo_root: &Path,
    args: &[&str],
    stdin_bytes: &[u8],
) -> Result<Vec<u8>, GitOpsError> {
    let mut child = Command::new("git")
        .arg("-c")
        .arg("core.quotepath=false")
        .args(args)
        .current_dir(repo_root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| {
            GitOpsError::SpawnFailed(format!("failed to spawn git {}: {err}", args.join(" ")))
        })?;

    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(GitOpsError::SpawnFailed(
            "git stdin pipe unavailable".to_string(),
        ));
    };
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(GitOpsError::SpawnFailed(
            "git stdout pipe unavailable".to_string(),
        ));
    };
    let Some(mut stderr) = child.stderr.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(GitOpsError::SpawnFailed(
            "git stderr pipe unavailable".to_string(),
        ));
    };

    let input = stdin_bytes.to_vec();
    let stdin_handle = thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let stdout_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = std::io::Read::read_to_end(&mut stdout, &mut buf);
        buf
    });
    let stderr_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ =
            std::io::Read::read_to_end(&mut std::io::Read::take(&mut stderr, 64 * 1024), &mut buf);
        buf
    });

    let deadline = Instant::now().checked_add(GIT_COMMAND_TIMEOUT);
    let mut sleep_ms: u64 = 1;

    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => {
                if let Some(dl) = deadline {
                    let now = Instant::now();
                    if now >= dl {
                        let _ = child.kill();
                        let _ = child.wait();
                        let _ = stdin_handle.join();
                        let _ = stdout_handle.join();
                        let _ = stderr_handle.join();
                        return Err(GitOpsError::Timeout(format!(
                            "git {} timed out after {:?}",
                            args.join(" "),
                            GIT_COMMAND_TIMEOUT
                        )));
                    }
                    let remaining = dl.saturating_duration_since(now);
                    thread::sleep(Duration::from_millis(sleep_ms).min(remaining));
                    sleep_ms = (sleep_ms.saturating_mul(2)).min(10);
                } else {
                    thread::sleep(Duration::from_millis(sleep_ms));
                    sleep_ms = (sleep_ms.saturating_mul(2)).min(10);
                }
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(err);
            }
        }
    };

    let _ = stdin_handle.join();
    let stdout_bytes = stdout_handle.join().unwrap_or_default();
    let stderr_bytes = stderr_handle.join().unwrap_or_default();

    let status = status.map_err(|err| {
        GitOpsError::CommandFailed(format!("git {} wait failed: {err}", args.join(" ")))
    })?;

    if !status.success() {
        let stderr_str = String::from_utf8_lossy(&stderr_bytes);
        return Err(GitOpsError::CommandFailed(format!(
            "git {} failed ({status}): {}",
            args.join(" "),
            stderr_str.trim()
        )));
    }

    Ok(stdout_bytes)
}

/// Validates a repository-relative path through the shared traversal/symlink guard.
pub(crate) fn validate_repo_path(
    repo_root: &Path,
    rel_path: &str,
) -> Result<(String, PathBuf), GitOpsError> {
    validate_repo_file_path(repo_root, rel_path).map_err(|err| match err {
        CoreError::Io(err) => GitOpsError::Io(err.to_string()),
        other => GitOpsError::InvalidPath(other.to_string()),
    })
}

/// Validates a Git revision/ref through the shared ref guard.
pub(crate) fn validate_ref(ref_str: &str) -> Result<String, GitOpsError> {
    match validate_git_ref(ref_str) {
        Ok(clean) => Ok(clean.to_string()),
        Err(err) => Err(GitOpsError::InvalidRef(err.to_string())),
    }
}

fn trim_stdout(out: &[u8]) -> String {
    String::from_utf8_lossy(out)
        .trim_end_matches(['\r', '\n'])
        .to_string()
}

fn map_git_exec_error(err: GitExecError) -> GitOpsError {
    match err {
        GitExecError::TimedOut(msg) => GitOpsError::Timeout(msg),
        GitExecError::Spawn(msg) => GitOpsError::SpawnFailed(msg),
        GitExecError::Failed(msg) => GitOpsError::CommandFailed(msg),
    }
}

fn map_core_error(err: CoreError) -> GitOpsError {
    match err {
        CoreError::Io(err) => GitOpsError::Io(err.to_string()),
        CoreError::Git(msg) => GitOpsError::CommandFailed(msg),
        other => GitOpsError::CommandFailed(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gitdiff::repo::{GIT_COMMAND_TIMEOUT, resolve_git_repo_root, run_git_with_timeout};
    use std::fs;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    static EXEC_TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

    struct ExecTempDir {
        path: PathBuf,
    }

    impl ExecTempDir {
        fn new(prefix: &str) -> Self {
            let id = EXEC_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "agent-desk-gitops-exec-{prefix}-{}-{id}",
                std::process::id()
            ));
            fs::create_dir_all(&path).expect("create exec temp dir");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for ExecTempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn git_in(dir: &Path, args: &[&str]) {
        let output = Command::new("git")
            .arg("-c")
            .arg("user.name=Test User")
            .arg("-c")
            .arg("user.email=test@example.com")
            .arg("-c")
            .arg("commit.gpgsign=false")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .expect("spawn test git");
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn validate_repo_path_matches_shared_path_guard() {
        let temp = ExecTempDir::new("path");
        let repo = temp.path().join("repo");
        fs::create_dir_all(&repo).expect("create repo");
        git_in(&repo, &["init", "-b", "main"]);
        fs::write(repo.join("ok.txt"), b"ok\n").expect("write file");

        let (clean, abs) = validate_repo_path(&repo, "ok.txt").expect("valid path");
        assert_eq!(clean, "ok.txt");
        assert!(abs.ends_with("ok.txt"));
        assert!(validate_repo_path(&repo, "../escape.txt").is_err());
        assert!(validate_repo_path(&repo, "/etc/passwd").is_err());
    }

    #[test]
    fn validate_ref_matches_shared_ref_guard() {
        assert_eq!(validate_ref(" HEAD~1 ").expect("valid ref"), "HEAD~1");
        assert_eq!(validate_ref("main").expect("valid branch"), "main");
        assert!(validate_ref("--upload-pack=evil").is_err());
        assert!(validate_ref("main branch").is_err());
        assert!(validate_ref("").is_err());
    }

    #[test]
    fn run_git_uses_timeout_helper_and_resolve_repo_root_matches_shared_helper() {
        let temp = ExecTempDir::new("run");
        let repo = temp.path().join("repo");
        fs::create_dir_all(&repo).expect("create repo");
        git_in(&repo, &["init", "-b", "main"]);

        let resolved = resolve_repo_root(&repo, None).expect("resolve wrapper");
        let shared = resolve_git_repo_root(&repo, None)
            .expect("shared resolve")
            .expect("is repo");
        assert_eq!(resolved, shared);

        let out = run_git(&repo, &["rev-parse", "--is-inside-work-tree"]).expect("run git");
        assert_eq!(String::from_utf8_lossy(&out).trim(), "true");

        let direct = run_git_with_timeout(
            &repo,
            &["rev-parse", "--is-inside-work-tree"],
            GIT_COMMAND_TIMEOUT,
        )
        .expect("direct shared helper");
        assert_eq!(out, direct);
    }
}
