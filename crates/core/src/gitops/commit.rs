use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::graph::{
    CommitGraphEntry, CommitGraphRow, CommitRefBadge, compute_commit_graph_layout,
    parse_ref_decorations_with_remotes,
};
use super::{AheadBehind, GitOpsError, exec, is_protected_branch, read_repo_status};
use crate::gitdiff::parse::{
    DiffCommitRange, DiffFileSummary, GIT_EMPTY_TREE_HASH, MAX_DIFF_FILE_BYTES,
    MAX_DIFF_SUMMARY_FILES, parse_name_status_z, parse_numstat_z,
};

/// Default number of recent commits requested by the commit log UI.
pub const DEFAULT_COMMIT_LOG_LIMIT: usize = 20;
/// Upper bound enforced by [`list_commits`] so responses stay bounded.
pub const MAX_COMMIT_LOG_LIMIT: usize = 100;
/// Default number of commits returned by [`list_commit_graph`].
pub const DEFAULT_COMMIT_GRAPH_LIMIT: usize = 50;
/// Upper bound enforced by [`list_commit_graph`] so responses stay bounded.
pub const MAX_COMMIT_GRAPH_LIMIT: usize = 500;

const GIT_WRITE_TIMEOUT: Duration = Duration::from_secs(60);
const GIT_NETWORK_TIMEOUT: Duration = Duration::from_secs(120);
const COMMIT_LOG_FORMAT: &str = "%H%x00%h%x00%an%x00%ae%x00%at%x00%aI%x00%s%x00";
const COMMIT_GRAPH_FORMAT: &str = "%H%x00%h%x00%P%x00%an%x00%ae%x00%at%x00%aI%x00%D%x00%s%x00";
const COMMIT_DETAIL_FORMAT: &str =
    "%H%x00%h%x00%P%x00%an%x00%ae%x00%at%x00%aI%x00%D%x00%s%x00%b%x00";

/// Force-push flags that safe push operations must never pass to `git push`.
pub const FORBIDDEN_PUSH_FLAGS: &[&str] = &["--force", "-f", "--force-with-lease"];

/// Branch, commit, pull, and push operations exposed by the Git integration layer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitOutcome {
    pub commit_hash: String,
    pub short_hash: String,
    pub branch: Option<String>,
    pub is_protected_branch: bool,
    pub message: String,
}

/// Result of amending the current `HEAD` commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AmendOutcome {
    pub commit_hash: String,
    pub short_hash: String,
    pub branch: Option<String>,
    pub is_protected_branch: bool,
    pub message: String,
    pub previous_head_oid: String,
    pub previous_head_pushed: bool,
    /// Alias for [`AmendOutcome::previous_head_pushed`].
    pub was_pushed: bool,
}

/// Result of fetching remote refs with pruning and the post-fetch tracking status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FetchOutcome {
    pub branch: Option<String>,
    pub upstream: Option<String>,
    pub ahead_behind: AheadBehind,
    pub updated: bool,
    pub is_protected_branch: bool,
}

/// Result of a safe (`--ff-only`) pull.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullOutcome {
    pub branch: String,
    pub upstream: String,
    pub head_oid: String,
    pub updated: bool,
    pub is_protected_branch: bool,
}

/// Result of a safe (never forced) push.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushOutcome {
    pub branch: String,
    pub remote: String,
    pub upstream_ref: String,
    pub head_oid: String,
    pub is_protected_branch: bool,
}

/// Result of committing the index and then pushing it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitAndPushOutcome {
    pub commit: CommitOutcome,
    pub push: PushOutcome,
}

/// One entry in the recent commit log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitLogEntry {
    pub sha: String,
    pub short_sha: String,
    pub subject: String,
    pub author: String,
    pub author_email: String,
    pub timestamp: i64,
    pub date: String,
}

/// Query options for [`list_commit_graph`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitGraphQuery {
    pub limit: Option<usize>,
    pub skip: usize,
    pub ref_filter: Option<String>,
    pub search: Option<String>,
}

/// Detailed metadata and changed files/diff for a single commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitDiffDetail {
    pub sha: String,
    pub short_sha: String,
    pub parents: Vec<String>,
    pub base_ref: String,
    pub is_merge: bool,
    pub is_root: bool,
    pub subject: String,
    pub body: String,
    pub author: String,
    pub author_email: String,
    pub timestamp: i64,
    pub date: String,
    pub refs: Vec<CommitRefBadge>,
    pub total_files: usize,
    pub total_additions: usize,
    pub total_deletions: usize,
    pub truncated: bool,
    pub files: Vec<DiffFileSummary>,
    pub diff: String,
}

/// Commits everything currently staged, requiring a non-blank message and a non-empty index.
pub fn commit_staged(
    workspace_path: &Path,
    allowed_roots: Option<&[PathBuf]>,
    message: &str,
) -> Result<CommitOutcome, GitOpsError> {
    let repo_root = exec::resolve_repo_root(workspace_path, allowed_roots)?;
    let message = validate_commit_message(message)?;
    if !has_staged_changes(&repo_root)? {
        return Err(GitOpsError::NothingToCommit(
            "no staged changes to commit".to_string(),
        ));
    }

    let branch = current_branch(&repo_root)?;
    let protected = branch.as_deref().is_some_and(is_protected_branch);

    exec::run_git_timeout(&repo_root, &["commit", "-m", message], GIT_WRITE_TIMEOUT).map_err(
        |err| match err {
            GitOpsError::CommandFailed(msg)
                if msg.to_ascii_lowercase().contains("nothing to commit") =>
            {
                GitOpsError::NothingToCommit("no staged changes to commit".to_string())
            }
            other => other,
        },
    )?;

    let commit_hash = exec::run_git_text(&repo_root, &["rev-parse", "HEAD"])?;
    let short_hash = exec::run_git_text(&repo_root, &["rev-parse", "--short", "HEAD"])?;

    Ok(CommitOutcome {
        commit_hash,
        short_hash,
        branch,
        is_protected_branch: protected,
        message: message.to_string(),
    })
}

/// Rewrites the current `HEAD` commit with the staged changes and provided message.
pub fn amend_commit(
    workspace_path: &Path,
    allowed_roots: Option<&[PathBuf]>,
    message: &str,
) -> Result<AmendOutcome, GitOpsError> {
    let repo_root = exec::resolve_repo_root(workspace_path, allowed_roots)?;
    let message = validate_commit_message(message)?;
    if !exec::has_head(&repo_root)? {
        return Err(GitOpsError::CommandFailed(
            "cannot amend: repository has no commits yet (HEAD is unborn)".to_string(),
        ));
    }

    let branch = current_branch(&repo_root)?;
    let protected = branch.as_deref().is_some_and(is_protected_branch);
    let previous_head_oid = exec::run_git_text(&repo_root, &["rev-parse", "HEAD"])?;
    let previous_head_pushed = head_pushed_to_upstream(&repo_root, &previous_head_oid)?;

    exec::run_git_timeout(
        &repo_root,
        &["commit", "--amend", "-m", message],
        GIT_WRITE_TIMEOUT,
    )?;

    let commit_hash = exec::run_git_text(&repo_root, &["rev-parse", "HEAD"])?;
    let short_hash = exec::run_git_text(&repo_root, &["rev-parse", "--short", "HEAD"])?;

    Ok(AmendOutcome {
        commit_hash,
        short_hash,
        branch,
        is_protected_branch: protected,
        message: message.to_string(),
        previous_head_oid,
        previous_head_pushed,
        was_pushed: previous_head_pushed,
    })
}

/// Fetches and prunes remote-tracking refs, then reports the updated ahead/behind status.
///
/// Repositories with no configured remotes are a no-op and return their current status.
pub fn fetch(
    workspace_path: &Path,
    allowed_roots: Option<&[PathBuf]>,
) -> Result<FetchOutcome, GitOpsError> {
    let repo_root = exec::resolve_repo_root(workspace_path, allowed_roots)?;
    let remotes_raw = exec::run_git_text(&repo_root, &["remote"])?;
    let remotes: Vec<&str> = remotes_raw
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();

    let mut updated = false;
    if !remotes.is_empty() {
        let before = remote_refs_snapshot(&repo_root)?;
        let args = fetch_args(&repo_root, &remotes)?;
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        exec::run_git_timeout(&repo_root, &arg_refs, GIT_NETWORK_TIMEOUT)?;
        let after = remote_refs_snapshot(&repo_root)?;
        updated = before != after;
    }

    let status = read_repo_status(&repo_root, None)?;
    Ok(FetchOutcome {
        branch: status.branch,
        upstream: status.upstream,
        ahead_behind: status.ahead_behind,
        updated,
        is_protected_branch: status.is_protected_branch,
    })
}

/// Pulls the current branch from its upstream using fast-forward only.
pub fn pull(
    workspace_path: &Path,
    allowed_roots: Option<&[PathBuf]>,
) -> Result<PullOutcome, GitOpsError> {
    let repo_root = exec::resolve_repo_root(workspace_path, allowed_roots)?;
    let branch = current_branch(&repo_root)?.ok_or_else(|| {
        GitOpsError::CommandFailed(
            "cannot pull from detached HEAD; checkout a branch first".to_string(),
        )
    })?;
    if !exec::has_head(&repo_root)? {
        return Err(GitOpsError::NoUpstream(format!(
            "branch '{branch}' has no commits or upstream branch configured"
        )));
    }
    let upstream = resolve_upstream(&repo_root, &branch)?.ok_or_else(|| {
        GitOpsError::NoUpstream(format!(
            "branch '{branch}' has no upstream branch configured"
        ))
    })?;

    let head_before = exec::run_git_text(&repo_root, &["rev-parse", "HEAD"])?;
    exec::run_git_timeout(
        &repo_root,
        &["pull", "--ff-only", "--no-rebase"],
        GIT_NETWORK_TIMEOUT,
    )
    .map_err(map_pull_error)?;
    let head_after = exec::run_git_text(&repo_root, &["rev-parse", "HEAD"])?;

    Ok(PullOutcome {
        branch: branch.clone(),
        upstream: upstream.display,
        updated: head_after != head_before,
        head_oid: head_after,
        is_protected_branch: is_protected_branch(&branch),
    })
}

