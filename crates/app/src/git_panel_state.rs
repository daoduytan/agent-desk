//! Pure, GPUI-free state structs for the unified Git tab.
//!
//! All state transitions in this module are deterministic and unit-testable
//! without a window or GPU context.

#![allow(dead_code)]

use agent_desk_core::gitdiff::parse::{DiffFileGroup, DiffFileSummary, DiffHunk, SessionFileDiff};
use agent_desk_core::gitops::branches::{BranchInfo, DirtyWorkingTree};
use agent_desk_core::gitops::commit::{
    CommitDiffDetail, CommitGraphQuery, DEFAULT_COMMIT_GRAPH_LIMIT,
};
use agent_desk_core::gitops::graph::{CommitGraphRow, CommitRefBadge, CommitRefKind};
use agent_desk_core::gitops::stash::StashEntry;
use agent_desk_core::gitops::{GitRepoStatus, is_protected_branch};
use agent_desk_core::metadata::{
    effective_session_project_path, normalize_project_path, session_belongs_to_project,
};
use agent_desk_core::models::{Project, Session};

/// Canonical display order for the unified Git tab sub-tabs.
pub const GIT_SUB_TAB_ORDER: [GitSubTab; 5] = [
    GitSubTab::Changes,
    GitSubTab::Graph,
    GitSubTab::Branches,
    GitSubTab::Stash,
    GitSubTab::PullRequests,
];

/// Sub-tabs inside the unified Git tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GitSubTab {
    #[default]
    Changes,
    Graph,
    Branches,
    Stash,
    PullRequests,
}

impl GitSubTab {
    /// Short display label for the sub-tab bar.
    pub fn label(self) -> &'static str {
        match self {
            Self::Changes => "Changes",
            Self::Graph => "Graph",
            Self::Branches => "Branches",
            Self::Stash => "Stash",
            Self::PullRequests => "PR / MR",
        }
    }

    /// Returns all sub-tabs in canonical order.
    pub fn all() -> &'static [GitSubTab] {
        &GIT_SUB_TAB_ORDER
    }
}

/// Commit & amend form state, including protected-branch and upstream-pushed warnings.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CommitFormState {
    pub message: String,
    pub amend: bool,
    pub branch: Option<String>,
    pub has_head: bool,
    pub head_oid: Option<String>,
    pub upstream: Option<String>,
    pub ahead_count: u32,
    pub behind_count: u32,
    pub is_protected_branch: bool,
    pub head_is_pushed: bool,
    pub protected_branch_acknowledged: bool,
    pub amend_pushed_acknowledged: bool,
    pub committing: bool,
    pub pushing: bool,
    pub pulling: bool,
    pub fetching: bool,
    pub error: Option<String>,
    pub status_message: Option<String>,
}

impl CommitFormState {
    /// Synchronizes branch, HEAD, upstream, and safety flags from a [`GitRepoStatus`] snapshot.
    pub fn sync_from_repo_status(&mut self, status: &GitRepoStatus) {
        let next_branch = normalize_optional(status.branch.clone());
        let next_head_oid = normalize_optional(Some(status.head_oid.clone()));
        let next_has_head = next_head_oid.is_some();
        let next_upstream = normalize_optional(status.upstream.clone());

        if self.branch != next_branch {
            self.protected_branch_acknowledged = false;
        }
        if self.head_oid != next_head_oid {
            self.amend_pushed_acknowledged = false;
        }

        self.branch = next_branch;
        self.is_protected_branch = self.branch.as_deref().is_some_and(is_protected_branch);
        self.has_head = next_has_head;
        self.head_oid = next_head_oid;
        self.upstream = next_upstream;
        self.ahead_count = status.ahead_behind.ahead;
        self.behind_count = status.ahead_behind.behind;
        self.head_is_pushed = self.has_head && self.upstream.is_some() && self.ahead_count == 0;

        if !self.has_head && self.amend {
            self.amend = false;
            self.amend_pushed_acknowledged = false;
        }
    }

    /// Updates the commit message draft and clears transient errors.
    pub fn set_message(&mut self, message: impl Into<String>) {
        self.message = message.into();
        self.error = None;
    }

    /// Enables or disables amend mode.
    ///
    /// Blocks enabling amend when `HEAD` is unborn (no commits yet).
    pub fn set_amend(&mut self, amend: bool) -> Result<(), &'static str> {
        if amend && !self.has_head {
            self.amend = false;
            self.amend_pushed_acknowledged = false;
            let msg = "Cannot amend before the initial commit (HEAD is unborn).";
            self.error = Some(msg.to_string());
            return Err(msg);
        }
        if self.amend != amend {
            self.amend = amend;
            self.amend_pushed_acknowledged = false;
        }
        self.error = None;
        Ok(())
    }

    /// Explicitly sets whether the current `HEAD` commit is already pushed to upstream.
    pub fn set_head_is_pushed(&mut self, pushed: bool) {
        if self.head_is_pushed != pushed {
            self.head_is_pushed = pushed;
            self.amend_pushed_acknowledged = false;
        }
    }

    pub fn acknowledge_protected_branch(&mut self, acknowledged: bool) {
        self.protected_branch_acknowledged = acknowledged;
    }

    pub fn acknowledge_amend_pushed(&mut self, acknowledged: bool) {
        self.amend_pushed_acknowledged = acknowledged;
    }

    /// Returns `true` when the active branch is protected (`main` / `master`).
    pub fn needs_protected_branch_warning(&self) -> bool {
        self.is_protected_branch
    }

    /// Returns `true` when committing requires explicit protected-branch confirmation.
    pub fn needs_protected_branch_confirmation(&self) -> bool {
        self.is_protected_branch && !self.protected_branch_acknowledged
    }

    /// Returns `true` when amend is enabled on a commit that is already on upstream.
    pub fn needs_amend_pushed_warning(&self) -> bool {
        self.amend && self.head_is_pushed
    }

    /// Returns `true` when amending requires explicit upstream-pushed confirmation.
    pub fn needs_amend_pushed_confirmation(&self) -> bool {
        self.amend && self.head_is_pushed && !self.amend_pushed_acknowledged
    }

    /// Returns `true` when the form has valid input to submit (ignoring confirmation checkboxes).
    pub fn can_submit(&self, staged_count: usize) -> bool {
        if self.committing || self.pushing || self.pulling || self.fetching {
            return false;
        }
        if self.message.trim().is_empty() {
            return false;
        }
        if self.amend {
            self.has_head
        } else {
            staged_count > 0
        }
    }

    /// Returns `true` when the commit/amend action can run immediately without extra prompts.
    pub fn can_submit_confirmed(&self, staged_count: usize) -> bool {
        self.can_submit(staged_count)
            && !self.needs_protected_branch_confirmation()
            && !self.needs_amend_pushed_confirmation()
    }

    /// Clears the draft message, resets amend mode, and clears acknowledgements/errors.
    pub fn clear_draft(&mut self) {
        self.message.clear();
        self.amend = false;
        self.protected_branch_acknowledged = false;
        self.amend_pushed_acknowledged = false;
        self.error = None;
    }
}

/// Pure state for commit graph filtering, pagination, selection, and commit diff preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitGraphState {
    pub query: CommitGraphQuery,
    pub rows: Vec<CommitGraphRow>,
    pub loading: bool,
    pub loading_more: bool,
    pub has_more: bool,
    pub error: Option<String>,
    pub selected_sha: Option<String>,
    pub diff_preview: Option<CommitDiffDetail>,
    pub diff_loading: bool,
    pub diff_error: Option<String>,
    pub branch_filter_open: bool,
    pub selected_diff_file: Option<String>,
}

