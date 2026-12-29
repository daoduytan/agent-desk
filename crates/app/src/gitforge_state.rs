use std::collections::{HashMap, HashSet};

use agent_desk_core::gitdiff::SessionFileDiff;
use agent_desk_core::gitforge::{
    GitAccountPublic, GitForgeStateSnapshot, GitNamespace, GitProvider, PRAgentReviewStatus,
    PRDraftComment, PRDraftCommentSource, PRDraftSeverity, PRReviewDraft, PRReviewVerdict,
    PullRequestDetail, PullRequestReviewThread, PullRequestSummary, RemoteRepoCandidate,
    RepoBranch, ReviewLineSide, WatchedRepo,
};
use agent_desk_core::review_prompt::ReviewFocusPreset;

/// State tab filter on the Desktop PR / MR list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GitForgePrStateFilter {
    #[default]
    Open,
    Merged,
    All,
}

impl GitForgePrStateFilter {
    pub fn as_api_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Merged => "merged",
            Self::All => "all",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Open => "Open",
            Self::Merged => "Merged",
            Self::All => "All",
        }
    }
}

/// Active sub-tab in the Desktop PR / MR detail panel.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GitForgeDetailTab {
    #[default]
    Overview,
    Commits,
    Files,
}

/// Review submission mode in the Desktop PR / MR detail composer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GitForgeReviewMode {
    #[default]
    Comment,
    RequestChanges,
}

/// Active tab inside the GitHub & GitLab Accounts/Repos modal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GitForgeAccountsTab {
    #[default]
    Accounts,
    Repos,
}

/// Confirmation dialog state for merging a PR / MR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitForgeMergeDialogState {
    pub pr: PullRequestSummary,
    pub allowed_methods: Vec<String>,
    pub selected_method: String,
    pub can_delete_branch: bool,
    pub delete_branch: bool,
    pub commit_message_draft: String,
    pub busy: bool,
    pub error: Option<String>,
}

/// Dialog state for cherry-picking a merged GitLab MR onto another branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitForgeCherryPickDialogState {
    pub pr: PullRequestSummary,
    pub branches: Vec<RepoBranch>,
    pub branches_loading: bool,
    pub branch_search_draft: String,
    pub selected_branch: String,
    pub create_merge_request: bool,
    pub busy: bool,
    pub error: Option<String>,
}

/// Form state for creating a new PR / MR (e.g., bridged from an isolated worktree session).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GitForgeCreatePrState {
    pub repo_id: Option<String>,
    pub repo_root: String,
    pub worktree_path: String,
    pub source_branch: String,
    pub target_branch: String,
    pub title_draft: String,
    pub body_draft: String,
    pub draft: bool,
    pub push_before_create: bool,
    pub busy: bool,
    pub error: Option<String>,
}

/// Inline diff comment composer state for creating or editing a staged PR/MR draft comment.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GitForgeInlineComposerState {
    pub file_path: String,
    pub old_path: String,
    pub line: u32,
    pub side: ReviewLineSide,
    pub editing_comment_id: Option<String>,
    pub body_draft: String,
}

#[allow(dead_code)]
impl GitForgeInlineComposerState {
    /// Returns `true` when editing an existing staged draft comment.
    pub fn is_editing(&self) -> bool {
        self.editing_comment_id.is_some()
    }

    /// Validates that the inline composer anchor and body are ready to save.
    pub fn can_submit(&self) -> Result<(), &'static str> {
        if self.file_path.trim().is_empty() {
            return Err("File path is required");
        }
        if self.line == 0 {
            return Err("Line number must be greater than 0");
        }
        if self.body_draft.trim().is_empty() {
            return Err("Comment body is required");
        }
        Ok(())
    }
}

/// Modal state for launching an AI agent review on a PR / MR.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GitForgeAgentReviewModalState {
    pub agent: Option<String>,
    pub model: Option<String>,
    pub focus_preset: ReviewFocusPreset,
    pub extra_instructions: String,
    pub busy: bool,
    pub error: Option<String>,
}

#[allow(dead_code)]
impl GitForgeAgentReviewModalState {
    /// Sets the selected agent, resetting `model` when the agent changes.
    pub fn set_agent(&mut self, agent: Option<String>) {
        let normalized = normalize_optional_str(agent);
        if self.agent != normalized {
            self.agent = normalized;
            self.model = None;
        }
        self.error = None;
    }

    /// Sets the selected model override for the chosen agent.
    pub fn set_model(&mut self, model: Option<String>) {
        self.model = normalize_optional_str(model);
        self.error = None;
    }

    /// Selects the review focus preset.
    pub fn set_focus_preset(&mut self, preset: ReviewFocusPreset) {
        self.focus_preset = preset;
        self.error = None;
    }

    /// Updates optional extra review instructions (required for `Custom` focus).
    pub fn set_extra_instructions(&mut self, text: impl Into<String>) {
        self.extra_instructions = text.into();
        self.error = None;
    }

    /// Validates whether the agent review modal can be submitted.
    pub fn can_submit(&self) -> Result<(), &'static str> {
        if self.busy {
            return Err("Agent review request is already in progress");
        }
        if self
            .agent
            .as_deref()
            .map(str::trim)
            .is_none_or(str::is_empty)
        {
            return Err("Select an agent first");
        }
        if matches!(self.focus_preset, ReviewFocusPreset::Custom)
            && self.extra_instructions.trim().is_empty()
        {
            return Err("Enter custom review focus instructions");
        }
        Ok(())
    }
}

/// Modal state for submitting a staged PR / MR review with verdict and summary.
#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GitForgeSubmitReviewState {
    pub verdict: PRReviewVerdict,
    pub overall_body_draft: String,
    pub busy: bool,
    pub error: Option<String>,
}

#[allow(dead_code)]
impl GitForgeSubmitReviewState {
    /// Sets the review verdict (`comment`, `approve`, or `request_changes`).
    pub fn set_verdict(&mut self, verdict: PRReviewVerdict) {
        self.verdict = verdict;
        self.error = None;
    }

    /// Updates the overall review summary body draft.
    pub fn set_overall_body(&mut self, body: impl Into<String>) {
        self.overall_body_draft = body.into();
        self.error = None;
    }

    /// Validates whether the review can be submitted with `included_comment_count` inline comments.
    pub fn can_submit(&self, included_comment_count: usize) -> Result<(), &'static str> {
        if self.busy {
            return Err("Review submission is already in progress");
        }
        match self.verdict {
            PRReviewVerdict::Approve => Ok(()),
            PRReviewVerdict::RequestChanges => {
                if self.overall_body_draft.trim().is_empty() && included_comment_count == 0 {
                    Err(
                        "Add a review summary or include at least one inline comment to request changes",
                    )
                } else {
                    Ok(())
                }
            }
            PRReviewVerdict::Comment => {
                if self.overall_body_draft.trim().is_empty() && included_comment_count == 0 {
                    Err("Add a review summary or include at least one inline comment")
                } else {
                    Ok(())
                }
            }
        }
    }
}

/// Per-file summary counts of remote review threads and local staged draft comments.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GitForgeFileReviewCounts {
    pub unresolved_threads: usize,
    pub resolved_threads: usize,
    pub draft_comments: usize,
    pub included_draft_comments: usize,
}

#[allow(dead_code)]
impl GitForgeFileReviewCounts {
    /// Total remote review threads (unresolved + resolved) on this file.
    pub fn total_threads(self) -> usize {
        self.unresolved_threads
            .saturating_add(self.resolved_threads)
    }

    /// Returns `true` when there are no threads or draft comments on this file.
    pub fn is_empty(self) -> bool {
        self.unresolved_threads == 0 && self.resolved_threads == 0 && self.draft_comments == 0
    }
}

/// Pure UI state for Desktop GitHub & GitLab PR/MR workspace and accounts modal
/// (100% unit-testable without GPUI / GPU).
#[derive(Debug, Clone, Default)]
pub struct GitForgeUiState {
    pub open_pr_count: usize,
    pub accounts: Vec<GitAccountPublic>,
    pub watched_repos: Vec<WatchedRepo>,

    pub state_filter: GitForgePrStateFilter,
    pub repo_filter_id: Option<String>,
    pub sidebar_collapsed: bool,
    pub prs: Vec<PullRequestSummary>,
    pub list_loading: bool,
    pub list_error: Option<String>,

    pub selected_pr: Option<(String, i64)>,
    pub detail: Option<PullRequestDetail>,
    pub detail_loading: bool,
    pub detail_error: Option<String>,
    pub detail_tab: GitForgeDetailTab,
    pub expanded_file: Option<String>,
    pub file_diffs: HashMap<String, SessionFileDiff>,
    pub file_loading: Option<String>,

    pub comment_draft: String,
    pub review_mode: GitForgeReviewMode,
    pub approved_local: HashSet<(String, i64)>,
    pub action_busy: bool,
    pub notice: Option<String>,
    pub review_warning: Option<String>,

    pub create_pr_form: Option<GitForgeCreatePrState>,
    pub merge_dialog: Option<GitForgeMergeDialogState>,
    pub cherry_pick_dialog: Option<GitForgeCherryPickDialogState>,

