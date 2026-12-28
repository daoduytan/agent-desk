use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use url::Url;

use crate::gitdiff::{DiffFileSummary, SessionFileDiff};
use crate::models::{
    deserialize_null_default, deserialize_opt_timestamp_ms, deserialize_timestamp_ms,
};

/// Supported remote Git forge hosting providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GitProvider {
    #[default]
    Github,
    Gitlab,
}

impl GitProvider {
    /// Returns the wire-format lowercase identifier (`"github"` or `"gitlab"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Github => "github",
            Self::Gitlab => "gitlab",
        }
    }

    /// Parses a provider identifier case-insensitively.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "github" => Some(Self::Github),
            "gitlab" => Some(Self::Gitlab),
            _ => None,
        }
    }

    /// Human-readable brand label.
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Github => "GitHub",
            Self::Gitlab => "GitLab",
        }
    }
}

/// Client-safe metadata for a connected Git account (never includes the PAT).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitAccountPublic {
    pub id: String,
    pub provider: GitProvider,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub label: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub base_url: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub web_url: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub username: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub avatar_url: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub last_error: String,
    #[serde(default, deserialize_with = "deserialize_timestamp_ms")]
    pub created_at: i64,
}

/// Persisted Git account record in SQLite holding the Personal Access Token (PAT)
/// strictly for backend API calls.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitAccountRecord {
    pub id: String,
    pub provider: GitProvider,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub label: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub base_url: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub web_url: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub username: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub avatar_url: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub token: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub last_error: String,
    #[serde(default, deserialize_with = "deserialize_timestamp_ms")]
    pub created_at: i64,
}

impl GitAccountRecord {
    /// Returns the client-safe view of this account without its PAT token.
    pub fn to_public(&self) -> GitAccountPublic {
        GitAccountPublic {
            id: self.id.clone(),
            provider: self.provider,
            label: self.label.clone(),
            base_url: self.base_url.clone(),
            web_url: self.web_url.clone(),
            username: self.username.clone(),
            avatar_url: self.avatar_url.clone(),
            last_error: self.last_error.clone(),
            created_at: self.created_at,
        }
    }
}

/// Remote repository tracked for open PRs/MRs.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WatchedRepo {
    pub id: String,
    pub account_id: String,
    pub provider: GitProvider,
    pub full_name: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub default_branch: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub web_url: String,
    #[serde(default)]
    pub notify_new_pr: bool,
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub open_pr_count: usize,
    #[serde(default, deserialize_with = "deserialize_timestamp_ms")]
    pub created_at: i64,
}

/// Per-PR notification tracking entry persisted in `git_pr_seen`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeenPRState {
    #[serde(default)]
    pub notified_ready: bool,
    #[serde(default)]
    pub last_draft: bool,
    #[serde(default, deserialize_with = "deserialize_timestamp_ms")]
    pub seen_at: i64,
}

/// Remote repository candidate returned when searching a connected account.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteRepoCandidate {
    pub full_name: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub default_branch: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub web_url: String,
    #[serde(default)]
    pub private: bool,
    #[serde(default)]
    pub already_watched: bool,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub local_project_name: String,
}

/// Aggregated CI / pipeline stage status shown on PR/MR cards and detail views.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestStage {
    pub stage: String,
    pub status: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub raw_status: String,
}

/// Lightweight PR/MR summary returned by list queries and embedded inside detail views.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestSummary {
    pub id: String,
    pub watched_repo_id: String,
    pub account_id: String,
    pub provider: GitProvider,
    pub repo_full_name: String,
    pub number: i64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub title: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub state: String,
    #[serde(default)]
    pub draft: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub author: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub author_avatar: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub source_branch: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub target_branch: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub head_sha: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub merge_commit_sha: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub ci_status: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub pipeline_status: String,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub pipeline_stages: Vec<PullRequestStage>,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub mergeable: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub web_url: String,
    #[serde(default, deserialize_with = "deserialize_timestamp_ms")]
    pub created_at: i64,
    #[serde(default, deserialize_with = "deserialize_timestamp_ms")]
    pub updated_at: i64,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_timestamp_ms"
    )]
    pub merged_at: Option<i64>,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub cherry_pick_of_number: i64,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub cherry_picks: Vec<PullRequestSummary>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_context_parent: bool,
}

