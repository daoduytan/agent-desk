use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::{GitOpsError, exec};

const GIT_WRITE_TIMEOUT: Duration = Duration::from_secs(60);
const STASH_FORMAT: &str = "%gd%x00%H%x00%at%x00%aI%x00%gs%x1e";
const RECORD_SEPARATOR: u8 = 0x1e;

/// One entry from `git stash list`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StashEntry {
    pub index: usize,
    pub reference: String,
    pub branch: Option<String>,
    pub message: String,
    pub oid: String,
    pub timestamp: i64,
    pub date: String,
}

/// Lists all stash entries ordered from newest (`stash@{0}`) to oldest.
pub fn list_stashes(
    workspace_path: &Path,
    allowed_roots: Option<&[PathBuf]>,
) -> Result<Vec<StashEntry>, GitOpsError> {
    let repo_root = exec::resolve_repo_root(workspace_path, allowed_roots)?;
    let arg = format!("--format={STASH_FORMAT}");
    let out = exec::run_git(&repo_root, &["stash", "list", &arg])?;
    Ok(parse_stash_list(&out))
}

/// Pushes current working-tree changes onto the stash stack.
///
/// Returns `Ok(None)` when there are no local changes to save.
pub fn push_stash(
    workspace_path: &Path,
    allowed_roots: Option<&[PathBuf]>,
    message: Option<&str>,
    include_untracked: bool,
) -> Result<Option<StashEntry>, GitOpsError> {
    let repo_root = exec::resolve_repo_root(workspace_path, allowed_roots)?;
    let clean_message = match message {
        Some(raw) => {
            if raw.contains('\0') {
                return Err(GitOpsError::InvalidRef(
                    "stash message must not contain NUL bytes".to_string(),
                ));
            }
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        }
        None => None,
    };

    let mut args = vec!["stash", "push"];
    if include_untracked {
        args.push("-u");
    }
    if let Some(msg) = clean_message {
        args.push("-m");
        args.push(msg);
    }

    let out = exec::run_git_timeout(&repo_root, &args, GIT_WRITE_TIMEOUT)?;
    let stdout = String::from_utf8_lossy(&out);
    if stdout.contains("No local changes to save") {
        return Ok(None);
    }

    let stashes = list_stashes(&repo_root, None)?;
    Ok(stashes.into_iter().next())
}

/// Pops a stash entry (defaults to `stash@{0}` when `stash_ref` is `None`).
pub fn pop_stash(
    workspace_path: &Path,
    allowed_roots: Option<&[PathBuf]>,
    stash_ref: Option<&str>,
) -> Result<(), GitOpsError> {
    let repo_root = exec::resolve_repo_root(workspace_path, allowed_roots)?;
    let validated = match stash_ref {
        Some(raw) => Some(validate_stash_ref(raw)?),
        None => None,
    };

    let mut args = vec!["stash", "pop"];
    if let Some(ref r) = validated {
        args.push(r.as_str());
    }
    exec::run_git_timeout(&repo_root, &args, GIT_WRITE_TIMEOUT)?;
    Ok(())
}

/// Drops a stash entry without applying its changes.
pub fn drop_stash(
    workspace_path: &Path,
    allowed_roots: Option<&[PathBuf]>,
    stash_ref: &str,
) -> Result<(), GitOpsError> {
    let repo_root = exec::resolve_repo_root(workspace_path, allowed_roots)?;
    let validated = validate_stash_ref(stash_ref)?;

    exec::run_git_timeout(
        &repo_root,
        &["stash", "drop", validated.as_str()],
        GIT_WRITE_TIMEOUT,
    )?;
    Ok(())
}

fn validate_stash_ref(raw: &str) -> Result<String, GitOpsError> {
    let clean = exec::validate_ref(raw)?;
    let index_part = clean
        .strip_prefix("stash@{")
        .and_then(|s| s.strip_suffix('}'));
    let Some(digits) = index_part else {
        return Err(GitOpsError::InvalidRef(format!(
            "invalid stash reference: {raw:?}"
        )));
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(GitOpsError::InvalidRef(format!(
            "invalid stash reference: {raw:?}"
        )));
    }
    Ok(clean)
}

