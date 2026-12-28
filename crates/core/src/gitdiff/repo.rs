use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Cursor, Read};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::gitdiff::parse::{
    BINARY_SNIFF_BYTES, DiffCommitRange, DiffFileGroup, DiffFileStatus, DiffFileSummary, DiffHunk,
    DiffLine, DiffLineType, DiffSource, FileLineChanges, GIT_EMPTY_TREE_HASH, GitStatusEntry,
    MAX_DIFF_FILE_BYTES, MAX_DIFF_FILE_LINES, MAX_DIFF_SUMMARY_FILES, ParsedUnifiedDiff,
    SessionDiffSummary, SessionFileDiff, TaskDiffScope, map_diff_to_line_changes,
    parse_git_status_z, parse_name_status_z, parse_numstat_z, parse_unified_diff_stream,
};
use crate::gitops;
use crate::models::CoreError;

/// Default timeout enforced on every read-only `git` subprocess invocation.
pub const GIT_COMMAND_TIMEOUT: Duration = Duration::from_secs(5);

const MAX_STDERR_CAPTURE_BYTES: usize = 64 * 1024;

#[derive(Debug)]
pub(crate) enum GitExecError {
    Spawn(String),
    TimedOut(String),
    Failed(String),
}

impl From<GitExecError> for CoreError {
    fn from(err: GitExecError) -> Self {
        match err {
            GitExecError::Spawn(msg) | GitExecError::TimedOut(msg) | GitExecError::Failed(msg) => {
                Self::Git(msg)
            }
        }
    }
}

/// Validates `workspace_path` (against `allowed_roots` if provided) and returns the
/// canonicalized Git repository root, or `Ok(None)` when `workspace_path` is not inside
/// an allowed Git repository.
pub fn resolve_git_repo_root(
    workspace_path: &Path,
    allowed_roots: Option<&[PathBuf]>,
) -> Result<Option<PathBuf>, CoreError> {
    if is_blank_or_nul_path(workspace_path) {
        return Err(CoreError::Git(
            "invalid workspace path: path is empty or contains NUL".to_string(),
        ));
    }

    let resolved_workspace = std::fs::canonicalize(workspace_path)
        .map_err(|err| CoreError::Git(format!("invalid workspace path: {err}")))?;
    if !resolved_workspace.is_dir() {
        return Err(CoreError::Git(
            "invalid workspace path: not an existing directory".to_string(),
        ));
    }

    if let Some(roots) = allowed_roots
        && !is_within_any_allowed_root(&resolved_workspace, roots)
    {
        return Err(CoreError::Git(
            "workspace path is outside configured allowed roots".to_string(),
        ));
    }

    let out = match run_git_with_timeout(
        &resolved_workspace,
        &["rev-parse", "--show-toplevel"],
        GIT_COMMAND_TIMEOUT,
    ) {
        Ok(out) => out,
        Err(GitExecError::Failed(_)) => return Ok(None),
        Err(err) => return Err(err.into()),
    };

    let raw_root = String::from_utf8_lossy(&out);
    let trimmed_root = raw_root.trim_end_matches(['\r', '\n']);
    if trimmed_root.is_empty() {
        return Ok(None);
    }

    let Ok(resolved_root) = std::fs::canonicalize(Path::new(trimmed_root)) else {
        return Ok(None);
    };

    // Guard against nested workspaces inside an external parent Git repo outside allowed_roots.
    if let Some(roots) = allowed_roots
        && !is_within_any_allowed_root(&resolved_root, roots)
    {
        return Ok(None);
    }

    Ok(Some(resolved_root))
}

/// Validates and normalizes `rel_path` inside `repo_root`, rejecting path traversal,
/// absolute paths, NUL bytes, and symlink escapes (including missing files under symlinked dirs).
///
/// Returns `(clean_rel_slash, joined_abs_path)`.
pub fn validate_repo_file_path(
    repo_root: &Path,
    rel_path: &str,
) -> Result<(String, PathBuf), CoreError> {
    if is_blank_or_nul_path(repo_root) {
        return Err(CoreError::Git(
            "invalid diff path: repository root is empty or contains NUL".to_string(),
        ));
    }

    let resolved_repo_root = std::fs::canonicalize(repo_root)
        .map_err(|err| CoreError::Git(format!("invalid diff path: bad repo root: {err}")))?;

    let clean_rel = clean_repo_rel_path(rel_path)?;
    let joined = resolved_repo_root.join(&clean_rel);

    if joined == resolved_repo_root || !joined.starts_with(&resolved_repo_root) {
        return Err(CoreError::Git(
            "invalid diff path: resolved outside repository root".to_string(),
        ));
    }

    match std::fs::symlink_metadata(&joined) {
        Ok(_) => {
            let resolved_target = std::fs::canonicalize(&joined).map_err(|err| {
                CoreError::Git(format!(
                    "invalid diff path: failed to resolve target: {err}"
                ))
            })?;
            if !resolved_target.starts_with(&resolved_repo_root) {
                return Err(CoreError::Git(
                    "invalid diff path: symlink resolves outside repository root".to_string(),
                ));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if !existing_ancestor_within_root(&resolved_repo_root, &joined) {
                return Err(CoreError::Git(
                    "invalid diff path: ancestor resolves outside repository root".to_string(),
                ));
            }
        }
        Err(err) => {
            return Err(CoreError::Git(format!(
                "invalid diff path: metadata lookup failed: {err}"
            )));
        }
    }

    Ok((clean_rel, joined))
}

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
) -> HashMap<String, usize> {
    let mut results = HashMap::with_capacity(inputs.len());
    let mut by_repo: HashMap<PathBuf, Vec<&SessionUncommittedInput>> = HashMap::new();

    for input in inputs {
        results.insert(input.session_id.clone(), 0);
        if input.scope.paths.is_empty() {
            continue;
        }
        let Ok(Some(repo_root)) = resolve_git_repo_root(&input.workspace_path, allowed_roots)
        else {
            continue;
        };
        by_repo.entry(repo_root).or_default().push(input);
    }

    for (repo_root, repo_inputs) in by_repo {
        let Ok(status_out) = run_git_with_timeout(
            &repo_root,
            &["status", "--porcelain=v1", "-z", "-uall"],
            GIT_COMMAND_TIMEOUT,
        ) else {
            continue;
        };
        let entries = parse_git_status_z(&status_out);
        if entries.is_empty() {
            continue;
        }

        for input in repo_inputs {
            let touched = normalize_touched_paths(&repo_root, &input.scope.paths);
            if touched.is_empty() {
                continue;
            }
            let count = entries
                .iter()
                .filter(|entry| {
                    touched.contains(&entry.path)
                        || (!entry.old_path.is_empty() && touched.contains(&entry.old_path))
                })
                .count();
            results.insert(input.session_id.clone(), count);
        }
    }

    results
}

/// Computes a read-only Git diff summary for `workspace_path`, marking task-touched files
/// from `scope` and falling back to committed task changes when the working tree is clean.
pub fn compute_workspace_diff_summary(
    session_id: &str,
    workspace_path: &Path,
    allowed_roots: Option<&[PathBuf]>,
    scope: &TaskDiffScope,
) -> Result<SessionDiffSummary, CoreError> {
    let mut summary = SessionDiffSummary {
        session_id: session_id.to_string(),
        workspace_path: workspace_path.to_string_lossy().into_owned(),
        ..SessionDiffSummary::default()
    };

    let Some(repo_root) = resolve_git_repo_root(workspace_path, allowed_roots)? else {
        return Ok(summary);
    };

    summary.is_git_repo = true;
    summary.repo_root = repo_root.to_string_lossy().into_owned();
    summary.branch = resolve_git_branch(&repo_root);

    let touched_rel_set = normalize_touched_paths(&repo_root, &scope.paths);

    let status_out = run_git_with_timeout(
        &repo_root,
        &["status", "--porcelain=v1", "-z", "-uall"],
        GIT_COMMAND_TIMEOUT,
    )?;
    let entries = parse_git_status_z(&status_out);
    let has_head = has_git_head(&repo_root)?;
    let ahead_behind = gitops::read_ahead_behind(&repo_root, has_head);
    summary.ahead = ahead_behind.ahead;
    summary.behind = ahead_behind.behind;

    if entries.is_empty() {
        if !touched_rel_set.is_empty() && has_head {
            return compute_committed_task_summary(&repo_root, summary, &touched_rel_set, scope);
        }
        return Ok(summary);
    }

    summary.source = DiffSource::WorkingTree;
    summary.committed_range = None;

    let has_staged = entries.iter().any(|e| e.staged);
    let has_unstaged = entries.iter().any(|e| e.unstaged);

    let staged_numstats = if has_staged {
        let out = run_git_with_timeout(
            &repo_root,
            &["diff", "--cached", "--numstat", "-z", "-M"],
            GIT_COMMAND_TIMEOUT,
        )?;
        parse_numstat_z(&out)
    } else {
        std::collections::HashMap::new()
    };

    let unstaged_numstats = if has_unstaged {
        let out = run_git_with_timeout(
            &repo_root,
            &["diff", "--numstat", "-z", "-M"],
            GIT_COMMAND_TIMEOUT,
        )?;
        parse_numstat_z(&out)
    } else {
        std::collections::HashMap::new()
    };

    let mut files = Vec::with_capacity(entries.len());
    let mut total_additions: usize = 0;
    let mut total_deletions: usize = 0;

    for entry in entries {
        let touched_by_task = touched_rel_set.contains(&entry.path)
            || (!entry.old_path.is_empty() && touched_rel_set.contains(&entry.old_path));

        if entry.is_untracked() {
            let mut item = DiffFileSummary {
                path: entry.path.clone(),
                old_path: entry.old_path,
                status: entry.status,
                group: DiffFileGroup::Untracked,
                additions: 0,
                deletions: 0,
                is_binary: false,
                touched_by_task,
            };
            if let Ok((additions, is_binary)) = inspect_untracked_summary(&repo_root, &entry.path) {
                item.additions = additions;
                item.is_binary = is_binary;
            }
            total_additions = total_additions.saturating_add(item.additions);
            total_deletions = total_deletions.saturating_add(item.deletions);
            files.push(item);
            continue;
        }

        if entry.staged {
            let mut item = DiffFileSummary {
                path: entry.path.clone(),
                old_path: entry.old_path.clone(),
                status: entry.status,
                group: DiffFileGroup::Staged,
                additions: 0,
                deletions: 0,
                is_binary: false,
                touched_by_task,
            };
            if let Some(stat) = staged_numstats.get(&entry.path) {
                item.additions = stat.additions;
                item.deletions = stat.deletions;
                item.is_binary = stat.is_binary;
            }
            total_additions = total_additions.saturating_add(item.additions);
            total_deletions = total_deletions.saturating_add(item.deletions);
            files.push(item);
        }

        if entry.unstaged {
            let unstaged_status = if entry.staged
                && matches!(
                    entry.status,
                    DiffFileStatus::Added | DiffFileStatus::Renamed
                ) {
                DiffFileStatus::Modified
            } else {
                entry.status
            };
            let unstaged_old_path = if entry.staged && entry.status == DiffFileStatus::Renamed {
                String::new()
            } else {
                entry.old_path.clone()
            };
            let mut item = DiffFileSummary {
                path: entry.path.clone(),
                old_path: unstaged_old_path,
                status: unstaged_status,
                group: DiffFileGroup::Unstaged,
                additions: 0,
                deletions: 0,
                is_binary: false,
                touched_by_task,
            };
            if let Some(stat) = unstaged_numstats.get(&entry.path) {
                item.additions = stat.additions;
                item.deletions = stat.deletions;
                item.is_binary = stat.is_binary;
            }
            total_additions = total_additions.saturating_add(item.additions);
            total_deletions = total_deletions.saturating_add(item.deletions);
            files.push(item);
        }
    }

    files.sort_by(|a, b| {
        b.touched_by_task
            .cmp(&a.touched_by_task)
            .then_with(|| a.path.cmp(&b.path))
            .then_with(|| diff_group_sort_rank(a.group).cmp(&diff_group_sort_rank(b.group)))
    });

    summary.has_task_filter = files.iter().any(|f| f.touched_by_task);
    summary.total_files = files.len();
    summary.total_additions = total_additions;
    summary.total_deletions = total_deletions;

    if files.len() > MAX_DIFF_SUMMARY_FILES {
        summary.truncated = true;
        files.truncate(MAX_DIFF_SUMMARY_FILES);
    }
    summary.files = files;

    Ok(summary)
}