/// Pushes the current branch to its configured upstream without ever forcing.
pub fn push(
    workspace_path: &Path,
    allowed_roots: Option<&[PathBuf]>,
) -> Result<PushOutcome, GitOpsError> {
    let repo_root = exec::resolve_repo_root(workspace_path, allowed_roots)?;
    let branch = current_branch(&repo_root)?.ok_or_else(|| {
        GitOpsError::CommandFailed(
            "cannot push from detached HEAD; checkout a branch first".to_string(),
        )
    })?;
    if !exec::has_head(&repo_root)? {
        return Err(GitOpsError::NoUpstream(format!(
            "cannot push: branch '{branch}' has no commits yet"
        )));
    }
    let upstream = resolve_upstream(&repo_root, &branch)?.ok_or_else(|| {
        GitOpsError::NoUpstream(format!(
            "branch '{branch}' has no upstream branch configured; set an upstream before pushing"
        ))
    })?;

    let head_oid = exec::run_git_text(&repo_root, &["rev-parse", "HEAD"])?;
    let refspec = format!("HEAD:{}", upstream.merge_ref);
    let push_args = build_push_args(upstream.remote.as_str(), refspec.as_str());
    exec::run_git_timeout(&repo_root, &push_args, GIT_NETWORK_TIMEOUT).map_err(map_push_error)?;

    Ok(PushOutcome {
        branch: branch.clone(),
        remote: upstream.remote,
        upstream_ref: upstream.merge_ref,
        head_oid,
        is_protected_branch: is_protected_branch(&branch),
    })
}

/// Commits staged changes and then pushes the resulting commit.
pub fn commit_and_push(
    workspace_path: &Path,
    allowed_roots: Option<&[PathBuf]>,
    message: &str,
) -> Result<CommitAndPushOutcome, GitOpsError> {
    let commit = commit_staged(workspace_path, allowed_roots, message)?;
    match push(workspace_path, allowed_roots) {
        Ok(push) => Ok(CommitAndPushOutcome { commit, push }),
        Err(err) => Err(with_commit_context(err, &commit)),
    }
}

/// Reads the currently staged unified diff (`git diff --cached --no-color`),
/// truncated to `max_bytes` on a UTF-8 character boundary.
pub fn read_staged_diff(
    workspace_path: &Path,
    allowed_roots: Option<&[PathBuf]>,
    max_bytes: usize,
) -> Result<String, GitOpsError> {
    let repo_root = exec::resolve_repo_root(workspace_path, allowed_roots)?;
    let raw = exec::run_git(&repo_root, &["diff", "--cached", "--no-color"])?;
    let slice = if raw.len() > max_bytes {
        &raw[..max_bytes]
    } else {
        raw.as_slice()
    };
    let text = String::from_utf8_lossy(slice);
    Ok(text.into_owned())
}

/// Lists up to `limit` recent commits (newest first), including the root commit.
pub fn list_commits(
    workspace_path: &Path,
    allowed_roots: Option<&[PathBuf]>,
    limit: usize,
) -> Result<Vec<CommitLogEntry>, GitOpsError> {
    let repo_root = exec::resolve_repo_root(workspace_path, allowed_roots)?;
    if limit == 0 || !exec::has_head(&repo_root)? {
        return Ok(Vec::new());
    }

    let effective_limit = limit.min(MAX_COMMIT_LOG_LIMIT);
    let limit_arg = effective_limit.to_string();
    let format_arg = format!("--format={COMMIT_LOG_FORMAT}");
    let out = exec::run_git(
        &repo_root,
        &[
            "log",
            "--no-color",
            "--no-show-signature",
            "-n",
            limit_arg.as_str(),
            format_arg.as_str(),
        ],
    )?;
    let mut entries = parse_commit_log(&out)?;
    entries.truncate(effective_limit);
    Ok(entries)
}

/// Lists commit graph rows with parent SHAs, ref decoration badges, and lane-layout edges.
///
/// Supports empty repositories (unborn `HEAD`), pagination (`limit`/`skip`), optional ref
/// filtering, and case-insensitive substring search across commit SHA, subject, author name,
/// and author email.
pub fn list_commit_graph(
    workspace_path: &Path,
    allowed_roots: Option<&[PathBuf]>,
    query: &CommitGraphQuery,
) -> Result<Vec<CommitGraphRow>, GitOpsError> {
    let repo_root = exec::resolve_repo_root(workspace_path, allowed_roots)?;
    if !exec::has_head(&repo_root)? {
        return Ok(Vec::new());
    }

    let effective_limit = query
        .limit
        .unwrap_or(DEFAULT_COMMIT_GRAPH_LIMIT)
        .min(MAX_COMMIT_GRAPH_LIMIT);
    if effective_limit == 0 {
        return Ok(Vec::new());
    }

    let ref_filter = match query
        .ref_filter
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(exec::validate_ref(raw)?),
        None => None,
    };

    let search = query
        .search
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);

    let remote_names = read_remote_names(&repo_root)?;
    let remote_refs: Vec<&str> = remote_names.iter().map(String::as_str).collect();

    let format_arg = format!("--format={COMMIT_GRAPH_FORMAT}");
    let skip_arg = format!("--skip={}", query.skip);
    let limit_arg = format!("-n{effective_limit}");

    let mut args = vec![
        "log",
        "--topo-order",
        "--decorate=short",
        "--no-color",
        "--no-show-signature",
        format_arg.as_str(),
    ];

    if search.is_none() {
        args.push(skip_arg.as_str());
        args.push(limit_arg.as_str());
    }

    if let Some(ref target_ref) = ref_filter {
        args.push(target_ref.as_str());
    } else {
        args.push("--all");
        args.push("HEAD");
    }
    args.push("--");

    let out = exec::run_git(&repo_root, &args)?;
    let mut entries = parse_commit_graph_entries(&out, &remote_refs)?;

    if let Some(needle) = search {
        entries.retain(|entry| commit_graph_entry_matches(entry, &needle));
        entries = entries
            .into_iter()
            .skip(query.skip)
            .take(effective_limit)
            .collect();
    } else {
        entries.truncate(effective_limit);
    }

    Ok(compute_commit_graph_layout(entries))
}