impl Default for GitGraphState {
    fn default() -> Self {
        Self {
            query: CommitGraphQuery {
                limit: Some(DEFAULT_COMMIT_GRAPH_LIMIT),
                skip: 0,
                ref_filter: None,
                search: None,
            },
            rows: Vec::new(),
            loading: false,
            loading_more: false,
            has_more: false,
            error: None,
            selected_sha: None,
            diff_preview: None,
            diff_loading: false,
            diff_error: None,
            branch_filter_open: false,
            selected_diff_file: None,
        }
    }
}

impl GitGraphState {
    /// Updates the search filter and resets pagination when it changes.
    pub fn set_search(&mut self, search: impl Into<String>) -> bool {
        let next = normalize_optional(Some(search.into()));
        if self.query.search == next {
            return false;
        }
        self.query.search = next;
        self.query.skip = 0;
        true
    }

    /// Updates the ref filter (e.g. a branch or tag) and resets pagination when it changes.
    pub fn set_ref_filter(&mut self, ref_filter: Option<String>) -> bool {
        let next = normalize_optional(ref_filter);
        if self.query.ref_filter == next {
            return false;
        }
        self.query.ref_filter = next;
        self.query.skip = 0;
        true
    }

    /// Updates the page size limit and resets pagination when it changes.
    pub fn set_limit(&mut self, limit: Option<usize>) -> bool {
        if self.query.limit == limit {
            return false;
        }
        self.query.limit = limit;
        self.query.skip = 0;
        true
    }

    /// Clears search and ref filters and resets pagination.
    pub fn clear_filters(&mut self) {
        self.query.search = None;
        self.query.ref_filter = None;
        self.query.skip = 0;
    }

    /// Effective page size used for pagination calculations.
    pub fn page_size(&self) -> usize {
        self.query.limit.unwrap_or(DEFAULT_COMMIT_GRAPH_LIMIT)
    }

    /// Advances pagination offset if more commits are available.
    /// Returns `true` when `skip` was incremented.
    pub fn next_page(&mut self) -> bool {
        if !self.has_more || self.loading || self.loading_more {
            return false;
        }
        self.query.skip = self.query.skip.saturating_add(self.page_size());
        true
    }

    /// Replaces the graph rows with a fresh first page.
    pub fn set_rows(&mut self, rows: Vec<CommitGraphRow>, page_size: usize) {
        self.has_more = page_size > 0 && rows.len() >= page_size;
        self.rows = rows;
        self.loading = false;
        self.loading_more = false;
        self.error = None;

        if let Some(selected) = self.selected_sha.as_deref()
            && !self.rows.iter().any(|row| row.entry.sha == selected)
        {
            self.selected_sha = None;
            self.diff_preview = None;
            self.diff_loading = false;
            self.diff_error = None;
        }
    }

    /// Appends a subsequent page of rows, skipping any duplicate commit SHAs.
    pub fn append_rows(&mut self, rows: Vec<CommitGraphRow>, page_size: usize) {
        self.has_more = page_size > 0 && rows.len() >= page_size;
        for row in rows {
            if !self
                .rows
                .iter()
                .any(|existing| existing.entry.sha == row.entry.sha)
            {
                self.rows.push(row);
            }
        }
        self.loading_more = false;
        self.error = None;
    }

    /// Selects a commit row by SHA (or clears selection when `None`).
    /// Clears stale diff preview state when selection changes.
    /// Returns `true` when the selection changed.
    pub fn select_commit(&mut self, sha: Option<String>) -> bool {
        let next =
            sha.filter(|target| self.rows.iter().any(|row| row.entry.sha == target.as_str()));
        if self.selected_sha == next {
            return false;
        }
        self.selected_sha = next;
        self.diff_preview = None;
        self.diff_error = None;
        self.selected_diff_file = None;
        self.diff_loading = self.selected_sha.is_some();
        true
    }

    /// Returns the currently selected graph row, if any.
    pub fn selected_row(&self) -> Option<&CommitGraphRow> {
        let sha = self.selected_sha.as_deref()?;
        self.rows.iter().find(|row| row.entry.sha == sha)
    }

    /// Toggles the selected changed file filter inside the commit diff preview.
    pub fn select_diff_file(&mut self, path: Option<String>) -> bool {
        let next = normalize_optional(path);
        if self.selected_diff_file == next {
            self.selected_diff_file = None;
            return true;
        }
        self.selected_diff_file = next;
        true
    }

    /// Stores a loaded commit diff preview only if it matches the currently selected SHA.
    pub fn set_diff_preview(&mut self, detail: CommitDiffDetail) -> bool {
        if self.selected_sha.as_deref() != Some(detail.sha.as_str()) {
            return false;
        }
        self.diff_preview = Some(detail);
        self.diff_loading = false;
        self.diff_error = None;
        self.selected_diff_file = None;
        true
    }

    /// Stores a diff preview error only if it matches the currently selected SHA.
    pub fn set_diff_error(&mut self, sha: &str, error: impl Into<String>) -> bool {
        if self.selected_sha.as_deref() != Some(sha) {
            return false;
        }
        self.diff_loading = false;
        self.diff_error = Some(error.into());
        true
    }

    /// Clears rows, selection, and diff preview while keeping query filters.
    pub fn clear_results(&mut self) {
        self.rows.clear();
        self.loading = false;
        self.loading_more = false;
        self.has_more = false;
        self.error = None;
        self.selected_sha = None;
        self.diff_preview = None;
        self.diff_loading = false;
        self.diff_error = None;
        self.branch_filter_open = false;
        self.selected_diff_file = None;
        self.query.skip = 0;
    }

    /// Returns `true` when either a ref filter or a search filter is active.
    pub fn has_active_filters(&self) -> bool {
        self.query.ref_filter.is_some() || self.query.search.is_some()
    }
}

/// Horizontal spacing per commit graph lane column in pixels.
pub const GRAPH_LANE_WIDTH_PX: f32 = 16.0;
/// Left/right padding around commit graph lanes in pixels.
pub const GRAPH_LANE_PADDING_PX: f32 = 10.0;
/// Deterministic color palette for commit graph lanes and nodes.
pub const GRAPH_LANE_COLORS: [u32; 8] = [
    0x3b82f6, // blue
    0x10b981, // emerald
    0xf59e0b, // amber
    0xa855f7, // purple
    0xec4899, // pink
    0x06b6d4, // cyan
    0xf97316, // orange
    0x84cc16, // lime
];

/// Returns the deterministic RGB hex color for a lane `color_index`.
pub fn graph_lane_color_hex(color_index: usize) -> u32 {
    GRAPH_LANE_COLORS[color_index % GRAPH_LANE_COLORS.len()]
}

/// Computes the width (in pixels) needed to render `active_lanes` lane columns.
pub fn graph_canvas_width(active_lanes: usize) -> f32 {
    let lanes = active_lanes.max(1) as f32;
    GRAPH_LANE_PADDING_PX * 2.0 + lanes * GRAPH_LANE_WIDTH_PX
}

/// Computes the X coordinate (in pixels) for the center of a lane column.
pub fn graph_lane_center_x(lane: usize) -> f32 {
    GRAPH_LANE_PADDING_PX + (lane as f32 + 0.5) * GRAPH_LANE_WIDTH_PX
}

/// Computes the maximum `active_lanes` across all visible commit graph rows.
pub fn graph_max_active_lanes(rows: &[CommitGraphRow]) -> usize {
    rows.iter()
        .map(|row| row.active_lanes)
        .max()
        .unwrap_or(1)
        .max(1)
}