fn diff_group_sort_rank(group: DiffFileGroup) -> u8 {
    match group {
        DiffFileGroup::Staged => 0,
        DiffFileGroup::Unstaged => 1,
        DiffFileGroup::Untracked => 2,
    }
}

/// Computes the lazy-loaded parsed unified diff (or synthesized untracked/unborn added diff)
/// for a single repository-relative path in either working-tree or committed mode.
pub fn compute_workspace_file_diff(
    workspace_path: &Path,
    allowed_roots: Option<&[PathBuf]>,
    rel_path: &str,
    old_path: Option<&str>,
    committed_range: Option<&DiffCommitRange>,
) -> Result<SessionFileDiff, CoreError> {
    compute_workspace_file_diff_for_group(
        workspace_path,
        allowed_roots,
        rel_path,
        old_path,
        committed_range,
        None,
    )
}

/// Computes the lazy-loaded parsed unified diff for a single repository-relative path,
/// optionally scoped to a specific working-tree [`DiffFileGroup`].
///
/// Passing `group = None` preserves the existing combined working-tree default (`HEAD` vs
/// working tree, or `--cached` when `HEAD` is unborn).
pub fn compute_workspace_file_diff_for_group(
    workspace_path: &Path,
    allowed_roots: Option<&[PathBuf]>,
    rel_path: &str,
    old_path: Option<&str>,
    committed_range: Option<&DiffCommitRange>,
    group: Option<DiffFileGroup>,
) -> Result<SessionFileDiff, CoreError> {
    let repo_root = resolve_git_repo_root(workspace_path, allowed_roots)?;
    let Some(repo_root) = repo_root else {
        // Still validate path inputs so traversal attempts report invalid path errors.
        let _ = validate_repo_file_path(workspace_path, rel_path)?;
        if let Some(old) = old_path
            && !old.is_empty()
        {
            let _ = validate_repo_file_path(workspace_path, old)?;
        }
        return Err(CoreError::Git(
            "workspace is not a Git repository".to_string(),
        ));
    };

    let (clean_rel, abs_path) = validate_repo_file_path(&repo_root, rel_path)?;
    let clean_old = match old_path {
        Some(old) if !old.is_empty() => Some(validate_repo_file_path(&repo_root, old)?.0),
        _ => None,
    };

    if let Some(range) = committed_range {
        let base_ref = validate_git_ref(&range.base_ref)?;
        let end_ref = validate_git_ref(&range.end_ref)?;

        let mut ns_args: Vec<&str> = vec!["diff", "--name-status", "-z", "-M", base_ref, end_ref];
        ns_args.push("--");
        if let Some(ref old) = clean_old {
            ns_args.push(old.as_str());
        }
        ns_args.push(clean_rel.as_str());

        let ns_out = run_git_with_timeout(&repo_root, &ns_args, GIT_COMMAND_TIMEOUT)?;
        let committed_entries = parse_name_status_z(&ns_out);

        let target = committed_entries
            .iter()
            .find(|e| {
                e.path == clean_rel
                    && clean_old
                        .as_deref()
                        .is_none_or(|old| e.old_path.is_empty() || e.old_path == old)
            })
            .or_else(|| committed_entries.iter().find(|e| e.path == clean_rel))
            .ok_or_else(|| {
                CoreError::Git(format!(
                    "diff file not found in committed range: {clean_rel}"
                ))
            })?;

        let validated_entry_old = if !target.old_path.is_empty() {
            Some(validate_repo_file_path(&repo_root, &target.old_path)?.0)
        } else {
            None
        };

        let mut diff_args: Vec<&str> = vec![
            "diff",
            "--no-ext-diff",
            "--no-color",
            "-M",
            base_ref,
            end_ref,
            "--",
        ];
        if target.status == DiffFileStatus::Renamed
            && let Some(ref old) = validated_entry_old
        {
            diff_args.push(old.as_str());
            diff_args.push(clean_rel.as_str());
        } else {
            diff_args.push(clean_rel.as_str());
        }

        let parsed = run_and_parse_unified_diff(&repo_root, &diff_args, GIT_COMMAND_TIMEOUT)?;
        return Ok(SessionFileDiff {
            path: clean_rel,
            old_path: validated_entry_old.unwrap_or_default(),
            status: target.status,
            is_binary: parsed.is_binary,
            truncated: parsed.truncated,
            additions: parsed.additions,
            deletions: parsed.deletions,
            hunks: parsed.hunks,
        });
    }

    // Working-tree mode: run unscoped `git status` so renames remain `R` with their old_path.
    let status_out = run_git_with_timeout(
        &repo_root,
        &["status", "--porcelain=v1", "-z", "-uall"],
        GIT_COMMAND_TIMEOUT,
    )?;
    let entries = parse_git_status_z(&status_out);
    let target_entry = entries
        .iter()
        .find(|entry| entry.path == clean_rel)
        .ok_or_else(|| CoreError::Git(format!("diff file not found: {clean_rel}")))?;

    let has_head = has_git_head(&repo_root)?;

    match group {
        Some(DiffFileGroup::Untracked) => {
            if !target_entry.is_untracked() {
                return Err(CoreError::Git(format!(
                    "diff file is not untracked: {clean_rel}"
                )));
            }
            return read_file_as_added_diff(&clean_rel, &abs_path, target_entry);
        }
        Some(DiffFileGroup::Staged) => {
            if !target_entry.staged {
                return Err(CoreError::Git(format!(
                    "diff file is not staged: {clean_rel}"
                )));
            }
            let validated_entry_old = if !target_entry.old_path.is_empty() {
                Some(validate_repo_file_path(&repo_root, &target_entry.old_path)?.0)
            } else {
                clean_old
            };
            let mut diff_args: Vec<&str> = vec![
                "diff",
                "--no-ext-diff",
                "--no-color",
                "-M",
                "--cached",
                "--",
            ];
            if target_entry.status == DiffFileStatus::Renamed
                && let Some(ref old) = validated_entry_old
            {
                diff_args.push(old.as_str());
                diff_args.push(clean_rel.as_str());
            } else {
                diff_args.push(clean_rel.as_str());
            }
            let parsed = run_and_parse_unified_diff(&repo_root, &diff_args, GIT_COMMAND_TIMEOUT)?;
            return Ok(SessionFileDiff {
                path: clean_rel,
                old_path: if target_entry.status == DiffFileStatus::Renamed {
                    validated_entry_old.unwrap_or_default()
                } else {
                    target_entry.old_path.clone()
                },
                status: target_entry.status,
                is_binary: parsed.is_binary,
                truncated: parsed.truncated,
                additions: parsed.additions,
                deletions: parsed.deletions,
                hunks: parsed.hunks,
            });
        }
        Some(DiffFileGroup::Unstaged) => {
            if !target_entry.unstaged {
                return Err(CoreError::Git(format!(
                    "diff file is not unstaged: {clean_rel}"
                )));
            }
            let diff_args: Vec<&str> = vec![
                "diff",
                "--no-ext-diff",
                "--no-color",
                "-M",
                "--",
                clean_rel.as_str(),
            ];
            let parsed = run_and_parse_unified_diff(&repo_root, &diff_args, GIT_COMMAND_TIMEOUT)?;
            let unstaged_status = if target_entry.staged
                && matches!(
                    target_entry.status,
                    DiffFileStatus::Added | DiffFileStatus::Renamed
                ) {
                DiffFileStatus::Modified
            } else {
                target_entry.status
            };
            return Ok(SessionFileDiff {
                path: clean_rel,
                old_path: String::new(),
                status: unstaged_status,
                is_binary: parsed.is_binary,
                truncated: parsed.truncated,
                additions: parsed.additions,
                deletions: parsed.deletions,
                hunks: parsed.hunks,
            });
        }
        None => {}
    }

    if target_entry.status == DiffFileStatus::Untracked
        || (!has_head
            && target_entry.status == DiffFileStatus::Added
            && std::fs::symlink_metadata(&abs_path).is_ok())
    {
        return read_file_as_added_diff(&clean_rel, &abs_path, target_entry);
    }

    let validated_entry_old = if !target_entry.old_path.is_empty() {
        Some(validate_repo_file_path(&repo_root, &target_entry.old_path)?.0)
    } else {
        clean_old
    };

    let mut diff_args: Vec<&str> = vec!["diff", "--no-ext-diff", "--no-color", "-M"];
    if has_head {
        diff_args.push("HEAD");
    } else {
        diff_args.push("--cached");
    }
    diff_args.push("--");
    if target_entry.status == DiffFileStatus::Renamed
        && let Some(ref old) = validated_entry_old
    {
        diff_args.push(old.as_str());
        diff_args.push(clean_rel.as_str());
    } else {
        diff_args.push(clean_rel.as_str());
    }

    let parsed = run_and_parse_unified_diff(&repo_root, &diff_args, GIT_COMMAND_TIMEOUT)?;
    Ok(SessionFileDiff {
        path: clean_rel,
        old_path: if target_entry.status == DiffFileStatus::Renamed {
            validated_entry_old.unwrap_or_default()
        } else {
            target_entry.old_path.clone()
        },
        status: target_entry.status,
        is_binary: parsed.is_binary,
        truncated: parsed.truncated,
        additions: parsed.additions,
        deletions: parsed.deletions,
        hunks: parsed.hunks,
    })
}

/// Computes working-tree line changes for one repository-relative file.
///
/// Returns `Ok(None)` for non-Git workspaces, clean or out-of-scope files, and binary files.
pub fn compute_workspace_file_line_changes(
    workspace_path: &Path,
    allowed_roots: Option<&[PathBuf]>,
    rel_path: &str,
) -> Result<Option<FileLineChanges>, CoreError> {
    let repo_root = resolve_git_repo_root(workspace_path, allowed_roots)?;
    let Some(repo_root) = repo_root else {
        let _ = validate_repo_file_path(workspace_path, rel_path)?;
        return Ok(None);
    };

    let (clean_rel, _) = validate_repo_file_path(&repo_root, rel_path)?;
    if !workspace_file_has_status(&repo_root, &clean_rel)? {
        return Ok(None);
    }

    let diff = compute_workspace_file_diff(workspace_path, allowed_roots, &clean_rel, None, None)?;
    if diff.is_binary {
        return Ok(None);
    }

    Ok(Some(map_diff_to_line_changes(&diff)))
}

