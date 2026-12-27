//! Pure, GPUI-free state structs for the desktop Git diff & workbench panel.
//!
//! All state transitions in this module are deterministic and unit-testable
//! without a window or GPU context.

#![allow(dead_code)]

use std::collections::HashMap;

use agent_desk_core::gitdiff::{DiffFileGroup, DiffLineType, SessionDiffSummary, SessionFileDiff};
use agent_desk_core::gitops::branches::{BranchInfo, DirtyWorkingTree};
use agent_desk_core::gitops::commit::CommitLogEntry;
use agent_desk_core::gitops::is_protected_branch;
use agent_desk_core::gitops::stash::StashEntry;
use agent_desk_core::review_prompt::{InlineReviewComment, ReviewFocusPreset, ReviewPromptInput};

/// Canonical display order for working-tree diff groups.
pub const DIFF_GROUP_ORDER: [DiffFileGroup; 3] = [
    DiffFileGroup::Staged,
    DiffFileGroup::Unstaged,
    DiffFileGroup::Untracked,
];

/// Display label for a working-tree [`DiffFileGroup`] header row.
pub fn diff_group_label(group: DiffFileGroup) -> &'static str {
    match group {
        DiffFileGroup::Staged => "Staged",
        DiffFileGroup::Unstaged => "Unstaged",
        DiffFileGroup::Untracked => "Untracked",
    }
}

/// Stored inline review comment with a stable per-session identifier for CRUD operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineReviewCommentEntry {
    pub id: u64,
    pub comment: InlineReviewComment,
}

impl InlineReviewCommentEntry {
    pub fn new(
        id: u64,
        file_path: impl Into<String>,
        line: u32,
        line_type: DiffLineType,
        body: impl Into<String>,
    ) -> Self {
        Self {
            id,
            comment: InlineReviewComment::new(file_path, line, line_type, body),
        }
    }
}

/// Target session mode for sending a code review request to a coding agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReviewSessionMode {
    #[default]
    CurrentSession,
    NewSession,
}

/// State for the dual-mode "Ask agent to review" modal.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReviewModalState {
    pub open: bool,
    pub mode: ReviewSessionMode,
    pub agent: Option<String>,
    pub model: Option<String>,
    pub focus_preset: ReviewFocusPreset,
    pub custom_prompt: String,
    pub overall_note: String,
    pub submitting: bool,
    pub error: Option<String>,
}

impl ReviewModalState {
    /// Opens the review modal, optionally initializing the mode, agent, and model.
    pub fn open(&mut self, mode: ReviewSessionMode, agent: Option<String>, model: Option<String>) {
        self.open = true;
        self.mode = mode;
        self.agent = agent;
        self.model = model;
        self.submitting = false;
        self.error = None;
    }

    /// Closes the modal and clears transient submission errors.
    pub fn close(&mut self) {
        self.open = false;
        self.submitting = false;
        self.error = None;
    }

    pub fn set_mode(&mut self, mode: ReviewSessionMode) {
        self.mode = mode;
        self.error = None;
    }

    pub fn set_agent(&mut self, agent: Option<String>) {
        let normalized = normalize_optional(agent);
        if self.agent != normalized {
            self.agent = normalized;
            self.model = None;
        }
        self.error = None;
    }

    pub fn set_model(&mut self, model: Option<String>) {
        self.model = normalize_optional(model);
        self.error = None;
    }

    pub fn set_focus_preset(&mut self, preset: ReviewFocusPreset) {
        self.focus_preset = preset;
        self.error = None;
    }

    pub fn set_custom_prompt(&mut self, prompt: impl Into<String>) {
        self.custom_prompt = prompt.into();
        self.error = None;
    }

    pub fn set_overall_note(&mut self, note: impl Into<String>) {
        self.overall_note = note.into();
        self.error = None;
    }

    /// Returns `true` when the modal has enough valid configuration to submit.
    pub fn can_submit(&self) -> bool {
        if self.submitting {
            return false;
        }
        if matches!(self.focus_preset, ReviewFocusPreset::Custom)
            && self.custom_prompt.trim().is_empty()
        {
            return false;
        }
        if matches!(self.mode, ReviewSessionMode::NewSession) && self.agent.is_none() {
            return false;
        }
        true
    }

