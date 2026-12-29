use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use url::Url;

use crate::gitdiff::{DiffFileSummary, SessionFileDiff};
use crate::models::{
    AgentType, deserialize_null_default, deserialize_opt_timestamp_ms, deserialize_timestamp_ms,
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

/// Base, start, and head commit SHAs defining a PR/MR diff range for inline review anchoring.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestDiffRefs {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub base_sha: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub start_sha: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub head_sha: String,
}

/// Side of a unified diff targeted by an inline review comment or thread (`"old"` or `"new"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReviewLineSide {
    Old,
    #[default]
    New,
}

impl ReviewLineSide {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Old => "old",
            Self::New => "new",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "old" | "left" => Some(Self::Old),
            "new" | "right" => Some(Self::New),
            _ => None,
        }
    }
}

/// Diff-anchored review discussion thread on a PR/MR.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PullRequestReviewThread {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub file_path: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub old_path: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub line: u32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub side: ReviewLineSide,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub is_resolved: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub is_outdated: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub comments: Vec<PullRequestComment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graphql_id: Option<String>,
}

/// Inline diff-anchored comment submitted as part of a PR/MR review.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PRInlineReviewCommentInput {
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub file_path: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub old_path: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub line: u32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub side: ReviewLineSide,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub body: String,
}

/// Outcome returned after submitting a PR/MR review with optional inline comments.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PRReviewSubmitResult {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub ok: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub submitted_comment_ids: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub failed_comment_ids: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub folded_out_of_diff_count: usize,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub warning: String,
}

/// Review verdict selected for a PR/MR review draft or submission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PRReviewVerdict {
    #[default]
    Comment,
    Approve,
    RequestChanges,
}

impl PRReviewVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Comment => "comment",
            Self::Approve => "approve",
            Self::RequestChanges => "request_changes",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "comment" => Some(Self::Comment),
            "approve" => Some(Self::Approve),
            "request_changes" => Some(Self::RequestChanges),
            _ => None,
        }
    }
}

/// Author origin of a staged PR/MR review draft comment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PRDraftCommentSource {
    #[default]
    Human,
    Agent,
}

impl PRDraftCommentSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Agent => "agent",
        }
    }
}

/// Severity classification of a staged PR/MR review draft comment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PRDraftSeverity {
    #[default]
    Info,
    Suggestion,
    Warning,
    Critical,
}

impl PRDraftSeverity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Suggestion => "suggestion",
            Self::Warning => "warning",
            Self::Critical => "critical",
        }
    }
}

/// Staged inline review comment saved in a local PR/MR review draft.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PRDraftComment {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub file_path: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub old_path: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub line: u32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub side: ReviewLineSide,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub body: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub source: PRDraftCommentSource,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub severity: PRDraftSeverity,
    #[serde(default = "default_true", deserialize_with = "deserialize_null_true")]
    pub included: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub out_of_diff: bool,
    #[serde(default, deserialize_with = "deserialize_timestamp_ms")]
    pub created_at: i64,
}

impl Default for PRDraftComment {
    fn default() -> Self {
        Self {
            id: String::new(),
            file_path: String::new(),
            old_path: String::new(),
            line: 0,
            side: ReviewLineSide::default(),
            body: String::new(),
            source: PRDraftCommentSource::default(),
            severity: PRDraftSeverity::default(),
            included: true,
            out_of_diff: false,
            created_at: 0,
        }
    }
}

/// Context provisioning mode used by an AI agent reviewing a PR/MR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PRAgentReviewContextMode {
    Worktree,
    #[default]
    DiffOnly,
}

impl PRAgentReviewContextMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Worktree => "worktree",
            Self::DiffOnly => "diff_only",
        }
    }
}

/// Execution status of an AI agent PR/MR code review run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PRAgentReviewStatus {
    #[default]
    Running,
    Completed,
    Failed,
    Cancelled,
}

impl PRAgentReviewStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

/// Persisted state of an AI agent review run attached to a PR/MR draft.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PRAgentReviewRun {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub run_id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub status: PRAgentReviewStatus,
    #[serde(default)]
    pub agent_type: AgentType,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub model: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub focus_preset: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub context_mode: PRAgentReviewContextMode,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub session_id: String,
    #[serde(default, deserialize_with = "deserialize_timestamp_ms")]
    pub started_at: i64,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_timestamp_ms"
    )]
    pub finished_at: Option<i64>,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub error: String,
}