/// Persisted parent-child cherry-pick link stored in `git_pr_links`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PRCherryPickLink {
    pub parent_number: i64,
    pub child_number: i64,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub target_branch: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub commit_sha: String,
    #[serde(default, deserialize_with = "deserialize_timestamp_ms")]
    pub created_at: i64,
}

/// Commit item inside a PR/MR detail response.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestCommit {
    pub sha: String,
    pub short_sha: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub message: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub author_name: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub author_username: String,
    #[serde(default, deserialize_with = "deserialize_timestamp_ms")]
    pub created_at: i64,
}

/// Discussion comment or review entry inside a PR/MR detail response.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestComment {
    pub id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub author: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub author_avatar: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub body: String,
    /// `"comment"` | `"approved"` | `"changes_requested"`
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub kind: String,
    #[serde(default, deserialize_with = "deserialize_timestamp_ms")]
    pub created_at: i64,
}

/// Individual CI check / pipeline job item inside a PR/MR detail response.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestCheck {
    pub name: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub stage: String,
    /// `"success"` | `"pending"` | `"failed"` | `"neutral"`
    pub status: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub raw_status: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub web_url: String,
}

/// Full on-demand PR/MR detail payload (flattens `PullRequestSummary` at the top level).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestDetail {
    #[serde(flatten)]
    pub summary: PullRequestSummary,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub body: String,
    #[serde(default)]
    pub approved_count: usize,
    #[serde(default)]
    pub approved_by_me: bool,
    #[serde(default)]
    pub comments_count: usize,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub commits: Vec<PullRequestCommit>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub comments: Vec<PullRequestComment>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub checks: Vec<PullRequestCheck>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub files: Vec<DiffFileSummary>,
    #[serde(default)]
    pub diff_truncated: bool,
    #[serde(default)]
    pub total_files: usize,
    #[serde(default)]
    pub total_additions: usize,
    #[serde(default)]
    pub total_deletions: usize,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub allowed_merge_methods: Vec<String>,
    #[serde(default)]
    pub can_delete_source_branch: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_pr: Option<Box<PullRequestSummary>>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub sibling_cherry_picks: Vec<PullRequestSummary>,
}

/// Request payload for submitting a PR/MR review (`approve`, `request_changes`, `comment`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PRReviewInput {
    pub action: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub body: String,
}

/// Request payload for merging a PR/MR.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PRMergeInput {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub method: String,
    #[serde(default)]
    pub delete_branch: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub commit_message: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub head_sha: String,
}

/// Outcome returned after merging a PR/MR.
/// Input payload for opening a new Pull Request (GitHub) or Merge Request (GitLab).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PRCreateInput {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub title: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub body: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub head_branch: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub base_branch: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub draft: bool,
}

/// Result returned after opening a new Pull Request / Merge Request.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PRCreateResult {
    pub number: i64,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub title: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub html_url: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub head_branch: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub base_branch: String,
    #[serde(default)]
    pub draft: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PRMergeResult {
    pub merged: bool,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub sha: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub message: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub deleted_branch: bool,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub warning: String,
}

/// Branch entry returned for a watched repository (used by GitLab Cherry-pick picker).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoBranch {
    pub name: String,
    #[serde(default)]
    pub default: bool,
    #[serde(default)]
    pub protected: bool,
}

/// Request payload for cherry-picking a merged PR/MR onto a target branch.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PRCherryPickInput {
    pub target_branch: String,
    #[serde(default)]
    pub create_merge_request: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub message: String,
}

/// Result returned after cherry-picking a merged PR/MR.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PRCherryPickResult {
    pub cherry_picked: bool,
    pub target_branch: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub branch_name: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub commit_sha: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub commit_web_url: String,
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub merge_request_number: i64,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub merge_request_web_url: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub message: String,
}

/// Conditional ETag list response from a provider.
#[derive(Debug, Clone, Default)]
pub struct OpenPRsResult {
    pub not_modified: bool,
    pub etag: String,
    pub prs: Vec<PullRequestSummary>,
}

/// On-demand PR/MR detail bundle pairing metadata with parsed file patches keyed by path.
#[derive(Debug, Clone, Default)]
pub struct PRDetailBundle {
    pub detail: PullRequestDetail,
    pub file_patches: HashMap<String, SessionFileDiff>,
}

