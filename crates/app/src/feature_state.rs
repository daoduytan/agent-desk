//! Pure Rust state, filtering, progress banner projection, and draft validation
//! helpers for the Desktop `Features` screen (`ChatViewMode::Features`).

use std::collections::{HashMap, HashSet};

use agent_desk_core::feature::{
    CreateFeatureInput, FeatureAdvanceMode, FeatureError, FeatureStartMode, FeatureStatus,
    FeatureTask, FeatureTaskStatus, FeatureView,
};
use agent_desk_core::metadata::{effective_session_project_path, normalize_project_path};
use agent_desk_core::models::{AgentType, Project, Session};
use agent_desk_core::workflow::{
    AutonomyLevel, ExecutionPolicy, FailurePolicy, SupervisorEvent, SupervisorEventKind,
    WorkflowStepKind, WorkflowStepSpec, compute_waves,
};
use agent_desk_core::worktree::{ConflictSummary, MergeOutcome};

/// Minimum parallel task concurrency allowed by [`ExecutionPolicy`].
pub const MIN_CONCURRENCY: usize = 1;

/// Maximum parallel task concurrency allowed by [`ExecutionPolicy`].
pub const MAX_CONCURRENCY: usize = 6;

/// Quick-toggle evaluation command presets shown in the Orchestrator Policy panel.
pub const EVALUATE_COMMAND_PRESETS: [&str; 6] = [
    "cargo test",
    "cargo clippy --workspace --all-targets -- -D warnings",
    "cargo fmt --all -- --check",
    "npm test",
    "npm run build",
    "go test ./...",
];

/// Project scope filter for the Features master list.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FeatureProjectFilter {
    #[default]
    AllProjects,
    CurrentProject,
}

#[allow(dead_code)]
impl FeatureProjectFilter {
    pub fn label(self) -> &'static str {
        match self {
            Self::AllProjects => "All Projects",
            Self::CurrentProject => "Current Project",
        }
    }
}

/// Lifecycle status filter for the Features master list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FeatureStatusFilter {
    #[default]
    All,
    Active,
    Draft,
    Done,
}

impl FeatureStatusFilter {
    pub const ALL: [Self; 4] = [Self::All, Self::Active, Self::Draft, Self::Done];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Active => "Active",
            Self::Draft => "Draft",
            Self::Done => "Done",
        }
    }

    pub fn matches(self, status: FeatureStatus) -> bool {
        match self {
            Self::All => true,
            Self::Active => status.is_active(),
            Self::Draft => matches!(
                status,
                FeatureStatus::Brainstorming
                    | FeatureStatus::SpecReview
                    | FeatureStatus::Draft
                    | FeatureStatus::PlanFailed
            ),
            Self::Done => status == FeatureStatus::Done,
        }
    }
}

/// Compact summary row rendered in the Active Progress Banner above the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeatureBannerEntry {
    pub feature_id: String,
    pub title: String,
    pub status: FeatureStatus,
    pub project_name: String,
    pub current_task_title: Option<String>,
    pub done_tasks: usize,
    pub total_tasks: usize,
    pub percent: u8,
    pub active_run_id: String,
    pub latest_session_id: Option<String>,
    pub can_confirm: bool,
    pub confirm_task_id: Option<String>,
    pub is_checkpoint_confirm: bool,
    pub can_pause: bool,
    pub can_resume: bool,
}

/// Draft payload for creating a new feature from the inline creation panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewFeatureDraft {
    pub title: String,
    pub requirement: String,
    pub workspace_path: String,
    pub project_name: String,
    pub default_agent: AgentType,
    pub default_model: String,
    pub advance_mode: FeatureAdvanceMode,
    pub auto_approve: bool,
    pub start_mode: FeatureStartMode,
}

impl Default for NewFeatureDraft {
    fn default() -> Self {
        Self {
            title: String::new(),
            requirement: String::new(),
            workspace_path: String::new(),
            project_name: String::new(),
            default_agent: AgentType::Antigravity,
            default_model: String::new(),
            advance_mode: FeatureAdvanceMode::Confirm,
            auto_approve: false,
            start_mode: FeatureStartMode::Brainstorm,
        }
    }
}

fn normalize_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed == "/" {
        return "/".to_string();
    }
    trimmed.trim_end_matches('/').to_string()
}

impl NewFeatureDraft {
    pub fn validate(&self) -> Result<(), String> {
        if self.title.contains('\0')
            || self.requirement.contains('\0')
            || self.workspace_path.contains('\0')
            || self.project_name.contains('\0')
            || self.default_model.contains('\0')
        {
            return Err("Feature fields cannot contain NUL bytes.".to_string());
        }
        if normalize_path(&self.workspace_path).is_empty() {
            return Err("Please select a project workspace.".to_string());
        }
        if self.requirement.trim().is_empty() {
            return Err("Please enter a feature requirement.".to_string());
        }
        Ok(())
    }

    pub fn build_create_input(&self, auto_plan: bool) -> Result<CreateFeatureInput, String> {
        self.validate()?;
        Ok(CreateFeatureInput {
            workspace_path: normalize_path(&self.workspace_path),
            project_name: self.project_name.trim().to_string(),
            title: self.title.trim().to_string(),
            requirement: self.requirement.trim().to_string(),
            default_agent: Some(self.default_agent.clone()),
            default_model: self.default_model.trim().to_string(),
            advance_mode: Some(self.advance_mode),
            auto_approve: self.auto_approve,
            auto_plan: Some(auto_plan),
            start_mode: None,
            ..Default::default()
        })
    }

    pub fn build_create_input_with_mode(&self) -> Result<CreateFeatureInput, String> {
        self.validate()?;
        Ok(CreateFeatureInput {
            workspace_path: normalize_path(&self.workspace_path),
            project_name: self.project_name.trim().to_string(),
            title: self.title.trim().to_string(),
            requirement: self.requirement.trim().to_string(),
            default_agent: Some(self.default_agent.clone()),
            default_model: self.default_model.trim().to_string(),
            advance_mode: Some(self.advance_mode),
            auto_approve: self.auto_approve,
            auto_plan: None,
            start_mode: Some(self.start_mode),
            ..Default::default()
        })
    }
}

/// Draft payload for adding or editing a task inside a feature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskEditDraft {
    pub feature_id: String,
    /// `None` when adding a new task; `Some(task_id)` when editing an existing task.
    pub task_id: Option<String>,
    pub title: String,
    pub description: String,
    /// `None` inherits the parent feature's `default_agent`.
    pub agent_type: Option<AgentType>,
    pub model: String,
}

impl TaskEditDraft {
    pub fn new_task(feature_id: String) -> Self {
        Self {
            feature_id,
            task_id: None,
            title: String::new(),
            description: String::new(),
            agent_type: None,
            model: String::new(),
        }
    }

    pub fn from_task(feature_id: String, task: &FeatureTask) -> Self {
        Self {
            feature_id,
            task_id: Some(task.id.clone()),
            title: task.title.clone(),
            description: task.description.clone(),
            agent_type: task.agent_type.clone(),
            model: task.model.clone(),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.title.contains('\0') || self.description.contains('\0') || self.model.contains('\0')
        {
            return Err("Task fields cannot contain NUL bytes.".to_string());
        }
        if self.title.trim().is_empty() {
            return Err("Task title cannot be empty.".to_string());
        }
        Ok(())
    }
}

/// Active inline dropdown menu inside the Features view.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum FeatureMenuState {
    #[default]
    None,
    NewProjectPicker,
    NewAgentPicker,
    NewModelPicker,
    DetailAgentPicker,
    DetailModelPicker,
    TaskAgentPicker,
    TaskModelPicker,
    TaskActions(String),
    TaskDepsPicker(String),
}

/// Live orchestration metadata fetched alongside a [`FeatureView`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FeatureDetailMeta {
    pub dirty_warning: Option<String>,
    pub dirty_files: Vec<agent_desk_core::feature::DirtyFileEntry>,
    pub supervisor_events: Vec<SupervisorEvent>,
    pub run_evaluation_report: String,
}

/// Editable draft wrapper around [`ExecutionPolicy`] with clamping and validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionPolicyDraft {
    pub policy: ExecutionPolicy,
}

impl ExecutionPolicyDraft {
    pub fn from_policy(policy: &ExecutionPolicy) -> Self {
        Self {
            policy: policy.normalized(),
        }
    }

    pub fn set_autonomy_level(&mut self, level: AutonomyLevel) {
        self.policy.autonomy_level = level;
    }

    pub fn set_failure_policy(&mut self, failure_policy: FailurePolicy) {
        self.policy.failure_policy = failure_policy;
    }

    pub fn set_max_concurrency(&mut self, value: usize) {
        self.policy.max_concurrency = value.clamp(MIN_CONCURRENCY, MAX_CONCURRENCY);
    }

    pub fn step_max_concurrency(&mut self, delta: isize) {
        let next = if delta >= 0 {
            self.policy
                .max_concurrency
                .saturating_add(delta.unsigned_abs())
        } else {
            self.policy
                .max_concurrency
                .saturating_sub(delta.unsigned_abs())
        };
        self.set_max_concurrency(next);
    }

    pub fn toggle_ai_review(&mut self) {
        self.policy.enable_ai_review = !self.policy.enable_ai_review;
    }

    pub fn toggle_auto_resolve_minor_conflicts(&mut self) {
        self.policy.allow_auto_resolve_minor_conflicts =
            !self.policy.allow_auto_resolve_minor_conflicts;
    }

    pub fn toggle_fallback_agent(&mut self, agent: AgentType) {
        if let Some(pos) = self
            .policy
            .fallback_agents
            .iter()
            .position(|existing| *existing == agent)
        {
            self.policy.fallback_agents.remove(pos);
        } else {
            self.policy.fallback_agents.push(agent);
        }
    }

    pub fn add_evaluate_command(&mut self, raw: &str) {
        if raw.contains('\0') {
            return;
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return;
        }
        if !self
            .policy
            .evaluate_commands
            .iter()
            .any(|cmd| cmd.trim() == trimmed)
        {
            self.policy.evaluate_commands.push(trimmed.to_string());
        }
    }

    pub fn remove_evaluate_command(&mut self, target: &str) {
        let needle = target.trim();
        self.policy
            .evaluate_commands
            .retain(|cmd| cmd.trim() != needle);
    }

    pub fn toggle_evaluate_command(&mut self, raw: &str) {
        let needle = raw.trim();
        if needle.is_empty() || raw.contains('\0') {
            return;
        }
        if self
            .policy
            .evaluate_commands
            .iter()
            .any(|cmd| cmd.trim() == needle)
        {
            self.remove_evaluate_command(needle);
        } else {
            self.add_evaluate_command(needle);
        }
    }

    pub fn is_dirty(&self, saved: &ExecutionPolicy) -> bool {
        self.build_policy() != saved.normalized()
    }

    pub fn build_policy(&self) -> ExecutionPolicy {
        self.policy.normalized()
    }
}

use crate::dag_canvas_state::DagCanvasState;

/// View mode for the tasks area inside a feature detail panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FeatureTasksViewMode {
    #[default]
    WaveList,
    Board,
    Graph,
}

/// Logical Kanban columns grouping the 7 [`FeatureTaskStatus`] states into a compact 4-column board.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KanbanColumn {
    Todo,
    Doing,
    Review,
    Done,
}

impl KanbanColumn {
    pub const ALL: [KanbanColumn; 4] = [
        KanbanColumn::Todo,
        KanbanColumn::Doing,
        KanbanColumn::Review,
        KanbanColumn::Done,
    ];

    pub fn label(self) -> &'static str {
        match self {
            KanbanColumn::Todo => "To do",
            KanbanColumn::Doing => "Doing",
            KanbanColumn::Review => "Review",
            KanbanColumn::Done => "Done",
        }
    }
}

/// Maps every [`FeatureTaskStatus`] into one of the 4 [`KanbanColumn`] buckets.
pub fn kanban_column_for_status(status: FeatureTaskStatus) -> KanbanColumn {
    match status {
        FeatureTaskStatus::Draft | FeatureTaskStatus::Todo | FeatureTaskStatus::Reopen => {
            KanbanColumn::Todo
        }
        FeatureTaskStatus::Doing => KanbanColumn::Doing,
        FeatureTaskStatus::Review | FeatureTaskStatus::Failed => KanbanColumn::Review,
        FeatureTaskStatus::Done => KanbanColumn::Done,
    }
}

/// One task card reference placed inside a [`KanbanColumnGroup`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KanbanTaskRef {
    pub task_index: usize,
    pub task_id: String,
    pub wave_number: usize,
    pub dependency_labels: Vec<String>,
}

/// One column bucket returned by [`group_tasks_into_kanban`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KanbanColumnGroup {
    pub column: KanbanColumn,
    pub tasks: Vec<KanbanTaskRef>,
}

/// Groups tasks into the 4 canonical Kanban columns while preserving wave metadata.
/// Failed tasks are surfaced at the top of the `Review` column for quick triage.
pub fn group_tasks_into_kanban(
    tasks: &[FeatureTask],
    waves: &[FeatureWaveGroup],
) -> Vec<KanbanColumnGroup> {
    let mut wave_lookup: HashMap<usize, (usize, Vec<String>)> = HashMap::new();
    for wave in waves {
        for wt in &wave.tasks {
            wave_lookup.insert(
                wt.task_index,
                (wave.wave_number, wt.dependency_labels.clone()),
            );
        }
    }

    let mut groups: Vec<KanbanColumnGroup> = KanbanColumn::ALL
        .into_iter()
        .map(|column| KanbanColumnGroup {
            column,
            tasks: Vec::new(),
        })
        .collect();

    for (idx, task) in tasks.iter().enumerate() {
        let col = kanban_column_for_status(task.status);
        let (wave_number, dependency_labels) = wave_lookup
            .remove(&idx)
            .unwrap_or_else(|| (idx.saturating_add(1), Vec::new()));
        let task_ref = KanbanTaskRef {
            task_index: idx,
            task_id: task.id.clone(),
            wave_number,
            dependency_labels,
        };
        if let Some(group) = groups.iter_mut().find(|g| g.column == col) {
            group.tasks.push(task_ref);
        }
    }

    // Surface Failed tasks before Review tasks inside the Review column.
    if let Some(review_group) = groups.iter_mut().find(|g| g.column == KanbanColumn::Review) {
        review_group.tasks.sort_by_key(|t| {
            let status = tasks.get(t.task_index).map(|task| task.status);
            (status != Some(FeatureTaskStatus::Failed), t.task_index)
        });
    }

    groups
}

/// Extracts a normalized `owner/repo` (or nested GitLab `group/sub/repo`) path from an HTTPS
/// or SSH git remote URL.
pub fn normalize_remote_repo_full_name(remote_url: &str) -> Option<String> {
    let trimmed = remote_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    let path_part = if let Some(idx) = trimmed.find("://") {
        let after_scheme = &trimmed[idx.saturating_add(3)..];
        let slash_idx = after_scheme.find('/')?;
        &after_scheme[slash_idx.saturating_add(1)..]
    } else if let Some((_user_host, rest)) = trimmed.split_once(':') {
        rest
    } else {
        return None;
    };
    let clean = path_part
        .trim_start_matches('/')
        .trim_end_matches('/')
        .trim_end_matches(".git")
        .trim_end_matches('/');
    if clean.is_empty() || !clean.contains('/') {
        return None;
    }
    Some(clean.to_string())
}