/// Derives incoming `(lane, color_index)` connectors entering the top of each row
/// from the outgoing edges of the row directly above it.
pub fn compute_incoming_lanes(rows: &[CommitGraphRow]) -> Vec<Vec<(usize, usize)>> {
    let mut incoming: Vec<Vec<(usize, usize)>> = Vec::with_capacity(rows.len());
    for (idx, _row) in rows.iter().enumerate() {
        if idx == 0 {
            incoming.push(Vec::new());
            continue;
        }
        let prev = &rows[idx - 1];
        let mut lanes: Vec<(usize, usize)> = Vec::new();
        for edge in &prev.edges {
            if !lanes.iter().any(|(lane, _)| *lane == edge.to_lane) {
                lanes.push((edge.to_lane, edge.color_index));
            }
        }
        incoming.push(lanes);
    }
    incoming
}

/// Visual classification of a Git ref badge in the commit graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphRefBadgeStyle {
    Head,
    LocalBranch,
    RemoteBranch,
    Tag,
    Stash,
    Other,
}

/// Maps a [`CommitRefBadge`] to its visual style category.
///
/// Current branch (`HEAD -> branch`) and detached `HEAD` both receive `Head`
/// styling so the user can always spot the active checkout immediately.
pub fn classify_ref_badge_style(badge: &CommitRefBadge) -> GraphRefBadgeStyle {
    if badge.kind == CommitRefKind::Head || badge.is_current {
        return GraphRefBadgeStyle::Head;
    }
    match badge.kind {
        CommitRefKind::Head => GraphRefBadgeStyle::Head,
        CommitRefKind::LocalBranch => GraphRefBadgeStyle::LocalBranch,
        CommitRefKind::RemoteBranch => GraphRefBadgeStyle::RemoteBranch,
        CommitRefKind::Tag => GraphRefBadgeStyle::Tag,
        CommitRefKind::Stash => GraphRefBadgeStyle::Stash,
        CommitRefKind::Other => GraphRefBadgeStyle::Other,
    }
}

/// Formats the display label of a commit ref badge.
pub fn format_ref_badge_label(badge: &CommitRefBadge) -> String {
    if badge.kind == CommitRefKind::LocalBranch && badge.is_current {
        format!("HEAD → {}", badge.label)
    } else {
        badge.label.clone()
    }
}

/// Visual classification of a single line in a unified diff preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffLineKind {
    FileHeader,
    HunkHeader,
    Added,
    Deleted,
    Context,
}

/// Classifies a unified diff line for syntax-tinted rendering.
pub fn classify_diff_line(line: &str) -> DiffLineKind {
    if line.starts_with("diff --git ")
        || line.starts_with("index ")
        || line.starts_with("--- ")
        || line.starts_with("+++ ")
        || line.starts_with("new file mode ")
        || line.starts_with("deleted file mode ")
        || line.starts_with("similarity index ")
        || line.starts_with("rename from ")
        || line.starts_with("rename to ")
        || line.starts_with("Binary files ")
    {
        DiffLineKind::FileHeader
    } else if line.starts_with("@@ ") {
        DiffLineKind::HunkHeader
    } else if line.starts_with('+') {
        DiffLineKind::Added
    } else if line.starts_with('-') {
        DiffLineKind::Deleted
    } else {
        DiffLineKind::Context
    }
}

/// Extracts the `diff --git` section matching `file_path` from a multi-file unified diff.
///
/// Returns an empty string if the file section is not present (e.g. truncated diff).
pub fn filter_diff_for_file(full_diff: &str, file_path: &str) -> String {
    let target = file_path.trim();
    if target.is_empty() {
        return full_diff.to_string();
    }
    let suffix_a = format!(" a/{target}");
    let suffix_b = format!(" b/{target}");
    let mut collecting = false;
    let mut out = String::new();

    for line in full_diff.split_inclusive('\n') {
        let stripped = line.trim_end_matches(['\r', '\n']);
        if stripped.starts_with("diff --git ") {
            let matches = stripped.ends_with(&suffix_b)
                || stripped
                    .split_once(" b/")
                    .is_some_and(|(lhs, rhs)| lhs.ends_with(&suffix_a) || rhs == target);
            if matches {
                collecting = true;
            } else if collecting {
                break;
            }
        }
        if collecting {
            out.push_str(line);
        }
    }
    out
}

/// Formats parent SHAs as a comma-separated short SHA list (or `"None (root commit)"`).
pub fn format_short_parents(parents: &[String]) -> String {
    if parents.is_empty() {
        return "None (root commit)".to_string();
    }
    parents
        .iter()
        .map(|sha| sha.chars().take(7).collect::<String>())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Confirmation dialog state for renaming a local branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchRenameDialog {
    pub old_name: String,
    pub new_name: String,
    pub is_current: bool,
    pub submitting: bool,
    pub error: Option<String>,
}

impl BranchRenameDialog {
    pub fn new(old_name: impl Into<String>, is_current: bool) -> Self {
        let old = old_name.into();
        Self {
            new_name: old.clone(),
            old_name: old,
            is_current,
            submitting: false,
            error: None,
        }
    }

    pub fn set_new_name(&mut self, name: impl Into<String>) {
        self.new_name = name.into();
        self.error = None;
    }

    pub fn can_submit(&self) -> bool {
        let next = self.new_name.trim();
        !self.submitting && !next.is_empty() && next != self.old_name.trim()
    }
}

/// Confirmation dialog state for deleting a local branch (`-d` by default, `-D` only after explicit confirmation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchDeleteDialog {
    pub branch_name: String,
    pub is_protected: bool,
    pub force: bool,
    pub force_confirmed: bool,
    pub unmerged_error: Option<String>,
    pub submitting: bool,
    pub error: Option<String>,
}

impl BranchDeleteDialog {
    pub fn new(branch_name: impl Into<String>, is_protected: bool) -> Self {
        Self {
            branch_name: branch_name.into(),
            is_protected,
            force: false,
            force_confirmed: false,
            unmerged_error: None,
            submitting: false,
            error: None,
        }
    }

    /// Returns the git flag to pass (`-D` only when force is requested AND explicitly confirmed).
    pub fn delete_flag(&self) -> &'static str {
        if self.force && self.force_confirmed {
            "-D"
        } else {
            "-d"
        }
    }

    /// Switches the dialog into force-delete prompt mode after a safe `-d` failure.
    pub fn request_force_delete(&mut self, reason: impl Into<String>) {
        self.force = true;
        self.force_confirmed = false;
        self.submitting = false;
        self.unmerged_error = Some(reason.into());
        self.error = None;
    }

    /// Toggles force mode. Always clears `force_confirmed` when toggling so confirmation is explicit.
    pub fn set_force(&mut self, force: bool) {
        if self.force != force {
            self.force = force;
            self.force_confirmed = false;
        }
        if !force {
            self.unmerged_error = None;
        }
        self.error = None;
    }

    /// Explicitly confirms or revokes force deletion (`-D`).
    pub fn confirm_force(&mut self, confirmed: bool) {
        self.force_confirmed = confirmed && self.force;
    }

    /// Returns `true` when the dialog is permitted to execute the delete command.
    pub fn can_execute(&self) -> bool {
        if self.submitting {
            return false;
        }
        if self.force {
            self.force_confirmed
        } else {
            true
        }
    }
}

/// Pure state for the Branches sub-tab and its rename/delete dialogs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BranchesPanelState {
    pub branches: Vec<BranchInfo>,
    pub filter: String,
    pub loading: bool,
    pub switching: bool,
    pub creating: bool,
    pub new_branch_name: String,
    pub new_branch_start_point: Option<String>,
    pub error: Option<String>,
    pub dirty_tree_prompt: Option<DirtyWorkingTree>,
    pub rename_dialog: Option<BranchRenameDialog>,
    pub delete_dialog: Option<BranchDeleteDialog>,
}

