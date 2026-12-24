//! Pure Rust state, filtering, progress banner projection, and draft validation
//! helpers for the Desktop `Features` screen (`ChatViewMode::Features`).

use agent_desk_core::feature::{
    CreateFeatureInput, FeatureAdvanceMode, FeatureError, FeatureStartMode, FeatureStatus,
    FeatureTask, FeatureTaskStatus, FeatureView,
};
use agent_desk_core::models::AgentType;

/// Project scope filter for the Features master list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FeatureProjectFilter {
    #[default]
    AllProjects,
    CurrentProject,
}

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
    NewAgentPicker,
    NewModelPicker,
    DetailAgentPicker,
    DetailModelPicker,
    TaskAgentPicker,
    TaskModelPicker,
    TaskActions(String),
}

/// Pure UI state for the Desktop Features screen.
#[derive(Debug, Clone)]
pub struct FeatureUiState {
    pub features: Vec<FeatureView>,
    pub offline_unavailable: bool,
    pub loading: bool,
    pub action_pending: bool,
    pub action_error: Option<String>,
    pub selected_feature_id: Option<String>,
    pub project_filter: FeatureProjectFilter,
    pub status_filter: FeatureStatusFilter,
    pub requirement_expanded: bool,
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
            selected_feature_id: None,
            project_filter: FeatureProjectFilter::AllProjects,
            status_filter: FeatureStatusFilter::All,
            requirement_expanded: true,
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
    /// Replaces cached feature views and reconciles selection and pending delete state.
    pub fn set_features(&mut self, views: Vec<FeatureView>) {
        self.features = views;
        if let Some(ref pending_id) = self.pending_delete_feature_id
            && !self.features.iter().any(|v| v.feature.id == *pending_id)
        {
            self.pending_delete_feature_id = None;
        }
        let still_exists = self
            .selected_feature_id
            .as_deref()
            .is_some_and(|id| self.features.iter().any(|v| v.feature.id == id));
        if !still_exists {
            self.selected_feature_id = self.features.first().map(|v| v.feature.id.clone());
        }
    }

    pub fn set_offline_unavailable(&mut self, offline: bool) {
        self.offline_unavailable = offline;
    }

    pub fn selected_feature(&self) -> Option<&FeatureView> {
        let id = self.selected_feature_id.as_deref()?;
        self.features.iter().find(|v| v.feature.id == id)
    }

    pub fn filtered_features(
        &self,
        active_project_path: Option<&str>,
        active_project_name: Option<&str>,
    ) -> Vec<&FeatureView> {
        let norm_active_path = active_project_path
            .map(normalize_path)
            .filter(|s| !s.is_empty());
        let norm_active_name = active_project_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);

        self.features
            .iter()
            .filter(|view| self.status_filter.matches(view.progress.status))
            .filter(|view| match self.project_filter {
                FeatureProjectFilter::AllProjects => true,
                FeatureProjectFilter::CurrentProject => matches_active_project(
                    &view.feature.workspace_path,
                    &view.feature.project_name,
                    norm_active_path.as_deref(),
                    norm_active_name.as_deref(),
                ),
            })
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
                can_confirm: status == FeatureStatus::WaitingConfirm
                    && (has_run || view.progress.review_tasks > 0),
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

/// Formats a [`FeatureError`] into a concise English user-facing message.
pub fn format_feature_error(err: &FeatureError) -> String {
    err.to_string()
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

        assert_eq!(banners[2].feature_id, "f-pause");
        assert_eq!(banners[2].status, FeatureStatus::Paused);
        assert!(banners[2].can_resume);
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
}