    /// Builds a pure [`ReviewPromptInput`] from the modal configuration, diff, and comments.
    pub fn to_review_prompt_input(
        &self,
        diff: impl Into<String>,
        comments: Vec<InlineReviewComment>,
    ) -> ReviewPromptInput {
        let mut input = ReviewPromptInput::new(diff, self.focus_preset).with_comments(comments);
        if !self.custom_prompt.trim().is_empty() {
            input = input.with_custom_focus(self.custom_prompt.trim());
        }
        if !self.overall_note.trim().is_empty() {
            input = input.with_overall_note(self.overall_note.trim());
        }
        input
    }
}

/// Pending commit action awaiting explicit confirmation on a protected branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingProtectedAction {
    Commit,
    CommitAndPush,
}

/// Draft and safety state for the Git commit bar.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CommitBarState {
    pub draft_message: String,
    pub branch: Option<String>,
    pub is_protected_branch: bool,
    pub protected_branch_acknowledged: bool,
    pub pending_protected_action: Option<PendingProtectedAction>,
    pub generating_message: bool,
    pub committing: bool,
    pub pushing: bool,
    pub pulling: bool,
    pub error: Option<String>,
    pub status_message: Option<String>,
}

impl CommitBarState {
    /// Updates the current branch and recomputes protected-branch warning state.
    pub fn set_branch(&mut self, branch: Option<String>) {
        let normalized = normalize_optional(branch);
        if self.branch != normalized {
            self.branch = normalized;
            self.is_protected_branch = self.branch.as_deref().is_some_and(is_protected_branch);
            self.protected_branch_acknowledged = false;
            self.pending_protected_action = None;
        }
    }

    pub fn set_draft_message(&mut self, message: impl Into<String>) {
        self.draft_message = message.into();
        self.error = None;
    }

    pub fn acknowledge_protected_branch(&mut self, acknowledged: bool) {
        self.protected_branch_acknowledged = acknowledged;
        if acknowledged {
            self.pending_protected_action = None;
        }
    }

    /// Requests a protected-branch confirmation prompt for `action`.
    pub fn request_protected_confirmation(&mut self, action: PendingProtectedAction) {
        self.pending_protected_action = Some(action);
        self.error = None;
    }

    /// Dismisses any pending protected-branch confirmation prompt.
    pub fn cancel_protected_confirmation(&mut self) {
        self.pending_protected_action = None;
    }

    /// Returns `true` when committing or pushing requires an explicit protected-branch confirmation.
    pub fn needs_protected_branch_confirmation(&self) -> bool {
        self.is_protected_branch && !self.protected_branch_acknowledged
    }

    /// Returns `true` when the commit button should be enabled for `staged_count` staged files.
    pub fn can_commit(&self, staged_count: usize) -> bool {
        staged_count > 0
            && !self.draft_message.trim().is_empty()
            && !self.committing
            && !self.pushing
            && !self.generating_message
    }

    /// Returns `true` when the Commit & Push button should be enabled (never force-pushes).
    pub fn can_commit_and_push(&self, staged_count: usize) -> bool {
        self.can_commit(staged_count)
    }

    /// Clears the commit message draft and resets the protected-branch acknowledgement.
    pub fn clear_draft(&mut self) {
        self.draft_message.clear();
        self.protected_branch_acknowledged = false;
        self.pending_protected_action = None;
        self.error = None;
    }
}