impl BranchesPanelState {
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

    /// Opens the rename dialog for a local branch.
    pub fn open_rename_dialog(&mut self, branch_name: &str) -> Result<(), &'static str> {
        let Some(branch) = self
            .branches
            .iter()
            .find(|b| b.name == branch_name && !b.is_remote)
        else {
            let msg = "Only existing local branches can be renamed.";
            self.error = Some(msg.to_string());
            return Err(msg);
        };
        self.rename_dialog = Some(BranchRenameDialog::new(
            branch.name.clone(),
            branch.is_current,
        ));
        self.delete_dialog = None;
        self.error = None;
        Ok(())
    }

    pub fn dismiss_rename_dialog(&mut self) {
        self.rename_dialog = None;
    }

    /// Opens the delete confirmation dialog for a non-current local branch (`-d` default).
    pub fn open_delete_dialog(&mut self, branch_name: &str) -> Result<(), &'static str> {
        let Some(branch) = self.branches.iter().find(|b| b.name == branch_name) else {
            let msg = "Branch not found.";
            self.error = Some(msg.to_string());
            return Err(msg);
        };
        if branch.is_remote {
            let msg = "Cannot delete a remote-tracking branch.";
            self.error = Some(msg.to_string());
            return Err(msg);
        }
        if branch.is_current {
            let msg = "Cannot delete the currently checked-out branch.";
            self.error = Some(msg.to_string());
            return Err(msg);
        }
        self.delete_dialog = Some(BranchDeleteDialog::new(
            branch.name.clone(),
            branch.is_protected,
        ));
        self.rename_dialog = None;
        self.error = None;
        Ok(())
    }

    pub fn dismiss_delete_dialog(&mut self) {
        self.delete_dialog = None;
    }

    pub fn show_dirty_tree_prompt(&mut self, dirty: DirtyWorkingTree) {
        self.switching = false;
        self.dirty_tree_prompt = Some(dirty);
    }

    pub fn dismiss_dirty_tree_prompt(&mut self) {
        self.dirty_tree_prompt = None;
    }

    pub fn clear(&mut self) {
        self.branches.clear();
        self.filter.clear();
        self.loading = false;
        self.switching = false;
        self.creating = false;
        self.new_branch_name.clear();
        self.new_branch_start_point = None;
        self.error = None;
        self.dirty_tree_prompt = None;
        self.rename_dialog = None;
        self.delete_dialog = None;
    }
}

/// Dialog state for pushing current working-tree changes onto the stash stack.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StashPushDialog {
    pub message: String,
    pub include_untracked: bool,
    pub submitting: bool,
    pub error: Option<String>,
}

/// Dialog state for popping a stash entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StashPopDialog {
    pub reference: String,
    pub summary: String,
    pub submitting: bool,
    pub error: Option<String>,
}

/// Confirmation dialog state for dropping a stash entry (requires explicit confirmation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StashDropDialog {
    pub reference: String,
    pub summary: String,
    pub confirmed: bool,
    pub submitting: bool,
    pub error: Option<String>,
}

impl StashDropDialog {
    pub fn new(reference: impl Into<String>, summary: impl Into<String>) -> Self {
        Self {
            reference: reference.into(),
            summary: summary.into(),
            confirmed: false,
            submitting: false,
            error: None,
        }
    }

    pub fn set_confirmed(&mut self, confirmed: bool) {
        self.confirmed = confirmed;
    }

    /// Returns `true` only after explicit user confirmation and while not submitting.
    pub fn can_execute(&self) -> bool {
        !self.submitting && self.confirmed
    }
}

/// Active dialog in the Stash sub-tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StashDialog {
    Push(StashPushDialog),
    Pop(StashPopDialog),
    Drop(StashDropDialog),
}

/// Pure state for the Stash sub-tab and its push/pop/drop dialogs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StashPanelState {
    pub entries: Vec<StashEntry>,
    pub loading: bool,
    pub busy: bool,
    pub selected_ref: Option<String>,
    pub error: Option<String>,
    pub dialog: Option<StashDialog>,
}

impl StashPanelState {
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

    /// Opens the stash push dialog.
    pub fn open_push_dialog(&mut self) {
        self.dialog = Some(StashDialog::Push(StashPushDialog::default()));
        self.error = None;
    }

    /// Opens the stash pop confirmation dialog for an existing stash entry.
    pub fn open_pop_dialog(&mut self, reference: &str) -> Result<(), &'static str> {
        let Some(entry) = self.entries.iter().find(|e| e.reference == reference) else {
            let msg = "Stash entry not found.";
            self.error = Some(msg.to_string());
            return Err(msg);
        };
        self.dialog = Some(StashDialog::Pop(StashPopDialog {
            reference: entry.reference.clone(),
            summary: entry.message.clone(),
            submitting: false,
            error: None,
        }));
        self.error = None;
        Ok(())
    }

    /// Opens the stash drop confirmation dialog with `confirmed = false`.
    pub fn open_drop_dialog(&mut self, reference: &str) -> Result<(), &'static str> {
        let Some(entry) = self.entries.iter().find(|e| e.reference == reference) else {
            let msg = "Stash entry not found.";
            self.error = Some(msg.to_string());
            return Err(msg);
        };
        self.dialog = Some(StashDialog::Drop(StashDropDialog::new(
            entry.reference.clone(),
            entry.message.clone(),
        )));
        self.error = None;
        Ok(())
    }

    /// Explicitly confirms or revokes a pending stash drop dialog.
    /// Returns `true` if a drop dialog was active.
    pub fn confirm_drop(&mut self, confirmed: bool) -> bool {
        if let Some(StashDialog::Drop(dialog)) = self.dialog.as_mut() {
            dialog.set_confirmed(confirmed);
            return true;
        }
        false
    }

    /// Returns `true` only when a stash drop dialog is open and explicitly confirmed.
    pub fn can_execute_drop(&self) -> bool {
        matches!(
            self.dialog.as_ref(),
            Some(StashDialog::Drop(dialog)) if dialog.can_execute()
        )
    }

    pub fn dismiss_dialog(&mut self) {
        self.dialog = None;
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.loading = false;
        self.busy = false;
        self.selected_ref = None;
        self.error = None;
        self.dialog = None;
    }
}

/// Pending destructive discard confirmation for a file or a single hunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingDiscard {
    File {
        path: String,
        group: DiffFileGroup,
    },
    Hunk {
        path: String,
        hunk_index: usize,
        hunk: DiffHunk,
    },
}

impl PendingDiscard {
    pub fn label(&self) -> String {
        match self {
            Self::File { path, group } => {
                let kind = match group {
                    DiffFileGroup::Untracked => "Delete untracked file",
                    DiffFileGroup::Staged | DiffFileGroup::Unstaged => "Discard changes in",
                };
                format!("{kind} {path}?")
            }
            Self::Hunk {
                path, hunk_index, ..
            } => format!("Discard hunk #{} in {path}?", hunk_index.saturating_add(1)),
        }
    }
}

/// Pure state for the Changes sub-tab (file list, selected diff, and discard/push guards).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ChangesPanelState {
    pub files: Vec<DiffFileSummary>,
    pub loading_files: bool,
    pub files_error: Option<String>,
    pub selected_file: Option<(DiffFileGroup, String, String)>,
    pub selected_diff: Option<SessionFileDiff>,
    pub diff_loading: bool,
    pub diff_error: Option<String>,
    pub busy_action: bool,
    pub action_error: Option<String>,
    pub action_status: Option<String>,
    pub confirm_discard: Option<PendingDiscard>,
    pub push_protected_warning: bool,
}

