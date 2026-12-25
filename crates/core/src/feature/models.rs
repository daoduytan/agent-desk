use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::models::{
    AgentType, deserialize_null_default, deserialize_opt_agent_type, deserialize_opt_timestamp_ms,
    deserialize_timestamp_ms,
};
use crate::workflow::{ExecutionPolicy, WorkflowNodeLayout, WorkflowRunStatus};

/// Maximum Unicode scalar characters allowed in a feature title.
pub const MAX_FEATURE_TITLE_CHARS: usize = 160;

/// Maximum Unicode scalar characters allowed in a feature task title.
pub const MAX_TASK_TITLE_CHARS: usize = 160;

static FEATURE_ID_SEQ: AtomicU64 = AtomicU64::new(1);

/// Transition mode applied after each task completes during feature or task execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeatureAdvanceMode {
    Auto,
    #[default]
    Confirm,
}

impl FeatureAdvanceMode {
    /// Returns the wire-format identifier for this advance mode.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Confirm => "confirm",
        }
    }
}

/// Lifecycle state of an individual [`FeatureTask`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeatureTaskStatus {
    #[default]
    Draft,
    Todo,
    Reopen,
    Doing,
    Review,
    Done,
    Failed,
}

impl FeatureTaskStatus {
    /// Returns the wire-format identifier for this task status.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Todo => "todo",
            Self::Reopen => "reopen",
            Self::Doing => "doing",
            Self::Review => "review",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }
}

/// Initial workflow mode chosen when creating a new [`Feature`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeatureStartMode {
    #[default]
    Brainstorm,
    QuickPlan,
    Manual,
}

impl FeatureStartMode {
    /// Returns the wire-format identifier for this start mode.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Brainstorm => "brainstorm",
            Self::QuickPlan => "quick_plan",
            Self::Manual => "manual",
        }
    }
}

/// Derived aggregate status for a [`Feature`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FeatureStatus {
    Brainstorming,
    SpecReview,
    Planning,
    PlanFailed,
    #[default]
    Draft,
    WaitingConfirm,
    Running,
    Paused,
    Done,
    Ready,
}

impl FeatureStatus {
    /// Returns the wire-format identifier for this feature status.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Brainstorming => "brainstorming",
            Self::SpecReview => "spec_review",
            Self::Planning => "planning",
            Self::PlanFailed => "plan_failed",
            Self::Draft => "draft",
            Self::WaitingConfirm => "waiting_confirm",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Done => "done",
            Self::Ready => "ready",
        }
    }

    /// Reports whether this status should float ahead of inactive features in listings.
    pub fn is_active(self) -> bool {
        matches!(
            self,
            Self::Planning | Self::WaitingConfirm | Self::Running | Self::Paused
        )
    }
}

/// Actionable subtask belonging to a [`Feature`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FeatureTask {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub id: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub title: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub description: String,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub acceptance_criteria: Vec<String>,
    pub status: FeatureTaskStatus,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub order: usize,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_agent_type"
    )]
    pub agent_type: Option<AgentType>,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub model: String,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub session_ids: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub latest_session_id: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub output_summary: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub last_error: String,
    #[serde(
        rename = "createdAt",
        alias = "createdAtMs",
        alias = "created_at_ms",
        deserialize_with = "deserialize_timestamp_ms"
    )]
    pub created_at_ms: i64,
    #[serde(
        rename = "updatedAt",
        alias = "updatedAtMs",
        alias = "updated_at_ms",
        deserialize_with = "deserialize_timestamp_ms"
    )]
    pub updated_at_ms: i64,
    #[serde(
        default,
        rename = "startedAt",
        alias = "startedAtMs",
        alias = "started_at_ms",
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_timestamp_ms"
    )]
    pub started_at_ms: Option<i64>,
    #[serde(
        default,
        rename = "finishedAt",
        alias = "finishedAtMs",
        alias = "finished_at_ms",
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_timestamp_ms"
    )]
    pub finished_at_ms: Option<i64>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub depends_on: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub fallback_agents: Vec<AgentType>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<WorkflowNodeLayout>,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub worktree_branch: String,
}