/// Formats a concise warning message describing dirty working-tree changes blocking a branch switch.
pub fn format_dirty_tree_summary(dirty: &DirtyWorkingTree) -> String {
    let mut parts = Vec::new();
    if dirty.staged_count > 0 {
        parts.push(format!("{} staged", dirty.staged_count));
    }
    if dirty.unstaged_count > 0 {
        parts.push(format!("{} unstaged", dirty.unstaged_count));
    }
    if dirty.untracked_count > 0 {
        parts.push(format!("{} untracked", dirty.untracked_count));
    }
    if dirty.conflicted_count > 0 {
        parts.push(format!("{} conflicted", dirty.conflicted_count));
    }
    let summary = if parts.is_empty() {
        "uncommitted changes".to_string()
    } else {
        parts.join(", ")
    };
    format!(
        "Cannot switch to `{}` with dirty working tree ({summary}). Stash changes and switch?",
        dirty.target_branch
    )
}

/// Target of a destructive discard confirmation dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscardTarget {
    File {
        path: String,
        is_untracked: bool,
    },
    Hunk {
        path: String,
        hunk_idx: usize,
        header: String,
    },
    AllChanges,
}

/// Confirmation dialog state for discarding file, hunk, or working-tree changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscardConfirmDialog {
    pub target: DiscardTarget,
    pub submitting: bool,
    pub error: Option<String>,
}

impl DiscardConfirmDialog {
    pub fn for_file(path: impl Into<String>, is_untracked: bool) -> Self {
        Self {
            target: DiscardTarget::File {
                path: path.into(),
                is_untracked,
            },
            submitting: false,
            error: None,
        }
    }

    pub fn for_hunk(path: impl Into<String>, hunk_idx: usize, header: impl Into<String>) -> Self {
        Self {
            target: DiscardTarget::Hunk {
                path: path.into(),
                hunk_idx,
                header: header.into(),
            },
            submitting: false,
            error: None,
        }
    }

    pub fn for_all() -> Self {
        Self {
            target: DiscardTarget::AllChanges,
            submitting: false,
            error: None,
        }
    }

    pub fn title(&self) -> String {
        match &self.target {
            DiscardTarget::File {
                path,
                is_untracked: true,
            } => format!("Delete untracked file `{path}`?"),
            DiscardTarget::File {
                path,
                is_untracked: false,
            } => format!("Discard changes in `{path}`?"),
            DiscardTarget::Hunk { path, .. } => format!("Discard hunk in `{path}`?"),
            DiscardTarget::AllChanges => "Discard all working-tree changes?".to_string(),
        }
    }

    pub fn description(&self) -> &'static str {
        match &self.target {
            DiscardTarget::File {
                is_untracked: true, ..
            } => "This untracked file will be permanently removed from disk.",
            DiscardTarget::File {
                is_untracked: false,
                ..
            } => "Local unstaged modifications in this file will be reverted.",
            DiscardTarget::Hunk { .. } => {
                "Only this hunk will be reverted from your working tree. Staged changes and other hunks stay intact."
            }
            DiscardTarget::AllChanges => {
                "All unstaged modifications and untracked files will be discarded."
            }
        }
    }

    pub fn confirm_label(&self) -> &'static str {
        match &self.target {
            DiscardTarget::File {
                is_untracked: true, ..
            } => "Delete file",
            DiscardTarget::File {
                is_untracked: false,
                ..
            } => "Discard changes",
            DiscardTarget::Hunk { .. } => "Discard hunk",
            DiscardTarget::AllChanges => "Discard all",
        }
    }
}

/// State for the branch switcher popover and dirty-tree stash-and-switch prompt.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BranchSwitcherState {
    pub open: bool,
    pub filter: String,
    pub branches: Vec<BranchInfo>,
    pub loading: bool,
    pub switching: bool,
    pub creating: bool,
    pub new_branch_name: String,
    pub error: Option<String>,
    pub dirty_tree_prompt: Option<DirtyWorkingTree>,
}

impl BranchSwitcherState {
    pub fn open(&mut self) {
        self.open = true;
        self.error = None;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.filter.clear();
        self.error = None;
        self.dirty_tree_prompt = None;
    }

    pub fn set_branches(&mut self, branches: Vec<BranchInfo>) {
        self.branches = branches;
        self.loading = false;
        self.error = None;
    }

    pub fn set_filter(&mut self, filter: impl Into<String>) {
        self.filter = filter.into();
    }