    // PR/MR inline review, staged draft, thread replies, and review modals
    #[allow(dead_code)]
    pub review_draft: Option<PRReviewDraft>,
    #[allow(dead_code)]
    pub draft_loading: bool,
    #[allow(dead_code)]
    pub draft_saving: bool,
    #[allow(dead_code)]
    pub inline_composer: Option<GitForgeInlineComposerState>,
    #[allow(dead_code)]
    pub replying_thread_id: Option<String>,
    #[allow(dead_code)]
    pub thread_reply_draft: String,
    #[allow(dead_code)]
    pub thread_action_busy_id: Option<String>,
    pub agent_review_modal: Option<GitForgeAgentReviewModalState>,
    pub submit_review_modal: Option<GitForgeSubmitReviewState>,

    // Accounts & Watched Repos modal drafts
    pub accounts_tab: GitForgeAccountsTab,
    pub new_account_provider: GitProvider,
    pub new_account_label_draft: String,
    pub new_account_base_url_draft: String,
    pub new_account_token_draft: String,
    pub editing_account_id: Option<String>,
    pub cli_token_loading: bool,
    pub picker_account_id: Option<String>,
    pub remote_repo_query_draft: String,
    pub remote_repos: Vec<RemoteRepoCandidate>,
    pub remote_repos_loading: bool,
    // Create remote repository form state
    pub show_create_repo: bool,
    pub namespaces: Vec<GitNamespace>,
    pub namespaces_loading: bool,
    pub create_repo_namespace: String,
    pub create_repo_name_draft: String,
    pub create_repo_desc_draft: String,
    pub create_repo_private: bool,
    pub create_repo_auto_init: bool,
    pub create_repo_watch: bool,
    pub last_created_repo_url: Option<String>,
    pub modal_busy: bool,
    pub modal_error: Option<String>,
    pub modal_notice: Option<String>,
}

impl GitForgeUiState {
    /// Toggles the PR/MR page's repo sidebar independently of the Conversation sidebar.
    pub fn toggle_sidebar(&mut self) {
        self.sidebar_collapsed = !self.sidebar_collapsed;
    }

    /// Applies a backend [`GitForgeStateSnapshot`] and reconciles selected filters/pickers.
    pub fn apply_snapshot(&mut self, snapshot: GitForgeStateSnapshot) {
        self.open_pr_count = snapshot.open_pr_count;
        self.accounts = snapshot.git_accounts;
        self.watched_repos = snapshot.watched_repos;

        if let Some(ref rid) = self.repo_filter_id
            && !self.watched_repos.iter().any(|r| &r.id == rid)
        {
            self.repo_filter_id = None;
        }
        if let Some(ref aid) = self.picker_account_id {
            if !self.accounts.iter().any(|a| &a.id == aid) {
                self.picker_account_id = self.accounts.first().map(|a| a.id.clone());
                self.remote_repos.clear();
            }
        } else if let Some(first) = self.accounts.first() {
            self.picker_account_id = Some(first.id.clone());
        }
        if let Some(form) = self.create_pr_form.as_mut() {
            let valid = form
                .repo_id
                .as_deref()
                .is_some_and(|rid| self.watched_repos.iter().any(|r| r.id == rid));
            if !valid {
                form.repo_id = self.watched_repos.first().map(|r| r.id.clone());
            }
            if form.target_branch.trim().is_empty()
                && let Some(rid) = form.repo_id.as_deref()
                && let Some(repo) = self.watched_repos.iter().find(|r| r.id == rid)
                && !repo.default_branch.trim().is_empty()
            {
                form.target_branch = repo.default_branch.trim().to_string();
            }
        }
    }

    /// Opens the PR/MR creation form prefilled from an isolated git worktree session.
    ///
    /// Existing PR list/selection state is preserved so switching back or browsing other PRs
    /// continues to work cleanly.
    pub fn open_create_pr_from_worktree(
        &mut self,
        session_title: &str,
        repo_root: &str,
        worktree_path: &str,
        source_branch: &str,
        base_branch: &str,
        matched_repo_id: Option<String>,
    ) {
        let clean_source = source_branch.trim().to_string();
        let resolved_repo_id = matched_repo_id
            .filter(|rid| {
                self.watched_repos.is_empty() || self.watched_repos.iter().any(|r| &r.id == rid)
            })
            .or_else(|| {
                self.repo_filter_id
                    .clone()
                    .filter(|rid| self.watched_repos.iter().any(|r| &r.id == rid))
            })
            .or_else(|| self.watched_repos.first().map(|r| r.id.clone()));

        if let Some(ref rid) = resolved_repo_id {
            self.repo_filter_id = Some(rid.clone());
        }

        let repo_default_branch = resolved_repo_id
            .as_deref()
            .and_then(|rid| self.watched_repos.iter().find(|r| r.id == rid))
            .map(|r| r.default_branch.trim())
            .filter(|b| !b.is_empty());
        let clean_base = base_branch.trim();
        let target_branch = if !clean_base.is_empty() {
            clean_base.to_string()
        } else if let Some(default_b) = repo_default_branch {
            default_b.to_string()
        } else {
            "main".to_string()
        };

        let clean_title = session_title.trim();
        let title_draft = if !clean_title.is_empty() {
            clean_title.to_string()
        } else {
            clean_source.clone()
        };

        let body_draft = if !clean_source.is_empty() {
            format!(
                "Created from isolated worktree session (`{clean_source}` → `{target_branch}`)."
            )
        } else {
            String::new()
        };

        self.notice = None;
        self.detail_error = None;
        self.create_pr_form = Some(GitForgeCreatePrState {
            repo_id: resolved_repo_id,
            repo_root: repo_root.trim().to_string(),
            worktree_path: worktree_path.trim().to_string(),
            source_branch: clean_source,
            target_branch,
            title_draft,
            body_draft,
            draft: false,
            push_before_create: true,
            busy: false,
            error: None,
        });
    }

    /// Closes the PR/MR creation form without touching PR list or merge state.
    pub fn close_create_pr_form(&mut self) {
        self.create_pr_form = None;
    }