/// Persisted Feature record containing the user requirement, execution settings, and tasks.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Feature {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub id: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub project_name: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub workspace_path: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub title: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub requirement: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub confirmed: bool,
    pub advance_mode: FeatureAdvanceMode,
    pub default_agent: AgentType,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub default_model: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub auto_approve: bool,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub brainstorm_session_id: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub spec_markdown: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub spec_approved: bool,
    #[serde(
        default,
        rename = "specApprovedAt",
        alias = "specApprovedAtMs",
        alias = "spec_approved_at_ms",
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_timestamp_ms"
    )]
    pub spec_approved_at_ms: Option<i64>,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub spec_exported_path: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub spec_draft_run_id: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub spec_error: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub planning_run_id: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub planning_session_id: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub plan_error: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub active_run_id: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub group_id: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub template_id: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub feature_branch: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub base_branch: String,
    #[serde(
        default,
        skip_serializing_if = "is_default_execution_policy",
        deserialize_with = "deserialize_null_default"
    )]
    pub execution_policy: ExecutionPolicy,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub evaluation_report: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub tasks: Vec<FeatureTask>,
    #[serde(
        rename = "createdAt",
        alias = "createdAtMs",
        alias = "created_at_ms",
        deserialize_with = "deserialize_timestamp_ms"
    )]
    pub created_at_ms: i64,
    #[serde(
        rename = "updatedAt",
        alias = "updatedAtMs",
        alias = "updated_at_ms",
        deserialize_with = "deserialize_timestamp_ms"
    )]
    pub updated_at_ms: i64,
    #[serde(
        default,
        rename = "finishedAt",
        alias = "finishedAtMs",
        alias = "finished_at_ms",
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_timestamp_ms"
    )]
    pub finished_at_ms: Option<i64>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub depends_on: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub fallback_agents: Vec<AgentType>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<WorkflowNodeLayout>,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub worktree_branch: String,
}

/// Computed progress summary returned alongside a [`Feature`] in API and UI snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FeatureProgress {
    pub status: FeatureStatus,
    pub total_tasks: usize,
    pub done_tasks: usize,
    pub doing_tasks: usize,
    pub review_tasks: usize,
    pub failed_tasks: usize,
    pub percent: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_task_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_run_status: Option<WorkflowRunStatus>,
}

/// Flattened [`Feature`] paired with its derived [`FeatureProgress`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FeatureView {
    #[serde(flatten)]
    pub feature: Feature,
    pub progress: FeatureProgress,
}