fn workspace_file_has_status(repo_root: &Path, rel_path: &str) -> Result<bool, CoreError> {
    let out = run_git_with_timeout(
        repo_root,
        &["status", "--porcelain=v1", "-z", "-uall", "--", rel_path],
        GIT_COMMAND_TIMEOUT,
    )?;
    Ok(parse_git_status_z(&out)
        .iter()
        .any(|entry| entry.path == rel_path))
}

fn is_blank_or_nul_path(path: &Path) -> bool {
    let raw = path.as_os_str();
    raw.is_empty()
        || raw.as_encoded_bytes().contains(&0)
        || path.to_string_lossy().trim().is_empty()
}

fn is_within_any_allowed_root(resolved_target: &Path, allowed_roots: &[PathBuf]) -> bool {
    for root in allowed_roots {
        if is_blank_or_nul_path(root) {
            continue;
        }
        let Ok(resolved_root) = std::fs::canonicalize(root) else {
            continue;
        };
        if resolved_target.starts_with(&resolved_root) {
            return true;
        }
    }
    false
}

fn clean_repo_rel_path(rel_path: &str) -> Result<String, CoreError> {
    if rel_path.trim().is_empty() || rel_path.contains('\0') {
        return Err(CoreError::Git(
            "invalid diff path: empty or contains NUL".to_string(),
        ));
    }
    if rel_path.starts_with('/') || rel_path.starts_with('\\') || Path::new(rel_path).is_absolute()
    {
        return Err(CoreError::Git(
            "invalid diff path: absolute path is not allowed".to_string(),
        ));
    }

    let mut segments = Vec::new();
    for part in rel_path.split(['/', '\\']) {
        if part.is_empty() {
            continue;
        }
        if part == "." || part == ".." {
            return Err(CoreError::Git(
                "invalid diff path: '.' and '..' segments are not allowed".to_string(),
            ));
        }
        segments.push(part);
    }

    if segments.is_empty() {
        return Err(CoreError::Git(
            "invalid diff path: no path segments".to_string(),
        ));
    }

    let cleaned = segments.join("/");
    for comp in Path::new(&cleaned).components() {
        if !matches!(comp, Component::Normal(_)) {
            return Err(CoreError::Git(
                "invalid diff path: non-normal path component".to_string(),
            ));
        }
    }

    Ok(cleaned)
}

fn existing_ancestor_within_root(resolved_repo_root: &Path, joined: &Path) -> bool {
    let mut cur = joined.parent();
    while let Some(dir) = cur {
        if std::fs::symlink_metadata(dir).is_ok() {
            return std::fs::canonicalize(dir)
                .is_ok_and(|resolved| resolved.starts_with(resolved_repo_root));
        }
        cur = dir.parent();
    }
    false
}

pub(crate) fn validate_git_ref(ref_str: &str) -> Result<&str, CoreError> {
    let trimmed = ref_str.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.contains('\0')
        || trimmed.chars().any(char::is_whitespace)
    {
        return Err(CoreError::Git(format!("invalid git ref: {ref_str:?}")));
    }
    Ok(trimmed)
}