impl ChangesPanelState {
    /// Stores the latest working-tree diff file summaries and clears stale selection if gone.
    pub fn set_files(&mut self, files: Vec<DiffFileSummary>) {
        self.files = files;
        self.loading_files = false;
        self.files_error = None;

        if let Some((sel_group, ref sel_path, _)) = self.selected_file
            && !self
                .files
                .iter()
                .any(|f| f.group == sel_group && f.path == *sel_path)
        {
            self.selected_file = None;
            self.selected_diff = None;
            self.diff_loading = false;
            self.diff_error = None;
        }
    }

    /// Groups files into `(staged, unstaged, untracked)`.
    pub fn grouped_files(
        &self,
    ) -> (
        Vec<&DiffFileSummary>,
        Vec<&DiffFileSummary>,
        Vec<&DiffFileSummary>,
    ) {
        let mut staged = Vec::new();
        let mut unstaged = Vec::new();
        let mut untracked = Vec::new();
        for file in &self.files {
            match file.group {
                DiffFileGroup::Staged => staged.push(file),
                DiffFileGroup::Unstaged => unstaged.push(file),
                DiffFileGroup::Untracked => untracked.push(file),
            }
        }
        (staged, unstaged, untracked)
    }

    /// Returns the number of staged files currently listed.
    pub fn staged_count(&self) -> usize {
        self.files
            .iter()
            .filter(|f| f.group == DiffFileGroup::Staged)
            .count()
    }

    /// Selects a file entry and resets any stale diff preview when the selection changes.
    /// Returns `true` when the selection changed.
    pub fn select_file(&mut self, group: DiffFileGroup, path: String, old_path: String) -> bool {
        let next = Some((group, path, old_path));
        if self.selected_file == next {
            return false;
        }
        self.selected_file = next;
        self.selected_diff = None;
        self.diff_error = None;
        self.diff_loading = true;
        true
    }

    /// Stores a loaded file diff only if it matches the currently selected path and group.
    pub fn set_diff(&mut self, group: DiffFileGroup, path: &str, diff: SessionFileDiff) -> bool {
        let matches = self
            .selected_file
            .as_ref()
            .is_some_and(|(g, p, _)| *g == group && p == path);
        if !matches {
            return false;
        }
        self.selected_diff = Some(diff);
        self.diff_loading = false;
        self.diff_error = None;
        true
    }

    /// Stores a diff load error only if it matches the currently selected path and group.
    pub fn set_diff_error(
        &mut self,
        group: DiffFileGroup,
        path: &str,
        error: impl Into<String>,
    ) -> bool {
        let matches = self
            .selected_file
            .as_ref()
            .is_some_and(|(g, p, _)| *g == group && p == path);
        if !matches {
            return false;
        }
        self.diff_loading = false;
        self.diff_error = Some(error.into());
        true
    }

    pub fn clear(&mut self) {
        self.files.clear();
        self.loading_files = false;
        self.files_error = None;
        self.selected_file = None;
        self.selected_diff = None;
        self.diff_loading = false;
        self.diff_error = None;
        self.busy_action = false;
        self.action_error = None;
        self.action_status = None;
        self.confirm_discard = None;
        self.push_protected_warning = false;
    }
}

/// Aggregate pure state for the unified Git tab.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GitPanelState {
    pub active_tab: GitSubTab,
    pub selected_project_id: Option<String>,
    pub selected_repo_root: Option<String>,
    pub repo_status: Option<GitRepoStatus>,
    pub loading_status: bool,
    pub status_error: Option<String>,
    pub changes: ChangesPanelState,
    pub commit_form: CommitFormState,
    pub graph: GitGraphState,
    pub branches: BranchesPanelState,
    pub stash: StashPanelState,
}

impl GitPanelState {
    /// Switches the active sub-tab. Returns `true` when it changed.
    pub fn set_active_tab(&mut self, tab: GitSubTab) -> bool {
        if self.active_tab == tab {
            return false;
        }
        self.active_tab = tab;
        true
    }

    /// Selects a project/repository root and clears stale repo-scoped state when it changes.
    /// Returns `true` when the selection changed.
    pub fn select_project(
        &mut self,
        project_id: Option<String>,
        repo_root: Option<String>,
    ) -> bool {
        let next_project = normalize_optional(project_id);
        let next_root = normalize_optional(repo_root);
        if self.selected_project_id == next_project && self.selected_repo_root == next_root {
            return false;
        }
        self.selected_project_id = next_project;
        self.selected_repo_root = next_root;
        self.repo_status = None;
        self.loading_status = false;
        self.status_error = None;
        self.changes.clear();
        self.commit_form = CommitFormState::default();
        self.graph.clear_results();
        self.branches.clear();
        self.stash.clear();
        true
    }

    /// Stores the latest repository status and synchronizes commit form safety flags.
    pub fn apply_repo_status(&mut self, status: GitRepoStatus) {
        self.commit_form.sync_from_repo_status(&status);
        self.repo_status = Some(status);
        self.loading_status = false;
        self.status_error = None;
    }

    /// Clears the cached repository status.
    pub fn clear_repo_status(&mut self) {
        self.repo_status = None;
        self.loading_status = false;
        self.status_error = None;
    }
}

/// Target selected in the unified Git tab when jumping from a session's Diff panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitTabProjectTarget {
    pub project_id: Option<String>,
    pub repo_root: String,
}