/// Reads metadata, changed file summaries, and the unified diff for a single commit.
///
/// Compares against the commit's first parent, or [`GIT_EMPTY_TREE_HASH`] for root commits.
pub fn read_commit_diff(
    workspace_path: &Path,
    allowed_roots: Option<&[PathBuf]>,
    sha: &str,
) -> Result<CommitDiffDetail, GitOpsError> {
    let repo_root = exec::resolve_repo_root(workspace_path, allowed_roots)?;
    let clean_ref = exec::validate_ref(sha)?;

    let commit_spec = format!("{clean_ref}^{{commit}}");
    let commit_sha = match exec::try_run_git_text(
        &repo_root,
        &["rev-parse", "--verify", "--quiet", commit_spec.as_str()],
    )? {
        Some(resolved) if !resolved.is_empty() => resolved,
        _ => {
            return Err(GitOpsError::InvalidRef(format!("unknown commit: {sha}")));
        }
    };

    let remote_names = read_remote_names(&repo_root)?;
    let remote_refs: Vec<&str> = remote_names.iter().map(String::as_str).collect();

    let format_arg = format!("--format={COMMIT_DETAIL_FORMAT}");
    let meta_out = exec::run_git(
        &repo_root,
        &[
            "show",
            "-s",
            "--no-color",
            "--no-show-signature",
            "--decorate=short",
            format_arg.as_str(),
            commit_sha.as_str(),
            "--",
        ],
    )?;
    let meta = parse_commit_detail_meta(&meta_out, &remote_refs)?;

    let is_root = meta.parents.is_empty();
    let is_merge = meta.parents.len() > 1;
    let base_ref = meta
        .parents
        .first()
        .cloned()
        .unwrap_or_else(|| GIT_EMPTY_TREE_HASH.to_string());

    let ns_out = exec::run_git(
        &repo_root,
        &[
            "diff",
            "--name-status",
            "-z",
            "-M",
            base_ref.as_str(),
            commit_sha.as_str(),
        ],
    )?;
    let status_entries = parse_name_status_z(&ns_out);

    let numstat_out = exec::run_git(
        &repo_root,
        &[
            "diff",
            "--numstat",
            "-z",
            "-M",
            base_ref.as_str(),
            commit_sha.as_str(),
        ],
    )?;
    let numstats = parse_numstat_z(&numstat_out);

    let mut files = Vec::with_capacity(status_entries.len());
    let mut total_additions: usize = 0;
    let mut total_deletions: usize = 0;

    for entry in status_entries {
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
    let total_files = files.len();
    let mut truncated = false;
    if files.len() > MAX_DIFF_SUMMARY_FILES {
        truncated = true;
        files.truncate(MAX_DIFF_SUMMARY_FILES);
    }

    let raw_diff = exec::run_git(
        &repo_root,
        &[
            "diff",
            "--no-color",
            "-M",
            base_ref.as_str(),
            commit_sha.as_str(),
        ],
    )?;
    let diff = if raw_diff.len() > MAX_DIFF_FILE_BYTES {
        truncated = true;
        String::from_utf8_lossy(&raw_diff[..MAX_DIFF_FILE_BYTES]).into_owned()
    } else {
        String::from_utf8_lossy(&raw_diff).into_owned()
    };

    Ok(CommitDiffDetail {
        sha: meta.sha,
        short_sha: meta.short_sha,
        parents: meta.parents,
        base_ref,
        is_merge,
        is_root,
        subject: meta.subject,
        body: meta.body,
        author: meta.author,
        author_email: meta.author_email,
        timestamp: meta.timestamp,
        date: meta.date,
        refs: meta.refs,
        total_files,
        total_additions,
        total_deletions,
        truncated,
        files,
        diff,
    })
}

/// Resolves the diff range that isolates a single commit for the diff viewer.
pub fn commit_diff_range(
    workspace_path: &Path,
    allowed_roots: Option<&[PathBuf]>,
    commit_ref: &str,
) -> Result<DiffCommitRange, GitOpsError> {
    let repo_root = exec::resolve_repo_root(workspace_path, allowed_roots)?;
    let clean_ref = exec::validate_ref(commit_ref)?;

    let commit_spec = format!("{clean_ref}^{{commit}}");
    let commit_sha = match exec::try_run_git_text(
        &repo_root,
        &["rev-parse", "--verify", "--quiet", commit_spec.as_str()],
    )? {
        Some(sha) if !sha.is_empty() => sha,
        _ => {
            return Err(GitOpsError::InvalidRef(format!(
                "unknown commit: {commit_ref}"
            )));
        }
    };

    let parent_spec = format!("{commit_sha}^");
    let base_ref = match exec::try_run_git_text(
        &repo_root,
        &["rev-parse", "--verify", "--quiet", parent_spec.as_str()],
    )? {
        Some(parent) if !parent.is_empty() => parent,
        _ => GIT_EMPTY_TREE_HASH.to_string(),
    };

    Ok(DiffCommitRange {
        base_ref,
        end_ref: commit_sha,
    })
}

struct UpstreamTarget {
    remote: String,
    merge_ref: String,
    display: String,
}

fn build_push_args<'a>(remote: &'a str, refspec: &'a str) -> Vec<&'a str> {
    let args = vec!["push", remote, refspec];
    debug_assert!(
        args.iter().all(|arg| !FORBIDDEN_PUSH_FLAGS.contains(arg)),
        "safe push must never pass force flags"
    );
    args
}

fn current_branch(repo_root: &Path) -> Result<Option<String>, GitOpsError> {
    match exec::try_run_git_text(repo_root, &["symbolic-ref", "--quiet", "--short", "HEAD"])? {
        Some(branch) if !branch.is_empty() => Ok(Some(branch)),
        _ => Ok(None),
    }
}

fn validate_commit_message(message: &str) -> Result<&str, GitOpsError> {
    if message.contains('\0') {
        return Err(GitOpsError::CommandFailed(
            "invalid commit message: contains NUL byte".to_string(),
        ));
    }
    let trimmed = message.trim();
    if trimmed.is_empty() {
        return Err(GitOpsError::EmptyCommitMessage(
            "commit message must not be blank".to_string(),
        ));
    }
    Ok(trimmed)
}

fn has_staged_changes(repo_root: &Path) -> Result<bool, GitOpsError> {
    let out = exec::run_git(repo_root, &["diff", "--cached", "--name-only", "-z"])?;
    Ok(out.iter().any(|&byte| byte != 0))
}

fn resolve_upstream(repo_root: &Path, branch: &str) -> Result<Option<UpstreamTarget>, GitOpsError> {
    let remote_key = format!("branch.{branch}.remote");
    let merge_key = format!("branch.{branch}.merge");
    let Some(remote_raw) =
        exec::try_run_git_text(repo_root, &["config", "--get", remote_key.as_str()])?
    else {
        return Ok(None);
    };
    let Some(merge_raw) =
        exec::try_run_git_text(repo_root, &["config", "--get", merge_key.as_str()])?
    else {
        return Ok(None);
    };
    if remote_raw.is_empty() || merge_raw.is_empty() {
        return Ok(None);
    }

    let remote = exec::validate_ref(&remote_raw)?;
    let merge_ref = exec::validate_ref(&merge_raw)?;
    let short_name = merge_ref.strip_prefix("refs/heads/").unwrap_or(&merge_ref);
    let display = if remote == "." {
        short_name.to_string()
    } else {
        format!("{remote}/{short_name}")
    };

    Ok(Some(UpstreamTarget {
        remote,
        merge_ref,
        display,
    }))
}

fn head_pushed_to_upstream(repo_root: &Path, head_oid: &str) -> Result<bool, GitOpsError> {
    let Some(upstream_oid) = exec::try_run_git_text(
        repo_root,
        &["rev-parse", "--verify", "--quiet", "@{upstream}"],
    )?
    else {
        return Ok(false);
    };
    if upstream_oid.is_empty() {
        return Ok(false);
    }
    let is_ancestor = exec::try_run_git_text(
        repo_root,
        &[
            "merge-base",
            "--is-ancestor",
            head_oid,
            upstream_oid.as_str(),
        ],
    )?
    .is_some();
    Ok(is_ancestor)
}

fn fetch_args(repo_root: &Path, remotes: &[&str]) -> Result<Vec<String>, GitOpsError> {
    let origin_present = remotes.contains(&"origin");
    let has_remote_upstream = match current_branch(repo_root)? {
        Some(branch) => resolve_upstream(repo_root, &branch)?.is_some_and(|upstream| {
            upstream.remote != "." && remotes.contains(&upstream.remote.as_str())
        }),
        None => false,
    };

    if origin_present || has_remote_upstream {
        return Ok(vec!["fetch".to_string(), "--prune".to_string()]);
    }
    if remotes.len() == 1 {
        return Ok(vec![
            "fetch".to_string(),
            "--prune".to_string(),
            remotes[0].to_string(),
        ]);
    }
    Ok(vec![
        "fetch".to_string(),
        "--prune".to_string(),
        "--all".to_string(),
    ])
}

fn remote_refs_snapshot(repo_root: &Path) -> Result<Vec<u8>, GitOpsError> {
    exec::run_git(
        repo_root,
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/remotes",
        ],
    )
}

fn is_fast_forward_violation(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("non-fast-forward")
        || lower.contains("fetch first")
        || lower.contains("updates were rejected")
        || lower.contains("not possible to fast-forward")
        || lower.contains("cannot fast-forward")
        || lower.contains("divergent branches")
}

fn map_push_error(err: GitOpsError) -> GitOpsError {
    match err {
        GitOpsError::CommandFailed(message) if is_fast_forward_violation(&message) => {
            GitOpsError::NonFastForward(format!(
                "push rejected (non-fast-forward): remote has commits not present locally; run pull --ff-only and retry. {message}"
            ))
        }
        other => other,
    }
}

fn map_pull_error(err: GitOpsError) -> GitOpsError {
    match err {
        GitOpsError::CommandFailed(message) if is_fast_forward_violation(&message) => {
            GitOpsError::NonFastForward(format!(
                "pull rejected (non-fast-forward): local and upstream branches diverged; cannot fast-forward. {message}"
            ))
        }
        other => other,
    }
}

fn with_commit_context(err: GitOpsError, commit: &CommitOutcome) -> GitOpsError {
    let suffix = format!(
        " (local commit {} was created but not pushed)",
        commit.short_hash
    );
    match err {
        GitOpsError::CommandFailed(msg) => GitOpsError::CommandFailed(format!("{msg}{suffix}")),
        GitOpsError::NoUpstream(msg) => GitOpsError::NoUpstream(format!("{msg}{suffix}")),
        GitOpsError::NonFastForward(msg) => GitOpsError::NonFastForward(format!("{msg}{suffix}")),
        GitOpsError::Timeout(msg) => GitOpsError::Timeout(format!("{msg}{suffix}")),
        GitOpsError::SpawnFailed(msg) => GitOpsError::SpawnFailed(format!("{msg}{suffix}")),
        other => other,
    }
}

fn parse_commit_log(raw: &[u8]) -> Result<Vec<CommitLogEntry>, GitOpsError> {
    let text = String::from_utf8_lossy(raw);
    let mut tokens = text.split('\0');
    let mut entries = Vec::new();

    while let Some(sha_raw) = tokens.next() {
        let sha = sha_raw.trim_start_matches(['\r', '\n']);
        if sha.is_empty() {
            break;
        }
        let (
            Some(short_sha),
            Some(author),
            Some(author_email),
            Some(timestamp_raw),
            Some(date),
            Some(subject),
        ) = (
            tokens.next(),
            tokens.next(),
            tokens.next(),
            tokens.next(),
            tokens.next(),
            tokens.next(),
        )
        else {
            return Err(GitOpsError::Parse(format!(
                "incomplete commit log record for {sha}"
            )));
        };
        let timestamp = timestamp_raw.trim().parse::<i64>().map_err(|_| {
            GitOpsError::Parse(format!(
                "invalid commit timestamp for {sha}: {timestamp_raw:?}"
            ))
        })?;
        entries.push(CommitLogEntry {
            sha: sha.to_string(),
            short_sha: short_sha.to_string(),
            subject: subject.to_string(),
            author: author.to_string(),
            author_email: author_email.to_string(),
            timestamp,
            date: date.to_string(),
        });
    }

    Ok(entries)
}

fn read_remote_names(repo_root: &Path) -> Result<Vec<String>, GitOpsError> {
    let raw = exec::run_git_text(repo_root, &["remote"])?;
    Ok(raw
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect())
}