/// Builds a concise Pull Request / Merge Request description from a feature's tasks and
/// evaluation report.
pub fn build_feature_pr_body(
    feature: &agent_desk_core::feature::Feature,
    evaluation_report: &str,
) -> String {
    let mut lines = Vec::new();
    let req = feature.requirement.trim();
    if !req.is_empty() {
        lines.push("## Requirement".to_string());
        lines.push(req.to_string());
        lines.push(String::new());
    }
    if !feature.tasks.is_empty() {
        lines.push("## Tasks".to_string());
        for task in &feature.tasks {
            let mark = if task.status == FeatureTaskStatus::Done {
                "x"
            } else {
                " "
            };
            lines.push(format!("- [{mark}] {}", task.title.trim()));
        }
        lines.push(String::new());
    }
    let eval = evaluation_report.trim();
    if !eval.is_empty() {
        lines.push("## Evaluate Result".to_string());
        lines.push(eval.to_string());
    }
    lines.join("\n").trim().to_string()
}

/// Metadata retained from the most recent merge conflict so the user can launch
/// an agent session to resolve it on the feature branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeatureMergeConflictState {
    pub feature_id: String,
    pub feature_branch: String,
    pub base_branch: String,
    pub summary: ConflictSummary,
}

/// Pure UI state for the Desktop Features screen.
#[derive(Debug, Clone)]
pub struct FeatureUiState {
    pub features: Vec<FeatureView>,
    pub offline_unavailable: bool,
    pub loading: bool,
    pub action_pending: bool,
    pub action_error: Option<String>,
    pub action_notice: Option<String>,
    pub merge_conflict: Option<FeatureMergeConflictState>,
    pub selected_feature_id: Option<String>,
    pub project_filter: FeatureProjectFilter,
    pub selected_project_name: Option<String>,
    pub sidebar_collapsed: bool,
    pub status_filter: FeatureStatusFilter,
    pub requirement_expanded: bool,
    pub policy_panel_expanded: bool,
    pub supervisor_expanded: bool,
    pub policy_draft: Option<ExecutionPolicyDraft>,
    pub policy_draft_feature_id: Option<String>,
    pub detail_meta: HashMap<String, FeatureDetailMeta>,
    pub aggregate_diff: Option<agent_desk_core::feature::FeatureAggregateDiff>,
    pub aggregate_diff_feature_id: Option<String>,
    pub aggregate_diff_open: bool,
    pub aggregate_diff_loading: bool,
    pub aggregate_diff_error: Option<String>,
    pub tasks_view_mode: FeatureTasksViewMode,
    pub expanded_kanban_task_ids: HashSet<String>,
    pub list_task_expand_overrides: HashMap<String, bool>,
    pub dag_canvas: DagCanvasState,
    pub new_modal_open: bool,
    pub new_draft: NewFeatureDraft,
    pub task_editor: Option<TaskEditDraft>,
    pub checkpoint_note: String,
    pub checkpoint_note_feature_id: Option<String>,
    pub pending_delete_feature_id: Option<String>,
    pub open_menu: FeatureMenuState,
}

impl Default for FeatureUiState {
    fn default() -> Self {
        Self {
            features: Vec::new(),
            offline_unavailable: false,
            loading: false,
            action_pending: false,
            action_error: None,
            action_notice: None,
            merge_conflict: None,
            selected_feature_id: None,
            project_filter: FeatureProjectFilter::AllProjects,
            selected_project_name: None,
            sidebar_collapsed: false,
            status_filter: FeatureStatusFilter::All,
            requirement_expanded: true,
            policy_panel_expanded: true,
            supervisor_expanded: false,
            policy_draft: None,
            policy_draft_feature_id: None,
            detail_meta: HashMap::new(),
            aggregate_diff: None,
            aggregate_diff_feature_id: None,
            aggregate_diff_open: false,
            aggregate_diff_loading: false,
            aggregate_diff_error: None,
            tasks_view_mode: FeatureTasksViewMode::WaveList,
            expanded_kanban_task_ids: HashSet::new(),
            list_task_expand_overrides: HashMap::new(),
            dag_canvas: DagCanvasState::default(),
            new_modal_open: false,
            new_draft: NewFeatureDraft::default(),
            task_editor: None,
            checkpoint_note: String::new(),
            checkpoint_note_feature_id: None,
            pending_delete_feature_id: None,
            open_menu: FeatureMenuState::None,
        }
    }
}

impl FeatureUiState {
    pub fn toggle_kanban_task_expanded(&mut self, task_id: &str) {
        if !self.expanded_kanban_task_ids.remove(task_id) {
            self.expanded_kanban_task_ids.insert(task_id.to_string());
        }
    }

    pub fn is_kanban_task_expanded(&self, task_id: &str) -> bool {
        self.expanded_kanban_task_ids.contains(task_id)
    }

    /// Returns whether a task card in the WaveList view should start expanded by default.
    pub fn default_list_task_expanded(task: &FeatureTask) -> bool {
        if !task.last_error.trim().is_empty() {
            return true;
        }
        task.status != FeatureTaskStatus::Done
    }

    pub fn is_list_task_expanded(&self, task: &FeatureTask) -> bool {
        self.list_task_expand_overrides
            .get(&task.id)
            .copied()
            .unwrap_or_else(|| Self::default_list_task_expanded(task))
    }

    pub fn toggle_list_task_expanded(&mut self, task: &FeatureTask) {
        let next = !self.is_list_task_expanded(task);
        self.list_task_expand_overrides
            .insert(task.id.clone(), next);
    }

    pub fn are_all_list_tasks_expanded(&self, tasks: &[FeatureTask]) -> bool {
        let collapsible: Vec<&FeatureTask> = tasks
            .iter()
            .filter(|t| {
                !t.description.trim().is_empty()
                    || !t.depends_on.is_empty()
                    || !t.last_error.trim().is_empty()
            })
            .collect();
        !collapsible.is_empty() && collapsible.iter().all(|t| self.is_list_task_expanded(t))
    }

    pub fn set_all_list_tasks_expanded(&mut self, tasks: &[FeatureTask], expanded: bool) {
        for task in tasks {
            self.list_task_expand_overrides
                .insert(task.id.clone(), expanded);
        }
    }

    /// Replaces cached feature views and reconciles selection and pending delete state.
    pub fn set_features(&mut self, views: Vec<FeatureView>) {
        let prev_selected = self.selected_feature_id.clone();
        let prev_draft_was_clean = match (&self.policy_draft, &self.policy_draft_feature_id) {
            (Some(draft), Some(draft_fid)) => self
                .features
                .iter()
                .find(|v| v.feature.id == *draft_fid)
                .is_some_and(|v| !draft.is_dirty(&v.feature.execution_policy)),
            _ => true,
        };
        self.features = views;
        let valid_ids: HashSet<String> =
            self.features.iter().map(|v| v.feature.id.clone()).collect();
        self.detail_meta.retain(|id, _| valid_ids.contains(id));

        if let Some(ref pending_id) = self.pending_delete_feature_id
            && !valid_ids.contains(pending_id)
        {
            self.pending_delete_feature_id = None;
        }
        let still_exists = self
            .selected_feature_id
            .as_deref()
            .is_some_and(|id| valid_ids.contains(id));
        if !still_exists {
            self.selected_feature_id = self.features.first().map(|v| v.feature.id.clone());
        }
        if prev_selected != self.selected_feature_id {
            self.supervisor_expanded = false;
            self.action_notice = None;
            self.merge_conflict = None;
            self.aggregate_diff = None;
            self.aggregate_diff_feature_id = None;
            self.aggregate_diff_open = false;
            self.aggregate_diff_loading = false;
            self.aggregate_diff_error = None;
            self.dag_canvas.reset_view();
            self.dag_canvas.selected_task_id = None;
            self.dag_canvas.selected_edge = None;
            self.dag_canvas.error_banner = None;
        }
        if prev_selected == self.selected_feature_id && prev_draft_was_clean {
            self.reset_policy_draft();
        } else {
            self.sync_policy_draft();
        }
        self.sync_dag_canvas();
    }

    pub fn select_feature(&mut self, feature_id: String) {
        if self.selected_feature_id.as_deref() != Some(feature_id.as_str()) {
            self.selected_feature_id = Some(feature_id);
            self.supervisor_expanded = false;
            self.action_notice = None;
            self.merge_conflict = None;
            self.aggregate_diff = None;
            self.aggregate_diff_feature_id = None;
            self.aggregate_diff_open = false;
            self.aggregate_diff_loading = false;
            self.aggregate_diff_error = None;
            self.dag_canvas.reset_view();
            self.dag_canvas.selected_task_id = None;
            self.dag_canvas.selected_edge = None;
            self.dag_canvas.error_banner = None;
        }
        self.sync_policy_draft();
        self.sync_dag_canvas();
    }

    /// Synchronizes the DAG node canvas with the currently selected feature without jumping
    /// any node currently being dragged.
    pub fn sync_dag_canvas(&mut self) {
        let Some(selected) = self
            .selected_feature_id
            .as_deref()
            .and_then(|id| self.features.iter().find(|v| v.feature.id == id))
        else {
            self.dag_canvas.nodes.clear();
            self.dag_canvas.edges.clear();
            return;
        };
        self.dag_canvas.sync_from_feature(&selected.feature);
    }

    pub fn set_detail_meta(&mut self, feature_id: String, meta: FeatureDetailMeta) {
        self.detail_meta.insert(feature_id, meta);
    }

    pub fn selected_detail_meta(&self) -> Option<&FeatureDetailMeta> {
        let id = self.selected_feature_id.as_deref()?;
        self.detail_meta.get(id)
    }

    pub fn sync_policy_draft(&mut self) {
        let Some(selected) = self.selected_feature() else {
            self.policy_draft = None;
            self.policy_draft_feature_id = None;
            return;
        };
        let selected_id = selected.feature.id.clone();
        let saved_policy = selected.feature.execution_policy.clone();
        if self.policy_draft_feature_id.as_deref() != Some(selected_id.as_str())
            || self.policy_draft.is_none()
        {
            self.policy_draft_feature_id = Some(selected_id);
            self.policy_draft = Some(ExecutionPolicyDraft::from_policy(&saved_policy));
        }
    }

    pub fn reset_policy_draft(&mut self) {
        let Some(selected) = self.selected_feature() else {
            self.policy_draft = None;
            self.policy_draft_feature_id = None;
            return;
        };
        let selected_id = selected.feature.id.clone();
        let saved_policy = selected.feature.execution_policy.clone();
        self.policy_draft_feature_id = Some(selected_id);
        self.policy_draft = Some(ExecutionPolicyDraft::from_policy(&saved_policy));
    }

    pub fn toggle_supervisor_expanded(&mut self) {
        self.supervisor_expanded = !self.supervisor_expanded;
    }

    pub fn toggle_policy_panel(&mut self) {
        self.policy_panel_expanded = !self.policy_panel_expanded;
    }

    pub fn set_offline_unavailable(&mut self, offline: bool) {
        self.offline_unavailable = offline;
    }

    pub fn selected_feature(&self) -> Option<&FeatureView> {
        let id = self.selected_feature_id.as_deref()?;
        self.features.iter().find(|v| v.feature.id == id)
    }

    /// Toggles the Features vertical project sidebar independently.
    pub fn toggle_sidebar(&mut self) {
        self.sidebar_collapsed = !self.sidebar_collapsed;
    }

    /// Counts features belonging to a given project workspace/name.
    pub fn count_features_for_project(&self, project_path: &str, project_name: &str) -> usize {
        let norm_path = {
            let p = normalize_path(project_path);
            (!p.is_empty()).then_some(p)
        };
        let norm_name = {
            let n = project_name.trim().to_ascii_lowercase();
            (!n.is_empty()).then_some(n)
        };
        self.features
            .iter()
            .filter(|view| {
                matches_active_project(
                    &view.feature.workspace_path,
                    &view.feature.project_name,
                    norm_path.as_deref(),
                    norm_name.as_deref(),
                )
            })
            .count()
    }

    /// Counts features matching `filter` within the active project scope.
    pub fn count_features_for_status(
        &self,
        filter: FeatureStatusFilter,
        active_project_path: Option<&str>,
        active_project_name: Option<&str>,
    ) -> usize {
        self.features_in_project_scope(active_project_path, active_project_name)
            .into_iter()
            .filter(|view| filter.matches(view.progress.status))
            .count()
    }

    fn features_in_project_scope(
        &self,
        active_project_path: Option<&str>,
        active_project_name: Option<&str>,
    ) -> Vec<&FeatureView> {
        let norm_selected_name = self
            .selected_project_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let norm_active_path = active_project_path
            .map(normalize_path)
            .filter(|s| !s.is_empty());
        let norm_active_name = active_project_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);

        self.features
            .iter()
            .filter(|view| {
                if let Some(ref sel_name) = norm_selected_name {
                    matches_active_project(
                        &view.feature.workspace_path,
                        &view.feature.project_name,
                        None,
                        Some(sel_name.as_str()),
                    )
                } else {
                    match self.project_filter {
                        FeatureProjectFilter::AllProjects => true,
                        FeatureProjectFilter::CurrentProject => matches_active_project(
                            &view.feature.workspace_path,
                            &view.feature.project_name,
                            norm_active_path.as_deref(),
                            norm_active_name.as_deref(),
                        ),
                    }
                }
            })
            .collect()
    }

    pub fn filtered_features(
        &self,
        active_project_path: Option<&str>,
        active_project_name: Option<&str>,
    ) -> Vec<&FeatureView> {
        self.features_in_project_scope(active_project_path, active_project_name)
            .into_iter()
            .filter(|view| self.status_filter.matches(view.progress.status))
            .collect()
    }

    pub fn active_banners(&self) -> Vec<FeatureBannerEntry> {
        active_feature_banners(&self.features)
    }

    pub fn open_new_draft(
        &mut self,
        workspace_path: String,
        project_name: String,
        default_agent: AgentType,
        default_model: String,
    ) {
        self.new_draft = NewFeatureDraft {
            workspace_path,
            project_name,
            default_agent,
            default_model,
            ..Default::default()
        };
        self.new_modal_open = true;
        self.open_menu = FeatureMenuState::None;
        self.action_error = None;
    }

    pub fn open_new_task(&mut self, feature_id: String) {
        self.task_editor = Some(TaskEditDraft::new_task(feature_id));
        self.open_menu = FeatureMenuState::None;
        self.action_error = None;
    }

    pub fn open_edit_task(&mut self, feature_id: String, task: &FeatureTask) {
        self.task_editor = Some(TaskEditDraft::from_task(feature_id, task));
        self.open_menu = FeatureMenuState::None;
        self.action_error = None;
    }

    pub fn close_task_editor(&mut self) {
        self.task_editor = None;
        if matches!(
            self.open_menu,
            FeatureMenuState::TaskAgentPicker | FeatureMenuState::TaskModelPicker
        ) {
            self.open_menu = FeatureMenuState::None;
        }
    }

    pub fn toggle_menu(&mut self, menu: FeatureMenuState) {
        if self.open_menu == menu {
            self.open_menu = FeatureMenuState::None;
        } else {
            self.open_menu = menu;
        }
    }

    pub fn close_menu(&mut self) {
        self.open_menu = FeatureMenuState::None;
    }
}