/// Local Git repository checkout detected on the host machine.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LocalRemote {
    pub host: String,
    pub full_name: String,
    pub project_name: String,
}

/// Push alert emitted when a newly opened or newly ready PR/MR is discovered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitForgePushAlert {
    pub title: String,
    pub body: String,
    pub tag: String,
    pub url: String,
    pub kind: String,
    pub repo_id: String,
    pub repo_full_name: String,
    pub pr_number: i64,
    pub pr_title: String,
    pub author: String,
}

/// Namespace (user, organization, or group) available for creating a new remote repository.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitNamespace {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub full_path: String,
    /// `"user"` | `"org"` | `"group"`
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub kind: String,
}

/// Request payload for creating a new remote repository on GitHub or GitLab.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateRemoteRepoInput {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub description: String,
    #[serde(default)]
    pub private: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub namespace: String,
    #[serde(default)]
    pub auto_init: bool,
    #[serde(default)]
    pub watch: bool,
}

/// Outcome returned after creating a new remote repository on GitHub or GitLab.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedRemoteRepo {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub full_name: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub default_branch: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub web_url: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub clone_url: String,
    #[serde(default)]
    pub private: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watched_repo: Option<WatchedRepo>,
}

/// Snapshot of GitForge summary state embedded in `/api/state` and desktop UI.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitForgeStateSnapshot {
    pub open_pr_count: usize,
    pub git_accounts: Vec<GitAccountPublic>,
    pub watched_repos: Vec<WatchedRepo>,
}

fn is_zero_usize(v: &usize) -> bool {
    *v == 0
}

fn is_zero_i64(v: &i64) -> bool {
    *v == 0
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// Returns current UTC Unix timestamp in milliseconds.
pub fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

/// Replaces all occurrences of a non-empty secret (raw and trimmed) with `[REDACTED]`.
pub fn redact_token(msg: &str, token: &str) -> String {
    let mut out = msg.to_string();
    if !token.is_empty() {
        out = out.replace(token, "[REDACTED]");
    }
    let trimmed = token.trim();
    if !trimmed.is_empty() && trimmed != token {
        out = out.replace(trimmed, "[REDACTED]");
    }
    out
}

/// Validates and normalizes a provider's API `base_url` and human-facing `web_url`.
pub fn normalize_git_base_url(
    provider: GitProvider,
    raw_base_url: &str,
) -> Result<(String, String), String> {
    let trimmed = raw_base_url.trim();
    if trimmed.is_empty() {
        return match provider {
            GitProvider::Github => Ok((
                "https://api.github.com".to_string(),
                "https://github.com".to_string(),
            )),
            GitProvider::Gitlab => Ok((
                "https://gitlab.com".to_string(),
                "https://gitlab.com".to_string(),
            )),
        };
    }

    let parsed = Url::parse(trimmed).map_err(|err| format!("invalid base URL: {err}"))?;
    let scheme = parsed.scheme().to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err("base URL must use http or https scheme".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("base URL must not include embedded credentials".to_string());
    }
    let host_str = parsed
        .host_str()
        .map(|h| h.to_ascii_lowercase())
        .filter(|h| !h.is_empty())
        .ok_or_else(|| "base URL must include a valid host".to_string())?;
    let host_with_port = match parsed.port() {
        Some(port) => format!("{host_str}:{port}"),
        None => host_str.clone(),
    };
    let origin = format!("{scheme}://{host_with_port}");

    match provider {
        GitProvider::Github => {
            if host_str == "api.github.com" || host_str == "github.com" {
                Ok((
                    "https://api.github.com".to_string(),
                    "https://github.com".to_string(),
                ))
            } else {
                Ok((format!("{origin}/api/v3"), origin))
            }
        }
        GitProvider::Gitlab => Ok((origin.clone(), origin)),
    }
}

/// Resolves `path_or_url` against `base_raw`, rejecting any absolute or scheme-relative
/// URL whose scheme or host differs from `base_raw` (including `https -> http` downgrades).
pub fn resolve_same_origin_url(base_raw: &str, path_or_url: &str) -> Result<String, String> {
    let trimmed_base = base_raw.trim().trim_end_matches('/');
    if trimmed_base.is_empty() {
        return Err("base URL must not be empty".to_string());
    }
    let base = Url::parse(trimmed_base).map_err(|err| format!("invalid base URL: {err}"))?;
    let base_host = base
        .host_str()
        .ok_or_else(|| format!("base URL '{base_raw}' must include scheme and host"))?;

    let trimmed_target = path_or_url.trim();
    if trimmed_target.is_empty() {
        return Err("request path or URL must not be empty".to_string());
    }

    if trimmed_target.starts_with("//") {
        let with_scheme = format!("{}:{trimmed_target}", base.scheme());
        let parsed = Url::parse(&with_scheme)
            .map_err(|err| format!("invalid request URL '{trimmed_target}': {err}"))?;
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(format!("userinfo in URL '{trimmed_target}' is not allowed"));
        }
        if !same_origin(&base, &parsed) {
            return Err(format!(
                "cross-origin URL '{trimmed_target}' is blocked (expected {}://{base_host})",
                base.scheme()
            ));
        }
        return Ok(parsed.to_string());
    }

    if trimmed_target.contains("://") {
        let parsed = Url::parse(trimmed_target)
            .map_err(|err| format!("invalid request URL '{trimmed_target}': {err}"))?;
        if !parsed.username().is_empty() || parsed.password().is_some() {
            return Err(format!("userinfo in URL '{trimmed_target}' is not allowed"));
        }
        if !same_origin(&base, &parsed) {
            return Err(format!(
                "cross-origin URL '{trimmed_target}' is blocked (expected {}://{base_host})",
                base.scheme()
            ));
        }
        return Ok(parsed.to_string());
    }

    if trimmed_target.starts_with('/') {
        Ok(format!("{trimmed_base}{trimmed_target}"))
    } else {
        Ok(format!("{trimmed_base}/{trimmed_target}"))
    }
}