    /// Validates whether the active PR/MR creation form can be submitted to `GitForgeManager::create_pr`.
    pub fn can_submit_create_pr(&self) -> Result<(), &'static str> {
        let Some(form) = self.create_pr_form.as_ref() else {
            return Err("No PR/MR creation form is open");
        };
        if form.busy {
            return Err("PR/MR creation is already in progress");
        }
        if form
            .repo_id
            .as_deref()
            .is_none_or(|rid| rid.trim().is_empty())
        {
            return Err("Select a watched repository first");
        }
        if form.title_draft.trim().is_empty() {
            return Err("Title is required");
        }
        let source = form.source_branch.trim();
        let target = form.target_branch.trim();
        if source.is_empty() || target.is_empty() {
            return Err("Source and target branches are required");
        }
        if source == target {
            return Err("Source and target branches must be different");
        }
        Ok(())
    }

    /// Clears sensitive PAT draft input (always called when submitting or closing modal).
    pub fn clear_sensitive_drafts(&mut self) {
        self.new_account_token_draft.clear();
    }

    /// Resets the Create Remote Repo form to sensible defaults (private=true, watch=true).
    pub fn reset_create_repo_form(&mut self) {
        self.create_repo_namespace.clear();
        self.create_repo_name_draft.clear();
        self.create_repo_desc_draft.clear();
        self.create_repo_private = true;
        self.create_repo_auto_init = false;
        self.create_repo_watch = true;
    }

    /// Resets transient modal messages/drafts when opening the Accounts & Repos modal.
    pub fn reset_accounts_modal(&mut self, tab: GitForgeAccountsTab) {
        self.accounts_tab = tab;
        self.editing_account_id = None;
        self.clear_sensitive_drafts();
        self.modal_error = None;
        self.modal_notice = None;
        self.last_created_repo_url = None;
        self.reset_create_repo_form();
        if self.picker_account_id.is_none()
            && let Some(first) = self.accounts.first()
        {
            self.picker_account_id = Some(first.id.clone());
        }
    }

    /// Opens the merge confirmation dialog for `pr`.
    pub fn open_merge_dialog(
        &mut self,
        pr: PullRequestSummary,
        allowed_methods: Option<Vec<String>>,
        can_delete_branch: Option<bool>,
    ) {
        let methods = match allowed_methods {
            Some(list) if !list.is_empty() => list,
            _ => default_merge_methods(pr.provider),
        };
        let selected_method = methods
            .first()
            .cloned()
            .unwrap_or_else(|| "merge".to_string());
        let can_del = can_delete_branch.unwrap_or(true);
        self.merge_dialog = Some(GitForgeMergeDialogState {
            pr,
            allowed_methods: methods,
            selected_method,
            can_delete_branch: can_del,
            delete_branch: can_del,
            commit_message_draft: String::new(),
            busy: false,
            error: None,
        });
    }

    /// Opens the GitLab cherry-pick dialog for a merged MR.
    pub fn open_cherry_pick_dialog(&mut self, pr: PullRequestSummary) {
        self.cherry_pick_dialog = Some(GitForgeCherryPickDialogState {
            pr,
            branches: Vec::new(),
            branches_loading: true,
            branch_search_draft: String::new(),
            selected_branch: String::new(),
            create_merge_request: true,
            busy: false,
            error: None,
        });
    }

    /// Applies loaded branches to the active cherry-pick dialog, auto-selecting the first eligible target.
    pub fn set_cherry_pick_branches(&mut self, branches: Vec<RepoBranch>) {
        if let Some(dialog) = &mut self.cherry_pick_dialog {
            dialog.branches_loading = false;
            if dialog.selected_branch.is_empty()
                && let Some(first) = branches.iter().find(|b| b.name != dialog.pr.target_branch)
            {
                dialog.selected_branch = first.name.clone();
            }
            dialog.branches = branches;
        }
    }

    /// Returns branches matching the current search draft in the cherry-pick dialog.
    pub fn filtered_cherry_pick_branches(&self) -> Vec<&RepoBranch> {
        let Some(dialog) = &self.cherry_pick_dialog else {
            return Vec::new();
        };
        let needle = dialog.branch_search_draft.trim().to_ascii_lowercase();
        dialog
            .branches
            .iter()
            .filter(|b| needle.is_empty() || b.name.to_ascii_lowercase().contains(&needle))
            .collect()
    }

    /// Clears all PR/MR review, draft, inline composer, thread reply, and review modal state
    /// without affecting the PR list, accounts, or watched repos.
    #[allow(dead_code)]
    pub fn clear_pr_review_state(&mut self) {
        self.review_warning = None;
        self.review_draft = None;
        self.draft_loading = false;
        self.draft_saving = false;
        self.inline_composer = None;
        self.replying_thread_id = None;
        self.thread_reply_draft.clear();
        self.thread_action_busy_id = None;
        self.agent_review_modal = None;
        self.submit_review_modal = None;
    }

    /// Returns `(total, included, human_count, agent_count, out_of_diff_included)` for the
    /// active PR/MR review draft.
    #[allow(dead_code)]
    pub fn draft_counts(&self) -> (usize, usize, usize, usize, usize) {
        let Some(draft) = self.review_draft.as_ref() else {
            return (0, 0, 0, 0, 0);
        };
        let mut total = 0usize;
        let mut included = 0usize;
        let mut human_count = 0usize;
        let mut agent_count = 0usize;
        let mut out_of_diff_included = 0usize;

        for comment in &draft.comments {
            total = total.saturating_add(1);
            if comment.included {
                included = included.saturating_add(1);
                if comment.out_of_diff {
                    out_of_diff_included = out_of_diff_included.saturating_add(1);
                }
            }
            match comment.source {
                PRDraftCommentSource::Human => {
                    human_count = human_count.saturating_add(1);
                }
                PRDraftCommentSource::Agent => {
                    agent_count = agent_count.saturating_add(1);
                }
            }
        }
        (
            total,
            included,
            human_count,
            agent_count,
            out_of_diff_included,
        )
    }

    /// Returns `true` when both `review_draft.head_sha` and `detail.summary.head_sha` are
    /// non-empty and differ (case-insensitively).
    #[allow(dead_code)]
    pub fn is_draft_stale(&self) -> bool {
        let Some(draft_sha) = self
            .review_draft
            .as_ref()
            .map(|d| d.head_sha.trim())
            .filter(|s| !s.is_empty())
        else {
            return false;
        };
        let Some(detail_sha) = self
            .detail
            .as_ref()
            .map(|d| d.summary.head_sha.trim())
            .filter(|s| !s.is_empty())
        else {
            return false;
        };
        !draft_sha.eq_ignore_ascii_case(detail_sha)
    }

    /// Returns `true` when the active PR/MR review draft has an agent review run in progress.
    #[allow(dead_code)]
    pub fn is_agent_review_running(&self) -> bool {
        self.review_draft
            .as_ref()
            .and_then(|d| d.agent_run.as_ref())
            .is_some_and(|run| run.status == PRAgentReviewStatus::Running)
    }

    /// Opens the inline comment composer anchored to `(file_path, old_path, line, side)`.
    /// Closes any active thread reply composer.
    #[allow(dead_code)]
    pub fn open_inline_composer(
        &mut self,
        file_path: impl Into<String>,
        old_path: impl Into<String>,
        line: u32,
        side: ReviewLineSide,
    ) {
        self.replying_thread_id = None;
        self.thread_reply_draft.clear();
        self.inline_composer = Some(GitForgeInlineComposerState {
            file_path: file_path.into().trim().to_string(),
            old_path: old_path.into().trim().to_string(),
            line,
            side,
            editing_comment_id: None,
            body_draft: String::new(),
        });
    }

    /// Opens the inline composer prefilled for editing an existing draft comment by ID.
    /// Leaves the existing composer untouched and returns `false` if not found.
    #[allow(dead_code)]
    pub fn open_edit_draft_comment(&mut self, comment_id: &str) -> bool {
        let target_id = comment_id.trim();
        if target_id.is_empty() {
            return false;
        }
        let Some(comment) = self
            .review_draft
            .as_ref()
            .and_then(|d| d.comments.iter().find(|c| c.id == target_id))
            .cloned()
        else {
            return false;
        };
        self.replying_thread_id = None;
        self.thread_reply_draft.clear();
        self.inline_composer = Some(GitForgeInlineComposerState {
            file_path: comment.file_path,
            old_path: comment.old_path,
            line: comment.line,
            side: comment.side,
            editing_comment_id: Some(comment.id),
            body_draft: comment.body,
        });
        true
    }

    /// Closes the active inline diff comment composer.
    #[allow(dead_code)]
    pub fn close_inline_composer(&mut self) {
        self.inline_composer = None;
    }

    /// Opens the reply composer for a remote review thread, closing any active inline composer.
    #[allow(dead_code)]
    pub fn open_thread_reply(&mut self, thread_id: impl Into<String>) {
        let clean = thread_id.into().trim().to_string();
        if clean.is_empty() {
            return;
        }
        self.inline_composer = None;
        self.replying_thread_id = Some(clean);
        self.thread_reply_draft.clear();
    }

    /// Closes the active thread reply composer and clears its draft text.
    #[allow(dead_code)]
    pub fn close_thread_reply(&mut self) {
        self.replying_thread_id = None;
        self.thread_reply_draft.clear();
    }

    /// Validates whether the active thread reply draft can be submitted.
    #[allow(dead_code)]
    pub fn can_submit_thread_reply(&self) -> Result<(), &'static str> {
        let Some(tid) = self
            .replying_thread_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Err("No review thread selected for reply");
        };
        if self.thread_action_busy_id.as_deref() == Some(tid) {
            return Err("Thread action is already in progress");
        }
        if self.thread_reply_draft.trim().is_empty() {
            return Err("Reply body is required");
        }
        Ok(())
    }

    fn ensure_review_draft_mut(&mut self) -> &mut PRReviewDraft {
        let detail_head_sha = self
            .detail
            .as_ref()
            .map(|d| d.summary.head_sha.trim().to_string())
            .unwrap_or_default();
        self.review_draft.get_or_insert_with(|| PRReviewDraft {
            head_sha: detail_head_sha,
            ..PRReviewDraft::default()
        })
    }

    /// Optimistically inserts a new human draft comment or updates an existing comment by ID.
    /// When updating an existing comment, its `source`, `severity`, `included`, `out_of_diff`,
    /// and `created_at` fields are preserved.
    #[allow(dead_code)]
    pub fn upsert_human_draft_comment(
        &mut self,
        comment_id: Option<&str>,
        file_path: impl Into<String>,
        old_path: impl Into<String>,
        line: u32,
        side: ReviewLineSide,
        body: impl Into<String>,
    ) -> Result<PRDraftComment, &'static str> {
        let clean_file = file_path.into().trim().to_string();
        if clean_file.is_empty() {
            return Err("File path is required");
        }
        if line == 0 {
            return Err("Line number must be greater than 0");
        }
        let clean_body = body.into().trim().to_string();
        if clean_body.is_empty() {
            return Err("Comment body is required");
        }
        let clean_old = old_path.into().trim().to_string();
        let requested_id = comment_id.map(str::trim).filter(|id| !id.is_empty());

        let draft = self.ensure_review_draft_mut();
        if let Some(target_id) = requested_id
            && let Some(existing) = draft.comments.iter_mut().find(|c| c.id == target_id)
        {
            existing.file_path = clean_file;
            existing.old_path = clean_old;
            existing.line = line;
            existing.side = side;
            existing.body = clean_body;
            return Ok(existing.clone());
        }

        let new_id = requested_id
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| next_local_draft_comment_id(&draft.comments));
        let comment = PRDraftComment {
            id: new_id,
            file_path: clean_file,
            old_path: clean_old,
            line,
            side,
            body: clean_body,
            source: PRDraftCommentSource::Human,
            severity: PRDraftSeverity::Info,
            included: true,
            out_of_diff: false,
            created_at: 0,
        };
        draft.comments.push(comment.clone());
        Ok(comment)
    }

    /// Commits the open inline composer into `review_draft` and closes the composer on success.
    #[allow(dead_code)]
    pub fn commit_inline_composer(&mut self) -> Result<PRDraftComment, &'static str> {
        let Some(composer) = self.inline_composer.clone() else {
            return Err("Inline composer is not open");
        };
        let saved = self.upsert_human_draft_comment(
            composer.editing_comment_id.as_deref(),
            composer.file_path,
            composer.old_path,
            composer.line,
            composer.side,
            composer.body_draft,
        )?;
        self.inline_composer = None;
        Ok(saved)
    }

    /// Toggles `included` for the staged draft comment with `comment_id`, returning the new state.
    #[allow(dead_code)]
    pub fn toggle_draft_comment_included(&mut self, comment_id: &str) -> Option<bool> {
        let target_id = comment_id.trim();
        let draft = self.review_draft.as_mut()?;
        let comment = draft.comments.iter_mut().find(|c| c.id == target_id)?;
        comment.included = !comment.included;
        Some(comment.included)
    }

    /// Removes a staged draft comment by ID. Closes the inline composer if it was editing it.
    #[allow(dead_code)]
    pub fn delete_draft_comment(&mut self, comment_id: &str) -> bool {
        let target_id = comment_id.trim();
        let Some(draft) = self.review_draft.as_mut() else {
            return false;
        };
        let before = draft.comments.len();
        draft.comments.retain(|c| c.id != target_id);
        let removed = draft.comments.len() < before;
        if removed
            && self
                .inline_composer
                .as_ref()
                .and_then(|c| c.editing_comment_id.as_deref())
                == Some(target_id)
        {
            self.inline_composer = None;
        }
        removed
    }

    fn find_file_diff(&self, file_path: &str) -> Option<&SessionFileDiff> {
        if let Some(diff) = self.file_diffs.get(file_path) {
            return Some(diff);
        }
        let target = normalize_review_path(file_path);
        if target.is_empty() {
            return None;
        }
        self.file_diffs
            .iter()
            .find(|(k, _)| normalize_review_path(k) == target)
            .map(|(_, diff)| diff)
    }

    fn is_thread_anchored_for_file(
        &self,
        file_path: &str,
        thread: &PullRequestReviewThread,
    ) -> bool {
        if thread.line == 0 || thread.is_outdated {
            return false;
        }
        match self.find_file_diff(file_path) {
            Some(diff) => diff_contains_anchor(diff, thread.line, thread.side),
            None => true,
        }
    }

    fn is_draft_anchored_for_file(&self, file_path: &str, comment: &PRDraftComment) -> bool {
        if comment.line == 0 || comment.out_of_diff {
            return false;
        }
        match self.find_file_diff(file_path) {
            Some(diff) => diff_contains_anchor(diff, comment.line, comment.side),
            None => true,
        }
    }

    /// Returns remote review threads anchored cleanly to `(file_path, line, side)`.
    #[allow(dead_code)]
    pub fn threads_for_file_line(
        &self,
        file_path: &str,
        line: u32,
        side: ReviewLineSide,
    ) -> Vec<&PullRequestReviewThread> {
        if line == 0 {
            return Vec::new();
        }
        let Some(detail) = self.detail.as_ref() else {
            return Vec::new();
        };
        detail
            .review_threads
            .iter()
            .filter(|t| {
                matches_review_file_path(&t.file_path, &t.old_path, file_path)
                    && t.line == line
                    && t.side == side
                    && self.is_thread_anchored_for_file(file_path, t)
            })
            .collect()
    }

    /// Returns remote review threads for `file_path` that cannot be anchored to a visible diff line
    /// (outdated, `line == 0`, or missing from the loaded `SessionFileDiff`).
    #[allow(dead_code)]
    pub fn unanchored_threads_for_file(&self, file_path: &str) -> Vec<&PullRequestReviewThread> {
        let Some(detail) = self.detail.as_ref() else {
            return Vec::new();
        };
        detail
            .review_threads
            .iter()
            .filter(|t| {
                matches_review_file_path(&t.file_path, &t.old_path, file_path)
                    && !self.is_thread_anchored_for_file(file_path, t)
            })
            .collect()
    }

    /// Returns staged draft comments anchored cleanly to `(file_path, line, side)`.
    #[allow(dead_code)]
    pub fn drafts_for_file_line(
        &self,
        file_path: &str,
        line: u32,
        side: ReviewLineSide,
    ) -> Vec<&PRDraftComment> {
        if line == 0 {
            return Vec::new();
        }
        let Some(draft) = self.review_draft.as_ref() else {
            return Vec::new();
        };
        draft
            .comments
            .iter()
            .filter(|c| {
                matches_review_file_path(&c.file_path, &c.old_path, file_path)
                    && c.line == line
                    && c.side == side
                    && self.is_draft_anchored_for_file(file_path, c)
            })
            .collect()
    }

    /// Returns staged draft comments for `file_path` that cannot be anchored to a visible diff line
    /// (`out_of_diff`, `line == 0`, or missing from the loaded `SessionFileDiff`).
    #[allow(dead_code)]
    pub fn unanchored_drafts_for_file(&self, file_path: &str) -> Vec<&PRDraftComment> {
        let Some(draft) = self.review_draft.as_ref() else {
            return Vec::new();
        };
        draft
            .comments
            .iter()
            .filter(|c| {
                matches_review_file_path(&c.file_path, &c.old_path, file_path)
                    && !self.is_draft_anchored_for_file(file_path, c)
            })
            .collect()
    }

    /// Returns thread and staged draft comment counts for `file_path`.
    #[allow(dead_code)]
    pub fn file_review_counts(&self, file_path: &str) -> GitForgeFileReviewCounts {
        let mut counts = GitForgeFileReviewCounts::default();
        if let Some(detail) = self.detail.as_ref() {
            for thread in &detail.review_threads {
                if matches_review_file_path(&thread.file_path, &thread.old_path, file_path) {
                    if thread.is_resolved {
                        counts.resolved_threads = counts.resolved_threads.saturating_add(1);
                    } else {
                        counts.unresolved_threads = counts.unresolved_threads.saturating_add(1);
                    }
                }
            }
        }
        if let Some(draft) = self.review_draft.as_ref() {
            for comment in &draft.comments {
                if matches_review_file_path(&comment.file_path, &comment.old_path, file_path) {
                    counts.draft_comments = counts.draft_comments.saturating_add(1);
                    if comment.included {
                        counts.included_draft_comments =
                            counts.included_draft_comments.saturating_add(1);
                    }
                }
            }
        }
        counts
    }

    /// Opens the "Ask Agent to Review" modal initialized with optional defaults.
    pub fn open_agent_review_modal(
        &mut self,
        default_agent: Option<String>,
        default_model: Option<String>,
    ) {
        let agent = normalize_optional_str(default_agent);
        let model = if agent.is_some() {
            normalize_optional_str(default_model)
        } else {
            None
        };
        self.agent_review_modal = Some(GitForgeAgentReviewModalState {
            agent,
            model,
            focus_preset: ReviewFocusPreset::default(),
            extra_instructions: String::new(),
            busy: false,
            error: None,
        });
    }

    /// Closes the "Ask Agent to Review" modal.
    pub fn close_agent_review_modal(&mut self) {
        self.agent_review_modal = None;
    }

    /// Validates whether the active agent review modal can start a new review run.
    #[allow(dead_code)]
    pub fn can_submit_agent_review(&self) -> Result<(), &'static str> {
        let Some(modal) = self.agent_review_modal.as_ref() else {
            return Err("No agent review modal is open");
        };
        if self.is_agent_review_running() {
            return Err("An agent review is already running");
        }
        modal.can_submit()
    }

    /// Opens the "Submit Review" modal seeded from the active `review_draft` when present.
    pub fn open_submit_review_modal(&mut self) {
        let (verdict, overall_body_draft) = match self.review_draft.as_ref() {
            Some(draft) => (draft.verdict, draft.overall_body.clone()),
            None => (PRReviewVerdict::default(), String::new()),
        };
        self.submit_review_modal = Some(GitForgeSubmitReviewState {
            verdict,
            overall_body_draft,
            busy: false,
            error: None,
        });
    }

    /// Closes the "Submit Review" modal without altering `review_draft`.
    pub fn close_submit_review_modal(&mut self) {
        self.submit_review_modal = None;
    }

    /// Validates whether the active submit review modal can submit against the current draft.
    #[allow(dead_code)]
    pub fn can_submit_review(&self) -> Result<(), &'static str> {
        let Some(modal) = self.submit_review_modal.as_ref() else {
            return Err("No submit review modal is open");
        };
        if self.draft_saving {
            return Err("Review draft is currently saving");
        }
        let (_, included, _, _, _) = self.draft_counts();
        modal.can_submit(included)
    }
}