/// Summary indicators consumed by the top-bar Tools dropdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FeatureTopBarSummary {
    pub active_count: usize,
    pub has_waiting_confirm: bool,
    pub has_running: bool,
}

fn matches_active_project(
    workspace_path: &str,
    project_name: &str,
    active_path: Option<&str>,
    active_name_lower: Option<&str>,
) -> bool {
    if let Some(target_path) = active_path
        && !workspace_path.trim().is_empty()
        && normalize_path(workspace_path) == target_path
    {
        return true;
    }
    if let Some(target_name) = active_name_lower
        && project_name.trim().eq_ignore_ascii_case(target_name)
    {
        return true;
    }
    active_path.is_none() && active_name_lower.is_none()
}

/// Selects the single `Review` task ID for `view`, prioritizing `progress.current_task_id`
/// and falling back to the first `Review` task in order.
pub fn active_review_task_id(view: &FeatureView) -> Option<&str> {
    if let Some(cur_id) = view.progress.current_task_id.as_deref()
        && view
            .feature
            .tasks
            .iter()
            .any(|t| t.id == cur_id && t.status == FeatureTaskStatus::Review)
    {
        return Some(cur_id);
    }
    view.feature
        .tasks
        .iter()
        .find(|t| t.status == FeatureTaskStatus::Review)
        .map(|t| t.id.as_str())
}

/// Returns the single task ID that owns the shared checkpoint note input card.
///
/// Only returns `Some` when the feature has an active run waiting at a checkpoint.
pub fn active_checkpoint_review_task_id(view: &FeatureView) -> Option<&str> {
    if view.feature.active_run_id.trim().is_empty()
        || view.progress.active_run_status
            != Some(agent_desk_core::workflow::WorkflowRunStatus::WaitingCheckpoint)
    {
        return None;
    }
    active_review_task_id(view)
}

/// Returns `true` when the feature's active run is waiting at a checkpoint,
/// but no task is currently in `Review` status to host the inline confirm card.
pub fn needs_fallback_checkpoint_card(view: &FeatureView) -> bool {
    !view.feature.active_run_id.trim().is_empty()
        && view.progress.active_run_status
            == Some(agent_desk_core::workflow::WorkflowRunStatus::WaitingCheckpoint)
        && active_checkpoint_review_task_id(view).is_none()
}

/// Returns the state key identifying the owner of the shared checkpoint note input.
///
/// Uses `<feature_id>:<task_id>` when a `Review` task hosts the inline card, or
/// `<feature_id>:__checkpoint__` when the fallback checkpoint card hosts it.
pub fn active_checkpoint_note_key(view: &FeatureView) -> Option<String> {
    if let Some(tid) = active_checkpoint_review_task_id(view) {
        return Some(format!("{}:{tid}", view.feature.id));
    }
    needs_fallback_checkpoint_card(view).then(|| format!("{}:__checkpoint__", view.feature.id))
}

/// Reports whether a task row's `Run` button should be enabled.
pub fn can_run_task_row(locked: bool, is_run_busy: bool, status: FeatureTaskStatus) -> bool {
    !locked && !is_run_busy && status != FeatureTaskStatus::Done
}

/// Reports whether a task row's quick-status buttons (`Done`/`Reopen`/`Todo`) should be enabled.
pub fn can_edit_task_status_row(locked: bool, is_checkpoint_task: bool) -> bool {
    !locked && !is_checkpoint_task
}

/// Resolves the effective agent type used when browsing models for a task editor draft.
///
/// Falls back to the parent feature's `default_agent` when the task inherits its agent.
pub fn effective_task_editor_agent<'a>(
    task_agent: Option<&'a AgentType>,
    feature_default_agent: &'a AgentType,
) -> &'a AgentType {
    task_agent.unwrap_or(feature_default_agent)
}

/// Returns the single primary action label shown inline on a confirmed task row.
pub fn task_row_primary_run_label(status: FeatureTaskStatus) -> &'static str {
    match status {
        FeatureTaskStatus::Failed | FeatureTaskStatus::Reopen => "Retry",
        _ => "Run",
    }
}

/// Formats an `AgentModelInfo` label preferring `name` over a shortened `id`.
pub fn format_model_label(model_id: &str, model_name: &str) -> String {
    let trimmed_name = model_name.trim();
    if !trimmed_name.is_empty() {
        return trimmed_name.to_string();
    }
    let trimmed_id = model_id.trim();
    if let Some((_, tail)) = trimmed_id.rsplit_once('/') {
        tail.to_string()
    } else {
        trimmed_id.to_string()
    }
}

/// Returns active feature count and dot flags for the top-bar `Features` menu item.
pub fn top_bar_feature_indicators(features: &[FeatureView]) -> FeatureTopBarSummary {
    let mut summary = FeatureTopBarSummary::default();
    for view in features {
        let status = view.progress.status;
        if status.is_active() {
            summary.active_count = summary.active_count.saturating_add(1);
        }
        if status == FeatureStatus::WaitingConfirm {
            summary.has_waiting_confirm = true;
        }
        if matches!(status, FeatureStatus::Running | FeatureStatus::Planning) {
            summary.has_running = true;
        }
    }
    summary
}

fn banner_priority(status: FeatureStatus) -> u8 {
    match status {
        FeatureStatus::WaitingConfirm => 3,
        FeatureStatus::Running => 2,
        FeatureStatus::Paused => 1,
        _ => 0,
    }
}

fn resolve_banner_session_id(view: &FeatureView) -> Option<String> {
    if let Some(cur_id) = view.progress.current_task_id.as_deref()
        && let Some(task) = view.feature.tasks.iter().find(|t| t.id == cur_id)
    {
        let sid = task.latest_session_id.trim();
        if !sid.is_empty() {
            return Some(sid.to_string());
        }
    }
    let latest_task_sid = view
        .feature
        .tasks
        .iter()
        .filter(|t| !t.latest_session_id.trim().is_empty())
        .max_by(|a, b| a.updated_at_ms.cmp(&b.updated_at_ms))
        .map(|t| t.latest_session_id.trim().to_string());
    if latest_task_sid.is_some() {
        return latest_task_sid;
    }
    let plan_sid = view.feature.planning_session_id.trim();
    (!plan_sid.is_empty()).then(|| plan_sid.to_string())
}

/// Projects features currently in `WaitingConfirm`, `Running`, or `Paused` into banner entries.
pub fn active_feature_banners(features: &[FeatureView]) -> Vec<FeatureBannerEntry> {
    let mut entries: Vec<(u8, i64, FeatureBannerEntry)> = features
        .iter()
        .filter_map(|view| {
            let status = view.progress.status;
            let priority = banner_priority(status);
            if priority == 0 {
                return None;
            }
            let active_run_id = view.feature.active_run_id.trim().to_string();
            let has_run = !active_run_id.is_empty();
            let checkpoint_task_id = active_checkpoint_review_task_id(view);
            let confirm_task_id = checkpoint_task_id
                .or_else(|| active_review_task_id(view))
                .map(str::to_string);
            let is_checkpoint_confirm = has_run
                && view.progress.active_run_status
                    == Some(agent_desk_core::workflow::WorkflowRunStatus::WaitingCheckpoint);
            let can_confirm = status == FeatureStatus::WaitingConfirm
                && (is_checkpoint_confirm || confirm_task_id.is_some());
            let entry = FeatureBannerEntry {
                feature_id: view.feature.id.clone(),
                title: view.feature.title.clone(),
                status,
                project_name: view.feature.project_name.clone(),
                current_task_title: view.progress.current_task_title.clone(),
                done_tasks: view.progress.done_tasks,
                total_tasks: view.progress.total_tasks,
                percent: view.progress.percent,
                active_run_id,
                latest_session_id: resolve_banner_session_id(view),
                can_confirm,
                confirm_task_id,
                is_checkpoint_confirm,
                can_pause: status == FeatureStatus::Running && has_run,
                can_resume: status == FeatureStatus::Paused && has_run,
            };
            Some((priority, view.feature.updated_at_ms, entry))
        })
        .collect();

    entries.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| a.2.feature_id.cmp(&b.2.feature_id))
    });
    entries.into_iter().map(|(_, _, entry)| entry).collect()
}

/// Swaps `task_id` one position up or down inside `task_ids`, returning `None` if not movable.
pub fn swap_task_order(task_ids: &[String], task_id: &str, move_up: bool) -> Option<Vec<String>> {
    let pos = task_ids.iter().position(|id| id == task_id)?;
    let target = if move_up {
        pos.checked_sub(1)?
    } else {
        let next = pos.checked_add(1)?;
        if next >= task_ids.len() {
            return None;
        }
        next
    };
    let mut reordered = task_ids.to_vec();
    reordered.swap(pos, target);
    Some(reordered)
}

/// Offline notice shown when `EmbeddedServerHandle::feature_manager()` is unavailable.
pub fn feature_offline_banner_text() -> &'static str {
    "Local server is offline — Features are unavailable in read-only mode."
}

/// English display label for a [`FeatureStatus`].
pub fn feature_status_label(status: FeatureStatus) -> &'static str {
    match status {
        FeatureStatus::Brainstorming => "Brainstorming",
        FeatureStatus::SpecReview => "Spec Review",
        FeatureStatus::Planning => "Planning",
        FeatureStatus::PlanFailed => "Plan Failed",
        FeatureStatus::Draft => "Draft",
        FeatureStatus::WaitingConfirm => "Waiting Confirm",
        FeatureStatus::Running => "Running",
        FeatureStatus::Paused => "Paused",
        FeatureStatus::Done => "Done",
        FeatureStatus::Ready => "Ready",
    }
}

/// Returns the active pre-confirmation step number (`1` Brainstorm, `2` Spec,
/// `3` Draft Tasks, `4` Confirm) for the 4-step workflow header.
pub fn feature_pre_confirm_step(view: &FeatureView) -> u8 {
    if !view.feature.tasks.is_empty() {
        return 4;
    }
    if view.feature.spec_approved {
        return 3;
    }
    if !view.feature.spec_markdown.trim().is_empty()
        || !view.feature.spec_draft_run_id.trim().is_empty()
    {
        return 2;
    }
    1
}

/// Finds an unconfirmed feature whose `brainstorm_session_id` matches `session_id`.
pub fn active_brainstorm_feature_for_session<'a>(
    features: &'a [FeatureView],
    session_id: &str,
) -> Option<&'a FeatureView> {
    let sid = session_id.trim();
    if sid.is_empty() {
        return None;
    }
    features
        .iter()
        .find(|view| !view.feature.confirmed && view.feature.brainstorm_session_id.trim() == sid)
}

/// English display label for a [`FeatureTaskStatus`].
pub fn feature_task_status_label(status: FeatureTaskStatus) -> &'static str {
    match status {
        FeatureTaskStatus::Draft => "Draft",
        FeatureTaskStatus::Todo => "Todo",
        FeatureTaskStatus::Reopen => "Reopen",
        FeatureTaskStatus::Doing => "Doing",
        FeatureTaskStatus::Review => "Review",
        FeatureTaskStatus::Done => "Done",
        FeatureTaskStatus::Failed => "Failed",
    }
}

/// Compact progress summary string (`done/total (percent%)`).
pub fn format_progress_summary(done_tasks: usize, total_tasks: usize, percent: u8) -> String {
    format!("{done_tasks}/{total_tasks} ({percent}%)")
}

/// Compact inline task progress label (`done of total`), e.g. `1 of 4`.
pub fn format_task_progress_of(done_tasks: usize, total_tasks: usize) -> String {
    format!("{done_tasks} of {total_tasks}")
}

/// Collapses a feature requirement into a single-line preview for list cards.
pub fn format_feature_description_preview(requirement: &str) -> Option<String> {
    let joined = requirement
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if joined.is_empty() {
        None
    } else {
        Some(joined)
    }
}

/// Formats a [`FeatureError`] into a concise English user-facing message.
pub fn format_feature_error(err: &FeatureError) -> String {
    err.to_string()
}

/// One task reference placed inside a [`FeatureWaveGroup`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeatureWaveTaskRef {
    pub task_index: usize,
    pub task_id: String,
    pub depends_on: Vec<String>,
    pub dependency_labels: Vec<String>,
}

/// One 1-indexed execution wave returned by [`group_tasks_into_waves`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeatureWaveGroup {
    pub wave_number: usize,
    pub tasks: Vec<FeatureWaveTaskRef>,
    pub is_parallel_running: bool,
    pub doing_count: usize,
    pub done_count: usize,
    pub failed_count: usize,
}

/// Returns `true` when at least one task declares a DAG dependency.
pub fn is_dag_mode(tasks: &[FeatureTask]) -> bool {
    tasks
        .iter()
        .any(|task| task.depends_on.iter().any(|dep| !dep.trim().is_empty()))
}

/// Returns how many tasks are currently running simultaneously (`FeatureTaskStatus::Doing`).
pub fn parallel_running_task_count(tasks: &[FeatureTask]) -> usize {
    tasks
        .iter()
        .filter(|task| task.status == FeatureTaskStatus::Doing)
        .count()
}

/// Groups feature tasks into topological execution waves via [`compute_waves`].
///
/// Legacy sequential tasks (without `depends_on`) and malformed/cyclic graphs fall back cleanly
/// to singleton sequential waves so the UI never fails to render tasks.
pub fn group_tasks_into_waves(tasks: &[FeatureTask]) -> Vec<FeatureWaveGroup> {
    if tasks.is_empty() {
        return Vec::new();
    }

    let specs: Vec<WorkflowStepSpec> = tasks
        .iter()
        .map(|task| WorkflowStepSpec {
            id: task.id.clone(),
            title: task.title.clone(),
            kind: WorkflowStepKind::AgentPrompt,
            depends_on: task.depends_on.clone(),
            ..Default::default()
        })
        .collect();

    let raw_waves =
        compute_waves(&specs).unwrap_or_else(|_| (0..tasks.len()).map(|idx| vec![idx]).collect());

    let task_lookup: HashMap<&str, (usize, &str)> = tasks
        .iter()
        .enumerate()
        .map(|(idx, task)| (task.id.trim(), (idx, task.title.trim())))
        .collect();

    raw_waves
        .into_iter()
        .enumerate()
        .map(|(wave_idx, indices)| {
            let mut doing_count = 0usize;
            let mut done_count = 0usize;
            let mut failed_count = 0usize;
            let mut refs = Vec::with_capacity(indices.len());

            for task_index in indices {
                let Some(task) = tasks.get(task_index) else {
                    continue;
                };
                match task.status {
                    FeatureTaskStatus::Doing => doing_count = doing_count.saturating_add(1),
                    FeatureTaskStatus::Done => done_count = done_count.saturating_add(1),
                    FeatureTaskStatus::Failed => failed_count = failed_count.saturating_add(1),
                    FeatureTaskStatus::Draft
                    | FeatureTaskStatus::Todo
                    | FeatureTaskStatus::Reopen
                    | FeatureTaskStatus::Review => {}
                }

                let mut seen = HashSet::new();
                let mut depends_on = Vec::new();
                let mut dependency_labels = Vec::new();
                for raw_dep in &task.depends_on {
                    let dep_id = raw_dep.trim();
                    if dep_id.is_empty() || !seen.insert(dep_id.to_string()) {
                        continue;
                    }
                    depends_on.push(dep_id.to_string());
                    let label = match task_lookup.get(dep_id) {
                        Some((idx, title)) if !title.is_empty() => {
                            format!("#{:02} {title}", idx.saturating_add(1))
                        }
                        Some((idx, _)) => format!("#{:02}", idx.saturating_add(1)),
                        None => dep_id.to_string(),
                    };
                    dependency_labels.push(label);
                }

                refs.push(FeatureWaveTaskRef {
                    task_index,
                    task_id: task.id.clone(),
                    depends_on,
                    dependency_labels,
                });
            }

            FeatureWaveGroup {
                wave_number: wave_idx.saturating_add(1),
                is_parallel_running: doing_count > 1,
                doing_count,
                done_count,
                failed_count,
                tasks: refs,
            }
        })
        .collect()
}