/// Checks whether two parsed URLs share the exact same scheme, host, and effective port.
pub fn same_origin(a: &Url, b: &Url) -> bool {
    let scheme_eq = a.scheme().eq_ignore_ascii_case(b.scheme());
    let host_eq = match (a.host_str(), b.host_str()) {
        (Some(ha), Some(hb)) => ha.eq_ignore_ascii_case(hb),
        _ => false,
    };
    let port_eq = a.port_or_known_default() == b.port_or_known_default();
    scheme_eq && host_eq && port_eq
}

/// Extracts `(host, full_name)` from HTTP(S), SSH, git, or SCP-like git remote URLs.
pub fn parse_git_remote_repo(raw_remote: &str) -> Option<(String, String)> {
    let raw = raw_remote.trim();
    if raw.is_empty() || raw.chars().any(|c| matches!(c, ' ' | '\t' | '\r' | '\n')) {
        return None;
    }

    let (host, repo_path) = if raw.contains("://") {
        let parsed = Url::parse(raw).ok()?;
        let scheme = parsed.scheme().to_ascii_lowercase();
        let h = match scheme.as_str() {
            "http" | "https" => {
                let host_only = parsed.host_str()?.to_ascii_lowercase();
                if host_only.is_empty() {
                    return None;
                }
                match parsed.port() {
                    Some(port) => format!("{host_only}:{port}"),
                    None => host_only,
                }
            }
            "ssh" | "git" => {
                let host_only = parsed.host_str()?.to_ascii_lowercase();
                if host_only.is_empty() {
                    return None;
                }
                host_only
            }
            _ => return None,
        };
        (h, parsed.path().to_string())
    } else {
        if raw.starts_with('/') || raw.contains('?') || raw.contains('#') {
            return None;
        }
        let (left, right) = raw.split_once(':')?;
        if left.is_empty() || right.is_empty() || left.contains('/') {
            return None;
        }
        let h = match left.rsplit_once('@') {
            Some((_, after)) => after.trim().to_ascii_lowercase(),
            None => left.trim().to_ascii_lowercase(),
        };
        if h.is_empty() {
            return None;
        }
        (h, right.to_string())
    };

    let mut clean = repo_path.trim_matches('/').to_string();
    if let Some(stripped) = clean.strip_suffix(".git") {
        clean = stripped.trim_matches('/').to_string();
    }
    if clean.is_empty() {
        return None;
    }
    let parts: Vec<&str> = clean.split('/').collect();
    if parts.len() < 2 {
        return None;
    }
    if parts
        .iter()
        .any(|p| p.is_empty() || *p == "." || *p == "..")
    {
        return None;
    }
    Some((host, parts.join("/")))
}