    /// Returns branches matching the current case-insensitive substring filter.
    pub fn filtered_branches(&self) -> Vec<&BranchInfo> {
        let needle = self.filter.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return self.branches.iter().collect();
        }
        self.branches
            .iter()
            .filter(|branch| branch.name.to_ascii_lowercase().contains(&needle))
            .collect()
    }

    pub fn show_dirty_tree_prompt(&mut self, dirty: DirtyWorkingTree) {
        self.switching = false;
        self.dirty_tree_prompt = Some(dirty);
    }

    pub fn dismiss_dirty_tree_prompt(&mut self) {
        self.dirty_tree_prompt = None;
    }

    pub fn has_dirty_tree_prompt(&self) -> bool {
        self.dirty_tree_prompt.is_some()
    }
}

/// State for the Git stash list panel.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StashListState {
    pub open: bool,
    pub entries: Vec<StashEntry>,
    pub loading: bool,
    pub busy: bool,
    pub draft_message: String,
    pub include_untracked: bool,
    pub selected_ref: Option<String>,
    pub error: Option<String>,
}

impl StashListState {
    pub fn toggle_open(&mut self) -> bool {
        self.open = !self.open;
        if !self.open {
            self.error = None;
        }
        self.open
    }

    pub fn set_entries(&mut self, entries: Vec<StashEntry>) {
        self.entries = entries;
        self.loading = false;
        self.error = None;
        if let Some(selected) = self.selected_ref.as_deref()
            && !self.entries.iter().any(|entry| entry.reference == selected)
        {
            self.selected_ref = None;
        }
    }

    /// Selects a stash entry by reference (or clears selection when `None`).
    /// Returns `true` when the selection changed.
    pub fn select(&mut self, reference: Option<String>) -> bool {
        let next = reference.filter(|r| self.entries.iter().any(|entry| entry.reference == *r));
        if self.selected_ref == next {
            return false;
        }
        self.selected_ref = next;
        true
    }

    pub fn selected_entry(&self) -> Option<&StashEntry> {
        let reference = self.selected_ref.as_deref()?;
        self.entries
            .iter()
            .find(|entry| entry.reference == reference)
    }
}

/// State for the mini commit log viewer.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CommitLogState {
    pub open: bool,
    pub entries: Vec<CommitLogEntry>,
    pub loading: bool,
    pub selected_sha: Option<String>,
    pub error: Option<String>,
}

impl CommitLogState {
    pub fn toggle_open(&mut self) -> bool {
        self.open = !self.open;
        if !self.open {
            self.error = None;
        }
        self.open
    }

    pub fn set_entries(&mut self, entries: Vec<CommitLogEntry>) {
        self.entries = entries;
        self.loading = false;
        self.error = None;
        if let Some(selected) = self.selected_sha.as_deref()
            && !self.entries.iter().any(|entry| entry.sha == selected)
        {
            self.selected_sha = None;
        }
    }

    /// Selects a commit entry by full SHA (or clears selection when `None`).
    /// Returns `true` when the selection changed.
    pub fn select(&mut self, sha: Option<String>) -> bool {
        let next = sha.filter(|target| self.entries.iter().any(|entry| entry.sha == *target));
        if self.selected_sha == next {
            return false;
        }
        self.selected_sha = next;
        true
    }

    pub fn selected_entry(&self) -> Option<&CommitLogEntry> {
        let sha = self.selected_sha.as_deref()?;
        self.entries.iter().find(|entry| entry.sha == sha)
    }
}

/// Pending inline comment composer anchor inside the diff viewer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffCommentDraft {
    pub file_path: String,
    pub hunk_idx: usize,
    pub line_idx: usize,
    pub line: u32,
    pub line_type: DiffLineType,
    pub editing_comment_id: Option<u64>,
}

/// Resolves the best 1-based line anchor number for a diff line.
pub fn diff_line_anchor(line_type: DiffLineType, old_line: u32, new_line: u32) -> u32 {
    match line_type {
        DiffLineType::Del => {
            if old_line > 0 {
                old_line
            } else {
                new_line
            }
        }
        DiffLineType::Add | DiffLineType::Context => {
            if new_line > 0 {
                new_line
            } else {
                old_line
            }
        }
    }
}