/// Formats a compact header string for a wave group.
pub fn format_wave_header(wave: &FeatureWaveGroup) -> String {
    let total = wave.tasks.len();
    let mut parts = vec![format!("Wave {}", wave.wave_number)];
    if total > 0 {
        parts.push(format!("{}/{total} done", wave.done_count));
    }
    if wave.is_parallel_running {
        parts.push(format!("{} parallel running", wave.doing_count));
    } else if wave.doing_count == 1 {
        parts.push("running".to_string());
    }
    if wave.failed_count > 0 {
        parts.push(format!("{} failed", wave.failed_count));
    }
    parts.join(" · ")
}

/// Toggles `dep_id` inside a task's `depends_on` list while blocking self-dependencies.
pub fn toggle_task_dependency(current: &[String], task_id: &str, dep_id: &str) -> Vec<String> {
    let target_tid = task_id.trim();
    let target_dep = dep_id.trim();
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut existed = false;

    for raw in current {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == target_tid || !seen.insert(trimmed.to_string()) {
            continue;
        }
        if trimmed == target_dep {
            existed = true;
            continue;
        }
        out.push(trimmed.to_string());
    }

    if !existed && !target_dep.is_empty() && target_dep != target_tid {
        out.push(target_dep.to_string());
    }
    out
}

/// Short autonomy level label (`L1`, `L2`, `L3`).
pub fn autonomy_level_short_label(level: AutonomyLevel) -> &'static str {
    match level {
        AutonomyLevel::Conservative => "L1",
        AutonomyLevel::Bounded => "L2",
        AutonomyLevel::High => "L3",
    }
}

/// Full display label for an [`AutonomyLevel`].
pub fn autonomy_level_label(level: AutonomyLevel) -> &'static str {
    match level {
        AutonomyLevel::Conservative => "L1 · Conservative",
        AutonomyLevel::Bounded => "L2 · Bounded",
        AutonomyLevel::High => "L3 · High",
    }
}

/// Display label for a [`FailurePolicy`].
pub fn failure_policy_label(policy: FailurePolicy) -> &'static str {
    match policy {
        FailurePolicy::ContinueIndependent => "ContinueIndependent",
        FailurePolicy::FailFast => "FailFast",
    }
}

/// Compact summary badge string for an [`ExecutionPolicy`].
pub fn format_policy_summary(policy: &ExecutionPolicy) -> String {
    let normalized = policy.normalized();
    let mut parts = vec![
        autonomy_level_short_label(normalized.autonomy_level).to_string(),
        format!("{}x", normalized.max_concurrency),
        failure_policy_label(normalized.failure_policy).to_string(),
    ];
    if normalized.enable_ai_review {
        parts.push("AI Review".to_string());
    }
    if !normalized.evaluate_commands.is_empty() {
        parts.push(format!("{} cmd", normalized.evaluate_commands.len()));
    }
    parts.join(" · ")
}

/// Display label for a [`SupervisorEventKind`].
pub fn supervisor_event_kind_label(kind: SupervisorEventKind) -> &'static str {
    match kind {
        SupervisorEventKind::Retry => "Retry",
        SupervisorEventKind::FallbackAgent => "Fallback Agent",
        SupervisorEventKind::InjectFixStep => "Inject Fix Step",
        SupervisorEventKind::AutoResolveConflict => "Auto-Resolve Conflict",
        SupervisorEventKind::PauseForUser => "Pause For User",
    }
}

/// Normalized event row displayed inside the expanded Supervisor log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupervisorEventRow {
    pub id: String,
    pub kind: SupervisorEventKind,
    pub kind_label: &'static str,
    pub step_id: String,
    pub message: String,
    pub created_at_ms: i64,
}

/// Projected Supervisor banner view model showing the latest event and toggle state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupervisorBannerView {
    pub latest_kind_label: &'static str,
    pub latest_step_id: String,
    pub latest_message: String,
    pub total_count: usize,
    pub entries: Vec<SupervisorEventRow>,
    pub expanded: bool,
    pub toggle_label: String,
}

/// Formats the Supervisor audit trail into a compact banner view ordered newest first.
pub fn build_supervisor_banner(
    events: &[SupervisorEvent],
    expanded: bool,
) -> Option<SupervisorBannerView> {
    if events.is_empty() {
        return None;
    }
    let mut ordered: Vec<(usize, &SupervisorEvent)> = events.iter().enumerate().collect();
    ordered.sort_by(|a, b| {
        b.1.created_at_ms
            .cmp(&a.1.created_at_ms)
            .then_with(|| b.0.cmp(&a.0))
    });

    let entries: Vec<SupervisorEventRow> = ordered
        .into_iter()
        .map(|(_, ev)| {
            let kind_label = supervisor_event_kind_label(ev.kind);
            let msg = ev.message.trim();
            SupervisorEventRow {
                id: ev.id.clone(),
                kind: ev.kind,
                kind_label,
                step_id: ev.step_id.trim().to_string(),
                message: if msg.is_empty() {
                    kind_label.to_string()
                } else {
                    msg.to_string()
                },
                created_at_ms: ev.created_at_ms,
            }
        })
        .collect();

    let total_count = entries.len();
    let latest = entries.first()?;
    let toggle_label = if expanded {
        "Hide log".to_string()
    } else if total_count > 1 {
        format!("View all ({total_count})")
    } else {
        "Details".to_string()
    };

    Some(SupervisorBannerView {
        latest_kind_label: latest.kind_label,
        latest_step_id: latest.step_id.clone(),
        latest_message: latest.message.clone(),
        total_count,
        entries,
        expanded,
        toggle_label,
    })
}

/// Formats the dirty workspace warning with extra DAG context when the feature uses DAG waves.
pub fn format_dirty_workspace_warning(warning: Option<&str>, has_dag: bool) -> Option<String> {
    let trimmed = warning?.trim();
    if trimmed.is_empty() {
        return None;
    }
    if has_dag && !trimmed.to_ascii_lowercase().contains("dag") {
        Some(format!(
            "{trimmed} (Note when starting DAG runs or merging into the base branch.)"
        ))
    } else {
        Some(trimmed.to_string())
    }
}

/// Prefers the feature's persisted evaluation report, falling back to the latest run's report.
pub fn effective_evaluation_report<'a>(feature_report: &'a str, run_report: &'a str) -> &'a str {
    let feat = feature_report.trim();
    if !feat.is_empty() {
        return feat;
    }
    run_report.trim()
}

/// Selects the best session ID to open when viewing a feature's diff.
pub fn resolve_feature_diff_session_id(view: &FeatureView) -> Option<String> {
    resolve_banner_session_id(view)
}

/// Derives a clean default template name from a feature title.
pub fn default_template_name(feature_title: &str) -> String {
    let trimmed = feature_title.trim();
    if trimmed.is_empty() {
        "Feature Template".to_string()
    } else if trimmed.to_ascii_lowercase().ends_with("template") {
        trimmed.to_string()
    } else {
        format!("{trimmed} Template")
    }
}

/// View model for the Evaluate Result card and post-run actions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvaluateResultSummary {
    pub report: String,
    pub status_label: &'static str,
    pub passed: Option<bool>,
    pub feature_branch: String,
    pub base_branch: String,
    pub merged_branch: String,
    pub merged_at_ms: Option<i64>,
    pub is_merged: bool,
    pub can_merge: bool,
    pub is_dirty: bool,
    pub can_view_diff: bool,
    pub diff_session_id: Option<String>,
    pub template_name_default: String,
}

/// Classifies an evaluation report into `(passed, status_label)` by checking
/// command marker prefixes (`[FAIL]` / `[PASS]`) at the start of lines before
/// any `## AI Review` section, avoiding false positives from words like "failed"
/// inside test output or review prose.
pub fn classify_evaluation_report(report: &str) -> (Option<bool>, &'static str) {
    let trimmed = report.trim();
    if trimmed.is_empty() {
        return (None, "Pending");
    }

    let mut has_pass = false;
    let mut has_fail = false;
    for line in trimmed.lines() {
        let l = line.trim();
        if l.eq_ignore_ascii_case("## AI Review") {
            break;
        }
        let upper = l.to_ascii_uppercase();
        if upper.starts_with("[FAIL]") {
            has_fail = true;
            break;
        } else if upper.starts_with("[PASS]") {
            has_pass = true;
        }
    }

    if has_fail {
        (Some(false), "Failed")
    } else if has_pass {
        (Some(true), "Passed")
    } else {
        (None, "Report")
    }
}

/// Builds the Evaluate Result summary card when a report, feature branch, or completed run exists.
pub fn build_evaluate_result_summary(
    view: &FeatureView,
    run_eval_report: &str,
    dirty_warning: Option<&str>,
) -> Option<EvaluateResultSummary> {
    let report = effective_evaluation_report(&view.feature.evaluation_report, run_eval_report);
    let feature_branch = view.feature.feature_branch.trim();
    let base_branch = view.feature.base_branch.trim();
    let merged_branch = view.feature.merged_branch.trim();
    let merged_at_ms = view.feature.merged_at_ms;
    let is_merged = merged_at_ms.is_some()
        || (feature_branch.is_empty()
            && !base_branch.is_empty()
            && view.progress.status == FeatureStatus::Done);
    if report.is_empty() && feature_branch.is_empty() && view.progress.status != FeatureStatus::Done
    {
        return None;
    }

    let (passed, status_label) = classify_evaluation_report(report);

    let is_dirty = dirty_warning.is_some_and(|w| !w.trim().is_empty());
    let can_merge = !is_merged
        && !feature_branch.is_empty()
        && !base_branch.is_empty()
        && feature_branch != base_branch
        && !is_dirty;
    let diff_session_id = resolve_feature_diff_session_id(view);
    let can_view_diff = diff_session_id.is_some();

    Some(EvaluateResultSummary {
        report: report.to_string(),
        status_label,
        passed,
        feature_branch: feature_branch.to_string(),
        base_branch: base_branch.to_string(),
        merged_branch: merged_branch.to_string(),
        merged_at_ms,
        is_merged,
        can_merge,
        is_dirty,
        can_view_diff,
        diff_session_id,
        template_name_default: default_template_name(&view.feature.title),
    })
}

/// Category of condition currently preventing **Merge into Base**.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeBlockerKind {
    MissingBranches,
    SameBranch,
    DirtyWorkspace,
    Busy,
}

/// One active condition blocking **Merge into Base**, rendered in the Evaluate Result checklist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeBlocker {
    pub kind: MergeBlockerKind,
    pub title: &'static str,
    pub detail: String,
}

/// Collects every active condition currently blocking **Merge into Base**.
pub fn collect_merge_blockers(
    summary: &EvaluateResultSummary,
    dirty_warning: Option<&str>,
    busy: bool,
    is_run_busy: bool,
) -> Vec<MergeBlocker> {
    if summary.is_merged {
        return Vec::new();
    }

    let mut blockers = Vec::new();
    let feature_branch = summary.feature_branch.trim();
    let base_branch = summary.base_branch.trim();

    if feature_branch.is_empty() || base_branch.is_empty() {
        let detail = match (feature_branch.is_empty(), base_branch.is_empty()) {
            (true, true) => {
                "Both feature_branch and base_branch are missing before merging.".to_string()
            }
            (true, false) => format!(
                "feature_branch is missing (base_branch is '{base_branch}'). Run the feature workflow with a branch or merge manually."
            ),
            (false, true) => {
                format!("base_branch is missing (feature_branch is '{feature_branch}').")
            }
            (false, false) => unreachable!(),
        };
        blockers.push(MergeBlocker {
            kind: MergeBlockerKind::MissingBranches,
            title: "Missing branch information",
            detail,
        });
    } else if feature_branch == base_branch {
        blockers.push(MergeBlocker {
            kind: MergeBlockerKind::SameBranch,
            title: "Feature branch equals base branch",
            detail: format!("Cannot merge '{feature_branch}' into itself."),
        });
    }

    if summary.is_dirty {
        let detail = dirty_warning
            .map(str::trim)
            .filter(|w| !w.is_empty())
            .unwrap_or("Commit or stash changes in the main workspace before merging.")
            .to_string();
        blockers.push(MergeBlocker {
            kind: MergeBlockerKind::DirtyWorkspace,
            title: "Uncommitted changes in main workspace",
            detail,
        });
    }

    if busy || is_run_busy {
        blockers.push(MergeBlocker {
            kind: MergeBlockerKind::Busy,
            title: "Operation in progress",
            detail: if is_run_busy {
                "Wait for the active workflow run to finish before merging.".to_string()
            } else {
                "Wait for the current action to finish before merging.".to_string()
            },
        });
    }

    blockers
}

/// Returns an accurate tooltip explaining why **Merge into Base** is enabled or disabled.
pub fn merge_disabled_tooltip(summary: &EvaluateResultSummary) -> &'static str {
    if summary.is_merged {
        "Feature branch already merged into base branch"
    } else if summary.feature_branch.is_empty() && summary.base_branch.is_empty() {
        "No feature/base branch to merge"
    } else if summary.feature_branch.is_empty() {
        "Missing feature_branch to merge"
    } else if summary.base_branch.is_empty() {
        "Missing base_branch to merge"
    } else if summary.feature_branch == summary.base_branch {
        "Feature branch and base branch are the same"
    } else if summary.is_dirty {
        "Commit or stash changes in the main workspace before merging"
    } else {
        "Merge feature branch into the base branch"
    }
}

/// Formats a [`MergeOutcome`] into either a success notice (`Ok`) or conflict error (`Err`).
pub fn format_merge_outcome(
    outcome: &MergeOutcome,
    feature_branch: &str,
    base_branch: &str,
) -> Result<String, String> {
    match outcome {
        MergeOutcome::Merged => Ok(format!(
            "Merged branch '{feature_branch}' into '{base_branch}'."
        )),
        MergeOutcome::Conflict(summary) => {
            let mut details = Vec::new();
            if !summary.files.is_empty() {
                details.push(format!("files: {}", summary.files.join(", ")));
            }
            if summary.has_binary {
                details.push("has binary conflict".to_string());
            }
            if summary.has_delete_modify {
                details.push("has delete/modify conflict".to_string());
            }
            if details.is_empty() {
                Err(format!(
                    "Merge conflict while merging '{feature_branch}' into '{base_branch}'."
                ))
            } else {
                Err(format!(
                    "Merge conflict while merging '{feature_branch}' into '{base_branch}' ({}).",
                    details.join("; ")
                ))
            }
        }
    }
}