/// Splits a GitHub `owner/repo` full name into validated `(owner, repo)` segments.
pub fn split_github_repo_full_name(full_name: &str) -> Result<(String, String), String> {
    let trimmed = full_name.trim().trim_matches('/');
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.len() != 2
        || parts[0].is_empty()
        || parts[1].is_empty()
        || parts[0] == "."
        || parts[0] == ".."
        || parts[1] == "."
        || parts[1] == ".."
    {
        return Err(format!("invalid GitHub repository '{full_name}'"));
    }
    Ok((parts[0].to_string(), parts[1].to_string()))
}

/// Percent-encodes a single URL path segment (including `/` for GitLab `group/sub/repo`).
pub fn url_encode_path_segment(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'_' | b'.' | b'~') {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{:02X}", byte));
        }
    }
    out
}

/// Percent-encodes a query parameter value (`application/x-www-form-urlencoded` style).
pub fn url_encode_query_value(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'_' | b'.' | b'~') {
            out.push(*byte as char);
        } else if *byte == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{:02X}", byte));
        }
    }
    out
}

/// Detects `origin` git remotes from a list of `(project_name, directory_path)` pairs.
/// Each probe has a tight 1.5s timeout so unresponsive directories never stall the UI.
pub fn detect_local_git_remotes(projects: &[(String, String)]) -> Vec<LocalRemote> {
    let mut out = Vec::new();
    let mut seen_paths = HashSet::new();
    let mut seen_remotes = HashSet::new();

    for (project_name, raw_path) in projects {
        let trimmed = raw_path.trim();
        if trimmed.is_empty() || !seen_paths.insert(trimmed.to_string()) {
            continue;
        }
        let dir = Path::new(trimmed);
        if !dir.is_dir() {
            continue;
        }
        let Some(remote_url) = run_git_remote_origin(dir, Duration::from_millis(1500)) else {
            continue;
        };
        let Some((host, full_name)) = parse_git_remote_repo(&remote_url) else {
            continue;
        };
        let key = format!("{host}/{}", full_name.to_ascii_lowercase());
        if !seen_remotes.insert(key) {
            continue;
        }
        let label = {
            let trimmed_name = project_name.trim();
            if !trimmed_name.is_empty() {
                trimmed_name.to_string()
            } else {
                dir.file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(&full_name)
                    .to_string()
            }
        };
        out.push(LocalRemote {
            host,
            full_name,
            project_name: label,
        });
    }

    out
}