impl Feature {
    /// Derives aggregate status, counts, completion percent, and active task pointer.
    pub fn progress(&self, active_run_status: Option<WorkflowRunStatus>) -> FeatureProgress {
        let total_tasks = self.tasks.len();
        let mut done_tasks = 0usize;
        let mut doing_tasks = 0usize;
        let mut review_tasks = 0usize;
        let mut failed_tasks = 0usize;

        for task in &self.tasks {
            match task.status {
                FeatureTaskStatus::Done => done_tasks = done_tasks.saturating_add(1),
                FeatureTaskStatus::Doing => doing_tasks = doing_tasks.saturating_add(1),
                FeatureTaskStatus::Review => review_tasks = review_tasks.saturating_add(1),
                FeatureTaskStatus::Failed => failed_tasks = failed_tasks.saturating_add(1),
                FeatureTaskStatus::Draft | FeatureTaskStatus::Todo | FeatureTaskStatus::Reopen => {}
            }
        }

        let percent = done_tasks
            .saturating_mul(100)
            .checked_div(total_tasks)
            .map_or(0, |scaled| u8::try_from(scaled.min(100)).unwrap_or(100));

        let current_task = self
            .tasks
            .iter()
            .find(|t| t.status == FeatureTaskStatus::Doing)
            .or_else(|| {
                self.tasks
                    .iter()
                    .find(|t| t.status == FeatureTaskStatus::Review)
            })
            .or_else(|| {
                self.tasks
                    .iter()
                    .find(|t| t.status == FeatureTaskStatus::Failed)
            });

        let has_planning_run =
            !self.planning_run_id.trim().is_empty() || !self.spec_draft_run_id.trim().is_empty();
        let planning_active =
            has_planning_run && active_run_status.is_none_or(WorkflowRunStatus::is_active);

        let status = if planning_active {
            FeatureStatus::Planning
        } else if !self.confirmed {
            if self.tasks.is_empty() && !self.plan_error.trim().is_empty() {
                FeatureStatus::PlanFailed
            } else if self.tasks.is_empty()
                && !self.spec_approved
                && !self.spec_markdown.trim().is_empty()
            {
                FeatureStatus::SpecReview
            } else if self.tasks.is_empty()
                && !self.spec_approved
                && !self.brainstorm_session_id.trim().is_empty()
            {
                FeatureStatus::Brainstorming
            } else {
                FeatureStatus::Draft
            }
        } else if active_run_status == Some(WorkflowRunStatus::WaitingCheckpoint)
            || (review_tasks > 0 && doing_tasks == 0)
        {
            FeatureStatus::WaitingConfirm
        } else if active_run_status == Some(WorkflowRunStatus::Paused) {
            FeatureStatus::Paused
        } else if active_run_status == Some(WorkflowRunStatus::Running) || doing_tasks > 0 {
            FeatureStatus::Running
        } else if failed_tasks > 0 {
            FeatureStatus::Paused
        } else if total_tasks > 0 && done_tasks == total_tasks {
            FeatureStatus::Done
        } else {
            FeatureStatus::Ready
        };

        FeatureProgress {
            status,
            total_tasks,
            done_tasks,
            doing_tasks,
            review_tasks,
            failed_tasks,
            percent,
            current_task_id: current_task.map(|t| t.id.clone()),
            current_task_title: current_task.map(|t| t.title.clone()),
            active_run_status,
        }
    }

    /// Consumes `self` and pairs it with its computed [`FeatureProgress`].
    pub fn into_view(self, active_run_status: Option<WorkflowRunStatus>) -> FeatureView {
        let progress = self.progress(active_run_status);
        FeatureView {
            feature: self,
            progress,
        }
    }
}

/// Generates a unique `feat-<now_ms_hex>-<seq>` feature identifier.
pub fn new_feature_id() -> String {
    next_prefixed_id("feat", current_epoch_ms())
}

/// Generates a unique `ftask-<now_ms_hex>-<seq>` task identifier.
pub fn new_task_id() -> String {
    next_prefixed_id("ftask", current_epoch_ms())
}

/// Reassigns contiguous 0-based `order` indices to `tasks`.
pub fn normalize_task_orders(tasks: &mut [FeatureTask]) {
    for (idx, task) in tasks.iter_mut().enumerate() {
        task.order = idx;
    }
}

fn next_prefixed_id(prefix: &str, now_ms: i64) -> String {
    let seq = FEATURE_ID_SEQ.fetch_add(1, Ordering::Relaxed);
    let ts = u64::try_from(now_ms.max(0)).unwrap_or(0);
    format!("{prefix}-{ts:x}-{seq}")
}

fn is_default_execution_policy(policy: &ExecutionPolicy) -> bool {
    *policy == ExecutionPolicy::default()
}