fn normalize_optional_str(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn normalize_review_path(path: &str) -> &str {
    path.trim().trim_start_matches("./")
}

fn matches_review_file_path(
    item_file_path: &str,
    item_old_path: &str,
    target_file_path: &str,
) -> bool {
    let norm_target = normalize_review_path(target_file_path);
    if norm_target.is_empty() {
        return false;
    }
    let norm_file = normalize_review_path(item_file_path);
    if !norm_file.is_empty() {
        return norm_file == norm_target;
    }
    normalize_review_path(item_old_path) == norm_target
}

fn diff_contains_anchor(diff: &SessionFileDiff, line: u32, side: ReviewLineSide) -> bool {
    if line == 0 {
        return false;
    }
    diff.hunks.iter().any(|hunk| {
        hunk.lines.iter().any(|dl| match side {
            ReviewLineSide::Old => dl.old_line == line,
            ReviewLineSide::New => dl.new_line == line,
        })
    })
}

fn next_local_draft_comment_id(comments: &[PRDraftComment]) -> String {
    let mut seq = comments.len().saturating_add(1);
    loop {
        let candidate = format!("draft-{seq}");
        if !comments.iter().any(|c| c.id == candidate) {
            return candidate;
        }
        seq = seq.saturating_add(1);
    }
}

/// Default merge methods offered when opening Merge from a list card summary.
pub fn default_merge_methods(provider: GitProvider) -> Vec<String> {
    match provider {
        GitProvider::Gitlab => vec!["merge".to_string(), "squash".to_string()],
        GitProvider::Github => vec![
            "merge".to_string(),
            "squash".to_string(),
            "rebase".to_string(),
        ],
    }
}

/// Checks whether quick-merging `pr` should be enabled in the UI.
pub fn can_quick_merge_pr(pr: &PullRequestSummary) -> Result<(), &'static str> {
    if !pr.state.eq_ignore_ascii_case("open") {
        return Err("PR/MR is no longer open");
    }
    if pr.draft {
        return Err("Cannot merge a draft PR/MR");
    }
    if pr.mergeable.eq_ignore_ascii_case("conflicting") {
        return Err("Has merge conflicts");
    }
    Ok(())
}