fn lexical_clean(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    let mut has_root = false;
    for comp in path.components() {
        match comp {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => {
                out.push(comp.as_os_str());
                has_root = true;
            }
            Component::CurDir => {}
            Component::ParentDir => {
                let can_pop = matches!(out.components().next_back(), Some(Component::Normal(_)));
                if can_pop {
                    out.pop();
                } else if !has_root {
                    out.push("..");
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    out
}

fn resolve_path_with_missing_tail(path: &Path) -> Option<PathBuf> {
    let cleaned = lexical_clean(path);
    let mut cur = cleaned.as_path();
    let mut tail = Vec::new();

    loop {
        if let Ok(resolved) = std::fs::canonicalize(cur) {
            let mut result = resolved;
            for segment in tail.into_iter().rev() {
                result.push(segment);
            }
            return Some(result);
        }
        let name = cur.file_name()?;
        let parent = cur.parent()?;
        if parent == cur {
            return None;
        }
        tail.push(name.to_os_string());
        cur = parent;
    }
}

fn path_to_slash(path: &Path) -> Option<String> {
    let mut segments = Vec::new();
    for comp in path.components() {
        match comp {
            Component::Normal(seg) => segments.push(seg.to_string_lossy().into_owned()),
            _ => return None,
        }
    }
    if segments.is_empty() {
        None
    } else {
        Some(segments.join("/"))
    }
}

fn normalize_touched_paths(resolved_repo_root: &Path, touched_paths: &[String]) -> HashSet<String> {
    let mut set = HashSet::new();
    for cand in touched_paths {
        let trimmed = cand.trim();
        if trimmed.is_empty() || trimmed.contains('\0') {
            continue;
        }
        let cand_path = Path::new(trimmed);
        let abs = if cand_path.is_absolute() {
            cand_path.to_path_buf()
        } else {
            resolved_repo_root.join(cand_path)
        };
        let Some(resolved) = resolve_path_with_missing_tail(&abs) else {
            continue;
        };
        let Ok(rel) = resolved.strip_prefix(resolved_repo_root) else {
            continue;
        };
        if let Some(slash) = path_to_slash(rel) {
            set.insert(slash);
        }
    }
    set
}

fn resolve_git_branch(repo_root: &Path) -> String {
    if let Ok(out) = run_git_with_timeout(
        repo_root,
        &["symbolic-ref", "--short", "HEAD"],
        GIT_COMMAND_TIMEOUT,
    ) {
        let branch = String::from_utf8_lossy(&out)
            .trim_end_matches(['\r', '\n'])
            .to_string();
        if !branch.is_empty() {
            return branch;
        }
    }
    if let Ok(out) = run_git_with_timeout(
        repo_root,
        &["rev-parse", "--short", "HEAD"],
        GIT_COMMAND_TIMEOUT,
    ) {
        let rev = String::from_utf8_lossy(&out)
            .trim_end_matches(['\r', '\n'])
            .to_string();
        if !rev.is_empty() {
            return rev;
        }
    }
    String::new()
}

pub(crate) fn has_git_head(repo_root: &Path) -> Result<bool, CoreError> {
    match run_git_with_timeout(
        repo_root,
        &["rev-parse", "--verify", "HEAD"],
        GIT_COMMAND_TIMEOUT,
    ) {
        Ok(_) => Ok(true),
        Err(GitExecError::Failed(_)) => Ok(false),
        Err(err) => Err(err.into()),
    }
}

#[derive(Debug, Clone)]
struct CommitRecord {
    sha: String,
    ct: i64,
}

fn resolve_committed_task_diff_range(
    repo_root: &Path,
    touched_rel_paths: &[String],
    scope: &TaskDiffScope,
) -> Result<Option<DiffCommitRange>, CoreError> {
    if touched_rel_paths.is_empty() {
        return Ok(None);
    }

    let mut log_args: Vec<&str> = vec!["log", "-n", "200", "--format=%H%x00%ct", "HEAD", "--"];
    for p in touched_rel_paths {
        log_args.push(p.as_str());
    }

    let out = match run_git_with_timeout(repo_root, &log_args, GIT_COMMAND_TIMEOUT) {
        Ok(out) => out,
        Err(GitExecError::Failed(_)) => return Ok(None),
        Err(err) => return Err(err.into()),
    };

    let stdout_str = String::from_utf8_lossy(&out);
    let mut commits = Vec::new();
    for raw_line in stdout_str.trim().lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let Some((sha_raw, ct_raw)) = line.split_once('\0') else {
            continue;
        };
        let sha = sha_raw.trim();
        if sha.is_empty() {
            continue;
        }
        let Ok(ct) = ct_raw.trim().parse::<i64>() else {
            continue;
        };
        commits.push(CommitRecord {
            sha: sha.to_string(),
            ct,
        });
    }

    if commits.is_empty() {
        return Ok(None);
    }

    let first_edit_sec = scope
        .first_edit_ms
        .filter(|&ms| ms > 0)
        .map(|ms| ms.div_euclid(1000));
    let last_step_sec = scope
        .last_step_ms
        .filter(|&ms| ms > 0)
        .map(|ms| ms.div_euclid(1000));

    let matched: Vec<CommitRecord> = match first_edit_sec {
        None => vec![commits[0].clone()],
        Some(first_sec) => {
            let min_unix = first_sec.saturating_sub(2);
            let max_unix = last_step_sec.map(|last| last.saturating_add(120));

            let mut window: Vec<CommitRecord> = commits
                .iter()
                .filter(|c| c.ct >= min_unix && max_unix.is_none_or(|max| c.ct <= max))
                .cloned()
                .collect();

            if window.is_empty() && max_unix.is_some() {
                // Fallback when the user committed manually after the task ended.
                window = commits
                    .iter()
                    .filter(|c| c.ct >= min_unix)
                    .cloned()
                    .collect();
            }
            window
        }
    };

    let (Some(newest), Some(oldest)) = (matched.first(), matched.last()) else {
        return Ok(None);
    };

    let end_ref = newest.sha.clone();
    let parent_spec = format!("{}^", oldest.sha);
    let base_ref = match run_git_with_timeout(
        repo_root,
        &["rev-parse", "--verify", parent_spec.as_str()],
        GIT_COMMAND_TIMEOUT,
    ) {
        Ok(parent_out) => {
            let parent_sha = String::from_utf8_lossy(&parent_out).trim().to_string();
            if parent_sha.is_empty() {
                GIT_EMPTY_TREE_HASH.to_string()
            } else {
                parent_sha
            }
        }
        Err(GitExecError::Failed(_)) => GIT_EMPTY_TREE_HASH.to_string(),
        Err(err) => return Err(err.into()),
    };

    Ok(Some(DiffCommitRange { base_ref, end_ref }))
}

fn compute_committed_task_summary(
    repo_root: &Path,
    mut summary: SessionDiffSummary,
    touched_rel_set: &HashSet<String>,
    scope: &TaskDiffScope,
) -> Result<SessionDiffSummary, CoreError> {
    let touched_rel_paths: Vec<String> = touched_rel_set
        .iter()
        .filter(|p| !p.is_empty())
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    let Some(range) = resolve_committed_task_diff_range(repo_root, &touched_rel_paths, scope)?
    else {
        return Ok(summary);
    };

    let mut ns_args: Vec<&str> = vec![
        "diff",
        "--name-status",
        "-z",
        "-M",
        range.base_ref.as_str(),
        range.end_ref.as_str(),
        "--",
    ];
    for p in &touched_rel_paths {
        ns_args.push(p.as_str());
    }
    let ns_out = run_git_with_timeout(repo_root, &ns_args, GIT_COMMAND_TIMEOUT)?;
    let entries = parse_name_status_z(&ns_out);
    if entries.is_empty() {
        return Ok(summary);
    }

    let mut numstat_args: Vec<&str> = vec![
        "diff",
        "--numstat",
        "-z",
        "-M",
        range.base_ref.as_str(),
        range.end_ref.as_str(),
        "--",
    ];
    for p in &touched_rel_paths {
        numstat_args.push(p.as_str());
    }
    let numstat_out = run_git_with_timeout(repo_root, &numstat_args, GIT_COMMAND_TIMEOUT)?;
    let numstats = parse_numstat_z(&numstat_out);

    let mut files = Vec::with_capacity(entries.len());
    let mut total_additions: usize = 0;
    let mut total_deletions: usize = 0;

    for entry in entries {
        if !touched_rel_set.contains(&entry.path)
            && (entry.old_path.is_empty() || !touched_rel_set.contains(&entry.old_path))
        {
            continue;
        }
        let mut item = DiffFileSummary {
            path: entry.path.clone(),
            old_path: entry.old_path,
            status: entry.status,
            additions: 0,
            deletions: 0,
            is_binary: false,
            touched_by_task: true,
            ..DiffFileSummary::default()
        };
        if let Some(stat) = numstats.get(&entry.path) {
            item.additions = stat.additions;
            item.deletions = stat.deletions;
            item.is_binary = stat.is_binary;
        }
        total_additions = total_additions.saturating_add(item.additions);
        total_deletions = total_deletions.saturating_add(item.deletions);
        files.push(item);
    }

    if files.is_empty() {
        return Ok(summary);
    }

    files.sort_by(|a, b| a.path.cmp(&b.path));

    summary.source = DiffSource::Committed;
    summary.committed_range = Some(range);
    summary.has_task_filter = false;
    summary.total_files = files.len();
    summary.total_additions = total_additions;
    summary.total_deletions = total_deletions;

    if files.len() > MAX_DIFF_SUMMARY_FILES {
        summary.truncated = true;
        files.truncate(MAX_DIFF_SUMMARY_FILES);
    }
    summary.files = files;

    Ok(summary)
}

/// Computes a [`SessionDiffSummary`] isolating a single commit range (`base_ref..end_ref`).
pub fn compute_commit_diff_summary(
    session_id: &str,
    workspace_path: &Path,
    allowed_roots: Option<&[PathBuf]>,
    range: &DiffCommitRange,
) -> Result<SessionDiffSummary, CoreError> {
    let mut summary = SessionDiffSummary {
        session_id: session_id.to_string(),
        workspace_path: workspace_path.to_string_lossy().into_owned(),
        ..SessionDiffSummary::default()
    };

    let Some(repo_root) = resolve_git_repo_root(workspace_path, allowed_roots)? else {
        return Ok(summary);
    };

    summary.is_git_repo = true;
    summary.repo_root = repo_root.to_string_lossy().into_owned();
    summary.branch = resolve_git_branch(&repo_root);
    let has_head = has_git_head(&repo_root)?;
    let ahead_behind = gitops::read_ahead_behind(&repo_root, has_head);
    summary.ahead = ahead_behind.ahead;
    summary.behind = ahead_behind.behind;

    let ns_args = [
        "diff",
        "--name-status",
        "-z",
        "-M",
        range.base_ref.as_str(),
        range.end_ref.as_str(),
    ];
    let ns_out = run_git_with_timeout(&repo_root, &ns_args, GIT_COMMAND_TIMEOUT)?;
    let entries = parse_name_status_z(&ns_out);

    let numstat_args = [
        "diff",
        "--numstat",
        "-z",
        "-M",
        range.base_ref.as_str(),
        range.end_ref.as_str(),
    ];
    let numstat_out = run_git_with_timeout(&repo_root, &numstat_args, GIT_COMMAND_TIMEOUT)?;
    let numstats = parse_numstat_z(&numstat_out);

    let mut files = Vec::with_capacity(entries.len());
    let mut total_additions: usize = 0;
    let mut total_deletions: usize = 0;

    for entry in entries {
        let mut item = DiffFileSummary {
            path: entry.path.clone(),
            old_path: entry.old_path,
            status: entry.status,
            additions: 0,
            deletions: 0,
            is_binary: false,
            touched_by_task: false,
            ..DiffFileSummary::default()
        };
        if let Some(stat) = numstats.get(&entry.path) {
            item.additions = stat.additions;
            item.deletions = stat.deletions;
            item.is_binary = stat.is_binary;
        }
        total_additions = total_additions.saturating_add(item.additions);
        total_deletions = total_deletions.saturating_add(item.deletions);
        files.push(item);
    }

    files.sort_by(|a, b| a.path.cmp(&b.path));

    summary.source = DiffSource::Committed;
    summary.committed_range = Some(range.clone());
    summary.has_task_filter = false;
    summary.total_files = files.len();
    summary.total_additions = total_additions;
    summary.total_deletions = total_deletions;

    if files.len() > MAX_DIFF_SUMMARY_FILES {
        summary.truncated = true;
        files.truncate(MAX_DIFF_SUMMARY_FILES);
    }
    summary.files = files;

    Ok(summary)
}

fn inspect_untracked_summary(repo_root: &Path, rel_path: &str) -> Result<(usize, bool), CoreError> {
    let (_, abs_path) = validate_repo_file_path(repo_root, rel_path)?;
    let mut file = File::open(&abs_path)?;

    let mut buf = [0u8; BINARY_SNIFF_BYTES];
    let mut total_read: usize = 0;
    let mut lines: usize = 0;
    let mut last_byte: u8 = 0;
    let mut first_chunk = true;

    while total_read < MAX_DIFF_FILE_BYTES {
        let to_read = buf
            .len()
            .min(MAX_DIFF_FILE_BYTES.saturating_sub(total_read));
        let n = file.read(&mut buf[..to_read])?;
        if n == 0 {
            break;
        }
        let chunk = &buf[..n];
        if first_chunk {
            first_chunk = false;
            if chunk.contains(&0) {
                return Ok((0, true));
            }
        }
        lines = lines.saturating_add(chunk.iter().filter(|&&b| b == b'\n').count());
        last_byte = chunk[n - 1];
        total_read = total_read.saturating_add(n);
    }

    if total_read > 0 && last_byte != b'\n' {
        lines = lines.saturating_add(1);
    }

    Ok((lines, false))
}

fn read_file_as_added_diff(
    clean_rel: &str,
    abs_path: &Path,
    entry: &GitStatusEntry,
) -> Result<SessionFileDiff, CoreError> {
    let mut file = File::open(abs_path).map_err(|err| {
        if err.kind() == io::ErrorKind::NotFound {
            CoreError::Git(format!("diff file not found: {clean_rel}"))
        } else {
            CoreError::Io(err)
        }
    })?;

    let mut sniff = vec![0u8; BINARY_SNIFF_BYTES];
    let mut sniff_len: usize = 0;
    while sniff_len < sniff.len() {
        let n = file.read(&mut sniff[sniff_len..])?;
        if n == 0 {
            break;
        }
        sniff_len = sniff_len.saturating_add(n);
    }
    sniff.truncate(sniff_len);

    if sniff.contains(&0) {
        return Ok(SessionFileDiff {
            path: clean_rel.to_string(),
            old_path: entry.old_path.clone(),
            status: entry.status,
            is_binary: true,
            truncated: false,
            additions: 0,
            deletions: 0,
            hunks: Vec::new(),
        });
    }

    let combined = Cursor::new(sniff).chain(file);
    let limited = combined.take(MAX_DIFF_FILE_BYTES.saturating_add(1) as u64);
    let mut reader = BufReader::new(limited);

    let mut lines: Vec<DiffLine> = Vec::new();
    let mut raw_line = Vec::new();
    let mut bytes_read: usize = 0;
    let mut truncated = false;

    loop {
        raw_line.clear();
        let n = reader.read_until(b'\n', &mut raw_line)?;
        if n == 0 {
            break;
        }
        if lines.len() >= MAX_DIFF_FILE_LINES {
            truncated = true;
            break;
        }
        if bytes_read.saturating_add(raw_line.len()) > MAX_DIFF_FILE_BYTES {
            truncated = true;
            if lines.is_empty() {
                let rem = MAX_DIFF_FILE_BYTES.saturating_sub(bytes_read);
                if rem > 0 {
                    let capped = &raw_line[..rem.min(raw_line.len())];
                    let safe_bytes = trim_incomplete_utf8_tail(capped);
                    let content_cow = String::from_utf8_lossy(safe_bytes);
                    let content = strip_line_ending(&content_cow).to_string();
                    lines.push(DiffLine {
                        line_type: DiffLineType::Add,
                        old_line: 0,
                        new_line: 1,
                        content,
                    });
                }
            }
            break;
        }

        bytes_read = bytes_read.saturating_add(raw_line.len());
        let content_cow = String::from_utf8_lossy(&raw_line);
        let content = strip_line_ending(&content_cow).to_string();
        let new_line = u32::try_from(lines.len().saturating_add(1)).unwrap_or(u32::MAX);
        lines.push(DiffLine {
            line_type: DiffLineType::Add,
            old_line: 0,
            new_line,
            content,
        });
    }

    let additions = lines.len();
    let hunks = if lines.is_empty() {
        Vec::new()
    } else {
        vec![DiffHunk {
            header: format!("@@ -0,0 +1,{additions} @@"),
            lines,
        }]
    };

    Ok(SessionFileDiff {
        path: clean_rel.to_string(),
        old_path: entry.old_path.clone(),
        status: entry.status,
        is_binary: false,
        truncated,
        additions,
        deletions: 0,
        hunks,
    })
}

fn read_all_bounded<R: Read>(mut reader: R, max_capture: usize) -> Vec<u8> {
    let mut captured = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if captured.len() < max_capture {
                    let keep = max_capture.saturating_sub(captured.len()).min(n);
                    captured.extend_from_slice(&buf[..keep]);
                }
            }
            Err(_) => break,
        }
    }
    captured
}