/// Collects deduplicated `(project_name, repo_root_path)` choices from registered projects and
/// sessions.
///
/// Sessions running inside isolated git worktrees (`<repo_root>/.worktrees/ad-*` or with
/// `worktree.repo_root` set) are resolved back to their parent repository root so they do not
/// appear as duplicate project entries.
pub fn collect_project_choices(
    projects: &[Project],
    sessions: &[Session],
) -> Vec<(String, String)> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for proj in projects {
        let path = normalize_path(&proj.path);
        let key = normalize_project_path(&path);
        if key.is_empty() || !seen.insert(key) {
            continue;
        }
        let name = if proj.name.trim().is_empty() {
            path.rsplit('/').next().unwrap_or(&path).to_string()
        } else {
            proj.name.trim().to_string()
        };
        out.push((name, path));
    }
    for sess in sessions {
        let path = normalize_path(effective_session_project_path(sess));
        let key = normalize_project_path(&path);
        if key.is_empty() || !seen.insert(key) {
            continue;
        }
        let name = if sess.project_name.trim().is_empty() {
            path.rsplit('/').next().unwrap_or(&path).to_string()
        } else {
            sess.project_name.trim().to_string()
        };
        out.push((name, path));
    }
    out.sort_by(|a, b| {
        a.0.to_lowercase()
            .cmp(&b.0.to_lowercase())
            .then_with(|| a.1.cmp(&b.1))
    });
    out
}

/// Resolves the initial `(project_name, workspace_path)` when opening the New Feature modal.
///
/// Ensures an active session inside a managed worktree resolves to its parent repository root, and
/// keeps the selected project consistent with `choices`.
pub fn resolve_initial_project_selection(
    selected_project: Option<&str>,
    active_session: Option<&Session>,
    choices: &[(String, String)],
) -> (String, String) {
    let active_root = active_session
        .map(|s| normalize_path(effective_session_project_path(s)))
        .filter(|s| !s.is_empty());
    let active_key = active_root.as_deref().map(normalize_project_path);

    if let Some(sel_name) = selected_project.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(key) = active_key.as_deref()
            && let Some(found) = choices
                .iter()
                .find(|(n, p)| normalize_project_path(p) == key && n.eq_ignore_ascii_case(sel_name))
        {
            return found.clone();
        }
        if let Some(found) = choices
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(sel_name))
        {
            return found.clone();
        }
    }

    if let Some(root) = active_root {
        let key = normalize_project_path(&root);
        if let Some(found) = choices
            .iter()
            .find(|(_, p)| normalize_project_path(p) == key)
        {
            return found.clone();
        }
        let name = active_session
            .map(|s| s.project_name.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| root.rsplit('/').next().unwrap_or(&root).to_string());
        return (name, root);
    }

    choices.first().cloned().unwrap_or_default()
}