/// Builds the `(binary, args)` pair for explicitly importing a token from `gh` or `glab` CLI.
/// Passes `--hostname <host>` when `base_url` points at a non-default Enterprise/self-hosted host.
pub fn parse_cli_token_args(provider: GitProvider, base_url: &str) -> (&'static str, Vec<String>) {
    let bin = match provider {
        GitProvider::Github => "gh",
        GitProvider::Gitlab => "glab",
    };
    let mut args = vec!["auth".to_string(), "token".to_string()];
    let trimmed = base_url.trim();
    if !trimmed.is_empty() {
        let host = trimmed
            .split("://")
            .nth(1)
            .unwrap_or(trimmed)
            .split('/')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let is_default = match provider {
            GitProvider::Github => {
                host.is_empty() || host == "github.com" || host == "api.github.com"
            }
            GitProvider::Gitlab => host.is_empty() || host == "gitlab.com",
        };
        if !is_default {
            args.push("--hostname".to_string());
            args.push(host);
        }
    }
    (bin, args)
}

/// Returns `"!"` for GitLab MRs and `"#"` for GitHub PRs.
pub fn pr_number_prefix(provider: GitProvider) -> &'static str {
    match provider {
        GitProvider::Gitlab => "!",
        GitProvider::Github => "#",
    }
}

/// Returns the short repository name (segment after the last `'/'`) for compact UI labels.
pub fn short_repo_name(full_name: &str) -> &str {
    let trimmed = full_name.trim().trim_end_matches('/');
    trimmed
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(trimmed)
}

/// Extracts a 1-character uppercase initial from an author handle/name for compact avatars.
pub fn author_initial(author: &str) -> String {
    let trimmed = author.trim().trim_start_matches('@');
    trimmed
        .chars()
        .next()
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "?".to_string())
}