fn parse_stash_list(raw: &[u8]) -> Vec<StashEntry> {
    let mut entries = Vec::new();
    for (fallback_idx, record) in raw.split(|&b| b == RECORD_SEPARATOR).enumerate() {
        let trimmed = trim_leading_newlines(record);
        if trimmed.is_empty() {
            continue;
        }
        let fields: Vec<&[u8]> = trimmed.split(|&b| b == 0).collect();
        if fields.len() < 5 {
            continue;
        }
        let reference = String::from_utf8_lossy(fields[0]).into_owned();
        let index = parse_stash_index(&reference).unwrap_or(fallback_idx);
        let oid = String::from_utf8_lossy(fields[1]).into_owned();
        let timestamp = String::from_utf8_lossy(fields[2])
            .parse::<i64>()
            .unwrap_or(0);
        let date = String::from_utf8_lossy(fields[3]).into_owned();
        let subject = String::from_utf8_lossy(fields[4]).into_owned();
        let (branch, message) = parse_stash_subject(&subject);

        entries.push(StashEntry {
            index,
            reference,
            branch,
            message,
            oid,
            timestamp,
            date,
        });
    }
    entries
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

fn parse_stash_index(reference: &str) -> Option<usize> {
    reference
        .strip_prefix("stash@{")
        .and_then(|s| s.strip_suffix('}'))
        .and_then(|s| s.parse::<usize>().ok())
}

fn parse_stash_subject(subject: &str) -> (Option<String>, String) {
    for prefix in ["WIP on ", "On "] {
        if let Some(rest) = subject.strip_prefix(prefix)
            && let Some((branch, msg)) = rest.split_once(':')
        {
            let branch = branch.trim();
            let branch_opt = if branch.is_empty() {
                None
            } else {
                Some(branch.to_string())
            };
            return (branch_opt, msg.trim().to_string());
        }
    }
    (None, subject.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    static STASH_TEMP_COUNTER: AtomicU64 = AtomicU64::new(1);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(prefix: &str) -> Self {
            let id = STASH_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "agent-desk-gitops-stash-{prefix}-{}-{id}",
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

    fn git_in(dir: &Path, args: &[&str]) {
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
    }

    fn init_repo(dir: &Path, branch: &str) {
        fs::create_dir_all(dir).expect("create repo dir");
        git_in(dir, &["init", "-b", branch]);
        fs::write(dir.join("file.txt"), b"base\n").expect("write base file");
        git_in(dir, &["add", "-A"]);
        git_in(dir, &["commit", "-m", "initial"]);
    }

    #[test]
    fn stash_list_push_pop_round_trip() {
        let temp = TempDir::new("roundtrip");
        let repo = temp.path().join("repo");
        init_repo(&repo, "main");

        assert!(list_stashes(&repo, None).expect("empty list").is_empty());
        assert_eq!(
            push_stash(&repo, None, Some("noop"), true).expect("clean push"),
            None
        );

        // Modify tracked file and add an untracked file.
        fs::write(repo.join("file.txt"), b"modified\n").expect("modify file");
        fs::write(repo.join("draft.txt"), b"untracked\n").expect("write untracked");

        let pushed = push_stash(&repo, None, Some("save wip"), true)
            .expect("push stash")
            .expect("stash entry created");
        assert_eq!(pushed.index, 0);
        assert_eq!(pushed.reference, "stash@{0}");
        assert_eq!(pushed.branch.as_deref(), Some("main"));
        assert_eq!(pushed.message, "save wip");

        assert_eq!(
            fs::read_to_string(repo.join("file.txt")).expect("read file"),
            "base\n"
        );
        assert!(!repo.join("draft.txt").exists());

        let listed = list_stashes(&repo, None).expect("list after push");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].reference, "stash@{0}");

        pop_stash(&repo, None, Some("stash@{0}")).expect("pop stash");
        assert_eq!(
            fs::read_to_string(repo.join("file.txt")).expect("read restored file"),
            "modified\n"
        );
        assert_eq!(
            fs::read_to_string(repo.join("draft.txt")).expect("read restored untracked"),
            "untracked\n"
        );
        assert!(
            list_stashes(&repo, None)
                .expect("list after pop")
                .is_empty()
        );
    }

    #[test]
    fn pop_stash_rejects_invalid_stash_reference() {
        let temp = TempDir::new("invalid-ref");
        let repo = temp.path().join("repo");
        init_repo(&repo, "main");

        for bad in ["-f", "main", "stash@{abc}", "stash@{}", "stash@{0} extra"] {
            let err = pop_stash(&repo, None, Some(bad)).expect_err("reject bad stash ref");
            assert!(
                matches!(err, GitOpsError::InvalidRef(_)),
                "expected InvalidRef for {bad:?}, got {err:?}"
            );
        }
    }

    #[test]
    fn drop_stash_removes_targeted_entry_without_applying_changes() {
        let temp = TempDir::new("drop-roundtrip");
        let repo = temp.path().join("repo");
        init_repo(&repo, "main");

        fs::write(repo.join("file.txt"), b"first\n").expect("modify file for first stash");
        push_stash(&repo, None, Some("first stash"), true).expect("push first stash");
        fs::write(repo.join("file.txt"), b"second\n").expect("modify file for second stash");
        push_stash(&repo, None, Some("second stash"), true).expect("push second stash");

        drop_stash(&repo, None, "stash@{0}").expect("drop newest stash");

        assert_eq!(
            fs::read_to_string(repo.join("file.txt")).expect("read file after drop"),
            "base\n"
        );
        let listed = list_stashes(&repo, None).expect("list after drop");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].reference, "stash@{0}");
        assert_eq!(listed[0].message, "first stash");

        let err = drop_stash(&repo, None, "stash@{1}").expect_err("missing stash entry");
        assert!(
            matches!(err, GitOpsError::CommandFailed(_)),
            "expected CommandFailed for missing stash entry, got {err:?}"
        );
        assert_eq!(
            list_stashes(&repo, None)
                .expect("list after failed drop")
                .len(),
            1
        );
    }

    #[test]
    fn drop_stash_rejects_invalid_stash_reference() {
        let temp = TempDir::new("drop-invalid-ref");
        let repo = temp.path().join("repo");
        init_repo(&repo, "main");

        for bad in [
            "",
            "-f",
            "--all",
            "main",
            "stash",
            "stash@{abc}",
            "stash@{}",
            "stash@{0} extra",
        ] {
            let err = drop_stash(&repo, None, bad).expect_err("reject bad stash ref");
            assert!(
                matches!(err, GitOpsError::InvalidRef(_)),
                "expected InvalidRef for {bad:?}, got {err:?}"
            );
        }
    }
}