pub(crate) fn run_git_with_timeout(
    dir: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<Vec<u8>, GitExecError> {
    let mut child = Command::new("git")
        .arg("-c")
        .arg("core.quotepath=false")
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| {
            GitExecError::Spawn(format!("failed to spawn git {}: {err}", args.join(" ")))
        })?;

    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(GitExecError::Spawn(
            "git stdout pipe unavailable".to_string(),
        ));
    };
    let Some(stderr) = child.stderr.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(GitExecError::Spawn(
            "git stderr pipe unavailable".to_string(),
        ));
    };

    let stdout_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.read_to_end(&mut buf);
        buf
    });
    let stderr_handle = thread::spawn(move || read_all_bounded(stderr, MAX_STDERR_CAPTURE_BYTES));

    let deadline = Instant::now().checked_add(timeout);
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
                        let _ = stdout_handle.join();
                        let _ = stderr_handle.join();
                        return Err(GitExecError::TimedOut(format!(
                            "git {} timed out after {:?}",
                            args.join(" "),
                            timeout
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

    let stdout_bytes = stdout_handle.join().unwrap_or_default();
    let stderr_bytes = stderr_handle.join().unwrap_or_default();

    let status = status.map_err(|err| {
        GitExecError::Failed(format!("git {} wait failed: {err}", args.join(" ")))
    })?;

    if !status.success() {
        let stderr_str = String::from_utf8_lossy(&stderr_bytes);
        return Err(GitExecError::Failed(format!(
            "git {} failed ({status}): {}",
            args.join(" "),
            stderr_str.trim()
        )));
    }

    Ok(stdout_bytes)
}

fn run_and_parse_unified_diff(
    dir: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<ParsedUnifiedDiff, CoreError> {
    let mut child = Command::new("git")
        .arg("-c")
        .arg("core.quotepath=false")
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| CoreError::Git(format!("failed to spawn git {}: {err}", args.join(" "))))?;

    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(CoreError::Git("git stdout pipe unavailable".to_string()));
    };
    let Some(stderr) = child.stderr.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(CoreError::Git("git stderr pipe unavailable".to_string()));
    };

    let stderr_handle = thread::spawn(move || read_all_bounded(stderr, MAX_STDERR_CAPTURE_BYTES));

    let child_slot: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(Some(child)));
    let done_signal: Arc<(Mutex<bool>, Condvar)> = Arc::new((Mutex::new(false), Condvar::new()));
    let timed_out: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));

    let watchdog_child = Arc::clone(&child_slot);
    let watchdog_done = Arc::clone(&done_signal);
    let watchdog_timed_out = Arc::clone(&timed_out);
    let watchdog_handle = thread::spawn(move || {
        let (lock, cvar) = &*watchdog_done;
        let mut done = lock.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = Instant::now().checked_add(timeout);

        while !*done {
            let Some(dl) = deadline else {
                done = cvar.wait(done).unwrap_or_else(|e| e.into_inner());
                continue;
            };
            let now = Instant::now();
            if now >= dl {
                break;
            }
            let wait_for = dl.saturating_duration_since(now);
            let (guard, wait_res) = cvar
                .wait_timeout(done, wait_for)
                .unwrap_or_else(|e| e.into_inner());
            done = guard;
            if wait_res.timed_out() {
                break;
            }
        }

        if !*done {
            let mut slot = watchdog_child.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(child_proc) = slot.as_mut() {
                watchdog_timed_out.store(true, Ordering::SeqCst);
                let _ = child_proc.kill();
            }
        }
    });

    // Stream stdout directly into the bounded parser; `stdout` is dropped upon return.
    let parsed = parse_unified_diff_stream(stdout);

    if parsed.truncated || parsed.is_binary {
        {
            let (lock, cvar) = &*done_signal;
            let mut done = lock.lock().unwrap_or_else(|e| e.into_inner());
            *done = true;
            cvar.notify_all();
        }
        let maybe_child = child_slot.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(mut child_proc) = maybe_child {
            let _ = child_proc.kill();
            let _ = child_proc.wait();
        }
        let _ = watchdog_handle.join();
        let _ = stderr_handle.join();
        return Ok(parsed);
    }

    let mut sleep_ms: u64 = 1;
    let exit_status = loop {
        let step = {
            let mut guard = child_slot.lock().unwrap_or_else(|e| e.into_inner());
            match guard.as_mut() {
                Some(child_proc) => match child_proc.try_wait() {
                    Ok(Some(status)) => {
                        let _ = guard.take();
                        Some(Ok(status))
                    }
                    Ok(None) => None,
                    Err(err) => {
                        let _ = guard.take();
                        Some(Err(err))
                    }
                },
                None => Some(Err(io::Error::other("git child handle missing"))),
            }
        };
        if let Some(res) = step {
            break res;
        }
        thread::sleep(Duration::from_millis(sleep_ms));
        sleep_ms = (sleep_ms.saturating_mul(2)).min(10);
    };

    {
        let (lock, cvar) = &*done_signal;
        let mut done = lock.lock().unwrap_or_else(|e| e.into_inner());
        *done = true;
        cvar.notify_all();
    }
    let _ = watchdog_handle.join();
    let stderr_bytes = stderr_handle.join().unwrap_or_default();

    if timed_out.load(Ordering::SeqCst) {
        return Err(CoreError::Git(format!(
            "git {} timed out after {:?}",
            args.join(" "),
            timeout
        )));
    }

    let status = exit_status
        .map_err(|err| CoreError::Git(format!("git {} wait failed: {err}", args.join(" "))))?;
    if !status.success() {
        let stderr_str = String::from_utf8_lossy(&stderr_bytes);
        return Err(CoreError::Git(format!(
            "git {} failed ({status}): {}",
            args.join(" "),
            stderr_str.trim()
        )));
    }

    Ok(parsed)
}

fn strip_line_ending(line: &str) -> &str {
    let line = line.strip_suffix('\n').unwrap_or(line);
    line.strip_suffix('\r').unwrap_or(line)
}