fn run_git_remote_origin(dir: &Path, timeout: Duration) -> Option<String> {
    let mut child = Command::new("git")
        .args(["-C", &dir.to_string_lossy(), "remote", "get-url", "origin"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return None;
                }
                let output = child.wait_with_output().ok()?;
                let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
                return (!text.is_empty()).then_some(text);
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_git_base_url_handles_defaults_enterprise_and_rejects_invalid() {
        assert_eq!(
            normalize_git_base_url(GitProvider::Github, "").unwrap(),
            (
                "https://api.github.com".to_string(),
                "https://github.com".to_string()
            )
        );
        assert_eq!(
            normalize_git_base_url(GitProvider::Github, "https://github.com/org/repo").unwrap(),
            (
                "https://api.github.com".to_string(),
                "https://github.com".to_string()
            )
        );
        assert_eq!(
            normalize_git_base_url(GitProvider::Github, "https://ghe.example.com/path").unwrap(),
            (
                "https://ghe.example.com/api/v3".to_string(),
                "https://ghe.example.com".to_string()
            )
        );
        assert_eq!(
            normalize_git_base_url(GitProvider::Gitlab, "").unwrap(),
            (
                "https://gitlab.com".to_string(),
                "https://gitlab.com".to_string()
            )
        );
        assert_eq!(
            normalize_git_base_url(GitProvider::Gitlab, "https://git.corp.local:8443/api/v4")
                .unwrap(),
            (
                "https://git.corp.local:8443".to_string(),
                "https://git.corp.local:8443".to_string()
            )
        );

        assert!(normalize_git_base_url(GitProvider::Gitlab, "ftp://git.corp.local").is_err());
        assert!(
            normalize_git_base_url(GitProvider::Github, "https://user:pass@github.com").is_err()
        );
        assert!(normalize_git_base_url(GitProvider::Gitlab, "not-a-url").is_err());
    }

    #[test]
    fn parse_git_remote_repo_handles_ssh_scp_and_https_and_rejects_invalid() {
        assert_eq!(
            parse_git_remote_repo("git@github.com:acme/agent-desk.git"),
            Some(("github.com".to_string(), "acme/agent-desk".to_string()))
        );
        assert_eq!(
            parse_git_remote_repo("https://gitlab.corp.io:8443/team/sub/service.git"),
            Some((
                "gitlab.corp.io:8443".to_string(),
                "team/sub/service".to_string()
            ))
        );
        assert_eq!(
            parse_git_remote_repo("ssh://git@gitlab.com/group/subgroup/repo.git"),
            Some(("gitlab.com".to_string(), "group/subgroup/repo".to_string()))
        );
        assert_eq!(parse_git_remote_repo("file:///tmp/repo.git"), None);
        assert_eq!(parse_git_remote_repo("https://github.com/only-owner"), None);
        assert_eq!(
            parse_git_remote_repo("https://github.com/acme/../secret"),
            None
        );
    }

    #[test]
    fn resolve_same_origin_url_blocks_cross_origin_and_scheme_downgrade() {
        assert_eq!(
            resolve_same_origin_url("https://api.github.com", "/user/repos?page=2").unwrap(),
            "https://api.github.com/user/repos?page=2"
        );
        assert_eq!(
            resolve_same_origin_url(
                "https://api.github.com",
                "https://api.github.com/user/repos?page=2"
            )
            .unwrap(),
            "https://api.github.com/user/repos?page=2"
        );
        assert!(
            resolve_same_origin_url("https://api.github.com", "https://evil.com/steal").is_err()
        );
        assert!(
            resolve_same_origin_url("https://api.github.com", "http://api.github.com/user")
                .is_err()
        );
        assert!(resolve_same_origin_url("https://api.github.com", "//evil.com/steal").is_err());
    }

    #[test]
    fn git_account_to_public_omits_token_in_serialized_json() {
        let rec = GitAccountRecord {
            id: "acc-1".to_string(),
            provider: GitProvider::Github,
            label: "Personal".to_string(),
            base_url: "https://api.github.com".to_string(),
            web_url: "https://github.com".to_string(),
            username: "octocat".to_string(),
            avatar_url: String::new(),
            token: "ghp_super_secret_token_123".to_string(),
            last_error: String::new(),
            created_at: 1_700_000_000_000,
        };
        let pub_json = serde_json::to_string(&rec.to_public()).unwrap();
        assert!(!pub_json.contains("ghp_super_secret_token_123"));
        assert!(!pub_json.contains("\"token\""));
    }

    #[test]
    fn pull_request_detail_flattens_summary_fields_and_parses_go_rfc3339() {
        let raw = r#"{
            "id": "repo-1#42",
            "watchedRepoId": "repo-1",
            "accountId": "acc-1",
            "provider": "gitlab",
            "repoFullName": "team/app",
            "number": 42,
            "title": "Add search",
            "state": "merged",
            "draft": false,
            "author": "alice",
            "sourceBranch": "feat/search",
            "targetBranch": "main",
            "webUrl": "https://gitlab.com/team/app/-/merge_requests/42",
            "createdAt": "2026-12-10T08:00:00Z",
            "updatedAt": "2026-12-10T09:00:00Z",
            "mergedAt": "2026-12-10T09:05:00Z",
            "body": "Looks good",
            "approvedCount": 1,
            "approvedByMe": true,
            "commentsCount": 2,
            "commits": [],
            "comments": [],
            "checks": [],
            "files": [],
            "allowedMergeMethods": ["merge", "squash"]
        }"#;
        let detail: PullRequestDetail = serde_json::from_str(raw).unwrap();
        assert_eq!(detail.summary.number, 42);
        assert_eq!(detail.summary.provider, GitProvider::Gitlab);
        assert!(detail.summary.merged_at.is_some());
        assert_eq!(detail.approved_count, 1);

        let reserialized = serde_json::to_string(&detail).unwrap();
        assert!(reserialized.contains("\"watchedRepoId\":\"repo-1\""));
        assert!(reserialized.contains("\"approvedByMe\":true"));
    }
}
