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
}