fn commit_graph_entry_matches(entry: &CommitGraphEntry, needle_lower: &str) -> bool {
    entry.sha.to_ascii_lowercase().contains(needle_lower)
        || entry.short_sha.to_ascii_lowercase().contains(needle_lower)
        || entry.subject.to_ascii_lowercase().contains(needle_lower)
        || entry.author.to_ascii_lowercase().contains(needle_lower)
        || entry
            .author_email
            .to_ascii_lowercase()
            .contains(needle_lower)
}

fn parse_commit_graph_entries(
    raw: &[u8],
    remote_names: &[&str],
) -> Result<Vec<CommitGraphEntry>, GitOpsError> {
    let text = String::from_utf8_lossy(raw);
    let mut tokens = text.split('\0');
    let mut entries = Vec::new();

    while let Some(sha_raw) = tokens.next() {
        let sha = sha_raw.trim_start_matches(['\r', '\n']);
        if sha.is_empty() {
            break;
        }
        let (
            Some(short_sha),
            Some(parents_raw),
            Some(author),
            Some(author_email),
            Some(timestamp_raw),
            Some(date),
            Some(refs_raw),
            Some(subject),
        ) = (
            tokens.next(),
            tokens.next(),
            tokens.next(),
            tokens.next(),
            tokens.next(),
            tokens.next(),
            tokens.next(),
            tokens.next(),
        )
        else {
            return Err(GitOpsError::Parse(format!(
                "incomplete commit graph record for {sha}"
            )));
        };
        let timestamp = timestamp_raw.trim().parse::<i64>().map_err(|_| {
            GitOpsError::Parse(format!(
                "invalid commit timestamp for {sha}: {timestamp_raw:?}"
            ))
        })?;
        let parents = parents_raw.split_whitespace().map(str::to_string).collect();
        let refs = parse_ref_decorations_with_remotes(refs_raw, remote_names);
        entries.push(CommitGraphEntry {
            sha: sha.to_string(),
            short_sha: short_sha.to_string(),
            parents,
            subject: subject.to_string(),
            author: author.to_string(),
            author_email: author_email.to_string(),
            timestamp,
            date: date.to_string(),
            refs,
        });
    }

    Ok(entries)
}

struct CommitDetailMeta {
    sha: String,
    short_sha: String,
    parents: Vec<String>,
    subject: String,
    body: String,
    author: String,
    author_email: String,
    timestamp: i64,
    date: String,
    refs: Vec<CommitRefBadge>,
}