fn current_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::AgentType;
    use crate::time_parse::parse_rfc3339_to_millis;
    use crate::workflow::{ExecutionPolicy, WorkflowNodeLayout, WorkflowRunStatus};

    fn make_task(id: &str, title: &str, status: FeatureTaskStatus, order: usize) -> FeatureTask {
        FeatureTask {
            id: id.to_string(),
            title: title.to_string(),
            status,
            order,
            ..Default::default()
        }
    }

    fn make_feature(id: &str, confirmed: bool, tasks: Vec<FeatureTask>) -> Feature {
        Feature {
            id: id.to_string(),
            project_name: "agent-desk".to_string(),
            workspace_path: "/ws/agent-desk".to_string(),
            title: format!("Feature {id}"),
            requirement: "Build feature flow".to_string(),
            confirmed,
            default_agent: AgentType::Antigravity,
            tasks,
            created_at_ms: 1_796_800_000_000,
            updated_at_ms: 1_796_800_001_000,
            ..Default::default()
        }
    }

    #[test]
    fn progress_derives_all_feature_statuses() {
        // Planning when planning_run_id is set and run status is None or active.
        let mut planning = make_feature("f-plan", false, vec![]);
        planning.planning_run_id = "wfr-plan-1".to_string();
        assert_eq!(planning.progress(None).status, FeatureStatus::Planning);
        assert_eq!(
            planning.progress(Some(WorkflowRunStatus::Running)).status,
            FeatureStatus::Planning
        );

        // PlanFailed when unconfirmed, empty tasks, and plan_error is non-empty.
        let mut plan_failed = make_feature("f-pf", false, vec![]);
        plan_failed.plan_error = "Failed to parse JSON".to_string();
        assert_eq!(plan_failed.progress(None).status, FeatureStatus::PlanFailed);

        // Planning run that already ended terminally falls through to PlanFailed.
        planning.plan_error = "Planner crashed".to_string();
        assert_eq!(
            planning.progress(Some(WorkflowRunStatus::Failed)).status,
            FeatureStatus::PlanFailed
        );

        // Draft when unconfirmed (empty without error, or with tasks even if plan_error exists).
        let draft_empty = make_feature("f-draft-0", false, vec![]);
        assert_eq!(draft_empty.progress(None).status, FeatureStatus::Draft);
        let mut draft_with_tasks = make_feature(
            "f-draft-1",
            false,
            vec![make_task("t1", "Draft task", FeatureTaskStatus::Draft, 0)],
        );
        draft_with_tasks.plan_error = "Retry failed".to_string();
        assert_eq!(draft_with_tasks.progress(None).status, FeatureStatus::Draft);

        // WaitingConfirm when active_run_status is WaitingCheckpoint or Review task without Doing.
        let waiting_cp = make_feature(
            "f-wait-cp",
            true,
            vec![make_task("t1", "Task 1", FeatureTaskStatus::Todo, 0)],
        );
        assert_eq!(
            waiting_cp
                .progress(Some(WorkflowRunStatus::WaitingCheckpoint))
                .status,
            FeatureStatus::WaitingConfirm
        );
        let waiting_review = make_feature(
            "f-wait-rev",
            true,
            vec![
                make_task("t1", "Task 1", FeatureTaskStatus::Review, 0),
                make_task("t2", "Task 2", FeatureTaskStatus::Todo, 1),
            ],
        );
        assert_eq!(
            waiting_review.progress(None).status,
            FeatureStatus::WaitingConfirm
        );

        // Running when active_run_status is Running or a task is Doing.
        let running_run = make_feature(
            "f-run-1",
            true,
            vec![make_task("t1", "Task 1", FeatureTaskStatus::Todo, 0)],
        );
        assert_eq!(
            running_run
                .progress(Some(WorkflowRunStatus::Running))
                .status,
            FeatureStatus::Running
        );
        let running_task = make_feature(
            "f-run-2",
            true,
            vec![
                make_task("t1", "Task 1", FeatureTaskStatus::Review, 0),
                make_task("t2", "Task 2", FeatureTaskStatus::Doing, 1),
            ],
        );
        assert_eq!(running_task.progress(None).status, FeatureStatus::Running);

        // Paused when active_run_status is Paused or has Failed task without active run.
        let paused_run = make_feature(
            "f-pause-1",
            true,
            vec![make_task("t1", "Task 1", FeatureTaskStatus::Todo, 0)],
        );
        assert_eq!(
            paused_run.progress(Some(WorkflowRunStatus::Paused)).status,
            FeatureStatus::Paused
        );
        let paused_failed = make_feature(
            "f-pause-2",
            true,
            vec![
                make_task("t1", "Task 1", FeatureTaskStatus::Done, 0),
                make_task("t2", "Task 2", FeatureTaskStatus::Failed, 1),
            ],
        );
        assert_eq!(paused_failed.progress(None).status, FeatureStatus::Paused);

        // Done when confirmed, non-empty tasks, and all tasks Done.
        let done = make_feature(
            "f-done",
            true,
            vec![
                make_task("t1", "Task 1", FeatureTaskStatus::Done, 0),
                make_task("t2", "Task 2", FeatureTaskStatus::Done, 1),
            ],
        );
        assert_eq!(done.progress(None).status, FeatureStatus::Done);

        // Ready otherwise (confirmed with Todo/Reopen, or confirmed with empty tasks).
        let ready = make_feature(
            "f-ready",
            true,
            vec![
                make_task("t1", "Task 1", FeatureTaskStatus::Done, 0),
                make_task("t2", "Task 2", FeatureTaskStatus::Reopen, 1),
            ],
        );
        assert_eq!(ready.progress(None).status, FeatureStatus::Ready);
        let ready_empty = make_feature("f-ready-empty", true, vec![]);
        assert_eq!(ready_empty.progress(None).status, FeatureStatus::Ready);
    }

    #[test]
    fn progress_paused_run_overrides_doing_task() {
        let feature = make_feature(
            "f-paused-doing",
            true,
            vec![
                make_task("t1", "Done Task", FeatureTaskStatus::Done, 0),
                make_task("t2", "Active Task", FeatureTaskStatus::Doing, 1),
                make_task("t3", "Next Task", FeatureTaskStatus::Todo, 2),
            ],
        );
        let prog = feature.progress(Some(WorkflowRunStatus::Paused));
        assert_eq!(prog.status, FeatureStatus::Paused);
        assert_eq!(prog.doing_tasks, 1);
        assert_eq!(prog.current_task_id.as_deref(), Some("t2"));
        assert_eq!(prog.current_task_title.as_deref(), Some("Active Task"));
        assert_eq!(prog.active_run_status, Some(WorkflowRunStatus::Paused));
    }

    #[test]
    fn progress_picks_current_task_and_percent() {
        let feature = make_feature(
            "f-pct",
            true,
            vec![
                make_task("t1", "Done 1", FeatureTaskStatus::Done, 0),
                make_task("t2", "Failed 1", FeatureTaskStatus::Failed, 1),
                make_task("t3", "Review 1", FeatureTaskStatus::Review, 2),
                make_task("t4", "Doing 1", FeatureTaskStatus::Doing, 3),
                make_task("t5", "Done 2", FeatureTaskStatus::Done, 4),
            ],
        );
        let prog = feature.progress(Some(WorkflowRunStatus::Running));
        assert_eq!(prog.status, FeatureStatus::Running);
        assert_eq!(prog.total_tasks, 5);
        assert_eq!(prog.done_tasks, 2);
        assert_eq!(prog.doing_tasks, 1);
        assert_eq!(prog.review_tasks, 1);
        assert_eq!(prog.failed_tasks, 1);
        assert_eq!(prog.percent, 40);
        assert_eq!(prog.current_task_id.as_deref(), Some("t4"));
        assert_eq!(prog.current_task_title.as_deref(), Some("Doing 1"));
        assert_eq!(prog.active_run_status, Some(WorkflowRunStatus::Running));

        // Fallback priority: Review over Failed.
        let review_fallback = make_feature(
            "f-rev",
            true,
            vec![
                make_task("t1", "Failed 1", FeatureTaskStatus::Failed, 0),
                make_task("t2", "Review 1", FeatureTaskStatus::Review, 1),
            ],
        );
        let rev_prog = review_fallback.progress(None);
        assert_eq!(rev_prog.current_task_id.as_deref(), Some("t2"));
        assert_eq!(rev_prog.current_task_title.as_deref(), Some("Review 1"));

        // Fallback priority: Failed when no Doing or Review.
        let failed_fallback = make_feature(
            "f-fail",
            true,
            vec![
                make_task("t1", "Done 1", FeatureTaskStatus::Done, 0),
                make_task("t2", "Failed 1", FeatureTaskStatus::Failed, 1),
            ],
        );
        let fail_prog = failed_fallback.progress(None);
        assert_eq!(fail_prog.percent, 50);
        assert_eq!(fail_prog.current_task_id.as_deref(), Some("t2"));
        assert_eq!(fail_prog.current_task_title.as_deref(), Some("Failed 1"));

        // Empty tasks -> percent 0, no current task.
        let empty = make_feature("f-empty", false, vec![]);
        let empty_prog = empty.progress(None);
        assert_eq!(empty_prog.percent, 0);
        assert_eq!(empty_prog.current_task_id, None);
        assert_eq!(empty_prog.current_task_title, None);

        // into_view flattens Feature and attaches matching progress.
        let view = feature.clone().into_view(Some(WorkflowRunStatus::Running));
        assert_eq!(view.feature, feature);
        assert_eq!(view.progress, prog);
    }

    #[test]
    fn normalize_orders_keeps_contiguous_indices() {
        let mut tasks = vec![
            make_task("t3", "Third", FeatureTaskStatus::Todo, 9),
            make_task("t1", "First", FeatureTaskStatus::Todo, 2),
            make_task("t2", "Second", FeatureTaskStatus::Todo, 5),
        ];
        tasks.remove(1);
        normalize_task_orders(&mut tasks);
        for (idx, task) in tasks.iter().enumerate() {
            assert_eq!(task.order, idx);
        }
        assert_eq!(tasks[0].id, "t3");
        assert_eq!(tasks[1].id, "t2");

        let mut empty: Vec<FeatureTask> = Vec::new();
        normalize_task_orders(&mut empty);
        assert!(empty.is_empty());
    }

    #[test]
    fn ids_constants_and_serde_wire_format_follow_conventions() {
        assert_eq!(MAX_FEATURE_TITLE_CHARS, 160);
        assert_eq!(MAX_TASK_TITLE_CHARS, 160);
        assert_eq!(FeatureAdvanceMode::default(), FeatureAdvanceMode::Confirm);

        let f1 = new_feature_id();
        let f2 = new_feature_id();
        assert!(f1.starts_with("feat-"));
        assert!(f2.starts_with("feat-"));
        assert_ne!(f1, f2);

        let t1 = new_task_id();
        let t2 = new_task_id();
        assert!(t1.starts_with("ftask-"));
        assert!(t2.starts_with("ftask-"));
        assert_ne!(t1, t2);

        let raw = r#"{
            "id": "feat-1",
            "projectName": "agent-desk",
            "workspacePath": "/ws/agent-desk",
            "title": "Auth",
            "requirement": "Add login",
            "confirmed": true,
            "advanceMode": "auto",
            "defaultAgent": "",
            "tasks": [
                {
                    "id": "ftask-1",
                    "title": "Models",
                    "status": "review",
                    "order": 0,
                    "agentType": null,
                    "createdAt": "2026-12-23T07:00:00Z",
                    "updatedAt": "2026-12-23T07:05:00Z",
                    "startedAt": "2026-12-23T07:01:00Z",
                    "finishedAt": null
                }
            ],
            "createdAt": "2026-12-23T07:00:00Z",
            "updatedAt": "2026-12-23T07:05:00Z"
        }"#;

        let parsed: Feature = serde_json::from_str(raw).unwrap();
        assert_eq!(parsed.advance_mode, FeatureAdvanceMode::Auto);
        assert_eq!(parsed.default_agent, AgentType::Antigravity);
        assert_eq!(parsed.tasks[0].status, FeatureTaskStatus::Review);
        assert_eq!(parsed.tasks[0].agent_type, None);
        assert_eq!(
            parsed.created_at_ms,
            parse_rfc3339_to_millis("2026-12-23T07:00:00Z").unwrap()
        );
        assert_eq!(
            parsed.tasks[0].started_at_ms,
            Some(parse_rfc3339_to_millis("2026-12-23T07:01:00Z").unwrap())
        );
        assert_eq!(parsed.tasks[0].finished_at_ms, None);

        let view = parsed.into_view(None);
        let value = serde_json::to_value(&view).unwrap();
        assert_eq!(value["id"], "feat-1");
        assert_eq!(value["advanceMode"], "auto");
        assert_eq!(value["tasks"][0]["status"], "review");
        assert_eq!(value["progress"]["status"], "waiting_confirm");
        assert_eq!(
            value["createdAt"].as_i64(),
            Some(view.feature.created_at_ms)
        );
        assert!(value["tasks"][0].get("agentType").is_none());
    }

    #[test]
    fn legacy_feature_json_without_brainstorm_fields_deserializes_cleanly() {
        let raw = r#"{
            "id": "feat-legacy",
            "projectName": "agent-desk",
            "workspacePath": "/ws/agent-desk",
            "title": "Legacy",
            "requirement": "Old feature record",
            "confirmed": false,
            "createdAt": 1700000000000,
            "updatedAt": 1700000000000
        }"#;

        let parsed: Feature = serde_json::from_str(raw).unwrap();
        assert_eq!(parsed.brainstorm_session_id, "");
        assert_eq!(parsed.spec_markdown, "");
        assert!(!parsed.spec_approved);
        assert_eq!(parsed.spec_approved_at_ms, None);
        assert_eq!(parsed.spec_exported_path, "");
        assert_eq!(parsed.spec_draft_run_id, "");
        assert_eq!(parsed.spec_error, "");
        assert_eq!(parsed.progress(None).status, FeatureStatus::Draft);
    }

    #[test]
    fn feature_progress_status_priority_brainstorming_and_spec_review() {
        let base = Feature {
            id: "feat-b".to_string(),
            title: "Brainstorm".to_string(),
            requirement: "Add feature".to_string(),
            confirmed: false,
            ..Default::default()
        };

        // 1. Active spec draft run -> Planning
        let mut f = base.clone();
        f.spec_draft_run_id = "run-spec-1".to_string();
        assert_eq!(
            f.progress(Some(WorkflowRunStatus::Running)).status,
            FeatureStatus::Planning
        );

        // 2. Plan error with no tasks -> PlanFailed
        let mut f = base.clone();
        f.brainstorm_session_id = "sess-b1".to_string();
        f.spec_markdown = "# Spec".to_string();
        f.plan_error = "bad json".to_string();
        assert_eq!(f.progress(None).status, FeatureStatus::PlanFailed);

        // 3. Unapproved spec markdown with no tasks -> SpecReview
        let mut f = base.clone();
        f.brainstorm_session_id = "sess-b1".to_string();
        f.spec_markdown = "# Spec\nDetails".to_string();
        assert_eq!(f.progress(None).status, FeatureStatus::SpecReview);

        // 4. Brainstorm session active with no spec and no tasks -> Brainstorming
        let mut f = base.clone();
        f.brainstorm_session_id = "sess-b1".to_string();
        assert_eq!(f.progress(None).status, FeatureStatus::Brainstorming);

        // 5. Spec approved with no tasks -> Draft
        let mut f = base.clone();
        f.brainstorm_session_id = "sess-b1".to_string();
        f.spec_markdown = "# Spec".to_string();
        f.spec_approved = true;
        assert_eq!(f.progress(None).status, FeatureStatus::Draft);

        // 6. Tasks present -> Draft even if brainstorm session exists
        let mut f = base;
        f.brainstorm_session_id = "sess-b1".to_string();
        f.tasks.push(FeatureTask {
            id: "ftask-1".to_string(),
            title: "Task 1".to_string(),
            status: FeatureTaskStatus::Draft,
            ..Default::default()
        });
        assert_eq!(f.progress(None).status, FeatureStatus::Draft);

        assert_eq!(FeatureStatus::Brainstorming.as_str(), "brainstorming");
        assert_eq!(FeatureStatus::SpecReview.as_str(), "spec_review");
        assert!(!FeatureStatus::Brainstorming.is_active());
        assert!(!FeatureStatus::SpecReview.is_active());
    }

    #[test]
    fn feature_start_mode_serde_round_trip() {
        assert_eq!(FeatureStartMode::default(), FeatureStartMode::Brainstorm);
        assert_eq!(FeatureStartMode::Brainstorm.as_str(), "brainstorm");
        assert_eq!(FeatureStartMode::QuickPlan.as_str(), "quick_plan");
        assert_eq!(FeatureStartMode::Manual.as_str(), "manual");
        assert_eq!(
            serde_json::to_string(&FeatureStartMode::QuickPlan).unwrap(),
            "\"quick_plan\""
        );
        assert_eq!(
            serde_json::from_str::<FeatureStartMode>("\"brainstorm\"").unwrap(),
            FeatureStartMode::Brainstorm
        );
        assert_eq!(
            serde_json::from_str::<FeatureStartMode>("\"manual\"").unwrap(),
            FeatureStartMode::Manual
        );
    }

    #[test]
    fn test_feature_legacy_json_defaults_dag_fields() {
        let raw = r#"{
            "id": "feat-legacy-dag",
            "projectName": "agent-desk",
            "workspacePath": "/ws/agent-desk",
            "title": "Legacy Feature",
            "requirement": "Old feature JSON without DAG fields",
            "confirmed": true,
            "tasks": [
                {
                    "id": "ftask-1",
                    "title": "Task 1",
                    "status": "todo",
                    "order": 0,
                    "createdAt": 1700000000000,
                    "updatedAt": 1700000000000
                }
            ],
            "createdAt": 1700000000000,
            "updatedAt": 1700000000000
        }"#;

        let parsed: Feature = serde_json::from_str(raw).unwrap();
        assert!(parsed.template_id.is_empty());
        assert!(parsed.feature_branch.is_empty());
        assert!(parsed.base_branch.is_empty());
        assert_eq!(parsed.execution_policy, ExecutionPolicy::default());
        assert!(parsed.evaluation_report.is_empty());

        let task = &parsed.tasks[0];
        assert!(task.depends_on.is_empty());
        assert!(task.fallback_agents.is_empty());
        assert_eq!(task.layout, None);
        assert!(task.worktree_branch.is_empty());

        let serialized_default = serde_json::to_value(&parsed).unwrap();
        assert!(serialized_default.get("executionPolicy").is_none());
        assert!(serialized_default.get("featureBranch").is_none());
        assert!(serialized_default["tasks"][0].get("dependsOn").is_none());

        let mut custom = parsed.clone();
        custom.template_id = "wft-1".to_string();
        custom.base_branch = "main".to_string();
        custom.feature_branch = "feat/hybrid".to_string();
        custom.execution_policy.max_concurrency = 5;
        custom.evaluation_report = "Passed".to_string();
        custom.tasks[0].depends_on = vec!["ftask-0".to_string()];
        custom.tasks[0].fallback_agents = vec![AgentType::Codex];
        custom.tasks[0].layout = Some(WorkflowNodeLayout { x: 10, y: 20 });
        custom.tasks[0].worktree_branch = "ad/ftask-1".to_string();

        let encoded = serde_json::to_value(&custom).unwrap();
        assert_eq!(encoded["templateId"], "wft-1");
        assert_eq!(encoded["executionPolicy"]["maxConcurrency"], 5);
        assert_eq!(encoded["tasks"][0]["layout"]["x"], 10);
        let roundtripped: Feature = serde_json::from_value(encoded).unwrap();
        assert_eq!(roundtripped, custom);
    }
}