/// Normalizes PR/MR markdown bodies coming from GitHub/GitLab APIs:
/// converts HTML `<br>`, `<br/>`, `<br />` tags (case-insensitive) into newlines
/// and ensures list items like `\n- item` or `\n* item` render cleanly in Markdown.
pub fn normalize_pr_body_markdown(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let lower = raw.to_ascii_lowercase();
    let bytes = raw.as_bytes();
    let lbytes = lower.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if lbytes[i] == b'<' {
            // Check for <br>, <br/>, <br />, etc.
            if lbytes[i..].starts_with(b"<br") {
                let mut j = i + 3;
                while j < lbytes.len() && (lbytes[j] == b' ' || lbytes[j] == b'\t') {
                    j += 1;
                }
                if j < lbytes.len() && lbytes[j] == b'/' {
                    j += 1;
                    while j < lbytes.len() && (lbytes[j] == b' ' || lbytes[j] == b'\t') {
                        j += 1;
                    }
                }
                if j < lbytes.len() && lbytes[j] == b'>' {
                    out.push('\n');
                    i = j + 1;
                    continue;
                }
            }
            // Strip HTML comments <!-- ... -->
            if lbytes[i..].starts_with(b"<!--")
                && let Some(end) = lower[i + 4..].find("-->")
            {
                i = i + 4 + end + 3;
                continue;
            }
        }
        let ch = raw[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }

    // Collapse excessive blank lines (3+ consecutive newlines -> 2).
    let mut cleaned = String::with_capacity(out.len());
    let mut newline_run = 0usize;
    for ch in out.chars() {
        if ch == '\r' {
            continue;
        }
        if ch == '\n' {
            newline_run = newline_run.saturating_add(1);
            if newline_run <= 2 {
                cleaned.push('\n');
            }
        } else {
            newline_run = 0;
            cleaned.push(ch);
        }
    }

    cleaned.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_pr(provider: GitProvider, state: &str, draft: bool) -> PullRequestSummary {
        PullRequestSummary {
            id: "repo-1#12".to_string(),
            watched_repo_id: "repo-1".to_string(),
            account_id: "acc-1".to_string(),
            provider,
            repo_full_name: "team/app".to_string(),
            number: 12,
            title: "Add feature".to_string(),
            state: state.to_string(),
            draft,
            source_branch: "feat/x".to_string(),
            target_branch: "develop".to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn quick_merge_guard_blocks_draft_merged_and_conflicting() {
        assert!(can_quick_merge_pr(&sample_pr(GitProvider::Github, "open", false)).is_ok());
        assert!(can_quick_merge_pr(&sample_pr(GitProvider::Github, "open", true)).is_err());
        assert!(can_quick_merge_pr(&sample_pr(GitProvider::Gitlab, "merged", false)).is_err());

        let mut conflicting = sample_pr(GitProvider::Gitlab, "open", false);
        conflicting.mergeable = "conflicting".to_string();
        assert!(can_quick_merge_pr(&conflicting).is_err());
    }

    #[test]
    fn cherry_pick_dialog_auto_selects_first_non_target_branch_and_filters() {
        let mut ui = GitForgeUiState::default();
        ui.open_cherry_pick_dialog(sample_pr(GitProvider::Gitlab, "merged", false));
        ui.set_cherry_pick_branches(vec![
            RepoBranch {
                name: "develop".to_string(),
                default: true,
                protected: true,
            },
            RepoBranch {
                name: "staging".to_string(),
                default: false,
                protected: true,
            },
            RepoBranch {
                name: "release/2.0".to_string(),
                default: false,
                protected: false,
            },
        ]);

        let dialog = ui.cherry_pick_dialog.as_ref().unwrap();
        assert_eq!(dialog.selected_branch, "staging");
        assert!(dialog.create_merge_request);

        ui.cherry_pick_dialog.as_mut().unwrap().branch_search_draft = "rel".to_string();
        let filtered = ui.filtered_cherry_pick_branches();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].name, "release/2.0");
    }

    #[test]
    fn apply_snapshot_reconciles_deleted_filters_and_clears_sensitive_drafts() {
        let mut ui = GitForgeUiState {
            repo_filter_id: Some("repo-gone".to_string()),
            new_account_token_draft: "glpat_secret".to_string(),
            ..Default::default()
        };
        ui.apply_snapshot(GitForgeStateSnapshot {
            open_pr_count: 3,
            git_accounts: vec![GitAccountPublic {
                id: "acc-1".to_string(),
                provider: GitProvider::Github,
                label: "GH".to_string(),
                ..Default::default()
            }],
            watched_repos: vec![],
        });
        assert_eq!(ui.open_pr_count, 3);
        assert_eq!(ui.repo_filter_id, None);
        assert_eq!(ui.picker_account_id.as_deref(), Some("acc-1"));

        ui.reset_accounts_modal(GitForgeAccountsTab::Accounts);
        assert!(ui.new_account_token_draft.is_empty());
        assert!(ui.create_repo_private);
        assert!(ui.create_repo_watch);
        assert!(!ui.create_repo_auto_init);
    }

    #[test]
    fn parse_cli_token_args_handles_default_and_self_hosted_hosts() {
        assert_eq!(
            parse_cli_token_args(GitProvider::Github, ""),
            ("gh", vec!["auth".to_string(), "token".to_string()])
        );
        assert_eq!(
            parse_cli_token_args(GitProvider::Github, "https://github.com"),
            ("gh", vec!["auth".to_string(), "token".to_string()])
        );
        assert_eq!(
            parse_cli_token_args(GitProvider::Github, "https://git.corp.com/api/v3"),
            (
                "gh",
                vec![
                    "auth".to_string(),
                    "token".to_string(),
                    "--hostname".to_string(),
                    "git.corp.com".to_string(),
                ]
            )
        );
        assert_eq!(
            parse_cli_token_args(GitProvider::Gitlab, ""),
            ("glab", vec!["auth".to_string(), "token".to_string()])
        );
        assert_eq!(
            parse_cli_token_args(GitProvider::Gitlab, "https://gitlab.corp.local"),
            (
                "glab",
                vec![
                    "auth".to_string(),
                    "token".to_string(),
                    "--hostname".to_string(),
                    "gitlab.corp.local".to_string(),
                ]
            )
        );
    }

    #[test]
    fn short_repo_name_and_author_initial_extract_compact_labels() {
        assert_eq!(
            short_repo_name("hilab-2026/hilab-2006-web"),
            "hilab-2006-web"
        );
        assert_eq!(short_repo_name("group/sub/repo/"), "repo");
        assert_eq!(short_repo_name("solo-repo"), "solo-repo");
        assert_eq!(author_initial("@jamesduy"), "J");
        assert_eq!(author_initial("hungp"), "H");
        assert_eq!(author_initial("  "), "?");
    }

    #[test]
    fn toggle_sidebar_flips_independent_pr_sidebar_state() {
        let mut ui = GitForgeUiState::default();
        assert!(!ui.sidebar_collapsed);
        ui.toggle_sidebar();
        assert!(ui.sidebar_collapsed);
        ui.toggle_sidebar();
        assert!(!ui.sidebar_collapsed);
    }

    #[test]
    fn normalize_pr_body_markdown_converts_br_tags_and_strips_comments() {
        let raw = "**Gộp MR**<br><br>**Quan trọng:** sửa lỗi.<br />- mục 1<BR>- mục 2<!-- hidden --><br><br><br>Xong.";
        let got = normalize_pr_body_markdown(raw);
        assert_eq!(
            got,
            "**Gộp MR**\n\n**Quan trọng:** sửa lỗi.\n- mục 1\n- mục 2\n\nXong."
        );
    }

    fn sample_watched_repo(id: &str, full_name: &str, default_branch: &str) -> WatchedRepo {
        WatchedRepo {
            id: id.to_string(),
            full_name: full_name.to_string(),
            default_branch: default_branch.to_string(),
            provider: GitProvider::Github,
            ..Default::default()
        }
    }

    #[test]
    fn open_create_pr_from_worktree_prefills_branches_and_title() {
        let mut ui = GitForgeUiState {
            watched_repos: vec![
                sample_watched_repo("r1", "org/other", "main"),
                sample_watched_repo("r2", "org/app", "develop"),
            ],
            prs: vec![sample_pr(GitProvider::Github, "open", false)],
            ..Default::default()
        };

        ui.open_create_pr_from_worktree(
            "Implement worktree PR bridge",
            "/tmp/repo",
            "/tmp/repo/.worktrees/ad-session-123",
            "ad/session-123",
            "main",
            Some("r2".to_string()),
        );

        assert_eq!(ui.repo_filter_id.as_deref(), Some("r2"));
        assert_eq!(ui.prs.len(), 1);
        let form = ui.create_pr_form.as_ref().unwrap();
        assert_eq!(form.repo_id.as_deref(), Some("r2"));
        assert_eq!(form.repo_root, "/tmp/repo");
        assert_eq!(form.worktree_path, "/tmp/repo/.worktrees/ad-session-123");
        assert_eq!(form.source_branch, "ad/session-123");
        assert_eq!(form.target_branch, "main");
        assert_eq!(form.title_draft, "Implement worktree PR bridge");
        assert!(form.body_draft.contains("ad/session-123"));
        assert!(form.push_before_create);
        assert!(!form.draft);
        assert!(ui.can_submit_create_pr().is_ok());
    }

    #[test]
    fn open_create_pr_from_worktree_falls_back_to_branch_and_repo_default_branch() {
        let mut ui = GitForgeUiState {
            watched_repos: vec![sample_watched_repo("r1", "org/app", "develop")],
            ..Default::default()
        };

        ui.open_create_pr_from_worktree(
            "   ",
            "/tmp/repo",
            "/tmp/repo/.worktrees/ad-session-456",
            "feat/bridge",
            "",
            None,
        );

        let form = ui.create_pr_form.as_ref().unwrap();
        assert_eq!(form.repo_id.as_deref(), Some("r1"));
        assert_eq!(form.source_branch, "feat/bridge");
        assert_eq!(form.target_branch, "develop");
        assert_eq!(form.title_draft, "feat/bridge");
    }

    #[test]
    fn can_submit_create_pr_validates_required_fields_and_matching_branches() {
        let mut ui = GitForgeUiState::default();
        assert!(ui.can_submit_create_pr().is_err());

        ui.open_create_pr_from_worktree(
            "My PR",
            "/tmp/repo",
            "/tmp/wt",
            "feat/x",
            "main",
            Some("r1".to_string()),
        );
        assert!(ui.can_submit_create_pr().is_ok());

        ui.create_pr_form.as_mut().unwrap().target_branch = "feat/x".to_string();
        assert_eq!(
            ui.can_submit_create_pr(),
            Err("Source and target branches must be different")
        );

        ui.create_pr_form.as_mut().unwrap().target_branch = "main".to_string();
        ui.create_pr_form.as_mut().unwrap().title_draft = "  ".to_string();
        assert_eq!(ui.can_submit_create_pr(), Err("Title is required"));

        ui.create_pr_form.as_mut().unwrap().title_draft = "My PR".to_string();
        ui.create_pr_form.as_mut().unwrap().repo_id = None;
        assert_eq!(
            ui.can_submit_create_pr(),
            Err("Select a watched repository first")
        );
    }

    #[test]
    fn apply_snapshot_reconciles_create_pr_repo_id_and_close_preserves_prs() {
        let mut ui = GitForgeUiState {
            prs: vec![sample_pr(GitProvider::Github, "open", false)],
            ..Default::default()
        };
        ui.open_create_pr_from_worktree(
            "Bridge",
            "/tmp/repo",
            "/tmp/wt",
            "ad/session-9",
            "",
            Some("repo-deleted".to_string()),
        );

        ui.apply_snapshot(GitForgeStateSnapshot {
            open_pr_count: 1,
            git_accounts: vec![],
            watched_repos: vec![sample_watched_repo("r-new", "org/new", "trunk")],
        });

        let form = ui.create_pr_form.as_ref().unwrap();
        assert_eq!(form.repo_id.as_deref(), Some("r-new"));

        ui.close_create_pr_form();
        assert!(ui.create_pr_form.is_none());
        assert_eq!(ui.prs.len(), 1);
    }

    fn sample_detail_with_head(head_sha: &str) -> PullRequestDetail {
        let mut summary = sample_pr(GitProvider::Github, "open", false);
        summary.head_sha = head_sha.to_string();
        PullRequestDetail {
            summary,
            ..Default::default()
        }
    }

    fn sample_draft_comment(
        id: &str,
        file_path: &str,
        line: u32,
        side: ReviewLineSide,
        source: PRDraftCommentSource,
        included: bool,
        out_of_diff: bool,
    ) -> PRDraftComment {
        PRDraftComment {
            id: id.to_string(),
            file_path: file_path.to_string(),
            old_path: String::new(),
            line,
            side,
            body: format!("note {id}"),
            source,
            severity: PRDraftSeverity::Warning,
            included,
            out_of_diff,
            created_at: 1_700_000_000_000,
        }
    }

    #[test]
    fn draft_counts_returns_zero_when_absent_and_counts_human_agent_included_out_of_diff() {
        let mut ui = GitForgeUiState::default();
        assert_eq!(ui.draft_counts(), (0, 0, 0, 0, 0));

        ui.review_draft = Some(PRReviewDraft {
            head_sha: "abc123".to_string(),
            comments: vec![
                sample_draft_comment(
                    "c1",
                    "src/a.rs",
                    10,
                    ReviewLineSide::New,
                    PRDraftCommentSource::Human,
                    true,
                    false,
                ),
                sample_draft_comment(
                    "c2",
                    "src/a.rs",
                    20,
                    ReviewLineSide::Old,
                    PRDraftCommentSource::Agent,
                    true,
                    true,
                ),
                sample_draft_comment(
                    "c3",
                    "src/b.rs",
                    5,
                    ReviewLineSide::New,
                    PRDraftCommentSource::Agent,
                    false,
                    true,
                ),
                sample_draft_comment(
                    "c4",
                    "src/b.rs",
                    8,
                    ReviewLineSide::New,
                    PRDraftCommentSource::Human,
                    false,
                    false,
                ),
            ],
            ..Default::default()
        });

        assert_eq!(ui.draft_counts(), (4, 2, 2, 2, 1));
    }

    #[test]
    fn is_draft_stale_compares_head_shas_safely() {
        let mut ui = GitForgeUiState::default();
        assert!(!ui.is_draft_stale());

        ui.review_draft = Some(PRReviewDraft {
            head_sha: "  AbC123  ".to_string(),
            ..Default::default()
        });
        assert!(!ui.is_draft_stale());

        ui.detail = Some(sample_detail_with_head(""));
        assert!(!ui.is_draft_stale());

        ui.detail = Some(sample_detail_with_head("abc123"));
        assert!(!ui.is_draft_stale());

        ui.detail = Some(sample_detail_with_head("def456"));
        assert!(ui.is_draft_stale());

        ui.review_draft.as_mut().unwrap().head_sha = "   ".to_string();
        assert!(!ui.is_draft_stale());
    }

    #[test]
    fn inline_composer_open_edit_close_and_validation() {
        let mut ui = GitForgeUiState {
            review_draft: Some(PRReviewDraft {
                head_sha: "head-1".to_string(),
                comments: vec![sample_draft_comment(
                    "agent-1",
                    "src/lib.rs",
                    42,
                    ReviewLineSide::Old,
                    PRDraftCommentSource::Agent,
                    false,
                    false,
                )],
                ..Default::default()
            }),
            replying_thread_id: Some("thread-1".to_string()),
            thread_reply_draft: "wip reply".to_string(),
            ..Default::default()
        };

        // Opening an inline composer clears any active thread reply composer.
        ui.open_inline_composer("  src/main.rs  ", "  src/old.rs ", 12, ReviewLineSide::New);
        assert!(ui.replying_thread_id.is_none());
        assert!(ui.thread_reply_draft.is_empty());
        let composer = ui.inline_composer.as_ref().unwrap();
        assert!(!composer.is_editing());
        assert_eq!(composer.file_path, "src/main.rs");
        assert_eq!(composer.old_path, "src/old.rs");
        assert_eq!(composer.line, 12);
        assert_eq!(composer.side, ReviewLineSide::New);
        assert_eq!(composer.can_submit(), Err("Comment body is required"));

        ui.inline_composer.as_mut().unwrap().line = 0;
        assert_eq!(
            ui.inline_composer.as_ref().unwrap().can_submit(),
            Err("Line number must be greater than 0")
        );
        ui.inline_composer.as_mut().unwrap().file_path = "   ".to_string();
        assert_eq!(
            ui.inline_composer.as_ref().unwrap().can_submit(),
            Err("File path is required")
        );

        // Editing a missing comment leaves the existing composer untouched.
        assert!(!ui.open_edit_draft_comment("missing-id"));
        assert!(ui.inline_composer.is_some());
        assert!(!ui.inline_composer.as_ref().unwrap().is_editing());

        // Editing an existing comment populates all anchor and body fields.
        ui.replying_thread_id = Some("thread-2".to_string());
        ui.thread_reply_draft = "other reply".to_string();
        assert!(ui.open_edit_draft_comment("agent-1"));
        assert!(ui.replying_thread_id.is_none());
        assert!(ui.thread_reply_draft.is_empty());
        let editing = ui.inline_composer.as_ref().unwrap();
        assert!(editing.is_editing());
        assert_eq!(editing.editing_comment_id.as_deref(), Some("agent-1"));
        assert_eq!(editing.file_path, "src/lib.rs");
        assert_eq!(editing.line, 42);
        assert_eq!(editing.side, ReviewLineSide::Old);
        assert_eq!(editing.body_draft, "note agent-1");
        assert!(editing.can_submit().is_ok());

        ui.close_inline_composer();
        assert!(ui.inline_composer.is_none());
    }

    #[test]
    fn draft_comment_optimistic_mutators_upsert_toggle_delete_and_commit() {
        let mut ui = GitForgeUiState {
            detail: Some(sample_detail_with_head("sha-new")),
            ..Default::default()
        };

        assert_eq!(
            ui.commit_inline_composer(),
            Err("Inline composer is not open")
        );
        assert_eq!(
            ui.upsert_human_draft_comment(None, "", "", 1, ReviewLineSide::New, "ok"),
            Err("File path is required")
        );
        assert_eq!(
            ui.upsert_human_draft_comment(None, "a.rs", "", 0, ReviewLineSide::New, "ok"),
            Err("Line number must be greater than 0")
        );
        assert_eq!(
            ui.upsert_human_draft_comment(None, "a.rs", "", 1, ReviewLineSide::New, "  "),
            Err("Comment body is required")
        );
        assert!(ui.review_draft.is_none());

        // First insert creates review_draft anchored to detail.summary.head_sha.
        let first = ui
            .upsert_human_draft_comment(None, "src/a.rs", "", 10, ReviewLineSide::New, "First")
            .unwrap();
        assert_eq!(first.id, "draft-1");
        assert_eq!(first.source, PRDraftCommentSource::Human);
        assert_eq!(first.severity, PRDraftSeverity::Info);
        assert!(first.included);
        assert!(!first.out_of_diff);
        assert_eq!(
            ui.review_draft.as_ref().unwrap().head_sha,
            "sha-new".to_string()
        );

        // Existing head_sha must not be overwritten when detail head changes.
        ui.detail.as_mut().unwrap().summary.head_sha = "sha-newer".to_string();
        let second = ui
            .upsert_human_draft_comment(
                Some("agent-9"),
                "src/b.rs",
                "src/old_b.rs",
                22,
                ReviewLineSide::Old,
                "Second",
            )
            .unwrap();
        assert_eq!(second.id, "agent-9");
        assert_eq!(
            ui.review_draft.as_ref().unwrap().head_sha,
            "sha-new".to_string()
        );

        // Updating an existing comment preserves metadata flags (source, severity, included, out_of_diff, created_at).
        {
            let existing = ui
                .review_draft
                .as_mut()
                .unwrap()
                .comments
                .iter_mut()
                .find(|c| c.id == "agent-9")
                .unwrap();
            existing.source = PRDraftCommentSource::Agent;
            existing.severity = PRDraftSeverity::Critical;
            existing.included = false;
            existing.out_of_diff = true;
            existing.created_at = 12_345;
        }
        assert!(ui.open_edit_draft_comment("agent-9"));
        ui.inline_composer.as_mut().unwrap().body_draft = "Edited body".to_string();
        let committed = ui.commit_inline_composer().unwrap();
        assert!(ui.inline_composer.is_none());
        assert_eq!(committed.body, "Edited body");
        assert_eq!(committed.source, PRDraftCommentSource::Agent);
        assert_eq!(committed.severity, PRDraftSeverity::Critical);
        assert!(!committed.included);
        assert!(committed.out_of_diff);
        assert_eq!(committed.created_at, 12_345);

        // Avoids ID collisions even after deleting an earlier comment.
        assert_eq!(ui.toggle_draft_comment_included("draft-1"), Some(false));
        assert_eq!(ui.toggle_draft_comment_included("draft-1"), Some(true));
        assert_eq!(ui.toggle_draft_comment_included("missing"), None);

        // Deleting a comment currently being edited closes the inline composer.
        assert!(ui.open_edit_draft_comment("agent-9"));
        assert!(ui.delete_draft_comment("agent-9"));
        assert!(ui.inline_composer.is_none());
        assert!(!ui.delete_draft_comment("agent-9"));

        // Inserting again picks a unique ID.
        let third = ui
            .upsert_human_draft_comment(None, "src/c.rs", "", 3, ReviewLineSide::New, "Third")
            .unwrap();
        assert_eq!(third.id, "draft-2");
    }

    #[test]
    fn threads_and_drafts_per_line_and_unanchored_partition_and_file_counts() {
        use agent_desk_core::gitdiff::{DiffHunk, DiffLine, DiffLineType};

        let mut detail = sample_detail_with_head("sha-1");
        detail.review_threads = vec![
            PullRequestReviewThread {
                id: "t-anchored-new".to_string(),
                file_path: "./src/new.rs".to_string(),
                old_path: "src/old.rs".to_string(),
                line: 10,
                side: ReviewLineSide::New,
                is_resolved: false,
                is_outdated: false,
                ..Default::default()
            },
            PullRequestReviewThread {
                id: "t-outdated".to_string(),
                file_path: "src/new.rs".to_string(),
                line: 10,
                side: ReviewLineSide::New,
                is_resolved: true,
                is_outdated: true,
                ..Default::default()
            },
            PullRequestReviewThread {
                id: "t-missing-line".to_string(),
                file_path: "src/new.rs".to_string(),
                line: 99,
                side: ReviewLineSide::New,
                is_resolved: false,
                is_outdated: false,
                ..Default::default()
            },
            PullRequestReviewThread {
                id: "t-zero-line".to_string(),
                file_path: "src/new.rs".to_string(),
                line: 0,
                side: ReviewLineSide::Old,
                is_resolved: true,
                is_outdated: false,
                ..Default::default()
            },
            PullRequestReviewThread {
                id: "t-old-only".to_string(),
                file_path: "".to_string(),
                old_path: "src/old.rs".to_string(),
                line: 7,
                side: ReviewLineSide::Old,
                is_resolved: false,
                is_outdated: false,
                ..Default::default()
            },
        ];

        let mut file_diffs = HashMap::new();
        file_diffs.insert(
            "src/new.rs".to_string(),
            SessionFileDiff {
                path: "src/new.rs".to_string(),
                hunks: vec![DiffHunk {
                    header: "@@ -7,1 +10,1 @@".to_string(),
                    lines: vec![
                        DiffLine {
                            line_type: DiffLineType::Del,
                            old_line: 7,
                            new_line: 0,
                            content: "-old".to_string(),
                        },
                        DiffLine {
                            line_type: DiffLineType::Add,
                            old_line: 0,
                            new_line: 10,
                            content: "+new".to_string(),
                        },
                    ],
                }],
                ..Default::default()
            },
        );

        let ui = GitForgeUiState {
            detail: Some(detail),
            file_diffs,
            review_draft: Some(PRReviewDraft {
                head_sha: "sha-1".to_string(),
                comments: vec![
                    sample_draft_comment(
                        "d-anchored",
                        "src/new.rs",
                        10,
                        ReviewLineSide::New,
                        PRDraftCommentSource::Human,
                        true,
                        false,
                    ),
                    sample_draft_comment(
                        "d-out-of-diff",
                        "src/new.rs",
                        10,
                        ReviewLineSide::New,
                        PRDraftCommentSource::Agent,
                        true,
                        true,
                    ),
                    sample_draft_comment(
                        "d-missing-line",
                        "src/new.rs",
                        50,
                        ReviewLineSide::New,
                        PRDraftCommentSource::Agent,
                        false,
                        false,
                    ),
                    sample_draft_comment(
                        "d-old-file",
                        "src/old.rs",
                        7,
                        ReviewLineSide::Old,
                        PRDraftCommentSource::Human,
                        true,
                        false,
                    ),
                ],
                ..Default::default()
            }),
            ..Default::default()
        };

        let anchored_threads: Vec<&str> = ui
            .threads_for_file_line("src/new.rs", 10, ReviewLineSide::New)
            .into_iter()
            .map(|t| t.id.as_str())
            .collect();
        assert_eq!(anchored_threads, vec!["t-anchored-new"]);

        let unanchored_threads: Vec<&str> = ui
            .unanchored_threads_for_file("src/new.rs")
            .into_iter()
            .map(|t| t.id.as_str())
            .collect();
        assert_eq!(
            unanchored_threads,
            vec!["t-outdated", "t-missing-line", "t-zero-line"]
        );

        // Renamed thread (`src/old.rs -> src/new.rs`) must not leak onto `src/old.rs`.
        let old_threads: Vec<&str> = ui
            .threads_for_file_line("src/old.rs", 7, ReviewLineSide::Old)
            .into_iter()
            .map(|t| t.id.as_str())
            .collect();
        assert_eq!(old_threads, vec!["t-old-only"]);
        assert!(ui.unanchored_threads_for_file("src/old.rs").is_empty());

        let anchored_drafts: Vec<&str> = ui
            .drafts_for_file_line("src/new.rs", 10, ReviewLineSide::New)
            .into_iter()
            .map(|d| d.id.as_str())
            .collect();
        assert_eq!(anchored_drafts, vec!["d-anchored"]);

        let unanchored_drafts: Vec<&str> = ui
            .unanchored_drafts_for_file("src/new.rs")
            .into_iter()
            .map(|d| d.id.as_str())
            .collect();
        assert_eq!(unanchored_drafts, vec!["d-out-of-diff", "d-missing-line"]);

        let new_counts = ui.file_review_counts("src/new.rs");
        assert_eq!(new_counts.unresolved_threads, 2);
        assert_eq!(new_counts.resolved_threads, 2);
        assert_eq!(new_counts.total_threads(), 4);
        assert_eq!(new_counts.draft_comments, 3);
        assert_eq!(new_counts.included_draft_comments, 2);
        assert!(!new_counts.is_empty());

        let empty_counts = ui.file_review_counts("src/unknown.rs");
        assert!(empty_counts.is_empty());
        assert_eq!(empty_counts.total_threads(), 0);
    }

    #[test]
    fn agent_review_modal_open_setters_and_validation() {
        use agent_desk_core::gitforge::PRAgentReviewRun;

        let mut ui = GitForgeUiState::default();
        assert_eq!(
            ui.can_submit_agent_review(),
            Err("No agent review modal is open")
        );

        ui.open_agent_review_modal(Some("  ".to_string()), Some("gpt-5".to_string()));
        let modal = ui.agent_review_modal.as_ref().unwrap();
        assert!(modal.agent.is_none());
        assert!(modal.model.is_none());
        assert_eq!(ui.can_submit_agent_review(), Err("Select an agent first"));

        let modal = ui.agent_review_modal.as_mut().unwrap();
        modal.error = Some("old error".to_string());
        modal.set_agent(Some("codex".to_string()));
        assert!(modal.error.is_none());
        modal.set_model(Some(" gpt-5-codex ".to_string()));
        assert_eq!(modal.model.as_deref(), Some("gpt-5-codex"));

        // Changing agent clears the previously selected model.
        modal.set_agent(Some("claude".to_string()));
        assert!(modal.model.is_none());
        assert!(ui.can_submit_agent_review().is_ok());

        // Custom focus preset requires non-empty extra instructions.
        ui.agent_review_modal
            .as_mut()
            .unwrap()
            .set_focus_preset(ReviewFocusPreset::Custom);
        assert_eq!(
            ui.can_submit_agent_review(),
            Err("Enter custom review focus instructions")
        );
        ui.agent_review_modal
            .as_mut()
            .unwrap()
            .set_extra_instructions("Focus on SQL safety");
        assert!(ui.can_submit_agent_review().is_ok());

        // Busy modal or running agent review blocks submission.
        ui.agent_review_modal.as_mut().unwrap().busy = true;
        assert_eq!(
            ui.can_submit_agent_review(),
            Err("Agent review request is already in progress")
        );
        ui.agent_review_modal.as_mut().unwrap().busy = false;
        ui.review_draft = Some(PRReviewDraft {
            agent_run: Some(PRAgentReviewRun {
                run_id: "run-1".to_string(),
                status: PRAgentReviewStatus::Running,
                ..Default::default()
            }),
            ..Default::default()
        });
        assert!(ui.is_agent_review_running());
        assert_eq!(
            ui.can_submit_agent_review(),
            Err("An agent review is already running")
        );

        ui.close_agent_review_modal();
        assert!(ui.agent_review_modal.is_none());
    }

    #[test]
    fn submit_review_modal_seeding_and_verdict_validation() {
        let mut ui = GitForgeUiState::default();
        assert_eq!(
            ui.can_submit_review(),
            Err("No submit review modal is open")
        );

        // Seeds from empty defaults when no review_draft exists.
        ui.open_submit_review_modal();
        let modal = ui.submit_review_modal.as_ref().unwrap();
        assert_eq!(modal.verdict, PRReviewVerdict::Comment);
        assert!(modal.overall_body_draft.is_empty());
        assert_eq!(
            ui.can_submit_review(),
            Err("Add a review summary or include at least one inline comment")
        );

        ui.submit_review_modal
            .as_mut()
            .unwrap()
            .set_verdict(PRReviewVerdict::RequestChanges);
        assert_eq!(
            ui.can_submit_review(),
            Err("Add a review summary or include at least one inline comment to request changes")
        );

        ui.submit_review_modal
            .as_mut()
            .unwrap()
            .set_verdict(PRReviewVerdict::Approve);
        assert!(ui.can_submit_review().is_ok());

        // Included comment allows Comment and RequestChanges with empty overall body.
        ui.review_draft = Some(PRReviewDraft {
            head_sha: "sha-1".to_string(),
            verdict: PRReviewVerdict::RequestChanges,
            overall_body: "Needs fixes".to_string(),
            comments: vec![sample_draft_comment(
                "d1",
                "src/a.rs",
                4,
                ReviewLineSide::New,
                PRDraftCommentSource::Human,
                true,
                false,
            )],
            ..Default::default()
        });
        ui.open_submit_review_modal();
        assert_eq!(
            ui.submit_review_modal.as_ref().unwrap().verdict,
            PRReviewVerdict::RequestChanges
        );
        assert_eq!(
            ui.submit_review_modal.as_ref().unwrap().overall_body_draft,
            "Needs fixes"
        );
        ui.submit_review_modal
            .as_mut()
            .unwrap()
            .set_overall_body("   ");
        assert!(ui.can_submit_review().is_ok());

        // Saving draft or busy modal blocks submit.
        ui.draft_saving = true;
        assert_eq!(
            ui.can_submit_review(),
            Err("Review draft is currently saving")
        );
        ui.draft_saving = false;
        ui.submit_review_modal.as_mut().unwrap().busy = true;
        assert_eq!(
            ui.can_submit_review(),
            Err("Review submission is already in progress")
        );

        ui.close_submit_review_modal();
        assert!(ui.submit_review_modal.is_none());
        assert!(ui.review_draft.is_some());
    }

    #[test]
    fn thread_reply_and_clear_pr_review_state_transitions() {
        let mut ui = GitForgeUiState {
            prs: vec![sample_pr(GitProvider::Github, "open", false)],
            ..Default::default()
        };
        assert_eq!(
            ui.can_submit_thread_reply(),
            Err("No review thread selected for reply")
        );

        ui.open_inline_composer("src/a.rs", "", 3, ReviewLineSide::New);
        ui.open_thread_reply("  thread-7  ");
        assert!(ui.inline_composer.is_none());
        assert_eq!(ui.replying_thread_id.as_deref(), Some("thread-7"));
        assert_eq!(ui.can_submit_thread_reply(), Err("Reply body is required"));

        ui.thread_reply_draft = "Looks good".to_string();
        assert!(ui.can_submit_thread_reply().is_ok());

        ui.thread_action_busy_id = Some("thread-7".to_string());
        assert_eq!(
            ui.can_submit_thread_reply(),
            Err("Thread action is already in progress")
        );

        ui.close_thread_reply();
        assert!(ui.replying_thread_id.is_none());
        assert!(ui.thread_reply_draft.is_empty());

        ui.review_warning = Some("Partial failure warning".to_string());
        ui.review_draft = Some(PRReviewDraft::default());
        ui.draft_loading = true;
        ui.draft_saving = true;
        ui.open_inline_composer("src/a.rs", "", 3, ReviewLineSide::New);
        ui.open_thread_reply("thread-9");
        ui.thread_reply_draft = "reply".to_string();
        ui.thread_action_busy_id = Some("thread-9".to_string());
        ui.open_agent_review_modal(Some("codex".to_string()), None);
        ui.open_submit_review_modal();

        ui.clear_pr_review_state();
        assert!(ui.review_warning.is_none());
        assert!(ui.review_draft.is_none());
        assert!(!ui.draft_loading);
        assert!(!ui.draft_saving);
        assert!(ui.inline_composer.is_none());
        assert!(ui.replying_thread_id.is_none());
        assert!(ui.thread_reply_draft.is_empty());
        assert!(ui.thread_action_busy_id.is_none());
        assert!(ui.agent_review_modal.is_none());
        assert!(ui.submit_review_modal.is_none());
        assert_eq!(ui.prs.len(), 1);
    }
}