fn parse_commit_detail_meta(
    raw: &[u8],
    remote_names: &[&str],
) -> Result<CommitDetailMeta, GitOpsError> {
    let text = String::from_utf8_lossy(raw);
    let mut tokens = text.split('\0');
    let sha = tokens
        .next()
        .map(|s| s.trim_start_matches(['\r', '\n']))
        .filter(|s| !s.is_empty())
        .ok_or_else(|| GitOpsError::Parse("empty commit metadata output".to_string()))?;

    let (
        Some(short_sha),
        Some(parents_raw),
        Some(author),
        Some(author_email),
        Some(timestamp_raw),
        Some(date),
        Some(refs_raw),
        Some(subject),
        Some(body),
    ) = (
        tokens.next(),
        tokens.next(),
        tokens.next(),
        tokens.next(),
        tokens.next(),
        tokens.next(),
        tokens.next(),
        tokens.next(),
        tokens.next(),
    )
    else {
        return Err(GitOpsError::Parse(format!(
            "incomplete commit metadata record for {sha}"
        )));
    };

    let timestamp = timestamp_raw.trim().parse::<i64>().map_err(|_| {
        GitOpsError::Parse(format!(
            "invalid commit timestamp for {sha}: {timestamp_raw:?}"
        ))
    })?;
    let parents = parents_raw.split_whitespace().map(str::to_string).collect();
    let refs = parse_ref_decorations_with_remotes(refs_raw, remote_names);

    Ok(CommitDetailMeta {
        sha: sha.to_string(),
        short_sha: short_sha.to_string(),
        parents,
        subject: subject.to_string(),
        body: body.trim_end_matches(['\r', '\n']).to_string(),
        author: author.to_string(),
        author_email: author_email.to_string(),
        timestamp,
        date: date.to_string(),
        refs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gitdiff::parse::{DiffCommitRange, DiffFileStatus, GIT_EMPTY_TREE_HASH};
    use crate::gitops::exec;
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
                "agent-desk-gitops-commit-{prefix}-{}-{id}",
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

    fn git_ok(dir: &Path, args: &[&str]) -> String {
        git_ok_env(dir, args, &[])
    }

    fn git_ok_env(dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> String {
        let mut cmd = Command::new("git");
        cmd.arg("-c")
            .arg("user.name=Test User")
            .arg("-c")
            .arg("user.email=test@example.com")
            .arg("-c")
            .arg("commit.gpgsign=false")
            .arg("-c")
            .arg("core.quotepath=false")
            .arg("-c")
            .arg("protocol.file.allow=always")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null");
        for (key, value) in envs {
            cmd.env(key, value);
        }
        let output = cmd.output().expect("spawn test git command");
        assert!(
            output.status.success(),
            "git {:?} failed: stdout={} stderr={}",
            args,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout)
            .trim_end_matches(['\r', '\n'])
            .to_string()
    }

    fn configure_test_repo(dir: &Path) {
        git_ok(dir, &["config", "user.name", "Test User"]);
        git_ok(dir, &["config", "user.email", "test@example.com"]);
        git_ok(dir, &["config", "commit.gpgsign", "false"]);
        git_ok(dir, &["config", "core.quotepath", "false"]);
        git_ok(dir, &["config", "protocol.file.allow", "always"]);
    }

    fn init_repo(dir: &Path, branch: &str) {
        fs::create_dir_all(dir).expect("create repo dir");
        git_ok(dir, &["init", "-b", branch]);
        configure_test_repo(dir);
    }

    fn init_bare_remote(dir: &Path, branch: &str) {
        fs::create_dir_all(dir).expect("create bare remote dir");
        git_ok(dir, &["init", "--bare", "-b", branch]);
    }

    fn write_file(dir: &Path, rel: &str, contents: &[u8]) {
        let full = dir.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(full, contents).expect("write test file");
    }

    fn seed_remote(temp: &TempDir) -> (PathBuf, PathBuf) {
        let remote = temp.path().join("remote.git");
        init_bare_remote(&remote, "main");
        let seed = temp.path().join("seed");
        init_repo(&seed, "main");
        write_file(&seed, "README.md", b"seed\n");
        git_ok(&seed, &["add", "-A"]);
        git_ok(&seed, &["commit", "-m", "seed commit"]);
        let remote_str = remote.to_string_lossy().into_owned();
        git_ok(&seed, &["remote", "add", "origin", &remote_str]);
        git_ok(&seed, &["push", "-u", "origin", "main"]);
        (remote, seed)
    }

    fn clone_repo(remote: &Path, dest: &Path) {
        let parent = dest.parent().expect("clone parent");
        let remote_str = remote.to_string_lossy().into_owned();
        let dest_str = dest.to_string_lossy().into_owned();
        git_ok(parent, &["clone", &remote_str, &dest_str]);
        configure_test_repo(dest);
    }

    fn commit_file_with_date(
        dir: &Path,
        file_name: &str,
        contents: &str,
        message: &str,
        author: &str,
        email: &str,
        timestamp: i64,
    ) -> String {
        write_file(dir, file_name, contents.as_bytes());
        git_ok(dir, &["add", "--", file_name]);
        let name_cfg = format!("user.name={author}");
        let email_cfg = format!("user.email={email}");
        let date = format!("{timestamp} +0000");
        git_ok_env(
            dir,
            &[
                "-c",
                name_cfg.as_str(),
                "-c",
                email_cfg.as_str(),
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-m",
                message,
            ],
            &[
                ("GIT_AUTHOR_DATE", date.as_str()),
                ("GIT_COMMITTER_DATE", date.as_str()),
            ],
        );
        git_ok(dir, &["rev-parse", "HEAD"])
    }

    #[test]
    fn push_arguments_never_include_force_flags() {
        let args = build_push_args("origin", "HEAD:refs/heads/main");
        assert_eq!(args, ["push", "origin", "HEAD:refs/heads/main"]);
        assert!(FORBIDDEN_PUSH_FLAGS.contains(&"--force"));
        assert!(FORBIDDEN_PUSH_FLAGS.contains(&"--force-with-lease"));
        for flag in FORBIDDEN_PUSH_FLAGS {
            assert!(
                !args.contains(flag),
                "force flag {flag} must never be passed"
            );
        }
    }

    #[test]
    fn commit_staged_rejects_blank_messages_and_empty_index() {
        let temp = TempDir::new("commit-reject");
        let repo = temp.path().join("repo");
        init_repo(&repo, "main");
        write_file(&repo, "a.txt", b"hello\n");
        git_ok(&repo, &["add", "a.txt"]);

        for blank in ["", "   ", "\n\t  \n"] {
            let err = commit_staged(&repo, None, blank).expect_err("blank message rejected");
            assert!(
                matches!(err, GitOpsError::EmptyCommitMessage(_)),
                "unexpected error for {blank:?}: {err:?}"
            );
        }
        assert!(
            !exec::has_head(&repo).expect("check head"),
            "no commit created"
        );

        let initial = commit_staged(&repo, None, "initial").expect("initial commit");
        let head = git_ok(&repo, &["rev-parse", "HEAD"]);
        assert_eq!(initial.commit_hash, head);

        let err = commit_staged(&repo, None, "clean index").expect_err("clean index rejected");
        assert!(matches!(err, GitOpsError::NothingToCommit(_)), "{err:?}");
        assert_eq!(git_ok(&repo, &["rev-parse", "HEAD"]), head);

        write_file(&repo, "a.txt", b"modified\n");
        write_file(&repo, "untracked.txt", b"new\n");
        let err = commit_staged(&repo, None, "unstaged only").expect_err("unstaged rejected");
        assert!(matches!(err, GitOpsError::NothingToCommit(_)), "{err:?}");
        assert_eq!(git_ok(&repo, &["rev-parse", "HEAD"]), head);

        git_ok(&repo, &["add", "a.txt"]);
        let err = commit_staged(&repo, None, "  ").expect_err("blank with staged rejected");
        assert!(matches!(err, GitOpsError::EmptyCommitMessage(_)), "{err:?}");
        assert_eq!(git_ok(&repo, &["rev-parse", "HEAD"]), head);
    }

    #[test]
    fn commit_staged_commits_index_only_and_reports_branch_metadata() {
        let temp = TempDir::new("commit-meta");
        let repo = temp.path().join("repo");
        init_repo(&repo, "main");
        write_file(&repo, "a.txt", b"one\n");
        git_ok(&repo, &["add", "a.txt"]);
        write_file(&repo, "a.txt", b"one\nunstaged\n");
        write_file(&repo, "b.txt", b"untracked\n");

        let outcome =
            commit_staged(&repo, None, "  feat: initial commit  ").expect("commit staged");
        assert_eq!(outcome.commit_hash, git_ok(&repo, &["rev-parse", "HEAD"]));
        assert_eq!(
            outcome.short_hash,
            git_ok(&repo, &["rev-parse", "--short", "HEAD"])
        );
        assert_eq!(outcome.commit_hash.len(), 40);
        assert!(outcome.commit_hash.starts_with(&outcome.short_hash));
        assert_eq!(outcome.branch.as_deref(), Some("main"));
        assert!(outcome.is_protected_branch);
        assert_eq!(outcome.message, "feat: initial commit");

        let json = serde_json::to_value(&outcome).expect("serialize outcome");
        assert_eq!(json["commitHash"], outcome.commit_hash.as_str());
        assert_eq!(json["isProtectedBranch"], true);

        assert_eq!(git_ok(&repo, &["show", "HEAD:a.txt"]), "one");
        let status = git_ok(&repo, &["status", "--porcelain=v1"]);
        assert!(status.contains(" M a.txt"), "status: {status:?}");
        assert!(status.contains("?? b.txt"), "status: {status:?}");

        git_ok(&repo, &["checkout", "-b", "feature/git-ops"]);
        git_ok(&repo, &["add", "-A"]);
        let feature = commit_staged(&repo, None, "feat: feature work").expect("feature commit");
        assert_eq!(feature.branch.as_deref(), Some("feature/git-ops"));
        assert!(!feature.is_protected_branch);

        git_ok(&repo, &["checkout", "--detach", "HEAD"]);
        write_file(&repo, "c.txt", b"detached\n");
        git_ok(&repo, &["add", "c.txt"]);
        let detached = commit_staged(&repo, None, "detached commit").expect("detached commit");
        assert_eq!(detached.branch, None);
        assert!(!detached.is_protected_branch);
    }

    #[test]
    fn commit_staged_creates_root_commit_on_unborn_head() {
        let temp = TempDir::new("commit-root");
        let repo = temp.path().join("repo");
        init_repo(&repo, "main");
        write_file(&repo, "root.txt", b"root\n");
        git_ok(&repo, &["add", "root.txt"]);

        let outcome = commit_staged(&repo, None, "root commit").expect("root commit");
        assert_eq!(outcome.branch.as_deref(), Some("main"));
        assert!(outcome.is_protected_branch);
        assert_eq!(
            git_ok(&repo, &["rev-list", "--max-parents=0", "HEAD"]),
            outcome.commit_hash
        );
    }

    #[test]
    fn pull_fast_forwards_and_rejects_diverged_branch() {
        let temp = TempDir::new("pull");
        let (remote, _seed) = seed_remote(&temp);
        let work = temp.path().join("work");
        let other = temp.path().join("other");
        clone_repo(&remote, &work);
        clone_repo(&remote, &other);

        write_file(&other, "remote.txt", b"remote\n");
        git_ok(&other, &["add", "-A"]);
        git_ok(&other, &["commit", "-m", "remote change"]);
        git_ok(&other, &["push"]);
        let remote_head = git_ok(&other, &["rev-parse", "HEAD"]);

        let before = git_ok(&work, &["rev-parse", "HEAD"]);
        let pulled = pull(&work, None).expect("fast-forward pull");
        assert_eq!(pulled.branch, "main");
        assert_eq!(pulled.upstream, "origin/main");
        assert!(pulled.updated);
        assert_eq!(pulled.head_oid, remote_head);
        assert!(pulled.is_protected_branch);
        assert_ne!(pulled.head_oid, before);
        assert_eq!(git_ok(&work, &["rev-parse", "HEAD"]), remote_head);
        assert_eq!(
            fs::read(work.join("remote.txt")).expect("pulled file"),
            b"remote\n"
        );

        let up_to_date = pull(&work, None).expect("up-to-date pull");
        assert!(!up_to_date.updated);
        assert_eq!(up_to_date.head_oid, remote_head);

        write_file(&work, "local.txt", b"local\n");
        git_ok(&work, &["add", "-A"]);
        git_ok(&work, &["commit", "-m", "local work"]);
        let local_head = git_ok(&work, &["rev-parse", "HEAD"]);

        write_file(&other, "remote2.txt", b"remote2\n");
        git_ok(&other, &["add", "-A"]);
        git_ok(&other, &["commit", "-m", "remote work 2"]);
        git_ok(&other, &["push"]);
        let remote_head2 = git_ok(&other, &["rev-parse", "HEAD"]);

        let err = pull(&work, None).expect_err("diverged pull rejected");
        assert!(matches!(err, GitOpsError::NonFastForward(_)), "{err:?}");
        let message = err.to_string().to_ascii_lowercase();
        assert!(message.contains("fast-forward"), "message: {message}");
        assert_eq!(
            git_ok(&work, &["rev-parse", "HEAD"]),
            local_head,
            "pull must not merge or rebase"
        );
        assert_eq!(
            git_ok(&remote, &["rev-parse", "refs/heads/main"]),
            remote_head2
        );
        assert!(work.join("local.txt").exists());
    }

    #[test]
    fn pull_requires_branch_and_upstream() {
        let temp = TempDir::new("pull-preconditions");
        let repo = temp.path().join("repo");
        init_repo(&repo, "main");
        write_file(&repo, "a.txt", b"a\n");
        git_ok(&repo, &["add", "-A"]);
        git_ok(&repo, &["commit", "-m", "initial"]);

        let err = pull(&repo, None).expect_err("no upstream");
        assert!(matches!(err, GitOpsError::NoUpstream(_)), "{err:?}");

        git_ok(&repo, &["checkout", "--detach", "HEAD"]);
        let err = pull(&repo, None).expect_err("detached head");
        assert!(matches!(err, GitOpsError::CommandFailed(_)), "{err:?}");
        assert!(err.to_string().to_ascii_lowercase().contains("detached"));
    }

    #[test]
    fn push_fast_forwards_and_never_forces_diverged_remote() {
        let temp = TempDir::new("push");
        let (remote, _seed) = seed_remote(&temp);
        let work = temp.path().join("work");
        let other = temp.path().join("other");
        clone_repo(&remote, &work);
        clone_repo(&remote, &other);

        write_file(&work, "work.txt", b"work\n");
        git_ok(&work, &["add", "-A"]);
        git_ok(&work, &["commit", "-m", "local work"]);
        let work_head = git_ok(&work, &["rev-parse", "HEAD"]);

        write_file(&other, "other.txt", b"other\n");
        git_ok(&other, &["add", "-A"]);
        git_ok(&other, &["commit", "-m", "remote work"]);
        git_ok(&other, &["push"]);
        let other_head = git_ok(&other, &["rev-parse", "HEAD"]);

        let err = push(&work, None).expect_err("diverged push rejected");
        assert!(matches!(err, GitOpsError::NonFastForward(_)), "{err:?}");
        let message = err.to_string().to_ascii_lowercase();
        assert!(message.contains("non-fast-forward"), "message: {message}");
        assert!(message.contains("pull"), "message: {message}");
        assert_eq!(
            git_ok(&remote, &["rev-parse", "refs/heads/main"]),
            other_head,
            "remote must never be overwritten by a forced push"
        );
        assert_eq!(git_ok(&work, &["rev-parse", "HEAD"]), work_head);

        let fresh = temp.path().join("fresh");
        clone_repo(&remote, &fresh);
        write_file(&fresh, "fresh.txt", b"fresh\n");
        git_ok(&fresh, &["add", "-A"]);
        git_ok(&fresh, &["commit", "-m", "fast-forward push"]);
        let fresh_head = git_ok(&fresh, &["rev-parse", "HEAD"]);

        let pushed = push(&fresh, None).expect("fast-forward push");
        assert_eq!(pushed.branch, "main");
        assert_eq!(pushed.remote, "origin");
        assert_eq!(pushed.upstream_ref, "refs/heads/main");
        assert_eq!(pushed.head_oid, fresh_head);
        assert!(pushed.is_protected_branch);
        assert_eq!(
            git_ok(&remote, &["rev-parse", "refs/heads/main"]),
            fresh_head
        );

        git_ok(&fresh, &["checkout", "-b", "feature/x"]);
        write_file(&fresh, "feature.txt", b"feature\n");
        git_ok(&fresh, &["add", "-A"]);
        git_ok(&fresh, &["commit", "-m", "feature push"]);
        let feature_head = git_ok(&fresh, &["rev-parse", "HEAD"]);

        let err = push(&fresh, None).expect_err("missing upstream");
        assert!(matches!(err, GitOpsError::NoUpstream(_)), "{err:?}");

        git_ok(&fresh, &["config", "branch.feature/x.remote", "origin"]);
        git_ok(
            &fresh,
            &["config", "branch.feature/x.merge", "refs/heads/feature/x"],
        );
        let pushed_feature = push(&fresh, None).expect("feature push");
        assert_eq!(pushed_feature.branch, "feature/x");
        assert!(!pushed_feature.is_protected_branch);
        assert_eq!(pushed_feature.head_oid, feature_head);
        assert_eq!(
            git_ok(&remote, &["rev-parse", "refs/heads/feature/x"]),
            feature_head
        );
    }

    #[test]
    fn commit_and_push_commits_then_pushes_fast_forward() {
        let temp = TempDir::new("commit-push-ok");
        let (remote, _seed) = seed_remote(&temp);
        let work = temp.path().join("work");
        clone_repo(&remote, &work);
        write_file(&work, "feature.txt", b"feature\n");
        git_ok(&work, &["add", "-A"]);

        let outcome = commit_and_push(&work, None, "feat: add feature").expect("commit and push");
        assert_eq!(
            outcome.commit.commit_hash,
            git_ok(&work, &["rev-parse", "HEAD"])
        );
        assert_eq!(outcome.commit.branch.as_deref(), Some("main"));
        assert!(outcome.commit.is_protected_branch);
        assert_eq!(outcome.push.head_oid, outcome.commit.commit_hash);
        assert_eq!(outcome.push.remote, "origin");
        assert!(outcome.push.is_protected_branch);
        assert_eq!(
            git_ok(&remote, &["rev-parse", "refs/heads/main"]),
            outcome.commit.commit_hash
        );
        assert_eq!(
            git_ok(&remote, &["log", "-1", "--format=%s", "refs/heads/main"]),
            "feat: add feature"
        );
    }

    #[test]
    fn commit_and_push_rejects_when_diverged_without_force_pushing() {
        let temp = TempDir::new("commit-push-diverge");
        let (remote, _seed) = seed_remote(&temp);
        let work = temp.path().join("work");
        let other = temp.path().join("other");
        clone_repo(&remote, &work);
        clone_repo(&remote, &other);

        write_file(&other, "other.txt", b"other\n");
        git_ok(&other, &["add", "-A"]);
        git_ok(&other, &["commit", "-m", "remote work"]);
        git_ok(&other, &["push"]);
        let remote_head = git_ok(&other, &["rev-parse", "HEAD"]);

        write_file(&work, "work.txt", b"work\n");
        git_ok(&work, &["add", "-A"]);
        let head_before = git_ok(&work, &["rev-parse", "HEAD"]);

        let err = commit_and_push(&work, None, "local work commit").expect_err("diverged");
        assert!(matches!(err, GitOpsError::NonFastForward(_)), "{err:?}");
        let message = err.to_string();
        assert!(
            message.to_ascii_lowercase().contains("non-fast-forward"),
            "message: {message}"
        );
        assert!(message.contains("local commit"), "message: {message}");

        let local_head = git_ok(&work, &["rev-parse", "HEAD"]);
        assert_ne!(local_head, head_before, "commit is kept locally");
        assert_eq!(
            git_ok(&work, &["log", "-1", "--format=%s"]),
            "local work commit"
        );
        assert!(
            message.contains(&git_ok(&work, &["rev-parse", "--short", "HEAD"])),
            "error should include local commit hash: {message}"
        );
        assert_eq!(
            git_ok(&remote, &["rev-parse", "refs/heads/main"]),
            remote_head,
            "remote must stay untouched"
        );
    }

    #[test]
    fn commit_and_push_rejects_blank_or_empty_index_without_committing() {
        let temp = TempDir::new("commit-push-reject");
        let repo = temp.path().join("repo");
        init_repo(&repo, "main");
        write_file(&repo, "a.txt", b"a\n");
        git_ok(&repo, &["add", "-A"]);
        git_ok(&repo, &["commit", "-m", "initial"]);
        let head = git_ok(&repo, &["rev-parse", "HEAD"]);

        let err = commit_and_push(&repo, None, "nothing staged").expect_err("empty index");
        assert!(matches!(err, GitOpsError::NothingToCommit(_)), "{err:?}");
        assert_eq!(git_ok(&repo, &["rev-parse", "HEAD"]), head);

        write_file(&repo, "a.txt", b"changed\n");
        git_ok(&repo, &["add", "a.txt"]);
        let err = commit_and_push(&repo, None, "  ").expect_err("blank message");
        assert!(matches!(err, GitOpsError::EmptyCommitMessage(_)), "{err:?}");
        assert_eq!(git_ok(&repo, &["rev-parse", "HEAD"]), head);
    }

    #[test]
    fn list_commits_returns_recent_commits_including_root_and_respects_limit() {
        let temp = TempDir::new("log");
        let repo = temp.path().join("repo");
        init_repo(&repo, "main");
        let base = 1_700_000_000i64;
        let root = commit_file_with_date(
            &repo,
            "f1.txt",
            "1\n",
            "first root",
            "Alice",
            "alice@example.com",
            base,
        );
        let second = commit_file_with_date(
            &repo,
            "f2.txt",
            "2\n",
            "second change",
            "Bob",
            "bob@example.com",
            base + 60,
        );
        let third = commit_file_with_date(
            &repo,
            "f3.txt",
            "3\n",
            "third | unicode ✓",
            "Test User",
            "test@example.com",
            base + 120,
        );

        let all = list_commits(&repo, None, 20).expect("list all commits");
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].sha, third);
        assert_eq!(
            all[0].short_sha,
            git_ok(&repo, &["rev-parse", "--short", "HEAD"])
        );
        assert_eq!(all[0].subject, "third | unicode ✓");
        assert_eq!(all[0].author, "Test User");
        assert_eq!(all[0].author_email, "test@example.com");
        assert_eq!(all[0].timestamp, base + 120);
        assert!(
            all[0].date.starts_with("2023-11-14T22:15:20"),
            "date: {}",
            all[0].date
        );
        assert_eq!(all[1].sha, second);
        assert_eq!(all[1].subject, "second change");
        assert_eq!(all[1].author, "Bob");
        assert_eq!(all[1].author_email, "bob@example.com");
        assert_eq!(all[1].timestamp, base + 60);
        assert_eq!(all[2].sha, root);
        assert_eq!(all[2].subject, "first root");
        assert_eq!(
            all.iter().filter(|entry| entry.sha == root).count(),
            1,
            "root commit must be included"
        );

        let two = list_commits(&repo, None, 2).expect("limit two");
        assert_eq!(two.len(), 2);
        assert_eq!(two[0].sha, third);
        assert_eq!(two[1].sha, second);

        let three = list_commits(&repo, None, 3).expect("limit three includes root");
        assert_eq!(three.len(), 3);
        assert_eq!(three[2].sha, root);

        assert!(list_commits(&repo, None, 0).expect("zero limit").is_empty());

        let unborn = temp.path().join("unborn");
        init_repo(&unborn, "main");
        assert!(
            list_commits(&unborn, None, 20)
                .expect("unborn repo has no commits")
                .is_empty()
        );

        let plain = temp.path().join("plain");
        fs::create_dir_all(&plain).expect("create plain dir");
        let err = list_commits(&plain, None, 20).expect_err("non-git rejected");
        assert!(matches!(err, GitOpsError::NotGitRepo(_)), "{err:?}");
    }

    #[test]
    fn amend_commit_rejects_unborn_head_and_blank_messages() {
        let temp = TempDir::new("amend-reject");
        let repo = temp.path().join("repo");
        init_repo(&repo, "main");
        write_file(&repo, "a.txt", b"a\n");
        git_ok(&repo, &["add", "a.txt"]);

        let err = amend_commit(&repo, None, "cannot amend unborn").expect_err("unborn head");
        assert!(matches!(err, GitOpsError::CommandFailed(_)), "{err:?}");
        let message = err.to_string().to_ascii_lowercase();
        assert!(message.contains("no commits"), "message: {message}");
        assert!(
            !exec::has_head(&repo).expect("check head"),
            "no commit created"
        );

        let initial = commit_staged(&repo, None, "initial").expect("initial commit");
        let head_before = initial.commit_hash;
        for blank in ["", "   ", "\n\t  \n"] {
            let err = amend_commit(&repo, None, blank).expect_err("blank message rejected");
            assert!(
                matches!(err, GitOpsError::EmptyCommitMessage(_)),
                "unexpected error for {blank:?}: {err:?}"
            );
        }
        assert_eq!(git_ok(&repo, &["rev-parse", "HEAD"]), head_before);
    }

    #[test]
    fn amend_commit_rewrites_head_and_reports_branch_metadata() {
        let temp = TempDir::new("amend-normal");
        let repo = temp.path().join("repo");
        init_repo(&repo, "main");
        let base = 1_700_000_000i64;
        let initial = commit_file_with_date(
            &repo,
            "first.txt",
            "first\n",
            "initial commit",
            "Test User",
            "test@example.com",
            base,
        );
        let second = commit_file_with_date(
            &repo,
            "second.txt",
            "second\n",
            "second commit",
            "Test User",
            "test@example.com",
            base + 60,
        );

        write_file(&repo, "amended.txt", b"amended\n");
        git_ok(&repo, &["add", "amended.txt"]);
        let outcome = amend_commit(&repo, None, "  feat: amended second  ").expect("amend commit");

        let new_head = git_ok(&repo, &["rev-parse", "HEAD"]);
        assert_ne!(new_head, second);
        assert_eq!(outcome.commit_hash, new_head);
        assert_eq!(
            outcome.short_hash,
            git_ok(&repo, &["rev-parse", "--short", "HEAD"])
        );
        assert_eq!(outcome.branch.as_deref(), Some("main"));
        assert!(outcome.is_protected_branch);
        assert_eq!(outcome.message, "feat: amended second");
        assert_eq!(outcome.previous_head_oid, second);
        assert!(!outcome.was_pushed);
        assert!(!outcome.previous_head_pushed);
        assert_eq!(
            git_ok(&repo, &["log", "-1", "--format=%s"]),
            "feat: amended second"
        );
        assert_eq!(git_ok(&repo, &["rev-parse", "HEAD^"]), initial);
        assert_eq!(git_ok(&repo, &["show", "HEAD:amended.txt"]), "amended");

        git_ok(&repo, &["checkout", "-b", "feature/amend"]);
        let feature = amend_commit(&repo, None, "feat: amend on branch").expect("feature amend");
        assert_eq!(feature.branch.as_deref(), Some("feature/amend"));
        assert!(!feature.is_protected_branch);
        assert!(!feature.was_pushed);
    }

    #[test]
    fn amend_commit_reports_when_previous_head_was_already_pushed() {
        let temp = TempDir::new("amend-pushed");
        let (remote, _seed) = seed_remote(&temp);
        let work = temp.path().join("work");
        clone_repo(&remote, &work);

        let old_head = git_ok(&work, &["rev-parse", "HEAD"]);
        write_file(&work, "amend.txt", b"amend\n");
        git_ok(&work, &["add", "amend.txt"]);
        let outcome = amend_commit(&work, None, "amend pushed commit").expect("amend pushed");

        assert!(outcome.was_pushed);
        assert!(outcome.previous_head_pushed);
        assert!(outcome.is_protected_branch);
        assert_eq!(outcome.previous_head_oid, old_head);
        assert_ne!(outcome.commit_hash, old_head);
        assert_eq!(
            git_ok(&remote, &["rev-parse", "refs/heads/main"]),
            old_head,
            "amend must stay local"
        );

        // Rewritten history diverges from upstream; safe push must reject it without forcing.
        let err = push(&work, None).expect_err("amended pushed commit cannot fast-forward");
        assert!(matches!(err, GitOpsError::NonFastForward(_)), "{err:?}");
        assert_eq!(git_ok(&remote, &["rev-parse", "refs/heads/main"]), old_head);

        // A subsequent local commit is not on upstream, so amending it reports false.
        write_file(&work, "local.txt", b"local\n");
        git_ok(&work, &["add", "local.txt"]);
        commit_staged(&work, None, "local commit").expect("local commit");
        write_file(&work, "local2.txt", b"local2\n");
        git_ok(&work, &["add", "local2.txt"]);
        let local_amend = amend_commit(&work, None, "local amended").expect("amend local commit");
        assert!(!local_amend.was_pushed);
        assert!(!local_amend.previous_head_pushed);
    }

    #[test]
    fn fetch_prunes_remote_refs_and_returns_updated_ahead_behind_status() {
        let temp = TempDir::new("fetch");
        let (remote, _seed) = seed_remote(&temp);
        let work = temp.path().join("work");
        let other = temp.path().join("other");
        clone_repo(&remote, &work);
        clone_repo(&remote, &other);

        git_ok(&other, &["checkout", "-b", "feature/old"]);
        write_file(&other, "old.txt", b"old\n");
        git_ok(&other, &["add", "-A"]);
        git_ok(&other, &["commit", "-m", "old feature"]);
        git_ok(&other, &["push", "-u", "origin", "feature/old"]);

        let fetched = fetch(&work, None).expect("fetch remote branch");
        assert!(fetched.updated);
        assert_eq!(fetched.branch.as_deref(), Some("main"));
        assert_eq!(fetched.upstream.as_deref(), Some("origin/main"));
        assert!(fetched.is_protected_branch);
        assert_eq!(fetched.ahead_behind, crate::gitops::AheadBehind::default());
        assert!(
            git_ok(&work, &["branch", "-r"]).contains("origin/feature/old"),
            "remote branch should be fetched"
        );

        git_ok(&other, &["push", "origin", "--delete", "feature/old"]);
        let pruned = fetch(&work, None).expect("fetch prune");
        assert!(pruned.updated);
        assert!(
            !git_ok(&work, &["branch", "-r"]).contains("origin/feature/old"),
            "deleted remote branch should be pruned"
        );

        git_ok(&other, &["checkout", "main"]);
        write_file(&other, "remote.txt", b"remote\n");
        git_ok(&other, &["add", "-A"]);
        git_ok(&other, &["commit", "-m", "remote change"]);
        git_ok(&other, &["push"]);

        let updated = fetch(&work, None).expect("fetch remote commit");
        assert!(updated.updated);
        assert_eq!(
            updated.ahead_behind,
            crate::gitops::AheadBehind {
                ahead: 0,
                behind: 1
            }
        );

        let up_to_date = fetch(&work, None).expect("no-op fetch");
        assert!(!up_to_date.updated);
        assert_eq!(
            up_to_date.ahead_behind,
            crate::gitops::AheadBehind {
                ahead: 0,
                behind: 1
            }
        );
    }

    #[test]
    fn fetch_handles_repository_without_remotes_gracefully() {
        let temp = TempDir::new("fetch-no-remotes");
        let repo = temp.path().join("repo");
        init_repo(&repo, "main");
        write_file(&repo, "a.txt", b"a\n");
        git_ok(&repo, &["add", "a.txt"]);
        commit_staged(&repo, None, "initial").expect("initial commit");

        let outcome = fetch(&repo, None).expect("fetch without remotes");
        assert!(!outcome.updated);
        assert_eq!(outcome.branch.as_deref(), Some("main"));
        assert_eq!(outcome.upstream, None);
        assert!(outcome.is_protected_branch);
        assert_eq!(outcome.ahead_behind, crate::gitops::AheadBehind::default());

        let plain = temp.path().join("plain");
        fs::create_dir_all(&plain).expect("create plain dir");
        let err = fetch(&plain, None).expect_err("non-git rejected");
        assert!(matches!(err, GitOpsError::NotGitRepo(_)), "{err:?}");
    }

    #[test]
    fn commit_diff_range_isolates_single_commit_including_root() {
        let temp = TempDir::new("range");
        let repo = temp.path().join("repo");
        init_repo(&repo, "main");
        let base = 1_700_000_000i64;
        let root = commit_file_with_date(
            &repo,
            "root.txt",
            "root\n",
            "root commit",
            "Test User",
            "test@example.com",
            base,
        );
        let second = commit_file_with_date(
            &repo,
            "second.txt",
            "second\n",
            "second commit",
            "Test User",
            "test@example.com",
            base + 60,
        );
        let third = commit_file_with_date(
            &repo,
            "third.txt",
            "line1\nline2\n",
            "third commit",
            "Test User",
            "test@example.com",
            base + 120,
        );

        let range = commit_diff_range(&repo, None, "HEAD").expect("HEAD range");
        assert_eq!(
            range,
            DiffCommitRange {
                base_ref: second.clone(),
                end_ref: third.clone(),
            }
        );
        let by_short =
            commit_diff_range(&repo, None, &third[..7]).expect("short sha resolves to commit");
        assert_eq!(by_short, range);

        let root_range = commit_diff_range(&repo, None, &root).expect("root range");
        assert_eq!(
            root_range,
            DiffCommitRange {
                base_ref: GIT_EMPTY_TREE_HASH.to_string(),
                end_ref: root.clone(),
            }
        );

        let file_diff = crate::gitdiff::repo::compute_workspace_file_diff(
            &repo,
            None,
            "third.txt",
            None,
            Some(&range),
        )
        .expect("diff viewer inspects single commit");
        assert_eq!(file_diff.path, "third.txt");
        assert_eq!(file_diff.status, DiffFileStatus::Added);
        assert_eq!(file_diff.additions, 2);
        assert!(!file_diff.hunks.is_empty());

        for bad in [
            "nope-does-not-exist",
            "--upload-pack=evil",
            "HEAD extra",
            "",
        ] {
            let err = commit_diff_range(&repo, None, bad).expect_err("invalid ref rejected");
            assert!(
                matches!(err, GitOpsError::InvalidRef(_)),
                "bad ref {bad:?} produced {err:?}"
            );
        }
    }

    #[test]
    fn list_commit_graph_handles_empty_repo_and_non_git() {
        let temp = TempDir::new("graph-empty");
        let unborn = temp.path().join("unborn");
        init_repo(&unborn, "main");
        let rows = list_commit_graph(&unborn, None, &CommitGraphQuery::default())
            .expect("unborn repo returns empty graph");
        assert!(rows.is_empty());

        let plain = temp.path().join("plain");
        fs::create_dir_all(&plain).expect("create plain dir");
        let err = list_commit_graph(&plain, None, &CommitGraphQuery::default())
            .expect_err("non-git rejected");
        assert!(matches!(err, GitOpsError::NotGitRepo(_)), "{err:?}");
    }

    #[test]
    fn list_commit_graph_parses_parents_badges_pagination_and_filters() {
        let temp = TempDir::new("graph-full");
        let repo = temp.path().join("repo");
        init_repo(&repo, "main");
        let base = 1_700_000_000i64;

        let root = commit_file_with_date(
            &repo,
            "root.txt",
            "root\n",
            "chore: initial root",
            "Alice",
            "alice@example.com",
            base,
        );
        git_ok(&repo, &["tag", "v0.1.0"]);

        git_ok(&repo, &["checkout", "-b", "feature/graph"]);
        let feat = commit_file_with_date(
            &repo,
            "feat.txt",
            "feat\n",
            "feat: add graph layout",
            "Bob",
            "bob@example.com",
            base + 60,
        );

        git_ok(&repo, &["checkout", "main"]);
        let main_c2 = commit_file_with_date(
            &repo,
            "main.txt",
            "main\n",
            "fix: stabilize main",
            "Carol",
            "carol@example.com",
            base + 120,
        );

        let merge_date = format!("{} +0000", base + 180);
        git_ok_env(
            &repo,
            &[
                "merge",
                "--no-ff",
                "-m",
                "merge: feature/graph into main",
                "feature/graph",
            ],
            &[
                ("GIT_AUTHOR_DATE", merge_date.as_str()),
                ("GIT_COMMITTER_DATE", merge_date.as_str()),
            ],
        );
        let merge_sha = git_ok(&repo, &["rev-parse", "HEAD"]);

        let rows = list_commit_graph(&repo, None, &CommitGraphQuery::default())
            .expect("list full commit graph");
        assert_eq!(rows.len(), 4);

        let merge_row = &rows[0];
        assert_eq!(merge_row.entry.sha, merge_sha);
        assert_eq!(merge_row.entry.parents, vec![main_c2.clone(), feat.clone()]);
        assert_eq!(merge_row.entry.subject, "merge: feature/graph into main");
        assert!(merge_row.entry.refs.iter().any(|r| {
            r.kind == crate::gitops::CommitRefKind::LocalBranch && r.label == "main" && r.is_current
        }));
        assert!(merge_row.edges.iter().any(|e| e.is_merge));

        let feat_row = rows
            .iter()
            .find(|r| r.entry.sha == feat)
            .expect("feature commit present");
        assert_eq!(feat_row.entry.parents, vec![root.clone()]);
        assert!(feat_row.entry.refs.iter().any(|r| {
            r.kind == crate::gitops::CommitRefKind::LocalBranch && r.label == "feature/graph"
        }));

        let root_row = rows
            .iter()
            .find(|r| r.entry.sha == root)
            .expect("root commit present");
        assert!(root_row.entry.parents.is_empty());
        assert!(
            root_row
                .entry
                .refs
                .iter()
                .any(|r| { r.kind == crate::gitops::CommitRefKind::Tag && r.label == "v0.1.0" })
        );

        // Pagination (limit / skip)
        let page1 = list_commit_graph(
            &repo,
            None,
            &CommitGraphQuery {
                limit: Some(2),
                skip: 0,
                ..CommitGraphQuery::default()
            },
        )
        .expect("page 1");
        assert_eq!(page1.len(), 2);
        assert_eq!(page1[0].entry.sha, merge_sha);

        let page2 = list_commit_graph(
            &repo,
            None,
            &CommitGraphQuery {
                limit: Some(2),
                skip: 2,
                ..CommitGraphQuery::default()
            },
        )
        .expect("page 2");
        assert_eq!(page2.len(), 2);
        assert_ne!(page2[0].entry.sha, page1[0].entry.sha);
        assert_ne!(page2[0].entry.sha, page1[1].entry.sha);

        // Ref filter
        let branch_only = list_commit_graph(
            &repo,
            None,
            &CommitGraphQuery {
                ref_filter: Some("feature/graph".to_string()),
                ..CommitGraphQuery::default()
            },
        )
        .expect("ref filter");
        let branch_shas: Vec<&str> = branch_only.iter().map(|r| r.entry.sha.as_str()).collect();
        assert_eq!(branch_shas, vec![feat.as_str(), root.as_str()]);

        // Search filter (case-insensitive substring across subject/author)
        let by_subject = list_commit_graph(
            &repo,
            None,
            &CommitGraphQuery {
                search: Some("GRAPH LAYOUT".to_string()),
                ..CommitGraphQuery::default()
            },
        )
        .expect("search subject");
        assert_eq!(by_subject.len(), 1);
        assert_eq!(by_subject[0].entry.sha, feat);

        let by_author = list_commit_graph(
            &repo,
            None,
            &CommitGraphQuery {
                search: Some("carol".to_string()),
                ..CommitGraphQuery::default()
            },
        )
        .expect("search author");
        assert_eq!(by_author.len(), 1);
        assert_eq!(by_author[0].entry.sha, main_c2);
    }

    #[test]
    fn list_commit_graph_classifies_custom_remote_branches() {
        let temp = TempDir::new("graph-remote");
        let (remote, _seed) = seed_remote(&temp);
        let work = temp.path().join("work");
        clone_repo(&remote, &work);

        let rows = list_commit_graph(&work, None, &CommitGraphQuery::default())
            .expect("list graph with remote");
        assert_eq!(rows.len(), 1);
        assert!(rows[0].entry.refs.iter().any(|r| {
            r.kind == crate::gitops::CommitRefKind::LocalBranch && r.label == "main" && r.is_current
        }));
        assert!(rows[0].entry.refs.iter().any(|r| {
            r.kind == crate::gitops::CommitRefKind::RemoteBranch && r.label == "origin/main"
        }));

        // Rename origin to a custom remote name and verify classification still marks it remote.
        git_ok(&work, &["remote", "rename", "origin", "corp"]);
        let rows_custom = list_commit_graph(&work, None, &CommitGraphQuery::default())
            .expect("list graph with custom remote");
        assert!(rows_custom[0].entry.refs.iter().any(|r| {
            r.kind == crate::gitops::CommitRefKind::RemoteBranch && r.label == "corp/main"
        }));
    }

    #[test]
    fn read_commit_diff_handles_root_normal_and_merge_commits() {
        let temp = TempDir::new("commit-diff");
        let repo = temp.path().join("repo");
        init_repo(&repo, "main");
        let base = 1_700_000_000i64;

        let root = commit_file_with_date(
            &repo,
            "root.txt",
            "alpha\nbeta\n",
            "initial root",
            "Alice",
            "alice@example.com",
            base,
        );
        let second = commit_file_with_date(
            &repo,
            "root.txt",
            "alpha\ngamma\n",
            "update root file",
            "Bob",
            "bob@example.com",
            base + 60,
        );

        git_ok(&repo, &["checkout", "-b", "topic"]);
        let topic = commit_file_with_date(
            &repo,
            "topic.txt",
            "topic line\n",
            "add topic file",
            "Carol",
            "carol@example.com",
            base + 120,
        );

        git_ok(&repo, &["checkout", "main"]);
        let main_next = commit_file_with_date(
            &repo,
            "main.txt",
            "main line\n",
            "add main file",
            "Dave",
            "dave@example.com",
            base + 180,
        );

        git_ok(
            &repo,
            &["merge", "--no-ff", "-m", "merge topic into main", "topic"],
        );
        let merge = git_ok(&repo, &["rev-parse", "HEAD"]);

        // Root commit diffs against GIT_EMPTY_TREE_HASH.
        let root_diff = read_commit_diff(&repo, None, &root).expect("root commit diff");
        assert!(root_diff.is_root);
        assert!(!root_diff.is_merge);
        assert!(root_diff.parents.is_empty());
        assert_eq!(root_diff.base_ref, GIT_EMPTY_TREE_HASH);
        assert_eq!(root_diff.total_files, 1);
        assert_eq!(root_diff.total_additions, 2);
        assert_eq!(root_diff.total_deletions, 0);
        assert_eq!(root_diff.files[0].path, "root.txt");
        assert_eq!(root_diff.files[0].status, DiffFileStatus::Added);
        assert!(root_diff.diff.contains("+alpha"));

        // Normal commit diffs against its single parent.
        let normal_diff = read_commit_diff(&repo, None, &second).expect("normal commit diff");
        assert!(!normal_diff.is_root);
        assert!(!normal_diff.is_merge);
        assert_eq!(normal_diff.parents, vec![root]);
        assert_eq!(normal_diff.base_ref, normal_diff.parents[0]);
        assert_eq!(normal_diff.total_files, 1);
        assert_eq!(normal_diff.total_additions, 1);
        assert_eq!(normal_diff.total_deletions, 1);
        assert_eq!(normal_diff.files[0].status, DiffFileStatus::Modified);
        assert!(normal_diff.diff.contains("-beta"));
        assert!(normal_diff.diff.contains("+gamma"));

        // Merge commit diffs against its first parent (main_next), showing topic.txt added.
        let merge_diff = read_commit_diff(&repo, None, &merge).expect("merge commit diff");
        assert!(!merge_diff.is_root);
        assert!(merge_diff.is_merge);
        assert_eq!(merge_diff.parents, vec![main_next.clone(), topic]);
        assert_eq!(merge_diff.base_ref, main_next);
        assert_eq!(merge_diff.total_files, 1);
        assert_eq!(merge_diff.files[0].path, "topic.txt");
        assert_eq!(merge_diff.files[0].status, DiffFileStatus::Added);
        assert!(merge_diff.diff.contains("+topic line"));

        // Invalid ref rejected.
        for bad in ["unknown-sha", "--upload-pack=evil", ""] {
            let err = read_commit_diff(&repo, None, bad).expect_err("invalid ref rejected");
            assert!(
                matches!(err, GitOpsError::InvalidRef(_)),
                "bad ref {bad:?} produced {err:?}"
            );
        }
    }
}
