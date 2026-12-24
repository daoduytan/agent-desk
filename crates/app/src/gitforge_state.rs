use std::collections::{HashMap, HashSet};

use agent_desk_core::gitdiff::SessionFileDiff;
use agent_desk_core::gitforge::{
    GitAccountPublic, GitForgeStateSnapshot, GitNamespace, GitProvider, PullRequestDetail,
    PullRequestSummary, RemoteRepoCandidate, RepoBranch, WatchedRepo,
};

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
            Self::Open => "Đang mở",
            Self::Merged => "Đã merge",
            Self::All => "Tất cả",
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

/// Pure UI state for Desktop GitHub & GitLab PR/MR workspace and accounts modal
/// (100% unit-testable without GPUI / GPU).
#[derive(Debug, Clone, Default)]
pub struct GitForgeUiState {
    pub open_pr_count: usize,
    pub accounts: Vec<GitAccountPublic>,
    pub watched_repos: Vec<WatchedRepo>,

    pub state_filter: GitForgePrStateFilter,
    pub repo_filter_id: Option<String>,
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

    pub merge_dialog: Option<GitForgeMergeDialogState>,
    pub cherry_pick_dialog: Option<GitForgeCherryPickDialogState>,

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
        return Err("PR/MR không còn mở");
    }
    if pr.draft {
        return Err("Không thể merge bản nháp (Draft)");
    }
    if pr.mergeable.eq_ignore_ascii_case("conflicting") {
        return Err("Đang có xung đột (Conflict)");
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
}