/// Resolves the project root and matching project row that the unified Git tab
/// should focus on for `session`.
///
/// The session Diff panel stays scoped to the session worktree, while the Git
/// tab manages the parent project repository. Worktree sessions therefore map
/// back to their parent repository root and project id.
pub fn resolve_git_tab_project_target(
    session: &Session,
    projects: &[Project],
) -> Option<GitTabProjectTarget> {
    let worktree_root = session
        .worktree
        .as_ref()
        .map(|worktree| worktree.repo_root.trim())
        .filter(|root| !root.is_empty());

    let project_by_repo_root = worktree_root.and_then(|root| {
        let root_key = normalize_project_path(root);
        projects.iter().find(|project| {
            !project.path.trim().is_empty() && normalize_project_path(&project.path) == root_key
        })
    });
    let project = project_by_repo_root.or_else(|| {
        projects
            .iter()
            .find(|project| session_belongs_to_project(session, project))
    });

    let effective_root = effective_session_project_path(session).trim();
    let project_path = project
        .map(|project| project.path.trim())
        .unwrap_or_default();
    let repo_root = worktree_root
        .or_else(|| (!project_path.is_empty()).then_some(project_path))
        .unwrap_or(effective_root);
    if repo_root.is_empty() {
        return None;
    }
    let project_id = project
        .map(|project| project.id.trim())
        .filter(|id| !id.is_empty())
        .map(str::to_string);
    Some(GitTabProjectTarget {
        project_id,
        repo_root: repo_root.to_string(),
    })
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
    use agent_desk_core::gitops::graph::{CommitGraphEntry, CommitRefBadge, CommitRefKind};

    fn sample_status(
        branch: Option<&str>,
        head_oid: &str,
        upstream: Option<&str>,
        ahead: u32,
        behind: u32,
    ) -> GitRepoStatus {
        let is_protected = branch.is_some_and(is_protected_branch);
        GitRepoStatus {
            repo_root: "/repo".to_string(),
            branch: branch.map(str::to_string),
            detached_head: branch.is_none() && !head_oid.is_empty(),
            head_oid: head_oid.to_string(),
            upstream: upstream.map(str::to_string),
            ahead_behind: AheadBehind { ahead, behind },
            is_dirty: false,
            staged_count: 0,
            unstaged_count: 0,
            untracked_count: 0,
            conflicted_count: 0,
            is_protected_branch: is_protected,
        }
    }

    fn sample_graph_row(sha: &str, subject: &str, lane: usize) -> CommitGraphRow {
        CommitGraphRow {
            entry: CommitGraphEntry {
                sha: sha.to_string(),
                short_sha: sha.chars().take(7).collect(),
                parents: Vec::new(),
                subject: subject.to_string(),
                author: "Dev".to_string(),
                author_email: "dev@example.com".to_string(),
                timestamp: 1_700_000_000,
                date: "2026-12-30T00:00:00Z".to_string(),
                refs: vec![CommitRefBadge {
                    kind: CommitRefKind::LocalBranch,
                    label: "main".to_string(),
                    is_current: lane == 0,
                }],
            },
            lane,
            color_index: lane,
            active_lanes: 1,
            edges: Vec::new(),
        }
    }

    fn sample_diff_detail(sha: &str, subject: &str) -> CommitDiffDetail {
        CommitDiffDetail {
            sha: sha.to_string(),
            short_sha: sha.chars().take(7).collect(),
            parents: Vec::new(),
            base_ref: "0000000".to_string(),
            is_merge: false,
            is_root: true,
            subject: subject.to_string(),
            body: String::new(),
            author: "Dev".to_string(),
            author_email: "dev@example.com".to_string(),
            timestamp: 1_700_000_000,
            date: "2026-12-30T00:00:00Z".to_string(),
            refs: Vec::new(),
            total_files: 1,
            total_additions: 3,
            total_deletions: 1,
            truncated: false,
            files: Vec::new(),
            diff: "@@ -1 +1 @@\n-old\n+new\n".to_string(),
        }
    }

    fn sample_branch(name: &str, is_current: bool, is_remote: bool) -> BranchInfo {
        BranchInfo {
            name: name.to_string(),
            is_current,
            is_remote,
            upstream: None,
            ahead_behind: AheadBehind::default(),
            last_commit_oid: "abc1234".to_string(),
            last_commit_subject: "init".to_string(),
            is_protected: !is_remote && is_protected_branch(name),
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
            date: "2026-12-30T00:00:00Z".to_string(),
        }
    }

    #[test]
    fn sub_tab_order_labels_and_switching() {
        assert_eq!(
            GitSubTab::all(),
            &[
                GitSubTab::Changes,
                GitSubTab::Graph,
                GitSubTab::Branches,
                GitSubTab::Stash,
                GitSubTab::PullRequests,
            ]
        );
        assert_eq!(GitSubTab::Changes.label(), "Changes");
        assert_eq!(GitSubTab::Graph.label(), "Graph");
        assert_eq!(GitSubTab::Branches.label(), "Branches");
        assert_eq!(GitSubTab::Stash.label(), "Stash");
        assert_eq!(GitSubTab::PullRequests.label(), "PR / MR");

        let mut panel = GitPanelState::default();
        assert_eq!(panel.active_tab, GitSubTab::Changes);
        assert!(!panel.set_active_tab(GitSubTab::Changes));
        assert!(panel.set_active_tab(GitSubTab::Graph));
        assert_eq!(panel.active_tab, GitSubTab::Graph);
        assert!(panel.set_active_tab(GitSubTab::PullRequests));
    }

    #[test]
    fn select_project_resets_stale_repo_scoped_state() {
        let mut panel = GitPanelState::default();
        assert!(panel.select_project(Some("proj-a".into()), Some("/repo/a".into())));
        panel.apply_repo_status(sample_status(Some("main"), "abc123", None, 0, 0));
        panel.commit_form.set_message("feat: x");
        panel
            .graph
            .set_rows(vec![sample_graph_row("abc123", "init", 0)], 10);
        panel
            .branches
            .set_branches(vec![sample_branch("main", true, false)]);
        panel
            .stash
            .set_entries(vec![sample_stash(0, "stash@{0}", "wip")]);

        // Selecting the same project/root is a no-op.
        assert!(!panel.select_project(Some("  proj-a ".into()), Some("/repo/a".into())));
        assert_eq!(panel.graph.rows.len(), 1);

        // Switching project resets repo-scoped state.
        assert!(panel.select_project(Some("proj-b".into()), Some("/repo/b".into())));
        assert!(panel.repo_status.is_none());
        assert!(panel.commit_form.message.is_empty());
        assert!(panel.graph.rows.is_empty());
        assert!(panel.branches.branches.is_empty());
        assert!(panel.stash.entries.is_empty());
    }

    #[test]
    fn commit_form_blocks_amend_on_unborn_head() {
        let mut form = CommitFormState::default();
        form.sync_from_repo_status(&sample_status(Some("main"), "", None, 0, 0));
        assert!(!form.has_head);
        assert!(form.set_amend(true).is_err());
        assert!(!form.amend);
        assert!(form.error.is_some());

        form.set_message("initial commit");
        assert!(!form.can_submit(0));
        assert!(form.can_submit(1));
        // Protected branch confirmation blocks immediate submit.
        assert!(form.needs_protected_branch_warning());
        assert!(form.needs_protected_branch_confirmation());
        assert!(!form.can_submit_confirmed(1));
        form.acknowledge_protected_branch(true);
        assert!(form.can_submit_confirmed(1));
    }

    #[test]
    fn commit_form_warns_when_amending_pushed_head_and_allows_message_only_amend() {
        let mut form = CommitFormState::default();
        // HEAD is pushed to upstream (ahead == 0).
        form.sync_from_repo_status(&sample_status(
            Some("feat/git"),
            "deadbeef",
            Some("origin/feat/git"),
            0,
            0,
        ));
        assert!(form.has_head);
        assert!(!form.is_protected_branch);
        assert!(form.head_is_pushed);

        assert!(form.set_amend(true).is_ok());
        assert!(form.needs_amend_pushed_warning());
        assert!(form.needs_amend_pushed_confirmation());

        form.set_message("reword commit");
        // Message-only amend works with 0 staged files once acknowledged.
        assert!(form.can_submit(0));
        assert!(!form.can_submit_confirmed(0));

        form.acknowledge_amend_pushed(true);
        assert!(form.can_submit_confirmed(0));

        // When a new unpushed commit exists (ahead == 1), warning clears.
        form.sync_from_repo_status(&sample_status(
            Some("feat/git"),
            "cafebabe",
            Some("origin/feat/git"),
            1,
            0,
        ));
        assert!(!form.head_is_pushed);
        assert!(!form.needs_amend_pushed_warning());
        assert!(form.can_submit_confirmed(0));
    }

    #[test]
    fn graph_filters_pagination_selection_and_diff_preview() {
        let mut graph = GitGraphState::default();
        assert!(graph.set_limit(Some(2)));
        assert!(graph.set_search("  fix  "));
        assert_eq!(graph.query.search.as_deref(), Some("fix"));
        assert!(graph.set_ref_filter(Some("main".into())));
        assert_eq!(graph.query.skip, 0);

        graph.set_rows(
            vec![
                sample_graph_row("sha1", "fix one", 0),
                sample_graph_row("sha2", "fix two", 0),
            ],
            2,
        );
        assert!(graph.has_more);
        assert!(graph.next_page());
        assert_eq!(graph.query.skip, 2);

        // Selecting a commit starts loading its diff preview.
        assert!(graph.select_commit(Some("sha1".into())));
        assert!(graph.diff_loading);
        assert!(graph.diff_preview.is_none());

        // Stale diff detail for another SHA is ignored.
        assert!(!graph.set_diff_preview(sample_diff_detail("sha2", "fix two")));
        assert!(graph.diff_preview.is_none());
        assert!(graph.diff_loading);

        // Matching diff detail populates preview.
        assert!(graph.set_diff_preview(sample_diff_detail("sha1", "fix one")));
        assert!(!graph.diff_loading);
        assert_eq!(
            graph.diff_preview.as_ref().map(|d| d.sha.as_str()),
            Some("sha1")
        );

        // Appending deduplicates existing SHAs.
        graph.append_rows(
            vec![
                sample_graph_row("sha2", "fix two", 0),
                sample_graph_row("sha3", "fix three", 1),
            ],
            2,
        );
        assert_eq!(graph.rows.len(), 3);

        // Clearing filters resets search/ref/skip.
        graph.clear_filters();
        assert!(graph.query.search.is_none());
        assert!(graph.query.ref_filter.is_none());
        assert_eq!(graph.query.skip, 0);
    }

    #[test]
    fn branch_dialogs_block_current_delete_and_require_confirm_for_force_delete() {
        let mut state = BranchesPanelState::default();
        state.set_branches(vec![
            sample_branch("main", true, false),
            sample_branch("feat/old", false, false),
            sample_branch("origin/main", false, true),
        ]);

        // Deleting current branch or remote branch is blocked.
        assert!(state.open_delete_dialog("main").is_err());
        assert!(state.delete_dialog.is_none());
        assert!(state.open_delete_dialog("origin/main").is_err());
        assert!(state.delete_dialog.is_none());

        // Rename dialog works for local branches and rejects unchanged/blank names.
        assert!(state.open_rename_dialog("origin/main").is_err());
        assert!(state.open_rename_dialog("feat/old").is_ok());
        {
            let rename = state.rename_dialog.as_mut().expect("rename dialog open");
            assert!(!rename.can_submit());
            rename.set_new_name("   ");
            assert!(!rename.can_submit());
            rename.set_new_name("feat/new");
            assert!(rename.can_submit());
        }

        // Delete dialog defaults to -d and requires explicit confirmation for -D.
        assert!(state.open_delete_dialog("feat/old").is_ok());
        assert!(state.rename_dialog.is_none());
        {
            let del = state.delete_dialog.as_mut().expect("delete dialog open");
            assert_eq!(del.delete_flag(), "-d");
            assert!(!del.force);
            assert!(del.can_execute());

            // Unmerged error transitions to force prompt without auto-confirming.
            del.request_force_delete("branch is not fully merged");
            assert!(del.force);
            assert!(!del.force_confirmed);
            assert_eq!(del.delete_flag(), "-d");
            assert!(!del.can_execute());

            del.confirm_force(true);
            assert_eq!(del.delete_flag(), "-D");
            assert!(del.can_execute());

            // Turning force off returns to safe -d and clears confirmation.
            del.set_force(false);
            assert!(!del.force_confirmed);
            assert_eq!(del.delete_flag(), "-d");
            assert!(del.can_execute());
        }
    }

    #[test]
    fn stash_dialogs_support_push_pop_and_require_explicit_drop_confirm() {
        let mut stash = StashPanelState::default();
        stash.set_entries(vec![
            sample_stash(0, "stash@{0}", "wip: graph"),
            sample_stash(1, "stash@{1}", "wip: branches"),
        ]);

        stash.open_push_dialog();
        assert!(matches!(stash.dialog, Some(StashDialog::Push(_))));

        assert!(stash.open_pop_dialog("stash@{99}").is_err());
        assert!(stash.open_pop_dialog("stash@{0}").is_ok());
        assert!(matches!(stash.dialog, Some(StashDialog::Pop(_))));

        assert!(stash.open_drop_dialog("stash@{99}").is_err());
        assert!(stash.open_drop_dialog("stash@{1}").is_ok());
        assert!(!stash.can_execute_drop());

        assert!(stash.confirm_drop(true));
        assert!(stash.can_execute_drop());

        assert!(stash.confirm_drop(false));
        assert!(!stash.can_execute_drop());

        stash.dismiss_dialog();
        assert!(stash.dialog.is_none());
        assert!(!stash.confirm_drop(true));
    }

    #[test]
    fn graph_helpers_compute_incoming_lanes_geometry_and_badge_styles() {
        use agent_desk_core::gitops::graph::{compute_commit_graph_layout, parse_ref_decorations};

        let entries = vec![
            CommitGraphEntry {
                sha: "m".to_string(),
                short_sha: "m".to_string(),
                parents: vec!["b".to_string(), "c".to_string()],
                subject: "merge".to_string(),
                author: "Dev".to_string(),
                author_email: "dev@example.com".to_string(),
                timestamp: 1_700_000_003,
                date: "2026-12-30T00:00:03Z".to_string(),
                refs: parse_ref_decorations("HEAD -> main, origin/main, tag: v1.0"),
            },
            CommitGraphEntry {
                sha: "c".to_string(),
                short_sha: "c".to_string(),
                parents: vec!["a".to_string()],
                subject: "branch".to_string(),
                author: "Dev".to_string(),
                author_email: "dev@example.com".to_string(),
                timestamp: 1_700_000_002,
                date: "2026-12-30T00:00:02Z".to_string(),
                refs: parse_ref_decorations("feature/x"),
            },
            CommitGraphEntry {
                sha: "b".to_string(),
                short_sha: "b".to_string(),
                parents: vec!["a".to_string()],
                subject: "main line".to_string(),
                author: "Dev".to_string(),
                author_email: "dev@example.com".to_string(),
                timestamp: 1_700_000_001,
                date: "2026-12-30T00:00:01Z".to_string(),
                refs: Vec::new(),
            },
            CommitGraphEntry {
                sha: "a".to_string(),
                short_sha: "a".to_string(),
                parents: Vec::new(),
                subject: "root".to_string(),
                author: "Dev".to_string(),
                author_email: "dev@example.com".to_string(),
                timestamp: 1_700_000_000,
                date: "2026-12-30T00:00:00Z".to_string(),
                refs: Vec::new(),
            },
        ];

        let rows = compute_commit_graph_layout(entries);
        assert_eq!(graph_max_active_lanes(&rows), 2);
        assert!(graph_canvas_width(2) > graph_canvas_width(1));
        assert!(graph_lane_center_x(1) > graph_lane_center_x(0));
        assert_ne!(graph_lane_color_hex(0), graph_lane_color_hex(1));

        let incoming = compute_incoming_lanes(&rows);
        assert_eq!(incoming.len(), 4);
        assert!(incoming[0].is_empty());
        assert_eq!(incoming[1], vec![(0, 0), (1, 1)]);
        assert_eq!(incoming[2], vec![(0, 0), (1, 1)]);
        assert_eq!(incoming[3], vec![(1, 1)]);

        // Ref badge styles distinguish HEAD, local branch, remote branch, and tag.
        let refs = &rows[0].entry.refs;
        assert_eq!(classify_ref_badge_style(&refs[0]), GraphRefBadgeStyle::Head);
        assert_eq!(format_ref_badge_label(&refs[0]), "HEAD → main");
        assert_eq!(
            classify_ref_badge_style(&refs[1]),
            GraphRefBadgeStyle::RemoteBranch
        );
        assert_eq!(classify_ref_badge_style(&refs[2]), GraphRefBadgeStyle::Tag);
        assert_eq!(
            classify_ref_badge_style(&rows[1].entry.refs[0]),
            GraphRefBadgeStyle::LocalBranch
        );

        let detached = CommitRefBadge {
            kind: CommitRefKind::Head,
            label: "HEAD".to_string(),
            is_current: true,
        };
        assert_eq!(
            classify_ref_badge_style(&detached),
            GraphRefBadgeStyle::Head
        );
        assert_eq!(format_ref_badge_label(&detached), "HEAD");

        // Parent formatting.
        assert_eq!(format_short_parents(&[]), "None (root commit)");
        assert_eq!(
            format_short_parents(&["abcdef123456".into(), "9876543210ff".into()]),
            "abcdef1, 9876543"
        );
    }

    #[test]
    fn graph_diff_helpers_classify_and_filter_files() {
        let diff = "\
diff --git a/src/a.rs b/src/a.rs
index 1111111..2222222 100644
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,2 +1,2 @@
-old a
+new a
 ctx
diff --git a/src/b.rs b/src/b.rs
index 3333333..4444444 100644
--- a/src/b.rs
+++ b/src/b.rs
@@ -1 +1 @@
-old b
+new b
";
        let section_a = filter_diff_for_file(diff, "src/a.rs");
        assert!(section_a.contains("+new a"));
        assert!(!section_a.contains("new b"));

        let section_b = filter_diff_for_file(diff, "src/b.rs");
        assert!(section_b.contains("+new b"));
        assert!(!section_b.contains("new a"));

        assert_eq!(
            classify_diff_line("diff --git a/x b/x"),
            DiffLineKind::FileHeader
        );
        assert_eq!(
            classify_diff_line("@@ -1,2 +1,2 @@"),
            DiffLineKind::HunkHeader
        );
        assert_eq!(classify_diff_line("+added"), DiffLineKind::Added);
        assert_eq!(classify_diff_line("-removed"), DiffLineKind::Deleted);
        assert_eq!(classify_diff_line(" context"), DiffLineKind::Context);
    }

    #[test]
    fn changes_panel_groups_files_and_guards_stale_diffs() {
        use agent_desk_core::gitdiff::parse::DiffFileStatus;

        let make_file = |path: &str, group: DiffFileGroup| DiffFileSummary {
            path: path.to_string(),
            old_path: String::new(),
            status: DiffFileStatus::Modified,
            group,
            additions: 1,
            deletions: 0,
            is_binary: false,
            touched_by_task: false,
        };

        let mut changes = ChangesPanelState::default();
        changes.set_files(vec![
            make_file("a.rs", DiffFileGroup::Staged),
            make_file("b.rs", DiffFileGroup::Unstaged),
            make_file("c.rs", DiffFileGroup::Untracked),
        ]);
        let (staged, unstaged, untracked) = changes.grouped_files();
        assert_eq!(staged.len(), 1);
        assert_eq!(unstaged.len(), 1);
        assert_eq!(untracked.len(), 1);
        assert_eq!(changes.staged_count(), 1);

        assert!(changes.select_file(DiffFileGroup::Unstaged, "b.rs".into(), String::new()));
        assert!(changes.diff_loading);

        // Stale diff for another group/path is ignored.
        assert!(!changes.set_diff(DiffFileGroup::Staged, "a.rs", SessionFileDiff::default(),));
        assert!(changes.selected_diff.is_none());
        assert!(changes.diff_loading);

        // Matching diff populates preview.
        assert!(changes.set_diff(
            DiffFileGroup::Unstaged,
            "b.rs",
            SessionFileDiff {
                path: "b.rs".into(),
                ..SessionFileDiff::default()
            },
        ));
        assert!(!changes.diff_loading);
        assert_eq!(
            changes.selected_diff.as_ref().map(|d| d.path.as_str()),
            Some("b.rs")
        );

        // Dropping the selected file from the summary clears selection & diff.
        changes.set_files(vec![make_file("a.rs", DiffFileGroup::Staged)]);
        assert!(changes.selected_file.is_none());
        assert!(changes.selected_diff.is_none());

        let pending = PendingDiscard::File {
            path: "c.rs".into(),
            group: DiffFileGroup::Untracked,
        };
        assert_eq!(pending.label(), "Delete untracked file c.rs?");
    }

    fn sample_project(id: &str, name: &str, path: &str) -> Project {
        Project {
            id: id.to_string(),
            name: name.to_string(),
            path: path.to_string(),
            ..Project::default()
        }
    }

    fn sample_session(workspace_path: &str, project_name: &str) -> Session {
        Session {
            id: "sess-1".to_string(),
            workspace_path: workspace_path.to_string(),
            project_name: project_name.to_string(),
            ..Session::default()
        }
    }

    #[test]
    fn git_tab_target_for_worktree_session_resolves_parent_project_root() {
        let projects = vec![sample_project("proj-a", "alpha", "/repo/alpha")];
        let mut session = sample_session("/repo/alpha/.worktrees/ad-task-1", "alpha");
        session.worktree = Some(agent_desk_core::models::SessionWorktreeInfo {
            repo_root: "/repo/alpha".to_string(),
            worktree_path: "/repo/alpha/.worktrees/ad-task-1".to_string(),
            worktree_branch: "feat/task-1".to_string(),
            base_branch: "main".to_string(),
        });

        let target = resolve_git_tab_project_target(&session, &projects)
            .expect("worktree session resolves to parent project");
        assert_eq!(target.project_id.as_deref(), Some("proj-a"));
        assert_eq!(target.repo_root, "/repo/alpha");
    }

    #[test]
    fn git_tab_target_matches_regular_session_by_path_and_falls_back_without_project() {
        let projects = vec![sample_project("proj-a", "Alpha", "/work/alpha")];
        let session = sample_session("/work/alpha/", "Alpha");
        let target = resolve_git_tab_project_target(&session, &projects)
            .expect("regular session resolves by path");
        assert_eq!(target.project_id.as_deref(), Some("proj-a"));
        assert_eq!(target.repo_root, "/work/alpha");

        let unmatched = sample_session("/tmp/unlisted", "Unlisted");
        let target = resolve_git_tab_project_target(&unmatched, &projects)
            .expect("unmatched session falls back to its workspace root");
        assert_eq!(target.project_id, None);
        assert_eq!(target.repo_root, "/tmp/unlisted");

        let empty = sample_session("   ", "");
        assert!(resolve_git_tab_project_target(&empty, &projects).is_none());
    }

    #[test]
    fn git_tab_target_prefers_explicit_worktree_repo_root() {
        let projects = vec![sample_project("proj-a", "alpha", "/repo/alpha")];
        let mut session = sample_session("", "alpha");
        session.worktree = Some(agent_desk_core::models::SessionWorktreeInfo {
            repo_root: "/repo/alpha".to_string(),
            worktree_path: "/repo/alpha/.worktrees/ad-task-2".to_string(),
            worktree_branch: "feat/task-2".to_string(),
            base_branch: "main".to_string(),
        });

        let target = resolve_git_tab_project_target(&session, &projects)
            .expect("explicit worktree repo root resolves the project");
        assert_eq!(target.project_id.as_deref(), Some("proj-a"));
        assert_eq!(target.repo_root, "/repo/alpha");

        let target = resolve_git_tab_project_target(&session, &[])
            .expect("explicit worktree repo root works without a project row");
        assert_eq!(target.project_id, None);
        assert_eq!(target.repo_root, "/repo/alpha");
    }

    #[test]
    fn git_tab_target_infers_parent_repo_for_managed_worktree_path() {
        let projects = vec![sample_project("proj-b", "beta", "/work/beta")];
        let session = sample_session("/work/beta/.worktrees/ad-managed", "beta");
        let target = resolve_git_tab_project_target(&session, &projects)
            .expect("managed worktree infers parent repo root");
        assert_eq!(target.project_id.as_deref(), Some("proj-b"));
        assert_eq!(target.repo_root, "/work/beta");
    }
}