/// Local staged PR/MR review draft persisted per `(repo_id, number)` in `state.db`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PRReviewDraft {
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub head_sha: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub verdict: PRReviewVerdict,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub overall_body: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub comments: Vec<PRDraftComment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_run: Option<PRAgentReviewRun>,
    #[serde(default, deserialize_with = "deserialize_timestamp_ms")]
    pub updated_at: i64,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_refs: Option<PullRequestDiffRefs>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub review_threads: Vec<PullRequestReviewThread>,
}

/// Request payload for submitting a PR/MR review (`approve`, `request_changes`, `comment`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PRReviewInput {
    pub action: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_sha: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub comments: Vec<PRInlineReviewCommentInput>,
    #[serde(
        default,
        skip_serializing_if = "is_false",
        deserialize_with = "deserialize_null_default"
    )]
    pub clear_draft: bool,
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
    pub repo_path: String,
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

fn default_true() -> bool {
    true
}

fn deserialize_null_true<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<bool>::deserialize(deserializer)?.unwrap_or(true))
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
            repo_path: trimmed.to_string(),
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

    #[test]
    fn pr_review_models_roundtrip_camel_case_and_enums() {
        let diff_refs = PullRequestDiffRefs {
            base_sha: "base123".to_string(),
            start_sha: "start456".to_string(),
            head_sha: "head789".to_string(),
        };
        let thread = PullRequestReviewThread {
            id: "thread-1".to_string(),
            file_path: "src/lib.rs".to_string(),
            old_path: "src/old.rs".to_string(),
            line: 42,
            side: ReviewLineSide::Old,
            is_resolved: true,
            is_outdated: false,
            comments: vec![PullRequestComment {
                id: "c-1".to_string(),
                author: "alice".to_string(),
                body: "Consider handling None".to_string(),
                kind: "comment".to_string(),
                created_at: 1_700_000_000_000,
                ..Default::default()
            }],
            graphql_id: Some("PRRT_kwDO...".to_string()),
        };
        let inline_input = PRInlineReviewCommentInput {
            id: "inline-1".to_string(),
            file_path: "src/main.rs".to_string(),
            old_path: String::new(),
            line: 12,
            side: ReviewLineSide::New,
            body: "Add check".to_string(),
        };
        let submit_result = PRReviewSubmitResult {
            ok: true,
            submitted_comment_ids: vec!["inline-1".to_string()],
            failed_comment_ids: vec!["inline-2".to_string()],
            folded_out_of_diff_count: 1,
            warning: "One comment folded".to_string(),
        };
        let draft = PRReviewDraft {
            head_sha: "head789".to_string(),
            verdict: PRReviewVerdict::RequestChanges,
            overall_body: "Please address inline notes".to_string(),
            comments: vec![PRDraftComment {
                id: "d-1".to_string(),
                file_path: "src/main.rs".to_string(),
                old_path: "src/prev.rs".to_string(),
                line: 8,
                side: ReviewLineSide::Old,
                body: "Potential panic".to_string(),
                source: PRDraftCommentSource::Agent,
                severity: PRDraftSeverity::Critical,
                included: false,
                out_of_diff: true,
                created_at: 1_700_000_001_000,
            }],
            agent_run: Some(PRAgentReviewRun {
                run_id: "run-1".to_string(),
                status: PRAgentReviewStatus::Completed,
                agent_type: AgentType::Codex,
                model: "o3".to_string(),
                focus_preset: "bugs_and_security".to_string(),
                context_mode: PRAgentReviewContextMode::Worktree,
                session_id: "sess-1".to_string(),
                started_at: 1_700_000_000_000,
                finished_at: Some(1_700_000_005_000),
                error: String::new(),
            }),
            updated_at: 1_700_000_006_000,
        };
        let detail = PullRequestDetail {
            diff_refs: Some(diff_refs.clone()),
            review_threads: vec![thread.clone()],
            ..Default::default()
        };
        let review_input = PRReviewInput {
            action: "request_changes".to_string(),
            body: "See comments".to_string(),
            commit_sha: Some("head789".to_string()),
            comments: vec![inline_input.clone()],
            clear_draft: true,
        };

        let diff_refs_val = serde_json::to_value(&diff_refs).unwrap();
        assert_eq!(diff_refs_val["baseSha"], "base123");
        assert_eq!(diff_refs_val["startSha"], "start456");
        assert_eq!(diff_refs_val["headSha"], "head789");
        assert_eq!(
            serde_json::from_value::<PullRequestDiffRefs>(diff_refs_val).unwrap(),
            diff_refs
        );

        let thread_val = serde_json::to_value(&thread).unwrap();
        assert_eq!(thread_val["filePath"], "src/lib.rs");
        assert_eq!(thread_val["oldPath"], "src/old.rs");
        assert_eq!(thread_val["side"], "old");
        assert_eq!(thread_val["isResolved"], true);
        assert_eq!(thread_val["isOutdated"], false);
        assert_eq!(thread_val["graphqlId"], "PRRT_kwDO...");
        assert_eq!(
            serde_json::from_value::<PullRequestReviewThread>(thread_val).unwrap(),
            thread
        );

        let inline_val = serde_json::to_value(&inline_input).unwrap();
        assert_eq!(inline_val["filePath"], "src/main.rs");
        assert_eq!(inline_val["side"], "new");
        assert!(inline_val.get("oldPath").is_none());
        assert_eq!(
            serde_json::from_value::<PRInlineReviewCommentInput>(inline_val).unwrap(),
            inline_input
        );

        let submit_val = serde_json::to_value(&submit_result).unwrap();
        assert_eq!(submit_val["submittedCommentIds"][0], "inline-1");
        assert_eq!(submit_val["failedCommentIds"][0], "inline-2");
        assert_eq!(submit_val["foldedOutOfDiffCount"], 1);
        assert_eq!(
            serde_json::from_value::<PRReviewSubmitResult>(submit_val).unwrap(),
            submit_result
        );

        let draft_val = serde_json::to_value(&draft).unwrap();
        assert_eq!(draft_val["headSha"], "head789");
        assert_eq!(draft_val["verdict"], "request_changes");
        assert_eq!(draft_val["overallBody"], "Please address inline notes");
        assert_eq!(draft_val["comments"][0]["filePath"], "src/main.rs");
        assert_eq!(draft_val["comments"][0]["oldPath"], "src/prev.rs");
        assert_eq!(draft_val["comments"][0]["source"], "agent");
        assert_eq!(draft_val["comments"][0]["severity"], "critical");
        assert_eq!(draft_val["comments"][0]["included"], false);
        assert_eq!(draft_val["comments"][0]["outOfDiff"], true);
        assert_eq!(draft_val["agentRun"]["runId"], "run-1");
        assert_eq!(draft_val["agentRun"]["status"], "completed");
        assert_eq!(draft_val["agentRun"]["agentType"], "codex");
        assert_eq!(draft_val["agentRun"]["focusPreset"], "bugs_and_security");
        assert_eq!(draft_val["agentRun"]["contextMode"], "worktree");
        assert_eq!(draft_val["agentRun"]["sessionId"], "sess-1");
        assert_eq!(draft_val["agentRun"]["startedAt"], 1_700_000_000_000i64);
        assert_eq!(draft_val["agentRun"]["finishedAt"], 1_700_000_005_000i64);
        assert_eq!(
            serde_json::from_value::<PRReviewDraft>(draft_val).unwrap(),
            draft
        );

        let detail_val = serde_json::to_value(&detail).unwrap();
        assert_eq!(detail_val["diffRefs"]["headSha"], "head789");
        assert_eq!(detail_val["reviewThreads"][0]["id"], "thread-1");
        assert_eq!(
            serde_json::from_value::<PullRequestDetail>(detail_val).unwrap(),
            detail
        );

        let input_val = serde_json::to_value(&review_input).unwrap();
        assert_eq!(input_val["commitSha"], "head789");
        assert_eq!(input_val["comments"][0]["id"], "inline-1");
        assert_eq!(input_val["clearDraft"], true);
        assert_eq!(
            serde_json::from_value::<PRReviewInput>(input_val).unwrap(),
            review_input
        );

        assert_eq!(ReviewLineSide::parse("LEFT"), Some(ReviewLineSide::Old));
        assert_eq!(ReviewLineSide::parse("right"), Some(ReviewLineSide::New));
        assert_eq!(ReviewLineSide::parse("invalid"), None);
        assert_eq!(ReviewLineSide::Old.as_str(), "old");
        assert_eq!(ReviewLineSide::New.as_str(), "new");

        assert_eq!(
            PRReviewVerdict::parse("REQUEST_CHANGES"),
            Some(PRReviewVerdict::RequestChanges)
        );
        assert_eq!(PRReviewVerdict::Approve.as_str(), "approve");
        assert_eq!(PRReviewVerdict::Comment.as_str(), "comment");
        assert_eq!(PRReviewVerdict::parse("unknown"), None);
        assert_eq!(PRDraftCommentSource::Human.as_str(), "human");
        assert_eq!(PRDraftCommentSource::Agent.as_str(), "agent");
        assert_eq!(PRDraftSeverity::Info.as_str(), "info");
        assert_eq!(PRDraftSeverity::Suggestion.as_str(), "suggestion");
        assert_eq!(PRDraftSeverity::Warning.as_str(), "warning");
        assert_eq!(PRDraftSeverity::Critical.as_str(), "critical");
        assert_eq!(PRAgentReviewContextMode::Worktree.as_str(), "worktree");
        assert_eq!(PRAgentReviewContextMode::DiffOnly.as_str(), "diff_only");
        assert_eq!(PRAgentReviewStatus::Running.as_str(), "running");
        assert_eq!(PRAgentReviewStatus::Completed.as_str(), "completed");
        assert_eq!(PRAgentReviewStatus::Failed.as_str(), "failed");
        assert_eq!(PRAgentReviewStatus::Cancelled.as_str(), "cancelled");
    }

    #[test]
    fn pr_review_models_deserialize_legacy_and_null_payloads() {
        let legacy_detail: PullRequestDetail = serde_json::from_str(
            r#"{
                "id": "repo-1#7",
                "watchedRepoId": "repo-1",
                "accountId": "acc-1",
                "provider": "github",
                "repoFullName": "acme/demo",
                "number": 7,
                "title": "Legacy PR"
            }"#,
        )
        .unwrap();
        assert!(legacy_detail.diff_refs.is_none());
        assert!(legacy_detail.review_threads.is_empty());

        let legacy_input: PRReviewInput =
            serde_json::from_str(r#"{"action":"approve","body":"LGTM"}"#).unwrap();
        assert!(legacy_input.commit_sha.is_none());
        assert!(legacy_input.comments.is_empty());
        assert!(!legacy_input.clear_draft);

        let empty_draft: PRReviewDraft = serde_json::from_str("{}").unwrap();
        assert_eq!(empty_draft.verdict, PRReviewVerdict::Comment);
        assert!(empty_draft.comments.is_empty());
        assert!(empty_draft.agent_run.is_none());

        let minimal_comment: PRDraftComment =
            serde_json::from_str(r#"{"id":"c1","body":"nit"}"#).unwrap();
        assert!(minimal_comment.included);
        assert_eq!(minimal_comment.side, ReviewLineSide::New);
        assert_eq!(minimal_comment.source, PRDraftCommentSource::Human);
        assert_eq!(minimal_comment.severity, PRDraftSeverity::Info);

        let null_included_comment: PRDraftComment =
            serde_json::from_str(r#"{"id":"c2","included":null}"#).unwrap();
        assert!(null_included_comment.included);

        let excluded_comment: PRDraftComment =
            serde_json::from_str(r#"{"id":"c3","included":false}"#).unwrap();
        assert!(!excluded_comment.included);

        let minimal_result: PRReviewSubmitResult = serde_json::from_str("{}").unwrap();
        assert!(!minimal_result.ok);
        assert!(minimal_result.submitted_comment_ids.is_empty());
        assert!(minimal_result.failed_comment_ids.is_empty());
        assert_eq!(minimal_result.folded_out_of_diff_count, 0);

        let run: PRAgentReviewRun = serde_json::from_str(
            r#"{
                "runId": "r1",
                "model": null,
                "focusPreset": null,
                "sessionId": null,
                "startedAt": "2026-12-29T00:00:00Z",
                "finishedAt": null,
                "error": null
            }"#,
        )
        .unwrap();
        assert_eq!(run.status, PRAgentReviewStatus::Running);
        assert_eq!(run.context_mode, PRAgentReviewContextMode::DiffOnly);
        assert_eq!(run.agent_type, AgentType::Antigravity);
        assert!(run.started_at > 0);
        assert!(run.finished_at.is_none());
        assert!(run.error.is_empty());
    }

    #[test]
    fn detect_local_git_remotes_populates_repo_path() {
        let dir = std::env::temp_dir().join(format!(
            "agent-desk-local-remote-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let init = Command::new("git")
            .args(["-C", &dir.to_string_lossy(), "init", "-b", "main"])
            .output()
            .unwrap();
        assert!(
            init.status.success(),
            "git init failed: {}",
            String::from_utf8_lossy(&init.stderr)
        );
        let remote = Command::new("git")
            .args([
                "-C",
                &dir.to_string_lossy(),
                "remote",
                "add",
                "origin",
                "https://github.com/acme/review-demo.git",
            ])
            .output()
            .unwrap();
        assert!(
            remote.status.success(),
            "git remote add failed: {}",
            String::from_utf8_lossy(&remote.stderr)
        );

        let dir_str = dir.to_string_lossy().to_string();
        let detected = detect_local_git_remotes(&[("Review Demo".to_string(), dir_str.clone())]);
        assert_eq!(detected.len(), 1);
        assert_eq!(detected[0].host, "github.com");
        assert_eq!(detected[0].full_name, "acme/review-demo");
        assert_eq!(detected[0].project_name, "Review Demo");
        assert_eq!(detected[0].repo_path, dir_str);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