/// Formats loaded unified diff patches (plus summary entries for unloaded files)
/// into diff context suitable for `build_review_prompt`.
pub fn format_diff_context_from_state(
    summary: &SessionDiffSummary,
    patches: &HashMap<String, SessionFileDiff>,
) -> String {
    let mut out = String::new();
    for file in &summary.files {
        if !out.is_empty() {
            out.push('\n');
        }
        if let Some(patch) = patches.get(&file.path)
            && !patch.hunks.is_empty()
        {
            let old_p = if file.old_path.is_empty() {
                file.path.as_str()
            } else {
                file.old_path.as_str()
            };
            out.push_str(&format!("diff --git a/{old_p} b/{}\n", file.path));
            for hunk in &patch.hunks {
                out.push_str(&hunk.header);
                out.push('\n');
                for line in &hunk.lines {
                    let prefix = match line.line_type {
                        DiffLineType::Add => '+',
                        DiffLineType::Del => '-',
                        DiffLineType::Context => ' ',
                    };
                    out.push(prefix);
                    out.push_str(&line.content);
                    out.push('\n');
                }
            }
        } else {
            out.push_str(&format!(
                "diff --git a/{} b/{} (+{} -{}, {:?})\n",
                file.path, file.path, file.additions, file.deletions, file.status
            ));
        }
    }
    out
}

/// Aggregate pure UI state for all Git workbench controls attached to a session.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GitWorkbenchState {
    pub review_modal: ReviewModalState,
    pub active_comment_draft: Option<DiffCommentDraft>,
    pub commit_bar: CommitBarState,
    pub discard_dialog: Option<DiscardConfirmDialog>,
    pub branch_switcher: BranchSwitcherState,
    pub stash_list: StashListState,
    pub commit_log: CommitLogState,
}

impl GitWorkbenchState {
    pub fn begin_comment_draft(
        &mut self,
        file_path: impl Into<String>,
        hunk_idx: usize,
        line_idx: usize,
        line: u32,
        line_type: DiffLineType,
    ) {
        self.active_comment_draft = Some(DiffCommentDraft {
            file_path: file_path.into(),
            hunk_idx,
            line_idx,
            line,
            line_type,
            editing_comment_id: None,
        });
    }

    pub fn begin_edit_comment_draft(
        &mut self,
        comment_id: u64,
        file_path: impl Into<String>,
        hunk_idx: usize,
        line_idx: usize,
        line: u32,
        line_type: DiffLineType,
    ) {
        self.active_comment_draft = Some(DiffCommentDraft {
            file_path: file_path.into(),
            hunk_idx,
            line_idx,
            line,
            line_type,
            editing_comment_id: Some(comment_id),
        });
    }

    pub fn clear_comment_draft(&mut self) {
        self.active_comment_draft = None;
    }

    pub fn open_discard_file(&mut self, path: impl Into<String>, is_untracked: bool) {
        self.discard_dialog = Some(DiscardConfirmDialog::for_file(path, is_untracked));
    }

    pub fn open_discard_hunk(
        &mut self,
        path: impl Into<String>,
        hunk_idx: usize,
        header: impl Into<String>,
    ) {
        self.discard_dialog = Some(DiscardConfirmDialog::for_hunk(path, hunk_idx, header));
    }

    pub fn open_discard_all(&mut self) {
        self.discard_dialog = Some(DiscardConfirmDialog::for_all());
    }

    pub fn dismiss_discard_dialog(&mut self) {
        self.discard_dialog = None;
    }
}