fn trim_incomplete_utf8_tail(bytes: &[u8]) -> &[u8] {
    let len = bytes.len();
    let start = len.saturating_sub(4);
    let tail = &bytes[start..];
    for offset in (0..tail.len()).rev() {
        let b = tail[offset];
        if (b & 0b1100_0000) != 0b1000_0000 {
            let expected_len = if b < 0x80 {
                1
            } else if (b & 0b1110_0000) == 0b1100_0000 {
                2
            } else if (b & 0b1111_0000) == 0b1110_0000 {
                3
            } else if (b & 0b1111_1000) == 0b1111_0000 {
                4
            } else {
                return bytes;
            };
            let available = tail.len().saturating_sub(offset);
            if available < expected_len {
                return &bytes[..start.saturating_add(offset)];
            }
            return bytes;
        }
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gitdiff::parse::{
        DiffCommitRange, DiffFileStatus, DiffLineType, DiffSource, GIT_EMPTY_TREE_HASH,
        LineChangeKind, MAX_DIFF_FILE_LINES, TaskDiffScope,
    };
    use crate::models::CoreError;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_DIR_COUNTER: AtomicU64 = AtomicU64::new(1);

    struct TempDirGuard {
        path: PathBuf,
    }

    impl TempDirGuard {
        fn new(prefix: &str) -> Self {
            let id = TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "agent-desk-gitdiff-{prefix}-{}-{id}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).expect("create temp dir");
            Self { path: dir }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn git_in(dir: &Path, args: &[&str]) -> String {
        git_in_with_env(dir, args, &[])
    }

    fn git_in_with_env(dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> String {
        let mut cmd = Command::new("git");
        cmd.arg("-c")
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
            .env("GIT_CONFIG_GLOBAL", "/dev/null");
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let output = cmd.output().expect("spawn test git command");
        assert!(
            output.status.success(),
            "git {:?} failed: stdout={} stderr={}",
            args,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn write_file_rel(root: &Path, rel: &str, bytes: &[u8]) {
        let full = root.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&full, bytes).expect("write test file");
    }

    fn init_repo(dir: &Path) {
        fs::create_dir_all(dir).expect("create repo dir");
        git_in(dir, &["init", "-b", "main"]);
    }

    #[test]
    fn validate_repo_file_path_rejects_traversal_absolute_nul_and_symlink_escape() {
        let outer = TempDirGuard::new("path-safety");
        let repo_dir = outer.path().join("repo");
        let outside_dir = outer.path().join("outside");
        init_repo(&repo_dir);
        fs::create_dir_all(&outside_dir).expect("create outside dir");

        write_file_rel(&outside_dir, "secret.txt", b"top secret\n");
        write_file_rel(&repo_dir, "src/lib.rs", b"pub fn ok() {}\n");

        // Reject blank, NUL, absolute, and traversal paths.
        for bad in [
            "",
            "   ",
            "a\0b.txt",
            "/etc/passwd",
            "\\etc\\passwd",
            "../outside/secret.txt",
            "src/../../outside/secret.txt",
            ".",
            "./src/lib.rs",
            "src/./lib.rs",
            "src\\..\\secret.txt",
        ] {
            assert!(
                validate_repo_file_path(&repo_dir, bad).is_err(),
                "expected error for bad path: {bad:?}"
            );
        }

        // Symlink inside repo pointing to file outside repo_root must be rejected.
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            let file_link = repo_dir.join("escape_file.txt");
            symlink(outside_dir.join("secret.txt"), &file_link).expect("create file symlink");
            assert!(validate_repo_file_path(&repo_dir, "escape_file.txt").is_err());

            // Missing file under a symlinked directory pointing outside repo_root must be rejected.
            let dir_link = repo_dir.join("escape_dir");
            symlink(&outside_dir, &dir_link).expect("create dir symlink");
            assert!(validate_repo_file_path(&repo_dir, "escape_dir/nonexistent.txt").is_err());
            assert!(validate_repo_file_path(&repo_dir, "escape_dir/deep/nonexistent.txt").is_err());

            // compute_workspace_file_diff must also reject malicious old_path.
            assert!(
                compute_workspace_file_diff(
                    &repo_dir,
                    None,
                    "src/lib.rs",
                    Some("../outside/secret.txt"),
                    None,
                )
                .is_err()
            );
        }

        // Valid existing nested path succeeds.
        let (clean_rel, abs_path) =
            validate_repo_file_path(&repo_dir, "src/lib.rs").expect("valid existing path");
        assert_eq!(clean_rel, "src/lib.rs");
        assert!(abs_path.ends_with("src/lib.rs"));

        // Valid non-existent path under an existing in-repo directory (e.g. deleted file) succeeds.
        let (deleted_rel, deleted_abs) =
            validate_repo_file_path(&repo_dir, "src/deleted.rs").expect("valid missing path");
        assert_eq!(deleted_rel, "src/deleted.rs");
        assert!(deleted_abs.ends_with("src/deleted.rs"));
    }

    #[test]
    fn compute_workspace_diff_summary_handles_non_git_unborn_head_and_all_working_tree_statuses() {
        let outer = TempDirGuard::new("summary");
        let non_git_dir = outer.path().join("plain-folder");
        fs::create_dir_all(&non_git_dir).expect("create plain dir");

        // 1. Non-git directory.
        let non_git_summary =
            compute_workspace_diff_summary("sess-1", &non_git_dir, None, &TaskDiffScope::default())
                .expect("non-git summary succeeds");
        assert!(!non_git_summary.is_git_repo);
        assert_eq!(non_git_summary.source, DiffSource::None);
        assert!(non_git_summary.files.is_empty());

        // 2. Unborn HEAD (git init, no commits yet) with staged Added + Untracked.
        let repo_dir = outer.path().join("repo");
        init_repo(&repo_dir);
        write_file_rel(&repo_dir, "staged.txt", b"line 1\nline 2\n");
        git_in(&repo_dir, &["add", "staged.txt"]);
        write_file_rel(&repo_dir, "untracked.txt", b"hello\nworld\nthree");

        let unborn_summary =
            compute_workspace_diff_summary("sess-2", &repo_dir, None, &TaskDiffScope::default())
                .expect("unborn summary succeeds");
        assert!(unborn_summary.is_git_repo);
        assert_eq!(unborn_summary.source, DiffSource::WorkingTree);
        assert_eq!(unborn_summary.files.len(), 2);
        let staged = unborn_summary
            .files
            .iter()
            .find(|f| f.path == "staged.txt")
            .expect("staged file");
        assert_eq!(staged.status, DiffFileStatus::Added);
        assert_eq!(staged.additions, 2);
        let untracked = unborn_summary
            .files
            .iter()
            .find(|f| f.path == "untracked.txt")
            .expect("untracked file");
        assert_eq!(untracked.status, DiffFileStatus::Untracked);
        assert_eq!(untracked.additions, 3);

        // 3. allowed_roots enforcement: workspace outside allowed_roots fails;
        // nested dir inside parent repo outside allowed_roots returns is_git_repo = false.
        let allowed_only_non_git = vec![non_git_dir.clone()];
        assert!(
            compute_workspace_diff_summary(
                "sess-err",
                &repo_dir,
                Some(&allowed_only_non_git),
                &TaskDiffScope::default(),
            )
            .is_err()
        );

        let nested_dir = repo_dir.join("nested-sub");
        fs::create_dir_all(&nested_dir).expect("create nested dir");
        let allowed_only_nested = vec![nested_dir.clone()];
        assert_eq!(
            resolve_git_repo_root(&nested_dir, Some(&allowed_only_nested)).expect("nested resolve"),
            None
        );

        // 4. Commit initial baseline, then create all working-tree statuses.
        write_file_rel(&repo_dir, "mod.txt", b"old line\nkeep\n");
        write_file_rel(&repo_dir, "del.txt", b"remove me\n");
        write_file_rel(&repo_dir, "old_name.txt", b"alpha\nbeta\ngamma\ndelta\n");
        git_in(&repo_dir, &["add", "."]);
        git_in(&repo_dir, &["commit", "-m", "initial commit"]);

        // Modified
        write_file_rel(&repo_dir, "mod.txt", b"new line\nkeep\nextra\n");
        // Staged Added
        write_file_rel(&repo_dir, "added.txt", b"fresh 1\nfresh 2\n");
        git_in(&repo_dir, &["add", "added.txt"]);
        // Deleted
        fs::remove_file(repo_dir.join("del.txt")).expect("delete del.txt");
        // Renamed (with edit)
        git_in(&repo_dir, &["mv", "old_name.txt", "new_name.txt"]);
        write_file_rel(
            &repo_dir,
            "new_name.txt",
            b"alpha\nbeta\ngamma\ndelta\nepsilon\n",
        );
        // Untracked text
        write_file_rel(&repo_dir, "notes.txt", b"note 1\nnote 2\n");
        // Untracked binary
        write_file_rel(&repo_dir, "blob.bin", &[0x89, 0x50, 0x4E, 0x47, 0x00, 0x01]);
        // Unicode filename (verifies -c core.quotepath=false)
        let unicode_rel = "tài-liệu/tiếng-việt.txt";
        write_file_rel(&repo_dir, unicode_rel, "xin chào\n".as_bytes());

        let scope = TaskDiffScope {
            paths: vec![
                repo_dir.join("notes.txt").to_string_lossy().into_owned(),
                "mod.txt".to_string(),
            ],
            first_edit_ms: None,
            last_step_ms: None,
        };
        let allowed_repo = vec![outer.path().to_path_buf()];
        let summary =
            compute_workspace_diff_summary("sess-3", &repo_dir, Some(&allowed_repo), &scope)
                .expect("full working tree summary");

        assert!(summary.is_git_repo);
        assert_eq!(summary.branch, "main");
        assert_eq!(summary.source, DiffSource::WorkingTree);
        assert!(summary.committed_range.is_none());
        assert!(summary.has_task_filter);
        assert_eq!(summary.total_files, 8);

        // Touched files come first, sorted by path ASC: mod.txt, notes.txt.
        assert_eq!(summary.files[0].path, "mod.txt");
        assert!(summary.files[0].touched_by_task);
        assert_eq!(summary.files[0].status, DiffFileStatus::Modified);
        assert_eq!(summary.files[0].additions, 2);
        assert_eq!(summary.files[0].deletions, 1);

        assert_eq!(summary.files[1].path, "notes.txt");
        assert!(summary.files[1].touched_by_task);
        assert_eq!(summary.files[1].status, DiffFileStatus::Untracked);
        assert_eq!(summary.files[1].additions, 2);

        // Remaining untouched files sorted alphabetically.
        let added = summary
            .files
            .iter()
            .find(|f| f.path == "added.txt")
            .expect("added");
        assert_eq!(added.status, DiffFileStatus::Added);
        assert!(!added.touched_by_task);

        let deleted = summary
            .files
            .iter()
            .find(|f| f.path == "del.txt")
            .expect("deleted");
        assert_eq!(deleted.status, DiffFileStatus::Deleted);
        assert_eq!(deleted.deletions, 1);

        let renamed = summary
            .files
            .iter()
            .find(|f| f.path == "new_name.txt" && f.group == DiffFileGroup::Staged)
            .expect("staged renamed");
        assert_eq!(renamed.status, DiffFileStatus::Renamed);
        assert_eq!(renamed.old_path, "old_name.txt");
        assert_eq!(renamed.additions, 0);

        let renamed_unstaged = summary
            .files
            .iter()
            .find(|f| f.path == "new_name.txt" && f.group == DiffFileGroup::Unstaged)
            .expect("unstaged edit on renamed file");
        assert_eq!(renamed_unstaged.status, DiffFileStatus::Modified);
        assert_eq!(renamed_unstaged.old_path, "");
        assert_eq!(renamed_unstaged.additions, 1);

        let bin = summary
            .files
            .iter()
            .find(|f| f.path == "blob.bin")
            .expect("binary");
        assert_eq!(bin.status, DiffFileStatus::Untracked);
        assert!(bin.is_binary);
        assert_eq!(bin.additions, 0);

        let uni = summary
            .files
            .iter()
            .find(|f| f.path == unicode_rel)
            .expect("unicode filename");
        assert_eq!(uni.status, DiffFileStatus::Untracked);
        assert_eq!(uni.additions, 1);
    }

    #[test]
    fn compute_workspace_diff_summary_falls_back_to_committed_range_including_root_commit() {
        let outer = TempDirGuard::new("committed-fallback");
        let repo_dir = outer.path().join("repo");
        init_repo(&repo_dir);

        // Root commit at t = 1_700_000_000s.
        write_file_rel(&repo_dir, "root.txt", b"root 1\nroot 2\n");
        git_in(&repo_dir, &["add", "root.txt"]);
        git_in_with_env(
            &repo_dir,
            &["commit", "-m", "root commit"],
            &[
                ("GIT_AUTHOR_DATE", "1700000000 +0000"),
                ("GIT_COMMITTER_DATE", "1700000000 +0000"),
            ],
        );
        let root_sha = git_in(&repo_dir, &["rev-parse", "HEAD"]);

        let root_scope = TaskDiffScope {
            paths: vec![repo_dir.join("root.txt").to_string_lossy().into_owned()],
            first_edit_ms: Some(1_700_000_000_000),
            last_step_ms: Some(1_700_000_010_000),
        };
        let root_summary =
            compute_workspace_diff_summary("sess-root", &repo_dir, None, &root_scope)
                .expect("root committed summary");

        assert!(root_summary.is_git_repo);
        assert_eq!(root_summary.source, DiffSource::Committed);
        assert!(!root_summary.has_task_filter);
        assert_eq!(
            root_summary.committed_range,
            Some(DiffCommitRange {
                base_ref: GIT_EMPTY_TREE_HASH.to_string(),
                end_ref: root_sha.clone(),
            })
        );
        assert_eq!(root_summary.files.len(), 1);
        assert_eq!(root_summary.files[0].path, "root.txt");
        assert_eq!(root_summary.files[0].status, DiffFileStatus::Added);
        assert_eq!(root_summary.files[0].additions, 2);
        assert!(root_summary.files[0].touched_by_task);

        // Second commit at t = 1_700_001_000s modifying root.txt + adding feature.rs.
        write_file_rel(&repo_dir, "root.txt", b"root 1\nroot 2 updated\nroot 3\n");
        write_file_rel(&repo_dir, "feature.rs", b"pub fn hi() {}\n");
        git_in(&repo_dir, &["add", "."]);
        git_in_with_env(
            &repo_dir,
            &["commit", "-m", "second commit"],
            &[
                ("GIT_AUTHOR_DATE", "1700001000 +0000"),
                ("GIT_COMMITTER_DATE", "1700001000 +0000"),
            ],
        );
        let second_sha = git_in(&repo_dir, &["rev-parse", "HEAD"]);

        // Task window matches only second commit (not root commit).
        let second_scope = TaskDiffScope {
            paths: vec!["root.txt".to_string(), "feature.rs".to_string()],
            first_edit_ms: Some(1_700_000_990_000),
            last_step_ms: Some(1_700_001_010_000),
        };
        let second_summary =
            compute_workspace_diff_summary("sess-2", &repo_dir, None, &second_scope)
                .expect("second committed summary");

        assert_eq!(second_summary.source, DiffSource::Committed);
        assert_eq!(
            second_summary.committed_range,
            Some(DiffCommitRange {
                base_ref: root_sha.clone(),
                end_ref: second_sha.clone(),
            })
        );
        assert_eq!(second_summary.files.len(), 2);
        assert_eq!(second_summary.files[0].path, "feature.rs");
        assert_eq!(second_summary.files[0].status, DiffFileStatus::Added);
        assert_eq!(second_summary.files[1].path, "root.txt");
        assert_eq!(second_summary.files[1].status, DiffFileStatus::Modified);
        assert_eq!(second_summary.files[1].additions, 2);
        assert_eq!(second_summary.files[1].deletions, 1);

        // Manual commit well after last_step_ms (+120s) still matches via >= first_edit - 2s fallback.
        let late_commit_scope = TaskDiffScope {
            paths: vec!["feature.rs".to_string()],
            first_edit_ms: Some(1_700_000_500_000),
            last_step_ms: Some(1_700_000_600_000),
        };
        let late_summary =
            compute_workspace_diff_summary("sess-late", &repo_dir, None, &late_commit_scope)
                .expect("late manual commit summary");
        assert_eq!(late_summary.source, DiffSource::Committed);
        assert_eq!(
            late_summary.committed_range,
            Some(DiffCommitRange {
                base_ref: root_sha,
                end_ref: second_sha,
            })
        );
    }

    #[test]
    fn compute_workspace_file_diff_handles_tracked_renamed_untracked_binary_committed_and_truncation()
     {
        let outer = TempDirGuard::new("file-diff");
        let repo_dir = outer.path().join("repo");
        init_repo(&repo_dir);

        write_file_rel(&repo_dir, "tracked.txt", b"one\ntwo\nthree\n");
        write_file_rel(&repo_dir, "orig.txt", b"a\nb\nc\nd\ne\n");
        write_file_rel(&repo_dir, "img.bin", &[0x00, 0x01, 0x02, 0x03]);
        write_file_rel(&repo_dir, "big.txt", b"seed\n");
        git_in(&repo_dir, &["add", "."]);
        git_in(&repo_dir, &["commit", "-m", "initial"]);
        let root_sha = git_in(&repo_dir, &["rev-parse", "HEAD"]);

        // 1. Committed file diff against root commit (exact Added status via --name-status).
        let committed_range = DiffCommitRange {
            base_ref: GIT_EMPTY_TREE_HASH.to_string(),
            end_ref: root_sha,
        };
        let committed_diff = compute_workspace_file_diff(
            &repo_dir,
            None,
            "tracked.txt",
            None,
            Some(&committed_range),
        )
        .expect("committed file diff");
        assert_eq!(committed_diff.status, DiffFileStatus::Added);
        assert_eq!(committed_diff.additions, 3);
        assert_eq!(committed_diff.deletions, 0);
        assert_eq!(committed_diff.hunks.len(), 1);

        // 2. Working-tree Modified file.
        write_file_rel(&repo_dir, "tracked.txt", b"one\ntwo-edited\nthree\nfour\n");
        let mod_diff = compute_workspace_file_diff(&repo_dir, None, "tracked.txt", None, None)
            .expect("modified file diff");
        assert_eq!(mod_diff.status, DiffFileStatus::Modified);
        assert_eq!(mod_diff.additions, 2);
        assert_eq!(mod_diff.deletions, 1);
        assert!(!mod_diff.is_binary);
        assert!(!mod_diff.truncated);
        assert_eq!(mod_diff.hunks.len(), 1);
        assert!(
            mod_diff.hunks[0]
                .lines
                .iter()
                .any(|l| l.line_type == DiffLineType::Del && l.content == "two")
        );
        assert!(
            mod_diff.hunks[0]
                .lines
                .iter()
                .any(|l| l.line_type == DiffLineType::Add && l.content == "two-edited")
        );

        // 3. Working-tree Renamed file (unscoped git status keeps status == Renamed + old_path).
        git_in(&repo_dir, &["mv", "orig.txt", "moved.txt"]);
        write_file_rel(&repo_dir, "moved.txt", b"a\nb\nc\nd\ne\nf\n");
        let ren_diff = compute_workspace_file_diff(&repo_dir, None, "moved.txt", None, None)
            .expect("renamed file diff");
        assert_eq!(ren_diff.status, DiffFileStatus::Renamed);
        assert_eq!(ren_diff.old_path, "orig.txt");
        assert_eq!(ren_diff.additions, 1);
        assert_eq!(ren_diff.hunks.len(), 1);

        // 4. Working-tree Untracked text file.
        write_file_rel(&repo_dir, "new_untracked.txt", b"first\nsecond\n");
        let unt_diff =
            compute_workspace_file_diff(&repo_dir, None, "new_untracked.txt", None, None)
                .expect("untracked text diff");
        assert_eq!(unt_diff.status, DiffFileStatus::Untracked);
        assert_eq!(unt_diff.additions, 2);
        assert_eq!(unt_diff.deletions, 0);
        assert_eq!(unt_diff.hunks.len(), 1);
        assert_eq!(unt_diff.hunks[0].header, "@@ -0,0 +1,2 @@");
        assert_eq!(unt_diff.hunks[0].lines[0].new_line, 1);
        assert_eq!(unt_diff.hunks[0].lines[1].content, "second");

        // 5. Untracked binary and tracked binary files.
        write_file_rel(&repo_dir, "raw.bin", &[0xFF, 0x00, 0xFE]);
        let unt_bin = compute_workspace_file_diff(&repo_dir, None, "raw.bin", None, None)
            .expect("untracked binary diff");
        assert!(unt_bin.is_binary);
        assert!(unt_bin.hunks.is_empty());

        write_file_rel(&repo_dir, "img.bin", &[0x00, 0x01, 0x02, 0x04, 0x05]);
        let tracked_bin = compute_workspace_file_diff(&repo_dir, None, "img.bin", None, None)
            .expect("tracked binary diff");
        assert!(tracked_bin.is_binary);
        assert!(tracked_bin.hunks.is_empty());

        // 6. Large tracked file (> MAX_DIFF_FILE_LINES) is truncated mid-stream.
        let mut big_content = String::new();
        for idx in 1..=2_200 {
            big_content.push_str(&format!("line {idx}\n"));
        }
        write_file_rel(&repo_dir, "big.txt", big_content.as_bytes());
        let big_diff = compute_workspace_file_diff(&repo_dir, None, "big.txt", None, None)
            .expect("truncated tracked diff");
        assert!(big_diff.truncated);
        let total_lines: usize = big_diff.hunks.iter().map(|h| h.lines.len()).sum();
        assert_eq!(total_lines, MAX_DIFF_FILE_LINES);

        // 7. Large untracked file (> MAX_DIFF_FILE_LINES) is truncated.
        write_file_rel(&repo_dir, "big_untracked.txt", big_content.as_bytes());
        let big_unt = compute_workspace_file_diff(&repo_dir, None, "big_untracked.txt", None, None)
            .expect("truncated untracked diff");
        assert!(big_unt.truncated);
        assert_eq!(big_unt.additions, MAX_DIFF_FILE_LINES);

        // 8. Committed Renamed and Deleted file diffs resolve exact statuses via --name-status.
        fs::remove_file(repo_dir.join("big_untracked.txt")).expect("clean big_untracked");
        write_file_rel(&repo_dir, "big.txt", b"seed\n");
        write_file_rel(&repo_dir, "to_delete.txt", b"bye\n");
        git_in(&repo_dir, &["add", "."]);
        git_in(&repo_dir, &["commit", "-m", "second"]);
        let second_sha = git_in(&repo_dir, &["rev-parse", "HEAD"]);

        git_in(&repo_dir, &["mv", "moved.txt", "final_moved.txt"]);
        write_file_rel(&repo_dir, "final_moved.txt", b"a\nb\nc\nd\ne\nf\ng\n");
        git_in(&repo_dir, &["rm", "to_delete.txt"]);
        git_in(&repo_dir, &["add", "final_moved.txt"]);
        git_in(&repo_dir, &["commit", "-m", "rename and delete"]);
        let third_sha = git_in(&repo_dir, &["rev-parse", "HEAD"]);

        let third_range = DiffCommitRange {
            base_ref: second_sha,
            end_ref: third_sha,
        };
        let committed_ren = compute_workspace_file_diff(
            &repo_dir,
            None,
            "final_moved.txt",
            Some("moved.txt"),
            Some(&third_range),
        )
        .expect("committed renamed diff");
        assert_eq!(committed_ren.status, DiffFileStatus::Renamed);
        assert_eq!(committed_ren.old_path, "moved.txt");
        assert_eq!(committed_ren.additions, 1);

        let committed_del =
            compute_workspace_file_diff(&repo_dir, None, "to_delete.txt", None, Some(&third_range))
                .expect("committed deleted diff");
        assert_eq!(committed_del.status, DiffFileStatus::Deleted);
        assert_eq!(committed_del.deletions, 1);
    }

    #[test]
    fn compute_workspace_file_line_changes_maps_working_tree_file_statuses() {
        let outer = TempDirGuard::new("line-changes");
        let repo_dir = outer.path().join("repo");
        init_repo(&repo_dir);

        write_file_rel(&repo_dir, "modified.txt", b"one\ntwo\nthree\nfour\n");
        write_file_rel(&repo_dir, "clean.txt", b"unchanged\n");
        write_file_rel(&repo_dir, "deleted.txt", b"gone\n");
        write_file_rel(&repo_dir, "binary.bin", &[0x00, 0x01, 0x02, 0x03]);
        git_in(&repo_dir, &["add", "."]);
        git_in(&repo_dir, &["commit", "-m", "initial"]);

        write_file_rel(&repo_dir, "modified.txt", b"one\nTWO\nthree\nfour\nfive\n");
        write_file_rel(&repo_dir, "added.txt", b"alpha\nbeta\n");
        git_in(&repo_dir, &["add", "added.txt"]);
        fs::remove_file(repo_dir.join("deleted.txt")).expect("delete tracked file");
        write_file_rel(&repo_dir, "untracked.txt", b"new 1\nnew 2\n");
        write_file_rel(&repo_dir, "binary.bin", &[0x00, 0x01, 0x02, 0x04]);

        let modified = compute_workspace_file_line_changes(&repo_dir, None, "modified.txt")
            .expect("modified line changes")
            .expect("modified file has changes");
        assert_eq!(modified.status, Some(DiffFileStatus::Modified));
        assert_eq!(modified.additions, 2);
        assert_eq!(modified.deletions, 1);
        assert_eq!(modified.lines.get(&2), Some(&LineChangeKind::Modified));
        assert_eq!(modified.lines.get(&5), Some(&LineChangeKind::Added));
        assert!(modified.deleted_markers.is_empty());

        let added = compute_workspace_file_line_changes(&repo_dir, None, "added.txt")
            .expect("added line changes")
            .expect("added file has changes");
        assert_eq!(added.status, Some(DiffFileStatus::Added));
        assert_eq!(added.additions, 2);
        assert_eq!(
            added.lines,
            std::collections::BTreeMap::from([
                (1, LineChangeKind::Added),
                (2, LineChangeKind::Added),
            ])
        );

        let deleted = compute_workspace_file_line_changes(&repo_dir, None, "deleted.txt")
            .expect("deleted line changes")
            .expect("deleted file has changes");
        assert_eq!(deleted.status, Some(DiffFileStatus::Deleted));
        assert_eq!(deleted.deletions, 1);
        assert_eq!(deleted.deleted_markers, vec![1]);
        assert_eq!(
            deleted.lines,
            std::collections::BTreeMap::from([(1, LineChangeKind::DeletedAbove)])
        );

        let untracked = compute_workspace_file_line_changes(&repo_dir, None, "untracked.txt")
            .expect("untracked line changes")
            .expect("untracked file has changes");
        assert_eq!(untracked.status, Some(DiffFileStatus::Untracked));
        assert_eq!(untracked.additions, 2);
        assert_eq!(
            untracked.lines,
            std::collections::BTreeMap::from([
                (1, LineChangeKind::Added),
                (2, LineChangeKind::Added),
            ])
        );

        assert!(
            compute_workspace_file_line_changes(&repo_dir, None, "clean.txt")
                .expect("clean file lookup")
                .is_none()
        );
        assert!(
            compute_workspace_file_line_changes(&repo_dir, None, "binary.bin")
                .expect("binary file lookup")
                .is_none()
        );

        let plain_dir = outer.path().join("plain");
        fs::create_dir_all(&plain_dir).expect("create plain dir");
        write_file_rel(&plain_dir, "file.txt", b"not git\n");
        assert!(
            compute_workspace_file_line_changes(&plain_dir, None, "file.txt")
                .expect("non-git lookup")
                .is_none()
        );
    }

    #[test]
    fn compute_workspace_file_line_changes_rejects_path_traversal() {
        let outer = TempDirGuard::new("line-changes-traversal");
        let repo_dir = outer.path().join("repo");
        init_repo(&repo_dir);
        write_file_rel(&repo_dir, "src/lib.rs", b"pub fn ok() {}\n");

        for bad in ["../secret.txt", "src/../../secret.txt", "/etc/passwd"] {
            match compute_workspace_file_line_changes(&repo_dir, None, bad) {
                Err(CoreError::Git(_)) => {}
                other => panic!("expected CoreError::Git for {bad:?}, got {other:?}"),
            }
        }
    }

    #[test]
    fn compute_workspace_diff_summary_groups_staged_unstaged_partial_and_untracked() {
        let outer = TempDirGuard::new("groups");
        let repo_dir = outer.path().join("repo");
        init_repo(&repo_dir);

        write_file_rel(&repo_dir, "partial.txt", b"base 1\nbase 2\nbase 3\n");
        write_file_rel(&repo_dir, "staged_only.txt", b"s1\ns2\n");
        write_file_rel(&repo_dir, "unstaged_only.txt", b"u1\nu2\n");
        git_in(&repo_dir, &["add", "."]);
        git_in(&repo_dir, &["commit", "-m", "baseline"]);

        // Staged-only edit
        write_file_rel(&repo_dir, "staged_only.txt", b"s1\ns2-staged\n");
        git_in(&repo_dir, &["add", "staged_only.txt"]);

        // Unstaged-only edit
        write_file_rel(&repo_dir, "unstaged_only.txt", b"u1\nu2-unstaged\n");

        // Partially staged (MM): stage line 1 edit, then edit line 3 without staging
        write_file_rel(&repo_dir, "partial.txt", b"base 1-staged\nbase 2\nbase 3\n");
        git_in(&repo_dir, &["add", "partial.txt"]);
        write_file_rel(
            &repo_dir,
            "partial.txt",
            b"base 1-staged\nbase 2\nbase 3-unstaged\nbase 4-unstaged\n",
        );

        // Staged add + unstaged modification (AM)
        write_file_rel(&repo_dir, "new_am.txt", b"added\n");
        git_in(&repo_dir, &["add", "new_am.txt"]);
        write_file_rel(&repo_dir, "new_am.txt", b"added\nmodified-unstaged\n");

        // Untracked file
        write_file_rel(&repo_dir, "untracked.txt", b"hello\n");

        let summary = compute_workspace_diff_summary(
            "sess-groups",
            &repo_dir,
            None,
            &TaskDiffScope::default(),
        )
        .expect("grouped summary");

        // No upstream configured -> ahead/behind default to 0.
        assert_eq!(summary.ahead, 0);
        assert_eq!(summary.behind, 0);
        assert_eq!(summary.source, DiffSource::WorkingTree);

        // Expected entries: new_am(S,U), partial(S,U), staged_only(S), unstaged_only(U), untracked(?) = 7.
        assert_eq!(summary.total_files, 7);

        let partial_entries: Vec<_> = summary
            .files
            .iter()
            .filter(|f| f.path == "partial.txt")
            .collect();
        assert_eq!(partial_entries.len(), 2);
        assert_eq!(partial_entries[0].group, DiffFileGroup::Staged);
        assert_eq!(partial_entries[0].status, DiffFileStatus::Modified);
        assert_eq!(partial_entries[0].additions, 1);
        assert_eq!(partial_entries[0].deletions, 1);
        assert_eq!(partial_entries[1].group, DiffFileGroup::Unstaged);
        assert_eq!(partial_entries[1].status, DiffFileStatus::Modified);
        assert_eq!(partial_entries[1].additions, 2);
        assert_eq!(partial_entries[1].deletions, 1);

        let am_entries: Vec<_> = summary
            .files
            .iter()
            .filter(|f| f.path == "new_am.txt")
            .collect();
        assert_eq!(am_entries.len(), 2);
        assert_eq!(am_entries[0].group, DiffFileGroup::Staged);
        assert_eq!(am_entries[0].status, DiffFileStatus::Added);
        assert_eq!(am_entries[0].additions, 1);
        assert_eq!(am_entries[1].group, DiffFileGroup::Unstaged);
        assert_eq!(am_entries[1].status, DiffFileStatus::Modified);
        assert_eq!(am_entries[1].additions, 1);

        let staged_only = summary
            .files
            .iter()
            .find(|f| f.path == "staged_only.txt")
            .expect("staged_only");
        assert_eq!(staged_only.group, DiffFileGroup::Staged);

        let unstaged_only = summary
            .files
            .iter()
            .find(|f| f.path == "unstaged_only.txt")
            .expect("unstaged_only");
        assert_eq!(unstaged_only.group, DiffFileGroup::Unstaged);

        let untracked = summary
            .files
            .iter()
            .find(|f| f.path == "untracked.txt")
            .expect("untracked");
        assert_eq!(untracked.group, DiffFileGroup::Untracked);
        assert_eq!(untracked.status, DiffFileStatus::Untracked);

        // Staged diff for partial.txt contains only line 1 change.
        let staged_diff = compute_workspace_file_diff_for_group(
            &repo_dir,
            None,
            "partial.txt",
            None,
            None,
            Some(DiffFileGroup::Staged),
        )
        .expect("staged partial diff");
        assert_eq!(staged_diff.additions, 1);
        assert_eq!(staged_diff.deletions, 1);
        assert!(
            staged_diff.hunks[0]
                .lines
                .iter()
                .any(|l| l.line_type == DiffLineType::Add && l.content == "base 1-staged")
        );
        assert!(
            !staged_diff.hunks[0]
                .lines
                .iter()
                .any(|l| l.content == "base 3-unstaged")
        );

        // Unstaged diff for partial.txt contains only line 3-4 changes.
        let unstaged_diff = compute_workspace_file_diff_for_group(
            &repo_dir,
            None,
            "partial.txt",
            None,
            None,
            Some(DiffFileGroup::Unstaged),
        )
        .expect("unstaged partial diff");
        assert_eq!(unstaged_diff.additions, 2);
        assert_eq!(unstaged_diff.deletions, 1);
        assert!(
            unstaged_diff.hunks[0]
                .lines
                .iter()
                .any(|l| l.line_type == DiffLineType::Add && l.content == "base 3-unstaged")
        );
        assert!(
            !unstaged_diff.hunks[0]
                .lines
                .iter()
                .any(|l| l.line_type == DiffLineType::Add && l.content == "base 1-staged")
        );

        // Default compute_workspace_file_diff preserves combined HEAD vs working-tree diff.
        let combined_diff = compute_workspace_file_diff(&repo_dir, None, "partial.txt", None, None)
            .expect("combined partial diff");
        assert_eq!(combined_diff.additions, 3);
        assert_eq!(combined_diff.deletions, 2);

        // Untracked group diff works and rejects tracked files.
        let untracked_diff = compute_workspace_file_diff_for_group(
            &repo_dir,
            None,
            "untracked.txt",
            None,
            None,
            Some(DiffFileGroup::Untracked),
        )
        .expect("untracked group diff");
        assert_eq!(untracked_diff.status, DiffFileStatus::Untracked);
        assert_eq!(untracked_diff.additions, 1);

        assert!(
            compute_workspace_file_diff_for_group(
                &repo_dir,
                None,
                "staged_only.txt",
                None,
                None,
                Some(DiffFileGroup::Unstaged),
            )
            .is_err()
        );
        assert!(
            compute_workspace_file_diff_for_group(
                &repo_dir,
                None,
                "unstaged_only.txt",
                None,
                None,
                Some(DiffFileGroup::Staged),
            )
            .is_err()
        );
        assert!(
            compute_workspace_file_diff_for_group(
                &repo_dir,
                None,
                "partial.txt",
                None,
                None,
                Some(DiffFileGroup::Untracked),
            )
            .is_err()
        );
    }

    #[test]
    fn compute_workspace_diff_summary_populates_ahead_behind_counts() {
        let outer = TempDirGuard::new("ahead-behind");
        let remote = outer.path().join("remote.git");
        fs::create_dir_all(&remote).expect("create remote dir");
        git_in(&remote, &["init", "--bare", "-b", "main"]);

        let seed = outer.path().join("seed");
        init_repo(&seed);
        write_file_rel(&seed, "seed.txt", b"seed\n");
        git_in(&seed, &["add", "."]);
        git_in(&seed, &["commit", "-m", "seed"]);
        let remote_str = remote.to_string_lossy().into_owned();
        git_in(&seed, &["remote", "add", "origin", &remote_str]);
        git_in(&seed, &["push", "-u", "origin", "main"]);

        let work = outer.path().join("work");
        let other = outer.path().join("other");
        git_in(
            outer.path(),
            &["clone", &remote_str, &work.to_string_lossy()],
        );
        git_in(
            outer.path(),
            &["clone", &remote_str, &other.to_string_lossy()],
        );

        write_file_rel(&work, "ahead.txt", b"ahead\n");
        git_in(&work, &["add", "."]);
        git_in(&work, &["commit", "-m", "ahead commit"]);

        let ahead_summary =
            compute_workspace_diff_summary("sess-ahead", &work, None, &TaskDiffScope::default())
                .expect("ahead summary");
        assert_eq!(ahead_summary.ahead, 1);
        assert_eq!(ahead_summary.behind, 0);

        write_file_rel(&other, "behind1.txt", b"b1\n");
        git_in(&other, &["add", "."]);
        git_in(&other, &["commit", "-m", "behind 1"]);
        write_file_rel(&other, "behind2.txt", b"b2\n");
        git_in(&other, &["add", "."]);
        git_in(&other, &["commit", "-m", "behind 2"]);
        git_in(&other, &["push"]);
        git_in(&work, &["fetch"]);

        let diverged_summary =
            compute_workspace_diff_summary("sess-div", &work, None, &TaskDiffScope::default())
                .expect("diverged summary");
        assert_eq!(diverged_summary.ahead, 1);
        assert_eq!(diverged_summary.behind, 2);
    }

    #[test]
    fn count_uncommitted_session_files_distinguishes_sessions_sharing_one_repo() {
        let dir = TempDirGuard::new("uncommitted-shared");
        init_repo(dir.path());
        write_file_rel(dir.path(), "a.txt", b"v1\n");
        write_file_rel(dir.path(), "b.txt", b"v1\n");
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "initial"]);

        write_file_rel(dir.path(), "a.txt", b"v2\n");

        let inputs = vec![
            SessionUncommittedInput {
                session_id: "sess-a".to_string(),
                workspace_path: dir.path().to_path_buf(),
                scope: TaskDiffScope {
                    paths: vec![dir.path().join("a.txt").to_string_lossy().into_owned()],
                    ..TaskDiffScope::default()
                },
            },
            SessionUncommittedInput {
                session_id: "sess-b".to_string(),
                workspace_path: dir.path().to_path_buf(),
                scope: TaskDiffScope {
                    paths: vec![dir.path().join("b.txt").to_string_lossy().into_owned()],
                    ..TaskDiffScope::default()
                },
            },
            SessionUncommittedInput {
                session_id: "sess-c".to_string(),
                workspace_path: dir.path().to_path_buf(),
                scope: TaskDiffScope::default(),
            },
        ];

        let counts = count_uncommitted_session_files(&inputs, None);
        assert_eq!(counts.get("sess-a"), Some(&1));
        assert_eq!(counts.get("sess-b"), Some(&0));
        assert_eq!(counts.get("sess-c"), Some(&0));
    }

    #[test]
    fn count_uncommitted_session_files_matches_renamed_old_and_new_paths() {
        let dir = TempDirGuard::new("uncommitted-rename");
        init_repo(dir.path());
        write_file_rel(dir.path(), "old.txt", b"hello\n");
        git_in(dir.path(), &["add", "."]);
        git_in(dir.path(), &["commit", "-m", "initial"]);

        git_in(dir.path(), &["mv", "old.txt", "new.txt"]);

        let inputs = vec![SessionUncommittedInput {
            session_id: "sess-old".to_string(),
            workspace_path: dir.path().to_path_buf(),
            scope: TaskDiffScope {
                paths: vec!["old.txt".to_string()],
                ..TaskDiffScope::default()
            },
        }];

        let counts = count_uncommitted_session_files(&inputs, None);
        assert_eq!(counts.get("sess-old"), Some(&1));
    }

    #[test]
    fn count_uncommitted_session_files_skips_non_git_and_missing_dirs_and_clears_when_clean() {
        let repo = TempDirGuard::new("uncommitted-clean");
        init_repo(repo.path());
        write_file_rel(repo.path(), "file.txt", b"clean\n");
        git_in(repo.path(), &["add", "."]);
        git_in(repo.path(), &["commit", "-m", "initial"]);

        let non_git = TempDirGuard::new("uncommitted-nongit");
        let missing = non_git.path().join("does-not-exist");

        let inputs = vec![
            SessionUncommittedInput {
                session_id: "sess-clean".to_string(),
                workspace_path: repo.path().to_path_buf(),
                scope: TaskDiffScope {
                    paths: vec!["file.txt".to_string()],
                    ..TaskDiffScope::default()
                },
            },
            SessionUncommittedInput {
                session_id: "sess-nongit".to_string(),
                workspace_path: non_git.path().to_path_buf(),
                scope: TaskDiffScope {
                    paths: vec!["x.txt".to_string()],
                    ..TaskDiffScope::default()
                },
            },
            SessionUncommittedInput {
                session_id: "sess-missing".to_string(),
                workspace_path: missing,
                scope: TaskDiffScope {
                    paths: vec!["y.txt".to_string()],
                    ..TaskDiffScope::default()
                },
            },
        ];

        let counts = count_uncommitted_session_files(&inputs, None);
        assert_eq!(counts.get("sess-clean"), Some(&0));
        assert_eq!(counts.get("sess-nongit"), Some(&0));
        assert_eq!(counts.get("sess-missing"), Some(&0));
    }
}