/// Shortens a filesystem path for display by replacing the `HOME` prefix with `~`.
pub fn display_short_path(path: &str, home_dir: Option<&str>) -> String {
    let trimmed = path.trim();
    if let Some(home) = home_dir.map(str::trim).filter(|h| !h.is_empty()) {
        let home_norm = home.trim_end_matches('/');
        if trimmed == home_norm {
            return "~".to_string();
        }
        if let Some(rest) = trimmed.strip_prefix(home_norm)
            && rest.starts_with('/')
        {
            return format!("~{rest}");
        }
    }
    trimmed.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_desk_core::feature::{Feature, FeatureTask};
    use agent_desk_core::workflow::WorkflowRunStatus;

    fn make_task(
        id: &str,
        title: &str,
        status: FeatureTaskStatus,
        order: usize,
        session_id: &str,
    ) -> FeatureTask {
        FeatureTask {
            id: id.to_string(),
            title: title.to_string(),
            status,
            order,
            latest_session_id: session_id.to_string(),
            updated_at_ms: 1_000 + i64::try_from(order).unwrap_or(0),
            ..Default::default()
        }
    }

    fn make_view(
        id: &str,
        project_name: &str,
        confirmed: bool,
        tasks: Vec<FeatureTask>,
        active_run_id: &str,
        active_run_status: Option<WorkflowRunStatus>,
        updated_at_ms: i64,
    ) -> FeatureView {
        let feature = Feature {
            id: id.to_string(),
            project_name: project_name.to_string(),
            workspace_path: format!("/ws/{project_name}"),
            title: format!("Title {id}"),
            requirement: "Ship feature flow".to_string(),
            confirmed,
            active_run_id: active_run_id.to_string(),
            tasks,
            updated_at_ms,
            ..Default::default()
        };
        feature.into_view(active_run_status)
    }

    #[test]
    fn active_banner_surfaces_running_and_waiting_features() {
        let running = make_view(
            "f-run",
            "agent-desk",
            true,
            vec![
                make_task("t1", "Models", FeatureTaskStatus::Done, 0, "s1"),
                make_task("t2", "View", FeatureTaskStatus::Doing, 1, "s2"),
                make_task("t3", "Tests", FeatureTaskStatus::Todo, 2, ""),
            ],
            "wfr-run",
            Some(WorkflowRunStatus::Running),
            200,
        );
        let waiting = make_view(
            "f-wait",
            "agent-desk",
            true,
            vec![
                make_task("t1", "Schema", FeatureTaskStatus::Done, 0, "s10"),
                make_task("t2", "API", FeatureTaskStatus::Review, 1, "s11"),
            ],
            "wfr-wait",
            Some(WorkflowRunStatus::WaitingCheckpoint),
            100,
        );
        let paused = make_view(
            "f-pause",
            "other",
            true,
            vec![make_task("t1", "Fix", FeatureTaskStatus::Failed, 0, "s20")],
            "wfr-pause",
            Some(WorkflowRunStatus::Paused),
            150,
        );
        let done = make_view(
            "f-done",
            "agent-desk",
            true,
            vec![make_task("t1", "Done", FeatureTaskStatus::Done, 0, "s30")],
            "",
            None,
            500,
        );
        let draft = make_view(
            "f-draft",
            "agent-desk",
            false,
            vec![make_task("t1", "Draft", FeatureTaskStatus::Draft, 0, "")],
            "",
            None,
            600,
        );

        let banners = active_feature_banners(&[done, draft, running, paused, waiting]);
        assert_eq!(banners.len(), 3);
        // WaitingConfirm surfaces first so user notices confirmation requests immediately.
        assert_eq!(banners[0].feature_id, "f-wait");
        assert_eq!(banners[0].status, FeatureStatus::WaitingConfirm);
        assert_eq!(banners[0].current_task_title.as_deref(), Some("API"));
        assert_eq!(banners[0].done_tasks, 1);
        assert_eq!(banners[0].total_tasks, 2);
        assert_eq!(banners[0].percent, 50);
        assert_eq!(banners[0].latest_session_id.as_deref(), Some("s11"));
        assert!(banners[0].can_confirm);
        assert_eq!(banners[0].confirm_task_id.as_deref(), Some("t2"));
        assert!(banners[0].is_checkpoint_confirm);
        assert!(!banners[0].can_pause);

        assert_eq!(banners[1].feature_id, "f-run");
        assert_eq!(banners[1].status, FeatureStatus::Running);
        assert_eq!(banners[1].current_task_title.as_deref(), Some("View"));
        assert_eq!(banners[1].done_tasks, 1);
        assert_eq!(banners[1].total_tasks, 3);
        assert_eq!(banners[1].percent, 33);
        assert_eq!(banners[1].latest_session_id.as_deref(), Some("s2"));
        assert!(banners[1].can_pause);
        assert!(!banners[1].can_confirm);
        assert!(!banners[1].is_checkpoint_confirm);

        assert_eq!(banners[2].feature_id, "f-pause");
        assert_eq!(banners[2].status, FeatureStatus::Paused);
        assert!(banners[2].can_resume);
    }

    #[test]
    fn active_feature_banner_non_checkpoint_review_populates_confirm_task() {
        let waiting_review = make_view(
            "f-review",
            "agent-desk",
            true,
            vec![
                make_task("t1", "Done", FeatureTaskStatus::Done, 0, "s1"),
                make_task("t2", "Review me", FeatureTaskStatus::Review, 1, "s2"),
            ],
            "",
            None,
            100,
        );
        let banners = active_feature_banners(&[waiting_review]);
        assert_eq!(banners.len(), 1);
        assert_eq!(banners[0].status, FeatureStatus::WaitingConfirm);
        assert!(banners[0].can_confirm);
        assert_eq!(banners[0].confirm_task_id.as_deref(), Some("t2"));
        assert!(!banners[0].is_checkpoint_confirm);
    }

    #[test]
    fn filters_by_project_and_status() {
        let mut ui = FeatureUiState::default();
        let active_a = make_view(
            "f-active-a",
            "alpha",
            true,
            vec![make_task("t1", "Work", FeatureTaskStatus::Doing, 0, "s1")],
            "r1",
            Some(WorkflowRunStatus::Running),
            10,
        );
        let draft_a = make_view(
            "f-draft-a",
            "alpha",
            false,
            vec![make_task("t1", "Idea", FeatureTaskStatus::Draft, 0, "")],
            "",
            None,
            20,
        );
        let mut plan_failed_b = make_view("f-pf-b", "beta", false, vec![], "", None, 30);
        plan_failed_b.feature.plan_error = "Bad JSON".to_string();
        plan_failed_b.progress = plan_failed_b.feature.progress(None);

        let done_b = make_view(
            "f-done-b",
            "beta",
            true,
            vec![make_task("t1", "Ship", FeatureTaskStatus::Done, 0, "s2")],
            "",
            None,
            40,
        );
        let ready_a = make_view(
            "f-ready-a",
            "alpha",
            true,
            vec![make_task("t1", "Ready", FeatureTaskStatus::Todo, 0, "")],
            "",
            None,
            50,
        );

        ui.set_features(vec![active_a, draft_a, plan_failed_b, done_b, ready_a]);

        ui.project_filter = FeatureProjectFilter::AllProjects;
        ui.status_filter = FeatureStatusFilter::All;
        assert_eq!(
            ui.filtered_features(Some("/ws/alpha"), Some("alpha")).len(),
            5
        );

        ui.status_filter = FeatureStatusFilter::Active;
        let ids: Vec<&str> = ui
            .filtered_features(Some("/ws/alpha"), Some("alpha"))
            .into_iter()
            .map(|v| v.feature.id.as_str())
            .collect();
        assert_eq!(ids, vec!["f-active-a"]);

        ui.status_filter = FeatureStatusFilter::Draft;
        let ids: Vec<&str> = ui
            .filtered_features(Some("/ws/alpha"), Some("alpha"))
            .into_iter()
            .map(|v| v.feature.id.as_str())
            .collect();
        assert_eq!(ids, vec!["f-draft-a", "f-pf-b"]);

        ui.status_filter = FeatureStatusFilter::Done;
        let ids: Vec<&str> = ui
            .filtered_features(Some("/ws/alpha"), Some("alpha"))
            .into_iter()
            .map(|v| v.feature.id.as_str())
            .collect();
        assert_eq!(ids, vec!["f-done-b"]);

        ui.project_filter = FeatureProjectFilter::CurrentProject;
        ui.status_filter = FeatureStatusFilter::All;
        let ids: Vec<&str> = ui
            .filtered_features(Some("/ws/alpha"), Some("alpha"))
            .into_iter()
            .map(|v| v.feature.id.as_str())
            .collect();
        assert_eq!(ids, vec!["f-active-a", "f-draft-a", "f-ready-a"]);
    }

    #[test]
    fn draft_reorder_and_validation_helpers() {
        let ids = vec!["t1".to_string(), "t2".to_string(), "t3".to_string()];
        assert_eq!(swap_task_order(&ids, "t1", true), None);
        assert_eq!(swap_task_order(&ids, "t3", false), None);
        assert_eq!(swap_task_order(&ids, "missing", true), None);
        assert_eq!(
            swap_task_order(&ids, "t2", true),
            Some(vec!["t2".to_string(), "t1".to_string(), "t3".to_string()])
        );
        assert_eq!(
            swap_task_order(&ids, "t2", false),
            Some(vec!["t1".to_string(), "t3".to_string(), "t2".to_string()])
        );

        let mut task_draft = TaskEditDraft::new_task("f1".to_string());
        task_draft.title = "   ".to_string();
        assert!(task_draft.validate().is_err());
        task_draft.title = "Implement API\0bad".to_string();
        assert!(task_draft.validate().is_err());
        task_draft.title = "Implement API".to_string();
        assert!(task_draft.validate().is_ok());

        let mut feature_draft = NewFeatureDraft::default();
        assert!(feature_draft.validate().is_err());
        feature_draft.workspace_path = "/ws/demo".to_string();
        feature_draft.requirement = "   ".to_string();
        assert!(feature_draft.validate().is_err());
        feature_draft.requirement = "Build login flow".to_string();
        let input = feature_draft
            .build_create_input(true)
            .expect("valid new feature draft");
        assert_eq!(input.workspace_path, "/ws/demo");
        assert_eq!(input.auto_plan, Some(true));
        assert_eq!(input.advance_mode, Some(FeatureAdvanceMode::Confirm));
    }

    #[test]
    fn top_bar_feature_indicators_prioritizes_waiting_over_running() {
        let running = make_view(
            "f-run",
            "alpha",
            true,
            vec![make_task("t1", "Work", FeatureTaskStatus::Doing, 0, "")],
            "r1",
            Some(WorkflowRunStatus::Running),
            10,
        );
        let summary_run = top_bar_feature_indicators(std::slice::from_ref(&running));
        assert_eq!(summary_run.active_count, 1);
        assert!(summary_run.has_running);
        assert!(!summary_run.has_waiting_confirm);

        let waiting = make_view(
            "f-wait",
            "alpha",
            true,
            vec![make_task("t1", "Check", FeatureTaskStatus::Review, 0, "")],
            "r2",
            Some(WorkflowRunStatus::WaitingCheckpoint),
            20,
        );
        let summary_both = top_bar_feature_indicators(&[running, waiting]);
        assert_eq!(summary_both.active_count, 2);
        assert!(summary_both.has_running);
        assert!(summary_both.has_waiting_confirm);
    }

    #[test]
    fn top_bar_feature_indicators_counts_planning_as_active() {
        let mut planning = make_view("f-plan", "alpha", false, vec![], "", None, 10);
        planning.feature.planning_run_id = "wfr-plan-1".to_string();
        planning.progress = planning.feature.progress(Some(WorkflowRunStatus::Running));
        assert_eq!(planning.progress.status, FeatureStatus::Planning);

        let summary = top_bar_feature_indicators(std::slice::from_ref(&planning));
        assert_eq!(summary.active_count, 1);
        assert!(summary.has_running);
        assert!(!summary.has_waiting_confirm);
        assert!(active_feature_banners(&[planning]).is_empty());
    }

    #[test]
    fn active_checkpoint_review_task_selects_single_task_and_ignores_non_checkpoint() {
        let mut multi_review = make_view(
            "f-multi",
            "alpha",
            true,
            vec![
                make_task("t1", "First review", FeatureTaskStatus::Review, 0, "s1"),
                make_task("t2", "Second review", FeatureTaskStatus::Review, 1, "s2"),
            ],
            "wfr-cp",
            Some(WorkflowRunStatus::WaitingCheckpoint),
            100,
        );
        // Falls back to first Review task when current_task_id points to t1.
        assert_eq!(active_checkpoint_review_task_id(&multi_review), Some("t1"));

        // Prioritizes progress.current_task_id when it points to a different Review task.
        multi_review.progress.current_task_id = Some("t2".to_string());
        assert_eq!(active_checkpoint_review_task_id(&multi_review), Some("t2"));

        // Returns None when not waiting at a checkpoint or active_run_id is empty.
        multi_review.progress.active_run_status = None;
        assert_eq!(active_checkpoint_review_task_id(&multi_review), None);
        multi_review.progress.active_run_status = Some(WorkflowRunStatus::WaitingCheckpoint);
        multi_review.feature.active_run_id.clear();
        assert_eq!(active_checkpoint_review_task_id(&multi_review), None);
    }

    #[test]
    fn fallback_checkpoint_card_shows_only_when_waiting_checkpoint_without_review_task() {
        let waiting_no_review = make_view(
            "f-cp-none",
            "alpha",
            true,
            vec![
                make_task("t1", "Done task", FeatureTaskStatus::Done, 0, "s1"),
                make_task("t2", "Doing task", FeatureTaskStatus::Doing, 1, "s2"),
            ],
            "wfr-cp",
            Some(WorkflowRunStatus::WaitingCheckpoint),
            100,
        );
        assert!(needs_fallback_checkpoint_card(&waiting_no_review));
        assert_eq!(
            active_checkpoint_note_key(&waiting_no_review).as_deref(),
            Some("f-cp-none:__checkpoint__")
        );

        let waiting_with_review = make_view(
            "f-cp-review",
            "alpha",
            true,
            vec![make_task(
                "t1",
                "Review task",
                FeatureTaskStatus::Review,
                0,
                "s1",
            )],
            "wfr-cp",
            Some(WorkflowRunStatus::WaitingCheckpoint),
            100,
        );
        assert!(!needs_fallback_checkpoint_card(&waiting_with_review));
        assert_eq!(
            active_checkpoint_note_key(&waiting_with_review).as_deref(),
            Some("f-cp-review:t1")
        );

        let running_no_review = make_view(
            "f-run",
            "alpha",
            true,
            vec![make_task("t1", "Doing", FeatureTaskStatus::Doing, 0, "s1")],
            "wfr-run",
            Some(WorkflowRunStatus::Running),
            100,
        );
        assert!(!needs_fallback_checkpoint_card(&running_no_review));
        assert_eq!(active_checkpoint_note_key(&running_no_review), None);

        let waiting_empty_run_id = make_view(
            "f-empty-run",
            "alpha",
            true,
            vec![make_task("t1", "Done", FeatureTaskStatus::Done, 0, "s1")],
            "   ",
            Some(WorkflowRunStatus::WaitingCheckpoint),
            100,
        );
        assert!(!needs_fallback_checkpoint_card(&waiting_empty_run_id));
        assert_eq!(active_checkpoint_note_key(&waiting_empty_run_id), None);
    }

    #[test]
    fn spotlight_indexes_active_features_and_matches_queries() {
        use crate::state::{
            SpotlightActionKind, SpotlightItemKind, SpotlightRow, WorkspaceState,
            build_spotlight_rows,
        };
        use agent_desk_core::models::WorkspaceSnapshot;

        let mut state = WorkspaceState::new(WorkspaceSnapshot::default());
        let active = make_view(
            "feat-auth",
            "agent-desk",
            true,
            vec![
                make_task("t1", "Schema", FeatureTaskStatus::Done, 0, "s1"),
                make_task("t2", "Login UI", FeatureTaskStatus::Review, 1, "s2"),
            ],
            "wfr-1",
            Some(WorkflowRunStatus::WaitingCheckpoint),
            100,
        );
        state.features.set_features(vec![active]);

        let empty_rows = build_spotlight_rows(&state, false, false, "");
        assert!(empty_rows.iter().any(|row| {
            matches!(row, SpotlightRow::SectionHeader(title) if title == "Features")
        }));
        assert!(empty_rows.iter().any(|row| {
            matches!(
                row.as_item().map(|i| &i.kind),
                Some(SpotlightItemKind::Action {
                    action: SpotlightActionKind::OpenFeatures
                })
            )
        }));

        let search_rows = build_spotlight_rows(&state, false, false, "feat-auth");
        assert!(search_rows.iter().any(|row| {
            matches!(
                row.as_item().map(|i| &i.kind),
                Some(SpotlightItemKind::Feature {
                    feature_id,
                    status: FeatureStatus::WaitingConfirm,
                    done_tasks: 1,
                    total_tasks: 2,
                }) if feature_id == "feat-auth"
            )
        }));
    }

    #[test]
    fn task_row_action_guards_disable_run_on_done_and_status_on_checkpoint() {
        assert!(can_run_task_row(false, false, FeatureTaskStatus::Todo));
        assert!(can_run_task_row(false, false, FeatureTaskStatus::Reopen));
        assert!(can_run_task_row(false, false, FeatureTaskStatus::Failed));
        assert!(!can_run_task_row(false, false, FeatureTaskStatus::Done));
        assert!(!can_run_task_row(true, false, FeatureTaskStatus::Todo));
        assert!(!can_run_task_row(false, true, FeatureTaskStatus::Todo));

        assert!(can_edit_task_status_row(false, false));
        assert!(!can_edit_task_status_row(false, true));
        assert!(!can_edit_task_status_row(true, false));
        assert!(!can_edit_task_status_row(true, true));
    }

    #[test]
    fn menu_toggle_and_model_label_helpers() {
        let mut ui = FeatureUiState::default();
        assert_eq!(ui.open_menu, FeatureMenuState::None);

        ui.toggle_menu(FeatureMenuState::DetailModelPicker);
        assert_eq!(ui.open_menu, FeatureMenuState::DetailModelPicker);
        ui.toggle_menu(FeatureMenuState::DetailModelPicker);
        assert_eq!(ui.open_menu, FeatureMenuState::None);

        ui.toggle_menu(FeatureMenuState::TaskActions("t1".to_string()));
        assert_eq!(
            ui.open_menu,
            FeatureMenuState::TaskActions("t1".to_string())
        );
        ui.toggle_menu(FeatureMenuState::TaskActions("t2".to_string()));
        assert_eq!(
            ui.open_menu,
            FeatureMenuState::TaskActions("t2".to_string())
        );
        ui.close_menu();
        assert_eq!(ui.open_menu, FeatureMenuState::None);

        // Task editor inherits parent feature's default agent for model listing.
        assert_eq!(
            effective_task_editor_agent(None, &AgentType::Codex),
            &AgentType::Codex
        );
        assert_eq!(
            effective_task_editor_agent(Some(&AgentType::OpenCode), &AgentType::Codex),
            &AgentType::OpenCode
        );

        assert_eq!(
            task_row_primary_run_label(FeatureTaskStatus::Failed),
            "Retry"
        );
        assert_eq!(
            task_row_primary_run_label(FeatureTaskStatus::Reopen),
            "Retry"
        );
        assert_eq!(task_row_primary_run_label(FeatureTaskStatus::Todo), "Run");

        assert_eq!(format_model_label("openai/gpt-5", "GPT-5"), "GPT-5");
        assert_eq!(format_model_label("openai/gpt-5", "  "), "gpt-5");
        assert_eq!(format_model_label("claude-sonnet-4", ""), "claude-sonnet-4");
    }

    #[test]
    fn feature_draft_defaults_to_brainstorm_start_mode() {
        let mut draft = NewFeatureDraft::default();
        assert_eq!(draft.start_mode, FeatureStartMode::Brainstorm);
        draft.workspace_path = "/ws/demo".to_string();
        draft.requirement = "Add brainstorming".to_string();
        let input = draft.build_create_input_with_mode().unwrap();
        assert_eq!(input.start_mode, Some(FeatureStartMode::Brainstorm));
        assert_eq!(input.auto_plan, None);
    }

    #[test]
    fn feature_status_labels_cover_brainstorming_and_spec_review() {
        assert_eq!(
            feature_status_label(FeatureStatus::Brainstorming),
            "Brainstorming"
        );
        assert_eq!(
            feature_status_label(FeatureStatus::SpecReview),
            "Spec Review"
        );
        assert!(FeatureStatusFilter::Draft.matches(FeatureStatus::Brainstorming));
        assert!(FeatureStatusFilter::Draft.matches(FeatureStatus::SpecReview));
    }

    #[test]
    fn feature_pre_confirm_step_progression() {
        let mut f = Feature {
            id: "feat-1".to_string(),
            brainstorm_session_id: "sess-1".to_string(),
            ..Default::default()
        };
        assert_eq!(feature_pre_confirm_step(&f.clone().into_view(None)), 1);

        f.spec_markdown = "# Spec".to_string();
        assert_eq!(feature_pre_confirm_step(&f.clone().into_view(None)), 2);

        f.spec_approved = true;
        assert_eq!(feature_pre_confirm_step(&f.clone().into_view(None)), 3);

        f.tasks
            .push(make_task("t1", "Task 1", FeatureTaskStatus::Draft, 0, ""));
        assert_eq!(feature_pre_confirm_step(&f.into_view(None)), 4);
    }

    #[test]
    fn active_brainstorm_feature_for_session_matches_only_unconfirmed_features() {
        let unconfirmed = Feature {
            id: "feat-open".to_string(),
            brainstorm_session_id: "sess-bs-1".to_string(),
            confirmed: false,
            ..Default::default()
        }
        .into_view(None);
        let confirmed = Feature {
            id: "feat-done".to_string(),
            brainstorm_session_id: "sess-bs-2".to_string(),
            confirmed: true,
            ..Default::default()
        }
        .into_view(None);
        let list = vec![unconfirmed, confirmed];

        assert_eq!(
            active_brainstorm_feature_for_session(&list, "sess-bs-1")
                .map(|v| v.feature.id.as_str()),
            Some("feat-open")
        );
        assert!(active_brainstorm_feature_for_session(&list, "sess-bs-2").is_none());
        assert!(active_brainstorm_feature_for_session(&list, "").is_none());
    }

    #[test]
    fn group_tasks_into_waves_groups_parallel_and_falls_back_sequentially() {
        let t1 = make_task("t1", "Schema", FeatureTaskStatus::Done, 0, "s1");
        let mut t2 = make_task("t2", "Backend API", FeatureTaskStatus::Doing, 1, "s2");
        t2.depends_on = vec!["t1".to_string()];
        let mut t3 = make_task("t3", "Frontend UI", FeatureTaskStatus::Doing, 2, "s3");
        t3.depends_on = vec!["t1".to_string()];
        let mut t4 = make_task("t4", "Integration", FeatureTaskStatus::Todo, 3, "");
        t4.depends_on = vec!["t2".to_string(), "t3".to_string()];

        assert!(is_dag_mode(&[
            t1.clone(),
            t2.clone(),
            t3.clone(),
            t4.clone()
        ]));
        let waves = group_tasks_into_waves(&[t1.clone(), t2.clone(), t3.clone(), t4.clone()]);
        assert_eq!(waves.len(), 3);
        assert_eq!(waves[0].wave_number, 1);
        assert_eq!(waves[0].tasks.len(), 1);
        assert_eq!(waves[0].tasks[0].task_id, "t1");
        assert_eq!(waves[0].done_count, 1);
        assert!(!waves[0].is_parallel_running);

        assert_eq!(waves[1].wave_number, 2);
        assert_eq!(
            waves[1]
                .tasks
                .iter()
                .map(|r| r.task_id.as_str())
                .collect::<Vec<_>>(),
            vec!["t2", "t3"]
        );
        assert_eq!(waves[1].doing_count, 2);
        assert!(waves[1].is_parallel_running);
        assert_eq!(waves[1].tasks[0].dependency_labels, vec!["#01 Schema"]);
        assert!(format_wave_header(&waves[1]).contains("Wave 2"));
        assert!(format_wave_header(&waves[1]).contains("2 parallel"));

        assert_eq!(waves[2].wave_number, 3);
        assert_eq!(waves[2].tasks[0].task_id, "t4");
        assert_eq!(
            waves[2].tasks[0].dependency_labels,
            vec!["#02 Backend API", "#03 Frontend UI"]
        );
        assert_eq!(parallel_running_task_count(&[t1, t2, t3, t4]), 2);

        // Legacy sequential tasks (no depends_on) become singleton waves.
        let s1 = make_task("a", "First", FeatureTaskStatus::Done, 0, "");
        let s2 = make_task("b", "Second", FeatureTaskStatus::Todo, 1, "");
        assert!(!is_dag_mode(&[s1.clone(), s2.clone()]));
        let seq_waves = group_tasks_into_waves(&[s1, s2]);
        assert_eq!(seq_waves.len(), 2);
        assert_eq!(seq_waves[0].tasks[0].task_id, "a");
        assert_eq!(seq_waves[1].tasks[0].task_id, "b");

        // Cyclic tasks fall back safely to sequential waves instead of failing.
        let mut c1 = make_task("c1", "One", FeatureTaskStatus::Todo, 0, "");
        c1.depends_on = vec!["c2".to_string()];
        let mut c2 = make_task("c2", "Two", FeatureTaskStatus::Todo, 1, "");
        c2.depends_on = vec!["c1".to_string()];
        let cyclic_waves = group_tasks_into_waves(&[c1, c2]);
        assert_eq!(cyclic_waves.len(), 2);
        assert_eq!(cyclic_waves[0].tasks[0].task_id, "c1");
        assert_eq!(cyclic_waves[1].tasks[0].task_id, "c2");

        assert!(group_tasks_into_waves(&[]).is_empty());
    }

    #[test]
    fn execution_policy_draft_updates_and_clamps() {
        let mut draft = ExecutionPolicyDraft::from_policy(&ExecutionPolicy::default());
        assert_eq!(draft.policy.autonomy_level, AutonomyLevel::Bounded);
        assert_eq!(
            draft.policy.failure_policy,
            FailurePolicy::ContinueIndependent
        );
        assert_eq!(draft.policy.max_concurrency, 3);
        assert!(draft.policy.enable_ai_review);
        assert!(!draft.is_dirty(&ExecutionPolicy::default()));

        draft.set_autonomy_level(AutonomyLevel::High);
        draft.set_failure_policy(FailurePolicy::FailFast);
        draft.set_max_concurrency(99);
        assert_eq!(draft.policy.max_concurrency, MAX_CONCURRENCY);
        draft.set_max_concurrency(0);
        assert_eq!(draft.policy.max_concurrency, MIN_CONCURRENCY);
        draft.step_max_concurrency(2);
        assert_eq!(draft.policy.max_concurrency, 3);
        draft.step_max_concurrency(-10);
        assert_eq!(draft.policy.max_concurrency, MIN_CONCURRENCY);
        draft.step_max_concurrency(10);
        assert_eq!(draft.policy.max_concurrency, MAX_CONCURRENCY);

        draft.add_evaluate_command("  cargo test  ");
        draft.add_evaluate_command("cargo test");
        draft.add_evaluate_command("bad\0cmd");
        draft.add_evaluate_command("   ");
        draft.toggle_evaluate_command("npm test");
        assert_eq!(
            draft.policy.evaluate_commands,
            vec!["cargo test".to_string(), "npm test".to_string()]
        );
        draft.remove_evaluate_command("cargo test");
        assert_eq!(draft.policy.evaluate_commands, vec!["npm test".to_string()]);
        draft.toggle_evaluate_command("cargo fmt");
        assert_eq!(
            draft.policy.evaluate_commands,
            vec!["npm test".to_string(), "cargo fmt".to_string()]
        );

        draft.toggle_ai_review();
        assert!(!draft.policy.enable_ai_review);
        draft.toggle_fallback_agent(AgentType::Codex);
        draft.toggle_fallback_agent(AgentType::OpenCode);
        draft.toggle_fallback_agent(AgentType::Codex);
        assert_eq!(draft.policy.fallback_agents, vec![AgentType::OpenCode]);

        assert!(draft.is_dirty(&ExecutionPolicy::default()));
        let summary = format_policy_summary(&draft.build_policy());
        assert!(summary.contains("L3"));
        assert!(summary.contains("6x"));
        assert!(summary.contains("FailFast"));
        assert!(!summary.contains("AI Review"));

        assert_eq!(
            autonomy_level_short_label(AutonomyLevel::Conservative),
            "L1"
        );
        assert_eq!(autonomy_level_short_label(AutonomyLevel::Bounded), "L2");
        assert_eq!(autonomy_level_short_label(AutonomyLevel::High), "L3");
        assert_eq!(
            failure_policy_label(FailurePolicy::ContinueIndependent),
            "ContinueIndependent"
        );
        assert_eq!(failure_policy_label(FailurePolicy::FailFast), "FailFast");
    }

    #[test]
    fn supervisor_banner_formats_latest_event_count_and_toggle() {
        assert!(build_supervisor_banner(&[], false).is_none());

        let events = vec![
            SupervisorEvent {
                id: "ev-1".to_string(),
                step_id: "t1".to_string(),
                kind: SupervisorEventKind::Retry,
                message: "Retrying flaky test".to_string(),
                created_at_ms: 100,
            },
            SupervisorEvent {
                id: "ev-2".to_string(),
                step_id: "t2".to_string(),
                kind: SupervisorEventKind::FallbackAgent,
                message: "Switched to Codex".to_string(),
                created_at_ms: 250,
            },
            SupervisorEvent {
                id: "ev-3".to_string(),
                step_id: "t3".to_string(),
                kind: SupervisorEventKind::InjectFixStep,
                message: "".to_string(),
                created_at_ms: 200,
            },
        ];

        let collapsed = build_supervisor_banner(&events, false).expect("banner present");
        assert_eq!(collapsed.total_count, 3);
        assert_eq!(collapsed.latest_kind_label, "Fallback Agent");
        assert_eq!(collapsed.latest_step_id, "t2");
        assert_eq!(collapsed.latest_message, "Switched to Codex");
        assert!(!collapsed.expanded);
        assert_eq!(collapsed.toggle_label, "View all (3)");
        assert_eq!(collapsed.entries[0].id, "ev-2");
        assert_eq!(collapsed.entries[1].id, "ev-3");
        assert_eq!(collapsed.entries[1].message, "Inject Fix Step");
        assert_eq!(collapsed.entries[2].id, "ev-1");

        let expanded = build_supervisor_banner(&events, true).expect("expanded banner");
        assert!(expanded.expanded);
        assert_eq!(expanded.toggle_label, "Hide log");

        let single = build_supervisor_banner(&events[..1], false).expect("single banner");
        assert_eq!(single.toggle_label, "Details");
    }

    #[test]
    fn dirty_warning_evaluate_result_and_merge_outcome_helpers() {
        assert_eq!(format_dirty_workspace_warning(None, true), None);
        assert_eq!(format_dirty_workspace_warning(Some("   "), true), None);
        let warn_dag = format_dirty_workspace_warning(
            Some("Workspace on branch 'main' has uncommitted changes."),
            true,
        )
        .expect("dag warning");
        assert!(warn_dag.contains("uncommitted changes"));
        assert!(warn_dag.contains("DAG"));

        let warn_seq = format_dirty_workspace_warning(
            Some("Workspace on branch 'main' has uncommitted changes."),
            false,
        )
        .expect("seq warning");
        assert_eq!(
            warn_seq,
            "Workspace on branch 'main' has uncommitted changes."
        );

        let mut view = make_view(
            "f-eval",
            "agent-desk",
            true,
            vec![make_task(
                "t1",
                "Build",
                FeatureTaskStatus::Done,
                0,
                "sess-1",
            )],
            "",
            None,
            100,
        );
        view.feature.title = "Hybrid DAG".to_string();
        view.feature.feature_branch = "ad-feat-1".to_string();
        view.feature.base_branch = "main".to_string();

        assert_eq!(effective_evaluation_report("", "[PASS] ok"), "[PASS] ok");
        assert_eq!(
            effective_evaluation_report("[FAIL] lint", "[PASS] ok"),
            "[FAIL] lint"
        );

        let eval_pass = build_evaluate_result_summary(&view, "[PASS] cargo test", None)
            .expect("evaluate summary");
        assert_eq!(eval_pass.passed, Some(true));
        assert_eq!(eval_pass.status_label, "Passed");
        assert!(eval_pass.can_merge);
        assert!(eval_pass.can_view_diff);
        assert_eq!(eval_pass.diff_session_id.as_deref(), Some("sess-1"));
        assert_eq!(eval_pass.template_name_default, "Hybrid DAG Template");
        assert_eq!(
            merge_disabled_tooltip(&eval_pass),
            "Merge feature branch into the base branch"
        );

        let eval_dirty =
            build_evaluate_result_summary(&view, "[FAIL] clippy failed", Some("dirty workspace"))
                .expect("dirty evaluate summary");
        assert_eq!(eval_dirty.passed, Some(false));
        assert_eq!(eval_dirty.status_label, "Failed");
        assert!(!eval_dirty.can_merge);
        assert!(eval_dirty.is_dirty);
        assert_eq!(
            merge_disabled_tooltip(&eval_dirty),
            "Commit or stash changes in the main workspace before merging"
        );

        let mut same_branch_view = view.clone();
        same_branch_view.feature.feature_branch = "main".to_string();
        same_branch_view.feature.base_branch = "main".to_string();
        let eval_same = build_evaluate_result_summary(&same_branch_view, "[PASS] ok", None)
            .expect("same branch evaluate summary");
        assert!(!eval_same.can_merge);
        assert_eq!(
            merge_disabled_tooltip(&eval_same),
            "Feature branch and base branch are the same"
        );

        let dirty_blockers =
            collect_merge_blockers(&eval_dirty, Some("dirty workspace"), false, true);
        assert_eq!(dirty_blockers.len(), 2);
        assert_eq!(dirty_blockers[0].kind, MergeBlockerKind::DirtyWorkspace);
        assert_eq!(dirty_blockers[0].detail, "dirty workspace");
        assert_eq!(dirty_blockers[1].kind, MergeBlockerKind::Busy);

        let same_blockers = collect_merge_blockers(&eval_same, None, false, false);
        assert_eq!(same_blockers.len(), 1);
        assert_eq!(same_blockers[0].kind, MergeBlockerKind::SameBranch);

        assert!(collect_merge_blockers(&eval_pass, None, false, false).is_empty());

        // Explicitly merged feature: no blocker banner, Merge disabled with merged tooltip.
        let mut explicit_merged_view = view.clone();
        explicit_merged_view.feature.feature_branch.clear();
        explicit_merged_view.feature.merged_branch = "ad-feat-1".to_string();
        explicit_merged_view.feature.merged_at_ms = Some(1_700_000_000_000);
        let eval_merged = build_evaluate_result_summary(&explicit_merged_view, "[PASS] ok", None)
            .expect("merged summary");
        assert!(eval_merged.is_merged);
        assert!(!eval_merged.can_merge);
        assert_eq!(eval_merged.merged_branch, "ad-feat-1");
        assert!(collect_merge_blockers(&eval_merged, Some("dirty"), true, true).is_empty());
        assert_eq!(
            merge_disabled_tooltip(&eval_merged),
            "Feature branch already merged into base branch"
        );

        // Legacy already-merged feature (branch cleared on merge before merged_at_ms existed).
        let mut legacy_merged_view = view.clone();
        legacy_merged_view.feature.feature_branch.clear();
        legacy_merged_view.feature.base_branch = "main".to_string();
        legacy_merged_view.feature.merged_at_ms = None;
        let eval_legacy_merged =
            build_evaluate_result_summary(&legacy_merged_view, "[PASS] ok", None)
                .expect("legacy merged summary");
        assert!(eval_legacy_merged.is_merged);
        assert!(!eval_legacy_merged.can_merge);
        assert!(collect_merge_blockers(&eval_legacy_merged, None, false, false).is_empty());

        // Truly missing feature_branch on an unfinished feature reports which field is missing.
        let mut missing_feat_view = make_view(
            "feat-missing-branch",
            "agent-desk",
            true,
            vec![make_task(
                "t1",
                "Build",
                FeatureTaskStatus::Doing,
                0,
                "sess-1",
            )],
            "",
            None,
            100,
        );
        missing_feat_view.feature.base_branch = "main".to_string();
        let eval_missing_feat =
            build_evaluate_result_summary(&missing_feat_view, "[PASS] ok", None)
                .expect("missing feature branch summary");
        assert!(!eval_missing_feat.is_merged);
        let missing_feat_blockers = collect_merge_blockers(&eval_missing_feat, None, false, false);
        assert_eq!(missing_feat_blockers.len(), 1);
        assert_eq!(
            missing_feat_blockers[0].kind,
            MergeBlockerKind::MissingBranches
        );
        assert!(missing_feat_blockers[0].detail.contains("feature_branch"));
        assert!(missing_feat_blockers[0].detail.contains("main"));
        assert_eq!(
            merge_disabled_tooltip(&eval_missing_feat),
            "Missing feature_branch to merge"
        );

        // Missing base_branch reports base_branch specifically.
        let mut missing_base_view = view.clone();
        missing_base_view.feature.base_branch.clear();
        let eval_missing_base =
            build_evaluate_result_summary(&missing_base_view, "[PASS] ok", None)
                .expect("missing base branch summary");
        let missing_base_blockers = collect_merge_blockers(&eval_missing_base, None, false, false);
        assert_eq!(missing_base_blockers.len(), 1);
        assert!(missing_base_blockers[0].detail.contains("base_branch"));
        assert!(missing_base_blockers[0].detail.contains("ad-feat-1"));
        assert_eq!(
            merge_disabled_tooltip(&eval_missing_base),
            "Missing base_branch to merge"
        );

        assert_eq!(
            format_merge_outcome(&MergeOutcome::Merged, "ad-feat-1", "main"),
            Ok("Merged branch 'ad-feat-1' into 'main'.".to_string())
        );
        let conflict = MergeOutcome::Conflict(agent_desk_core::worktree::ConflictSummary {
            files: vec!["src/lib.rs".to_string(), "Cargo.toml".to_string()],
            has_binary: true,
            has_delete_modify: false,
        });
        let err = format_merge_outcome(&conflict, "ad-feat-1", "main").unwrap_err();
        assert!(err.contains("src/lib.rs"));
        assert!(err.contains("Cargo.toml"));
        assert!(err.contains("binary"));

        // Dependency toggle prevents self-dependency and deduplicates.
        let deps = toggle_task_dependency(&["t1".to_string()], "t2", "t2");
        assert_eq!(deps, vec!["t1".to_string()]);
        let deps = toggle_task_dependency(&deps, "t2", "t3");
        assert_eq!(deps, vec!["t1".to_string(), "t3".to_string()]);
        let deps = toggle_task_dependency(&deps, "t2", "t1");
        assert_eq!(deps, vec!["t3".to_string()]);
    }

    #[test]
    fn build_evaluate_result_summary_avoids_false_positive_failed_in_logs_and_ai_review() {
        let mut view = make_view(
            "f-eval-status",
            "agent-desk",
            true,
            vec![make_task(
                "t1",
                "Build",
                FeatureTaskStatus::Done,
                0,
                "sess-1",
            )],
            "",
            None,
            100,
        );
        view.feature.title = "Eval Status".to_string();
        view.feature.base_branch = "main".to_string();

        // Output mentions "0 tests failed" after a [PASS] line.
        let pass_with_failed_word = build_evaluate_result_summary(
            &view,
            "[PASS] `cargo test`\ntest result: ok. 12 passed; 0 failed; 0 ignored",
            None,
        )
        .expect("summary");
        assert_eq!(pass_with_failed_word.passed, Some(true));
        assert_eq!(pass_with_failed_word.status_label, "Passed");

        // AI Review section mentions "[FAIL]" / "failed" in prose after passing commands.
        let pass_with_ai_review = build_evaluate_result_summary(
            &view,
            "[PASS] `cargo test`\n\n## AI Review\nNo failed checks; earlier [FAIL] was resolved.",
            None,
        )
        .expect("summary");
        assert_eq!(pass_with_ai_review.passed, Some(true));
        assert_eq!(pass_with_ai_review.status_label, "Passed");

        // Real [FAIL] line prefix still marks Failed even if another command passed.
        let real_fail = build_evaluate_result_summary(
            &view,
            "[PASS] `cargo fmt --check`\n[FAIL] `cargo test` (exit 101)\nassertion failed",
            None,
        )
        .expect("summary");
        assert_eq!(real_fail.passed, Some(false));
        assert_eq!(real_fail.status_label, "Failed");

        // Prose containing "failed" without any [PASS]/[FAIL] line marker stays neutral Report.
        let prose_only =
            build_evaluate_result_summary(&view, "Previously failed build is now fixed.", None)
                .expect("summary");
        assert_eq!(prose_only.passed, None);
        assert_eq!(prose_only.status_label, "Report");
    }

    #[test]
    fn test_kanban_column_mapping_and_grouping_prioritizes_failed_in_review() {
        assert_eq!(
            kanban_column_for_status(FeatureTaskStatus::Draft),
            KanbanColumn::Todo
        );
        assert_eq!(
            kanban_column_for_status(FeatureTaskStatus::Todo),
            KanbanColumn::Todo
        );
        assert_eq!(
            kanban_column_for_status(FeatureTaskStatus::Reopen),
            KanbanColumn::Todo
        );
        assert_eq!(
            kanban_column_for_status(FeatureTaskStatus::Doing),
            KanbanColumn::Doing
        );
        assert_eq!(
            kanban_column_for_status(FeatureTaskStatus::Review),
            KanbanColumn::Review
        );
        assert_eq!(
            kanban_column_for_status(FeatureTaskStatus::Failed),
            KanbanColumn::Review
        );
        assert_eq!(
            kanban_column_for_status(FeatureTaskStatus::Done),
            KanbanColumn::Done
        );

        let tasks = vec![
            FeatureTask {
                id: "t1".to_string(),
                title: "Done task".to_string(),
                status: FeatureTaskStatus::Done,
                ..Default::default()
            },
            FeatureTask {
                id: "t2".to_string(),
                title: "Review task".to_string(),
                status: FeatureTaskStatus::Review,
                depends_on: vec!["t1".to_string()],
                ..Default::default()
            },
            FeatureTask {
                id: "t3".to_string(),
                title: "Failed task".to_string(),
                status: FeatureTaskStatus::Failed,
                depends_on: vec!["t1".to_string()],
                ..Default::default()
            },
            FeatureTask {
                id: "t4".to_string(),
                title: "Doing task".to_string(),
                status: FeatureTaskStatus::Doing,
                ..Default::default()
            },
            FeatureTask {
                id: "t5".to_string(),
                title: "Reopen task".to_string(),
                status: FeatureTaskStatus::Reopen,
                ..Default::default()
            },
        ];
        let waves = group_tasks_into_waves(&tasks);
        let groups = group_tasks_into_kanban(&tasks, &waves);
        assert_eq!(groups.len(), 4);
        assert_eq!(groups[0].column, KanbanColumn::Todo);
        assert_eq!(groups[0].tasks.len(), 1);
        assert_eq!(groups[0].tasks[0].task_id, "t5");

        assert_eq!(groups[1].column, KanbanColumn::Doing);
        assert_eq!(groups[1].tasks[0].task_id, "t4");

        assert_eq!(groups[2].column, KanbanColumn::Review);
        assert_eq!(groups[2].tasks.len(), 2);
        // Failed task should be surfaced ahead of Review task.
        assert_eq!(groups[2].tasks[0].task_id, "t3");
        assert_eq!(groups[2].tasks[1].task_id, "t2");
        assert_eq!(groups[2].tasks[0].wave_number, 2);
        assert_eq!(groups[2].tasks[0].dependency_labels, vec!["#01 Done task"]);

        assert_eq!(groups[3].column, KanbanColumn::Done);
        assert_eq!(groups[3].tasks[0].task_id, "t1");

        let mut ui = FeatureUiState::default();
        assert!(!ui.is_kanban_task_expanded("t3"));
        ui.toggle_kanban_task_expanded("t3");
        assert!(ui.is_kanban_task_expanded("t3"));
        ui.toggle_kanban_task_expanded("t3");
        assert!(!ui.is_kanban_task_expanded("t3"));
    }

    #[test]
    fn test_list_task_expand_smart_defaults_and_bulk_toggle() {
        let done_task = FeatureTask {
            id: "t-done".to_string(),
            title: "Done task".to_string(),
            description: "Long details".to_string(),
            status: FeatureTaskStatus::Done,
            ..Default::default()
        };
        let doing_task = FeatureTask {
            id: "t-doing".to_string(),
            title: "Doing task".to_string(),
            description: "Active details".to_string(),
            status: FeatureTaskStatus::Doing,
            ..Default::default()
        };
        let done_with_error = FeatureTask {
            id: "t-done-err".to_string(),
            title: "Done with error".to_string(),
            description: "Details".to_string(),
            status: FeatureTaskStatus::Done,
            last_error: "Something failed".to_string(),
            ..Default::default()
        };
        let tasks = vec![
            done_task.clone(),
            doing_task.clone(),
            done_with_error.clone(),
        ];

        let mut ui = FeatureUiState::default();
        // Done collapses by default; Doing and tasks with last_error expand by default.
        assert!(!ui.is_list_task_expanded(&done_task));
        assert!(ui.is_list_task_expanded(&doing_task));
        assert!(ui.is_list_task_expanded(&done_with_error));
        assert!(!ui.are_all_list_tasks_expanded(&tasks));

        // Individual toggles override the smart default.
        ui.toggle_list_task_expanded(&done_task);
        assert!(ui.is_list_task_expanded(&done_task));
        assert!(ui.are_all_list_tasks_expanded(&tasks));

        ui.toggle_list_task_expanded(&doing_task);
        assert!(!ui.is_list_task_expanded(&doing_task));
        assert!(!ui.are_all_list_tasks_expanded(&tasks));

        // Bulk collapse / expand sets all tasks.
        ui.set_all_list_tasks_expanded(&tasks, false);
        assert!(!ui.is_list_task_expanded(&done_task));
        assert!(!ui.is_list_task_expanded(&doing_task));
        assert!(!ui.is_list_task_expanded(&done_with_error));
        assert!(!ui.are_all_list_tasks_expanded(&tasks));

        ui.set_all_list_tasks_expanded(&tasks, true);
        assert!(ui.is_list_task_expanded(&done_task));
        assert!(ui.is_list_task_expanded(&doing_task));
        assert!(ui.is_list_task_expanded(&done_with_error));
        assert!(ui.are_all_list_tasks_expanded(&tasks));
    }

    #[test]
    fn test_tasks_view_mode_toggle_and_canvas_resync_guard_while_dragging() {
        let mut ui = FeatureUiState::default();
        assert_eq!(ui.tasks_view_mode, FeatureTasksViewMode::WaveList);
        ui.tasks_view_mode = FeatureTasksViewMode::Board;
        assert_eq!(ui.tasks_view_mode, FeatureTasksViewMode::Board);
        ui.tasks_view_mode = FeatureTasksViewMode::Graph;
        assert_eq!(ui.tasks_view_mode, FeatureTasksViewMode::Graph);

        let f = Feature {
            id: "feat-drag".to_string(),
            title: "Drag Guard".to_string(),
            tasks: vec![FeatureTask {
                id: "t1".to_string(),
                title: "Task 1".to_string(),
                layout: Some(agent_desk_core::workflow::WorkflowNodeLayout { x: 100, y: 120 }),
                ..Default::default()
            }],
            ..Default::default()
        };
        ui.set_features(vec![FeatureView {
            feature: f.clone(),
            ..Default::default()
        }]);
        ui.dag_canvas.begin_node_drag("t1", 120.0, 140.0);
        assert!(ui.dag_canvas.update_node_drag(260.0, 210.0));
        let dragged_x = ui.dag_canvas.nodes[0].x;
        let dragged_y = ui.dag_canvas.nodes[0].y;

        // Live refresh while dragging must keep the dragged coordinates intact.
        ui.set_features(vec![FeatureView {
            feature: f,
            ..Default::default()
        }]);
        assert_eq!(ui.dag_canvas.nodes[0].x, dragged_x);
        assert_eq!(ui.dag_canvas.nodes[0].y, dragged_y);
    }

    #[test]
    fn test_clean_policy_draft_resyncs_on_refresh_while_dirty_draft_persists() {
        let mut ui = FeatureUiState::default();
        let initial = Feature {
            id: "f1".to_string(),
            title: "Policy Refresh".to_string(),
            execution_policy: ExecutionPolicy {
                autonomy_level: AutonomyLevel::Bounded,
                max_concurrency: 3,
                ..Default::default()
            },
            ..Default::default()
        };
        ui.set_features(vec![FeatureView {
            feature: initial.clone(),
            ..Default::default()
        }]);
        assert_eq!(
            ui.policy_draft.as_ref().unwrap().policy.autonomy_level,
            AutonomyLevel::Bounded
        );

        // Background refresh updates saved policy while draft is clean -> draft updates.
        let mut updated = initial.clone();
        updated.execution_policy.autonomy_level = AutonomyLevel::High;
        updated.execution_policy.max_concurrency = 5;
        ui.set_features(vec![FeatureView {
            feature: updated.clone(),
            ..Default::default()
        }]);
        assert_eq!(
            ui.policy_draft.as_ref().unwrap().policy.autonomy_level,
            AutonomyLevel::High
        );
        assert_eq!(ui.policy_draft.as_ref().unwrap().policy.max_concurrency, 5);
        assert!(
            !ui.policy_draft
                .as_ref()
                .unwrap()
                .is_dirty(&updated.execution_policy)
        );

        // User edits draft (dirty) -> background refresh preserves unsaved edit.
        ui.policy_draft.as_mut().unwrap().policy.autonomy_level = AutonomyLevel::Conservative;
        let mut updated2 = updated;
        updated2.execution_policy.max_concurrency = 4;
        ui.set_features(vec![FeatureView {
            feature: updated2,
            ..Default::default()
        }]);
        assert_eq!(
            ui.policy_draft.as_ref().unwrap().policy.autonomy_level,
            AutonomyLevel::Conservative
        );
    }

    #[test]
    fn test_normalize_remote_repo_full_name_and_pr_body() {
        assert_eq!(
            normalize_remote_repo_full_name("https://github.com/octocat/demo.git"),
            Some("octocat/demo".to_string())
        );
        assert_eq!(
            normalize_remote_repo_full_name("git@gitlab.example.com:group/sub/repo.git"),
            Some("group/sub/repo".to_string())
        );
        assert_eq!(normalize_remote_repo_full_name(""), None);
        assert_eq!(normalize_remote_repo_full_name("not-a-url"), None);

        let f = Feature {
            title: "Hybrid DAG".to_string(),
            requirement: "Run tasks in parallel".to_string(),
            tasks: vec![
                FeatureTask {
                    title: "Task A".to_string(),
                    status: FeatureTaskStatus::Done,
                    ..Default::default()
                },
                FeatureTask {
                    title: "Task B".to_string(),
                    status: FeatureTaskStatus::Todo,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let body = build_feature_pr_body(&f, "[PASS] cargo test");
        assert!(body.contains("## Requirement"));
        assert!(body.contains("- [x] Task A"));
        assert!(body.contains("- [ ] Task B"));
        assert!(body.contains("[PASS] cargo test"));
    }

    #[test]
    fn count_features_for_status_respects_selected_project_scope() {
        let mut ui = FeatureUiState {
            features: vec![
                make_view("f1", "Alpha", false, vec![], "", None, 100),
                make_view(
                    "f2",
                    "Alpha",
                    true,
                    vec![make_task("t1", "Task 1", FeatureTaskStatus::Doing, 0, "")],
                    "run-1",
                    Some(WorkflowRunStatus::Running),
                    200,
                ),
                make_view(
                    "f3",
                    "Beta",
                    true,
                    vec![make_task("t2", "Task 2", FeatureTaskStatus::Done, 0, "")],
                    "",
                    None,
                    300,
                ),
            ],
            ..Default::default()
        };

        assert_eq!(
            ui.count_features_for_status(FeatureStatusFilter::All, None, None),
            3
        );
        assert_eq!(
            ui.count_features_for_status(FeatureStatusFilter::Active, None, None),
            1
        );
        assert_eq!(
            ui.count_features_for_status(FeatureStatusFilter::Draft, None, None),
            1
        );
        assert_eq!(
            ui.count_features_for_status(FeatureStatusFilter::Done, None, None),
            1
        );

        ui.selected_project_name = Some("Alpha".to_string());
        assert_eq!(
            ui.count_features_for_status(FeatureStatusFilter::All, None, None),
            2
        );
        assert_eq!(
            ui.count_features_for_status(FeatureStatusFilter::Done, None, None),
            0
        );
    }

    #[test]
    fn format_task_progress_of_formats_done_and_total() {
        assert_eq!(format_task_progress_of(0, 0), "0 of 0");
        assert_eq!(format_task_progress_of(1, 4), "1 of 4");
        assert_eq!(format_task_progress_of(4, 4), "4 of 4");
    }

    fn make_test_session(id: &str, project_name: &str, workspace_path: &str) -> Session {
        Session {
            id: id.to_string(),
            project_name: project_name.to_string(),
            workspace_path: workspace_path.to_string(),
            ..Default::default()
        }
    }

    #[test]
    fn collect_project_choices_dedupes_managed_worktrees_to_repo_root() {
        let projects = vec![Project {
            id: "p1".to_string(),
            name: "agent-desk-with-rust".to_string(),
            path: "/Users/dev/agent-desk-with-rust/".to_string(),
            ..Default::default()
        }];
        let sessions = vec![
            make_test_session(
                "s1",
                "agent-desk-with-rust",
                "/Users/dev/agent-desk-with-rust/.worktrees/ad-session-111",
            ),
            make_test_session(
                "s2",
                "agent-desk-with-rust",
                "/Users/dev/agent-desk-with-rust/.worktrees/ad-session-222",
            ),
            make_test_session(
                "s3",
                "other-repo",
                "/Users/dev/other-repo/.worktrees/ad-session-333",
            ),
        ];

        let choices = collect_project_choices(&projects, &sessions);
        assert_eq!(
            choices,
            vec![
                (
                    "agent-desk-with-rust".to_string(),
                    "/Users/dev/agent-desk-with-rust".to_string()
                ),
                (
                    "other-repo".to_string(),
                    "/Users/dev/other-repo".to_string()
                ),
            ]
        );
    }

    #[test]
    fn collect_project_choices_uses_worktree_repo_root_metadata() {
        let mut sess = make_test_session("s1", "my-app", "/tmp/custom-wt-location/my-app-feat");
        sess.worktree = Some(agent_desk_core::models::SessionWorktreeInfo {
            repo_root: "/Users/dev/my-app".to_string(),
            worktree_path: "/tmp/custom-wt-location/my-app-feat".to_string(),
            worktree_branch: "feat/x".to_string(),
            base_branch: "main".to_string(),
        });
        let projects = vec![Project {
            id: "p1".to_string(),
            name: "My App".to_string(),
            path: "/Users/dev/my-app".to_string(),
            ..Default::default()
        }];

        let choices = collect_project_choices(&projects, &[sess]);
        assert_eq!(
            choices,
            vec![("My App".to_string(), "/Users/dev/my-app".to_string())]
        );
    }

    #[test]
    fn collect_project_choices_keeps_distinct_repos_with_same_basename() {
        let projects = vec![
            Project {
                id: "p1".to_string(),
                name: "web".to_string(),
                path: "/Users/dev/work/web".to_string(),
                ..Default::default()
            },
            Project {
                id: "p2".to_string(),
                name: "web".to_string(),
                path: "/Users/dev/personal/web".to_string(),
                ..Default::default()
            },
        ];

        let choices = collect_project_choices(&projects, &[]);
        assert_eq!(
            choices,
            vec![
                ("web".to_string(), "/Users/dev/personal/web".to_string()),
                ("web".to_string(), "/Users/dev/work/web".to_string()),
            ]
        );
    }

    #[test]
    fn resolve_initial_project_selection_normalizes_worktree_session_to_repo_root() {
        let choices = vec![
            (
                "agent-desk-with-rust".to_string(),
                "/Users/dev/agent-desk-with-rust".to_string(),
            ),
            (
                "other-repo".to_string(),
                "/Users/dev/other-repo".to_string(),
            ),
        ];
        let sess = make_test_session(
            "s1",
            "agent-desk-with-rust",
            "/Users/dev/agent-desk-with-rust/.worktrees/ad-session-999",
        );

        let selected = resolve_initial_project_selection(None, Some(&sess), &choices);
        assert_eq!(
            selected,
            (
                "agent-desk-with-rust".to_string(),
                "/Users/dev/agent-desk-with-rust".to_string()
            )
        );
    }

    #[test]
    fn display_short_path_replaces_home_prefix() {
        assert_eq!(
            display_short_path("/Users/dev/agent-desk-with-rust", Some("/Users/dev")),
            "~/agent-desk-with-rust"
        );
        assert_eq!(
            display_short_path("/Users/developer/repo", Some("/Users/dev")),
            "/Users/developer/repo"
        );
        assert_eq!(display_short_path("/Users/dev", Some("/Users/dev")), "~");
    }

    #[test]
    fn format_feature_description_preview_collapses_whitespace_and_skips_empty() {
        assert_eq!(format_feature_description_preview(""), None);
        assert_eq!(format_feature_description_preview("   \n\t  \n"), None);
        assert_eq!(
            format_feature_description_preview("  First line\n\n  Second line  "),
            Some("First line Second line".to_string())
        );
    }
}