fn normalize_optional(value: Option<String>) -> Option<String> {
    value.and_then(|raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_desk_core::gitops::AheadBehind;

    fn sample_branch(name: &str, is_current: bool, is_protected: bool) -> BranchInfo {
        BranchInfo {
            name: name.to_string(),
            is_current,
            is_remote: false,
            upstream: None,
            ahead_behind: AheadBehind::default(),
            last_commit_oid: "abc1234".to_string(),
            last_commit_subject: "init".to_string(),
            is_protected,
        }
    }

    fn sample_stash(index: usize, reference: &str, message: &str) -> StashEntry {
        StashEntry {
            index,
            reference: reference.to_string(),
            branch: Some("feat/git".to_string()),
            message: message.to_string(),
            oid: format!("oid{index}"),
            timestamp: 1_700_000_000,
            date: "2026-12-27T00:00:00Z".to_string(),
        }
    }

    fn sample_commit(sha: &str, subject: &str) -> CommitLogEntry {
        CommitLogEntry {
            sha: sha.to_string(),
            short_sha: sha.chars().take(7).collect(),
            subject: subject.to_string(),
            author: "Dev".to_string(),
            author_email: "dev@example.com".to_string(),
            timestamp: 1_700_000_000,
            date: "2026-12-27T00:00:00Z".to_string(),
        }
    }

    #[test]
    fn group_order_and_labels_follow_staged_unstaged_untracked() {
        assert_eq!(
            DIFF_GROUP_ORDER,
            [
                DiffFileGroup::Staged,
                DiffFileGroup::Unstaged,
                DiffFileGroup::Untracked,
            ]
        );
        assert_eq!(diff_group_label(DiffFileGroup::Staged), "Staged");
        assert_eq!(diff_group_label(DiffFileGroup::Unstaged), "Unstaged");
        assert_eq!(diff_group_label(DiffFileGroup::Untracked), "Untracked");
    }

    #[test]
    fn review_modal_supports_dual_mode_agent_model_focus_and_prompt_building() {
        let mut modal = ReviewModalState::default();
        assert!(!modal.open);

        modal.open(
            ReviewSessionMode::CurrentSession,
            Some("antigravity".to_string()),
            Some("gemini-2.5-pro".to_string()),
        );
        assert!(modal.open);
        assert!(modal.can_submit());

        // Switching to NewSession without an agent disables submit.
        modal.set_mode(ReviewSessionMode::NewSession);
        modal.set_agent(None);
        assert!(!modal.can_submit());

        // Setting a new agent clears the stale model and re-enables submit.
        modal.set_agent(Some("codex".to_string()));
        assert_eq!(modal.model, None);
        assert!(modal.can_submit());
        modal.set_model(Some("o3".to_string()));

        // Custom preset requires non-blank custom prompt.
        modal.set_focus_preset(ReviewFocusPreset::Custom);
        assert!(!modal.can_submit());
        modal.set_custom_prompt("Check error handling");
        modal.set_overall_note("Be concise");
        assert!(modal.can_submit());

        let input = modal.to_review_prompt_input(
            "+fn ok() {}",
            vec![InlineReviewComment::new(
                "src/lib.rs",
                10,
                DiffLineType::Add,
                "Check overflow",
            )],
        );
        assert_eq!(input.focus_preset, ReviewFocusPreset::Custom);
        assert_eq!(input.custom_focus.as_deref(), Some("Check error handling"));
        assert_eq!(input.overall_note.as_deref(), Some("Be concise"));
        assert_eq!(input.comments.len(), 1);

        modal.close();
        assert!(!modal.open);
    }

    #[test]
    fn commit_bar_tracks_protected_branch_warning_and_commit_readiness() {
        let mut bar = CommitBarState::default();
        bar.set_branch(Some("main".to_string()));
        assert!(bar.is_protected_branch);
        assert!(bar.needs_protected_branch_confirmation());
        assert!(!bar.can_commit(1));

        bar.set_draft_message("feat: add workbench state");
        assert!(bar.can_commit(2));
        assert!(!bar.can_commit(0));

        bar.acknowledge_protected_branch(true);
        assert!(!bar.needs_protected_branch_confirmation());

        // Switching to another branch resets acknowledgement and updates protection.
        bar.set_branch(Some("feat/git-ui".to_string()));
        assert!(!bar.is_protected_branch);
        assert!(!bar.needs_protected_branch_confirmation());
        assert!(!bar.protected_branch_acknowledged);

        bar.set_branch(Some("master".to_string()));
        assert!(bar.is_protected_branch);
        assert!(bar.needs_protected_branch_confirmation());

        bar.clear_draft();
        assert_eq!(bar.draft_message, "");
        assert!(!bar.can_commit(2));
        assert!(!bar.can_commit_and_push(2));

        bar.request_protected_confirmation(PendingProtectedAction::CommitAndPush);
        assert_eq!(
            bar.pending_protected_action,
            Some(PendingProtectedAction::CommitAndPush)
        );
        bar.cancel_protected_confirmation();
        assert_eq!(bar.pending_protected_action, None);
    }

    #[test]
    fn format_dirty_tree_summary_lists_nonzero_counts() {
        let dirty = DirtyWorkingTree {
            current_branch: Some("main".to_string()),
            target_branch: "feat/ui".to_string(),
            staged_count: 1,
            unstaged_count: 2,
            untracked_count: 0,
            conflicted_count: 0,
        };
        let msg = format_dirty_tree_summary(&dirty);
        assert!(msg.contains("feat/ui"));
        assert!(msg.contains("1 staged"));
        assert!(msg.contains("2 unstaged"));
        assert!(!msg.contains("untracked"));
    }

    #[test]
    fn discard_confirmation_dialog_describes_file_untracked_and_all_targets() {
        let mut workbench = GitWorkbenchState::default();
        assert!(workbench.discard_dialog.is_none());

        workbench.open_discard_file("src/main.rs", false);
        let modified = workbench.discard_dialog.as_ref().expect("dialog open");
        assert!(modified.title().contains("Discard changes"));
        assert!(modified.title().contains("src/main.rs"));
        assert!(modified.description().contains("reverted"));
        assert_eq!(modified.confirm_label(), "Discard changes");

        workbench.open_discard_file("scratch.txt", true);
        let untracked = workbench.discard_dialog.as_ref().expect("dialog open");
        assert!(untracked.title().contains("Delete untracked file"));
        assert!(untracked.description().contains("permanently removed"));
        assert_eq!(untracked.confirm_label(), "Delete file");

        workbench.open_discard_hunk("src/lib.rs", 2, "@@ -10,3 +10,5 @@");
        let hunk = workbench.discard_dialog.as_ref().expect("dialog open");
        assert!(hunk.title().contains("Discard hunk"));
        assert!(hunk.title().contains("src/lib.rs"));
        assert!(hunk.description().contains("Only this hunk"));
        assert_eq!(hunk.confirm_label(), "Discard hunk");

        workbench.open_discard_all();
        let all = workbench.discard_dialog.as_ref().expect("dialog open");
        assert!(all.title().contains("all working-tree changes"));
        assert_eq!(all.confirm_label(), "Discard all");

        workbench.dismiss_discard_dialog();
        assert!(workbench.discard_dialog.is_none());
    }

    #[test]
    fn branch_switcher_filters_branches_and_tracks_dirty_tree_stash_prompt() {
        let mut switcher = BranchSwitcherState::default();
        switcher.open();
        switcher.set_branches(vec![
            sample_branch("main", true, true),
            sample_branch("feat/diff-groups", false, false),
            sample_branch("fix/stash-ui", false, false),
        ]);

        assert_eq!(switcher.filtered_branches().len(), 3);
        switcher.set_filter("FEAT");
        let filtered = switcher.filtered_branches();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].name, "feat/diff-groups");

        switcher.switching = true;
        switcher.show_dirty_tree_prompt(DirtyWorkingTree {
            current_branch: Some("main".to_string()),
            target_branch: "feat/diff-groups".to_string(),
            staged_count: 1,
            unstaged_count: 2,
            untracked_count: 1,
            conflicted_count: 0,
        });
        assert!(!switcher.switching);
        assert!(switcher.has_dirty_tree_prompt());
        assert_eq!(
            switcher
                .dirty_tree_prompt
                .as_ref()
                .map(|d| d.target_branch.as_str()),
            Some("feat/diff-groups")
        );

        switcher.dismiss_dirty_tree_prompt();
        assert!(!switcher.has_dirty_tree_prompt());

        switcher.close();
        assert!(!switcher.open);
        assert_eq!(switcher.filter, "");
    }

    #[test]
    fn stash_list_and_commit_log_track_selection_and_prune_stale_entries() {
        let mut stashes = StashListState::default();
        assert!(stashes.toggle_open());
        stashes.set_entries(vec![
            sample_stash(0, "stash@{0}", "wip diff"),
            sample_stash(1, "stash@{1}", "wip review"),
        ]);
        assert!(stashes.select(Some("stash@{1}".to_string())));
        assert!(!stashes.select(Some("stash@{1}".to_string())));
        assert_eq!(
            stashes.selected_entry().map(|s| s.message.as_str()),
            Some("wip review")
        );
        // Selecting a nonexistent ref clears selection.
        assert!(stashes.select(Some("stash@{99}".to_string())));
        assert!(stashes.selected_entry().is_none());
        // Refreshing without the previously selected ref clears it.
        assert!(stashes.select(Some("stash@{1}".to_string())));
        stashes.set_entries(vec![sample_stash(0, "stash@{0}", "wip diff")]);
        assert!(stashes.selected_entry().is_none());

        let mut log = CommitLogState::default();
        assert!(log.toggle_open());
        log.set_entries(vec![
            sample_commit("1111111aaaaaaaa", "feat: first"),
            sample_commit("2222222bbbbbbbb", "fix: second"),
        ]);
        assert!(log.select(Some("2222222bbbbbbbb".to_string())));
        assert!(!log.select(Some("2222222bbbbbbbb".to_string())));
        assert_eq!(
            log.selected_entry().map(|c| c.subject.as_str()),
            Some("fix: second")
        );
        log.set_entries(vec![sample_commit("1111111aaaaaaaa", "feat: first")]);
        assert!(log.selected_entry().is_none());
        assert!(!log.toggle_open());
    }

    #[test]
    fn diff_line_anchor_and_context_formatter_handle_loaded_and_unloaded_files() {
        use agent_desk_core::gitdiff::{DiffFileStatus, DiffFileSummary, DiffHunk, DiffLine};

        assert_eq!(diff_line_anchor(DiffLineType::Add, 0, 12), 12);
        assert_eq!(diff_line_anchor(DiffLineType::Del, 9, 0), 9);
        assert_eq!(diff_line_anchor(DiffLineType::Context, 5, 7), 7);

        let summary = SessionDiffSummary {
            files: vec![
                DiffFileSummary {
                    path: "src/lib.rs".to_string(),
                    status: DiffFileStatus::Modified,
                    additions: 1,
                    deletions: 1,
                    ..DiffFileSummary::default()
                },
                DiffFileSummary {
                    path: "src/unloaded.rs".to_string(),
                    status: DiffFileStatus::Added,
                    additions: 4,
                    deletions: 0,
                    ..DiffFileSummary::default()
                },
            ],
            ..SessionDiffSummary::default()
        };
        let mut patches = HashMap::new();
        patches.insert(
            "src/lib.rs".to_string(),
            SessionFileDiff {
                path: "src/lib.rs".to_string(),
                hunks: vec![DiffHunk {
                    header: "@@ -1,2 +1,2 @@".to_string(),
                    lines: vec![
                        DiffLine {
                            line_type: DiffLineType::Del,
                            old_line: 1,
                            new_line: 0,
                            content: "let old = 1;".to_string(),
                        },
                        DiffLine {
                            line_type: DiffLineType::Add,
                            old_line: 0,
                            new_line: 1,
                            content: "let new = 2;".to_string(),
                        },
                    ],
                }],
                ..SessionFileDiff::default()
            },
        );

        let formatted = format_diff_context_from_state(&summary, &patches);
        assert!(formatted.contains("diff --git a/src/lib.rs b/src/lib.rs"));
        assert!(formatted.contains("-let old = 1;"));
        assert!(formatted.contains("+let new = 2;"));
        assert!(formatted.contains("src/unloaded.rs (+4 -0, Added)"));
    }
}
