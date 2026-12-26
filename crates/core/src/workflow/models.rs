use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::de::Deserializer;
use serde::{Deserialize, Serialize};

use crate::models::{
    AgentType, PromptAttachment, deserialize_null_default, deserialize_opt_agent_type,
    deserialize_opt_timestamp_ms, deserialize_timestamp_ms,
};

pub use super::WorkflowError;

/// Default local node identifier assigned to workflow runs when omitted.
pub const DEFAULT_WORKFLOW_NODE_ID: &str = "mac-mini-local";

/// Maximum Unicode scalar characters allowed in a workflow template or run name.
pub const MAX_WORKFLOW_NAME_CHARS: usize = 120;

/// Maximum Unicode scalar characters allowed in a workflow step title.
pub const MAX_STEP_TITLE_CHARS: usize = 120;

/// Maximum Unicode scalar characters retained from `{{prev_output}}` tail.
pub const MAX_PREV_OUTPUT_CHARS: usize = 4000;

/// Maximum Unicode scalar characters retained for raw AI planning output parsing.
pub const MAX_PLANNING_OUTPUT_CHARS: usize = 256 * 1024;

/// Maximum Unicode scalar characters allowed in an auto-created workflow session title.
pub const MAX_WORKFLOW_SESSION_TITLE_CHARS: usize = 200;

/// Maximum number of terminal workflow runs included in state snapshots.
pub const MAX_FINISHED_WORKFLOW_RUNS_IN_STATE: usize = 30;

/// Allowed target task statuses for `update_task_status` steps.
pub const VALID_WORKFLOW_TASK_STATUSES: [&str; 6] =
    ["todo", "reopen", "doing", "review", "done", "failed"];

static WORKFLOW_ID_SEQ: AtomicU64 = AtomicU64::new(1);

/// Discriminator for a workflow step's behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowStepKind {
    #[default]
    AgentPrompt,
    Checkpoint,
    UpdateTaskStatus,
    EvaluateResult,
    RunScript,
}

impl WorkflowStepKind {
    /// Returns the wire-format identifier for this step kind.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::AgentPrompt => "agent_prompt",
            Self::Checkpoint => "checkpoint",
            Self::UpdateTaskStatus => "update_task_status",
            Self::EvaluateResult => "evaluate_result",
            Self::RunScript => "run_script",
        }
    }
}

/// Optional 2D canvas coordinates for DAG node layout persistence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkflowNodeLayout {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub x: i32,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub y: i32,
}

/// Supervisor autonomy level governing automatic retries, fallbacks, and fix steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutonomyLevel {
    Conservative,
    #[default]
    Bounded,
    High,
}

impl AutonomyLevel {
    /// Returns the wire-format identifier for this autonomy level.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Conservative => "conservative",
            Self::Bounded => "bounded",
            Self::High => "high",
        }
    }
}

/// Behavior when a branch fails while independent sibling branches are still running.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailurePolicy {
    #[default]
    ContinueIndependent,
    FailFast,
}

impl FailurePolicy {
    /// Returns the wire-format identifier for this failure policy.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ContinueIndependent => "continue_independent",
            Self::FailFast => "fail_fast",
        }
    }
}

const DEFAULT_EXECUTION_MAX_CONCURRENCY: usize = 3;
const MIN_EXECUTION_MAX_CONCURRENCY: usize = 1;
const MAX_EXECUTION_MAX_CONCURRENCY: usize = 6;
const DEFAULT_EXECUTION_MAX_RETRIES_PER_STEP: usize = 2;
const DEFAULT_EXECUTION_MAX_FIX_STEPS: usize = 2;

/// Execution and supervision policy attached to a [`WorkflowTemplate`], [`WorkflowRun`], or [`Feature`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExecutionPolicy {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub autonomy_level: AutonomyLevel,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub failure_policy: FailurePolicy,
    #[serde(
        default = "default_max_concurrency",
        deserialize_with = "deserialize_null_default_max_concurrency"
    )]
    pub max_concurrency: usize,
    #[serde(
        default = "default_max_retries_per_step",
        deserialize_with = "deserialize_null_default_max_retries_per_step"
    )]
    pub max_retries_per_step: usize,
    #[serde(
        default = "default_max_fix_steps",
        deserialize_with = "deserialize_null_default_max_fix_steps"
    )]
    pub max_fix_steps: usize,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub fallback_agents: Vec<AgentType>,
    #[serde(
        default = "default_true",
        deserialize_with = "deserialize_null_default_true"
    )]
    pub allow_auto_resolve_minor_conflicts: bool,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub evaluate_commands: Vec<String>,
    #[serde(
        default = "default_true",
        deserialize_with = "deserialize_null_default_true"
    )]
    pub enable_ai_review: bool,
}

impl Default for ExecutionPolicy {
    fn default() -> Self {
        Self {
            autonomy_level: AutonomyLevel::Bounded,
            failure_policy: FailurePolicy::ContinueIndependent,
            max_concurrency: DEFAULT_EXECUTION_MAX_CONCURRENCY,
            max_retries_per_step: DEFAULT_EXECUTION_MAX_RETRIES_PER_STEP,
            max_fix_steps: DEFAULT_EXECUTION_MAX_FIX_STEPS,
            fallback_agents: Vec::new(),
            allow_auto_resolve_minor_conflicts: true,
            evaluate_commands: Vec::new(),
            enable_ai_review: true,
        }
    }
}

impl ExecutionPolicy {
    /// Returns a copy with `max_concurrency` clamped to `1..=6`.
    pub fn normalized(&self) -> Self {
        let mut out = self.clone();
        out.max_concurrency = out
            .max_concurrency
            .clamp(MIN_EXECUTION_MAX_CONCURRENCY, MAX_EXECUTION_MAX_CONCURRENCY);
        out
    }

    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Discriminator for automated recovery/supervision actions recorded on a [`WorkflowRun`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SupervisorEventKind {
    #[default]
    Retry,
    FallbackAgent,
    InjectFixStep,
    AutoResolveConflict,
    PauseForUser,
}

impl SupervisorEventKind {
    /// Returns the wire-format identifier for this supervisor event kind.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Retry => "retry",
            Self::FallbackAgent => "fallback_agent",
            Self::InjectFixStep => "inject_fix_step",
            Self::AutoResolveConflict => "auto_resolve_conflict",
            Self::PauseForUser => "pause_for_user",
        }
    }
}

/// Audit log entry emitted by the DAG supervisor during a [`WorkflowRun`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SupervisorEvent {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub id: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub step_id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub kind: SupervisorEventKind,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub message: String,
    #[serde(
        rename = "createdAt",
        alias = "createdAtMs",
        alias = "created_at_ms",
        deserialize_with = "deserialize_timestamp_ms"
    )]
    pub created_at_ms: i64,
}

/// Session targeting mode for an `agent_prompt` workflow step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowSessionMode {
    #[default]
    Continue,
    New,
    NewSub,
    Existing,
}

impl WorkflowSessionMode {
    /// Returns the wire-format identifier for this session mode.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Continue => "continue",
            Self::New => "new",
            Self::NewSub => "new_sub",
            Self::Existing => "existing",
        }
    }
}

/// Session selection behavior when retrying a failed or rewound workflow step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowRetrySessionMode {
    #[default]
    Reuse,
    New,
}

impl WorkflowRetrySessionMode {
    /// Returns the wire-format identifier for this retry session mode.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reuse => "reuse",
            Self::New => "new",
        }
    }
}

/// Execution status of an individual [`WorkflowStepRun`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowStepStatus {
    #[default]
    Pending,
    Running,
    Waiting,
    Completed,
    Failed,
    Skipped,
}

impl WorkflowStepStatus {
    /// Returns the wire-format identifier for this step status.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Waiting => "waiting",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
        }
    }
}

/// Lifecycle status of a [`WorkflowRun`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowRunStatus {
    #[default]
    Running,
    WaitingCheckpoint,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

impl WorkflowRunStatus {
    /// Returns the wire-format identifier for this run status.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::WaitingCheckpoint => "waiting_checkpoint",
            Self::Paused => "paused",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    /// Reports whether `self` represents a non-terminal active workflow run.
    pub fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::WaitingCheckpoint | Self::Paused)
    }
}

/// Static specification of a single step in a [`WorkflowTemplate`] or run request.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkflowStepSpec {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub id: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub title: String,
    pub kind: WorkflowStepKind,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub prompt: String,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub attachments: Vec<PromptAttachment>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_session_mode"
    )]
    pub session_mode: Option<WorkflowSessionMode>,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub target_session_id: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub subagent_id: String,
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
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub hidden_context: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub target_status: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub task_id: String,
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
    #[serde(
        default,
        skip_serializing_if = "is_false",
        deserialize_with = "deserialize_null_default"
    )]
    pub worktree_isolated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<WorkflowNodeLayout>,
    #[serde(
        default,
        skip_serializing_if = "is_false",
        deserialize_with = "deserialize_null_default"
    )]
    pub injected_by_supervisor: bool,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub script_id: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub script_command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script_timeout_secs: Option<u64>,
}

/// Reusable multi-step workflow definition persisted in `state.db` or read from `hub.db`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkflowTemplate {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub id: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub name: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub description: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub default_project_name: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_agent_type"
    )]
    pub default_agent: Option<AgentType>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub auto_approve: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub steps: Vec<WorkflowStepSpec>,
    #[serde(
        default,
        skip_serializing_if = "ExecutionPolicy::is_default",
        deserialize_with = "deserialize_null_default"
    )]
    pub execution_policy: ExecutionPolicy,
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
}

/// Runtime execution state of a single step within a [`WorkflowRun`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkflowStepRun {
    #[serde(flatten)]
    pub spec: WorkflowStepSpec,
    pub status: WorkflowStepStatus,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub rendered_prompt: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub session_id: String,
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
    pub note: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub pending_retry_note: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_retry_session_mode"
    )]
    pub pending_retry_mode: Option<WorkflowRetrySessionMode>,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub error_message: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub attempts: usize,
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
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub worktree_path: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub worktree_branch: String,
    #[serde(
        default,
        skip_serializing_if = "is_false",
        deserialize_with = "deserialize_null_default"
    )]
    pub merged_into_feature: bool,
}

/// Live or completed multi-step workflow execution state.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkflowRun {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub id: String,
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
    pub template_name: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub name: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub node_id: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub project_name: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub workspace_path: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub task_id: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub feature_id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub is_feature_planning: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub is_feature_spec_draft: bool,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub attached_session_id: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub parent_session_id: String,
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
    pub session_title: String,
    pub default_agent: AgentType,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub auto_approve: bool,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub input_title: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub input_description: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub initial_output: String,
    pub status: WorkflowRunStatus,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub current_step_index: isize,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub waiting_current_turn: bool,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub waiting_target_session_id: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub current_session_id: String,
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
    pub pause_reason: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub error_message: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub steps: Vec<WorkflowStepRun>,
    #[serde(
        default,
        skip_serializing_if = "ExecutionPolicy::is_default",
        deserialize_with = "deserialize_null_default"
    )]
    pub execution_policy: ExecutionPolicy,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub base_branch: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub feature_branch: String,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub supervisor_events: Vec<SupervisorEvent>,
    #[serde(
        default,
        skip_serializing_if = "is_zero_usize",
        deserialize_with = "deserialize_null_default"
    )]
    pub fix_steps_used: usize,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub evaluation_report: String,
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
}

/// Generates a unique `wft-<hex>-<seq>` template identifier.
pub fn next_template_id(now_ms: i64) -> String {
    next_prefixed_workflow_id("wft", now_ms)
}

/// Generates a unique `wfr-<hex>-<seq>` workflow run identifier.
pub fn next_run_id(now_ms: i64) -> String {
    next_prefixed_workflow_id("wfr", now_ms)
}

/// Generates a unique `wfs-<hex>-<seq>` workflow step identifier.
pub fn next_step_id(now_ms: i64) -> String {
    next_prefixed_workflow_id("wfs", now_ms)
}

fn next_prefixed_workflow_id(prefix: &str, now_ms: i64) -> String {
    let seq = WORKFLOW_ID_SEQ.fetch_add(1, Ordering::Relaxed);
    let ts = u64::try_from(now_ms.max(0)).unwrap_or(0);
    format!("{prefix}-{ts:x}-{seq}")
}

/// Truncates `text` to at most `max_chars` Unicode scalar values on a UTF-8 `char` boundary.
pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 || text.is_empty() {
        return String::new();
    }
    match text.char_indices().nth(max_chars) {
        Some((idx, _)) => text[..idx].to_string(),
        None => text.to_string(),
    }
}

/// Retains at most the last `max_chars` Unicode scalar values of `text` on a UTF-8 `char` boundary.
pub fn tail_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 || text.is_empty() {
        return String::new();
    }
    match text.char_indices().rev().nth(max_chars.saturating_sub(1)) {
        Some((idx, _)) => text[idx..].to_string(),
        None => text.to_string(),
    }
}

/// Validates and normalizes workflow step specifications for templates or runs.
///
/// `_reject_non_antigravity` is retained for signature compatibility; multi-agent workflows are
/// now accepted unconditionally.
pub fn validate_workflow_step_specs(
    steps: &[WorkflowStepSpec],
    allow_empty: bool,
    is_template: bool,
    _reject_non_antigravity: bool,
) -> Result<Vec<WorkflowStepSpec>, WorkflowError> {
    if steps.is_empty() {
        if allow_empty {
            return Ok(Vec::new());
        }
        return Err(WorkflowError::InvalidInput {
            code: "empty_steps",
            message: "Workflow requires at least one step".to_string(),
        });
    }

    let now_ms = current_epoch_ms();
    let mut seen_ids = HashSet::with_capacity(steps.len());
    let mut normalized = Vec::with_capacity(steps.len());

    for (idx, sp) in steps.iter().enumerate() {
        if sp.title.contains('\0')
            || sp.prompt.contains('\0')
            || sp.target_session_id.contains('\0')
            || sp.model.contains('\0')
            || sp.hidden_context.contains('\0')
            || sp.subagent_id.contains('\0')
            || sp.target_status.contains('\0')
            || sp.task_id.contains('\0')
            || sp.depends_on.iter().any(|dep| dep.contains('\0'))
        {
            return Err(WorkflowError::InvalidInput {
                code: "invalid_step",
                message: format!("Step {} contains invalid NUL bytes", idx.saturating_add(1)),
            });
        }
        let clean_title = sp.title.trim();
        if clean_title.chars().count() > MAX_STEP_TITLE_CHARS {
            return Err(WorkflowError::InvalidInput {
                code: "invalid_step_title",
                message: format!(
                    "Step {} title must be at most {MAX_STEP_TITLE_CHARS} characters",
                    idx.saturating_add(1)
                ),
            });
        }

        let mut id = sp.id.trim().to_string();
        while id.is_empty() || seen_ids.contains(&id) {
            id = next_step_id(now_ms);
        }
        seen_ids.insert(id.clone());

        let mut out = WorkflowStepSpec {
            id,
            title: clean_title.to_string(),
            kind: sp.kind,
            task_id: sp.task_id.trim().to_string(),
            depends_on: sp
                .depends_on
                .iter()
                .map(|d| d.trim().to_string())
                .filter(|d| !d.is_empty())
                .collect(),
            fallback_agents: sp.fallback_agents.clone(),
            worktree_isolated: sp.worktree_isolated,
            layout: sp.layout,
            injected_by_supervisor: sp.injected_by_supervisor,
            ..Default::default()
        };

        // Normalize/validate attachments (dedupe by kind+key, preserve first).
        let mut attachments: Vec<PromptAttachment> = Vec::new();
        let mut seen_attachment_keys: HashSet<String> = HashSet::new();
        for (att_idx, att) in sp.attachments.iter().enumerate() {
            let kind_raw = att.kind.trim();
            let kind_norm = kind_raw.to_ascii_lowercase();
            match kind_norm.as_str() {
                crate::attachments::ATTACHMENT_KIND_UPLOAD
                | crate::attachments::ATTACHMENT_KIND_WORKSPACE => {}
                _ => {
                    return Err(WorkflowError::InvalidInput {
                        code: "invalid_attachment",
                        message: format!(
                            "Step {} attachment {} kind is invalid",
                            idx.saturating_add(1),
                            att_idx.saturating_add(1)
                        ),
                    });
                }
            }
            if is_template && kind_norm == crate::attachments::ATTACHMENT_KIND_UPLOAD {
                return Err(WorkflowError::InvalidInput {
                    code: "invalid_attachment",
                    message: format!(
                        "Step {} upload attachments are not allowed in templates",
                        idx.saturating_add(1)
                    ),
                });
            }
            let att_name = att.name.trim();
            let att_mime = att.mime_type.trim();
            if att_name.contains('\0') || att_mime.contains('\0') {
                return Err(WorkflowError::InvalidInput {
                    code: "invalid_attachment",
                    message: format!(
                        "Step {} attachment {} contains invalid NUL bytes",
                        idx.saturating_add(1),
                        att_idx.saturating_add(1)
                    ),
                });
            }
            let att_id = att.id.trim().to_string();
            let mut rel_path = att.rel_path.trim().replace('\\', "/");
            while rel_path.starts_with("./") {
                rel_path = rel_path[2..].to_string();
            }
            if kind_norm == crate::attachments::ATTACHMENT_KIND_UPLOAD {
                if att_id.is_empty() || att_id.contains('\0') {
                    return Err(WorkflowError::InvalidInput {
                        code: "invalid_attachment",
                        message: format!(
                            "Step {} attachment {} id is required",
                            idx.saturating_add(1),
                            att_idx.saturating_add(1)
                        ),
                    });
                }
                rel_path.clear();
            } else {
                if rel_path.is_empty()
                    || rel_path.contains('\0')
                    || rel_path.starts_with('/')
                    || std::path::Path::new(&rel_path).components().any(|c| {
                        matches!(
                            c,
                            std::path::Component::ParentDir
                                | std::path::Component::RootDir
                                | std::path::Component::Prefix(_)
                        )
                    })
                {
                    return Err(WorkflowError::InvalidInput {
                        code: "invalid_attachment",
                        message: format!(
                            "Step {} attachment {} relPath is invalid",
                            idx.saturating_add(1),
                            att_idx.saturating_add(1)
                        ),
                    });
                }
            }
            let dedupe_key = if kind_norm == crate::attachments::ATTACHMENT_KIND_UPLOAD {
                format!("upload:{att_id}")
            } else {
                format!("workspace:{rel_path}")
            };
            if !seen_attachment_keys.insert(dedupe_key) {
                continue;
            }
            attachments.push(PromptAttachment {
                id: if kind_norm == crate::attachments::ATTACHMENT_KIND_UPLOAD {
                    att_id
                } else {
                    String::new()
                },
                kind: kind_norm,
                name: att_name.to_string(),
                rel_path,
                mime_type: att_mime.to_string(),
                size_bytes: 0,
                is_image: false,
            });
        }
        if attachments.len() > crate::attachments::MAX_PROMPT_ATTACHMENTS {
            return Err(WorkflowError::InvalidInput {
                code: "too_many_attachments",
                message: format!(
                    "Step {} exceeds maximum of {} attachments",
                    idx.saturating_add(1),
                    crate::attachments::MAX_PROMPT_ATTACHMENTS
                ),
            });
        }

        match sp.kind {
            WorkflowStepKind::AgentPrompt => {
                if sp.prompt.trim().is_empty() && attachments.is_empty() {
                    return Err(WorkflowError::InvalidInput {
                        code: "invalid_step",
                        message: format!(
                            "Step {} (agent_prompt) requires a non-empty prompt",
                            idx.saturating_add(1)
                        ),
                    });
                }

                let mode = sp.session_mode.unwrap_or(WorkflowSessionMode::Continue);
                if is_template && mode == WorkflowSessionMode::Existing {
                    return Err(WorkflowError::InvalidInput {
                        code: "invalid_step",
                        message: format!(
                            "Step {} cannot use 'existing' session mode in a reusable workflow template",
                            idx.saturating_add(1)
                        ),
                    });
                }

                out.prompt = sp.prompt.clone();
                out.attachments = attachments.clone();
                out.session_mode = Some(mode);
                out.subagent_id = sp.subagent_id.trim().to_string();
                out.hidden_context = sp.hidden_context.trim().to_string();

                if mode == WorkflowSessionMode::Existing {
                    let target_sid = sp.target_session_id.trim().to_string();
                    if target_sid.is_empty() {
                        return Err(WorkflowError::InvalidInput {
                            code: "invalid_step",
                            message: format!(
                                "Step {} (existing) requires targetSessionId",
                                idx.saturating_add(1)
                            ),
                        });
                    }
                    out.target_session_id = target_sid;
                    out.agent_type = None;
                    out.model.clear();
                } else {
                    out.agent_type = sp.agent_type.clone();
                    out.model = sp.model.trim().to_string();
                }
            }
            WorkflowStepKind::Checkpoint => {
                if !attachments.is_empty() {
                    return Err(WorkflowError::InvalidInput {
                        code: "invalid_step",
                        message: format!(
                            "Step {} attachments are only supported for agent_prompt steps",
                            idx.saturating_add(1)
                        ),
                    });
                }
            }
            WorkflowStepKind::UpdateTaskStatus => {
                if !attachments.is_empty() {
                    return Err(WorkflowError::InvalidInput {
                        code: "invalid_step",
                        message: format!(
                            "Step {} attachments are only supported for agent_prompt steps",
                            idx.saturating_add(1)
                        ),
                    });
                }
                let target_status = sp.target_status.trim().to_ascii_lowercase();
                if !VALID_WORKFLOW_TASK_STATUSES.contains(&target_status.as_str()) {
                    return Err(WorkflowError::InvalidInput {
                        code: "invalid_step",
                        message: format!(
                            "Step {} (update_task_status) has invalid targetStatus '{}'",
                            idx.saturating_add(1),
                            sp.target_status
                        ),
                    });
                }
                out.target_status = target_status;
            }
            WorkflowStepKind::EvaluateResult => {
                if !attachments.is_empty() {
                    return Err(WorkflowError::InvalidInput {
                        code: "invalid_step",
                        message: format!(
                            "Step {} attachments are only supported for agent_prompt steps",
                            idx.saturating_add(1)
                        ),
                    });
                }
                out.model = sp.model.trim().to_string();
            }
            WorkflowStepKind::RunScript => {
                if !attachments.is_empty() {
                    return Err(WorkflowError::InvalidInput {
                        code: "invalid_step",
                        message: format!(
                            "Step {} attachments are only supported for agent_prompt steps",
                            idx.saturating_add(1)
                        ),
                    });
                }
                out.script_id = sp.script_id.trim().to_string();
                out.script_command = sp.script_command.trim().to_string();
                out.script_timeout_secs = sp
                    .script_timeout_secs
                    .map(crate::scripts::models::normalize_timeout_secs);
                if out.script_id.is_empty() && out.script_command.is_empty() {
                    return Err(WorkflowError::InvalidInput {
                        code: "invalid_step",
                        message: format!(
                            "Step {} (run_script) requires either scriptId or scriptCommand",
                            idx.saturating_add(1)
                        ),
                    });
                }
            }
        }

        normalized.push(out);
    }

    Ok(normalized)
}

/// Converts normalized [`WorkflowStepSpec`] entries into initial `Pending` [`WorkflowStepRun`] states.
pub fn step_specs_to_runs(specs: &[WorkflowStepSpec]) -> Vec<WorkflowStepRun> {
    specs
        .iter()
        .cloned()
        .map(|spec| WorkflowStepRun {
            spec,
            status: WorkflowStepStatus::Pending,
            ..Default::default()
        })
        .collect()
}

pub(crate) fn deserialize_opt_session_mode<'de, D>(
    deserializer: D,
) -> Result<Option<WorkflowSessionMode>, D::Error>
where
    D: Deserializer<'de>,
{
    let Some(raw) = Option::<String>::deserialize(deserializer)? else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "continue" => Ok(Some(WorkflowSessionMode::Continue)),
        "new" => Ok(Some(WorkflowSessionMode::New)),
        "new_sub" => Ok(Some(WorkflowSessionMode::NewSub)),
        "existing" => Ok(Some(WorkflowSessionMode::Existing)),
        other => Err(serde::de::Error::unknown_variant(
            other,
            &["continue", "new", "new_sub", "existing"],
        )),
    }
}

pub(crate) fn deserialize_opt_retry_session_mode<'de, D>(
    deserializer: D,
) -> Result<Option<WorkflowRetrySessionMode>, D::Error>
where
    D: Deserializer<'de>,
{
    let Some(raw) = Option::<String>::deserialize(deserializer)? else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "reuse" => Ok(Some(WorkflowRetrySessionMode::Reuse)),
        "new" => Ok(Some(WorkflowRetrySessionMode::New)),
        other => Err(serde::de::Error::unknown_variant(other, &["reuse", "new"])),
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn is_zero_usize(value: &usize) -> bool {
    *value == 0
}

fn default_true() -> bool {
    true
}

fn default_max_concurrency() -> usize {
    DEFAULT_EXECUTION_MAX_CONCURRENCY
}

fn default_max_retries_per_step() -> usize {
    DEFAULT_EXECUTION_MAX_RETRIES_PER_STEP
}

fn default_max_fix_steps() -> usize {
    DEFAULT_EXECUTION_MAX_FIX_STEPS
}

fn deserialize_null_default_true<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<bool>::deserialize(deserializer)?.unwrap_or(true))
}

fn deserialize_null_default_max_concurrency<'de, D>(deserializer: D) -> Result<usize, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<usize>::deserialize(deserializer)?.unwrap_or(DEFAULT_EXECUTION_MAX_CONCURRENCY))
}

fn deserialize_null_default_max_retries_per_step<'de, D>(deserializer: D) -> Result<usize, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<usize>::deserialize(deserializer)?
        .unwrap_or(DEFAULT_EXECUTION_MAX_RETRIES_PER_STEP))
}

fn deserialize_null_default_max_fix_steps<'de, D>(deserializer: D) -> Result<usize, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(Option::<usize>::deserialize(deserializer)?.unwrap_or(DEFAULT_EXECUTION_MAX_FIX_STEPS))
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
    use crate::models::{AgentType, PromptAttachment};
    use crate::time_parse::parse_rfc3339_to_millis;

    #[test]
    fn workflow_serde_decodes_go_rfc3339_and_legacy_fields_while_emitting_epoch_ms() {
        let go_tpl_json = r#"{
            "id": "wft-legacy-1",
            "name": "Code & Review",
            "description": "Implement then review",
            "defaultProjectName": "agent-desk",
            "defaultAgent": "",
            "autoApprove": true,
            "steps": [
                {
                    "id": "step-1",
                    "title": "Implement",
                    "kind": "agent_prompt",
                    "prompt": "Build {{title}}",
                    "attachments": [
                        {
                            "id": "att-1",
                            "kind": "upload",
                            "name": "spec.md",
                            "relPath": "uploads/spec.md",
                            "mimeType": "text/markdown",
                            "sizeBytes": 128,
                            "isImage": false
                        }
                    ],
                    "sessionMode": "",
                    "subagentId": "sub-reviewer",
                    "agentType": "",
                    "hiddenContext": "Focus on auth"
                },
                {
                    "id": "step-2",
                    "title": "Approve plan",
                    "kind": "checkpoint",
                    "sessionMode": null,
                    "agentType": null
                },
                {
                    "id": "step-3",
                    "title": "Move to review",
                    "kind": "update_task_status",
                    "targetStatus": "review"
                }
            ],
            "createdAt": "2026-12-10T08:00:00Z",
            "updatedAt": "2026-12-10T09:00:00Z"
        }"#;

        let tpl: WorkflowTemplate = serde_json::from_str(go_tpl_json).unwrap();
        assert_eq!(tpl.id, "wft-legacy-1");
        assert_eq!(tpl.default_agent, None);
        assert!(tpl.auto_approve);
        assert_eq!(
            tpl.created_at_ms,
            parse_rfc3339_to_millis("2026-12-10T08:00:00Z").unwrap()
        );
        assert_eq!(
            tpl.updated_at_ms,
            parse_rfc3339_to_millis("2026-12-10T09:00:00Z").unwrap()
        );
        assert_eq!(tpl.steps.len(), 3);
        assert_eq!(tpl.steps[0].kind, WorkflowStepKind::AgentPrompt);
        assert_eq!(tpl.steps[0].agent_type, None);
        assert_eq!(tpl.steps[0].session_mode, None);
        assert_eq!(tpl.steps[0].subagent_id, "sub-reviewer");
        assert_eq!(tpl.steps[0].hidden_context, "Focus on auth");
        assert_eq!(
            tpl.steps[0].attachments,
            vec![PromptAttachment {
                id: "att-1".to_string(),
                kind: "upload".to_string(),
                name: "spec.md".to_string(),
                rel_path: "uploads/spec.md".to_string(),
                mime_type: "text/markdown".to_string(),
                size_bytes: 128,
                is_image: false,
            }]
        );
        assert_eq!(tpl.steps[1].kind, WorkflowStepKind::Checkpoint);
        assert_eq!(tpl.steps[2].kind, WorkflowStepKind::UpdateTaskStatus);
        assert_eq!(tpl.steps[2].target_status, "review");

        let tpl_val = serde_json::to_value(&tpl).unwrap();
        assert_eq!(tpl_val["createdAt"].as_i64(), Some(tpl.created_at_ms));
        assert_eq!(tpl_val["updatedAt"].as_i64(), Some(tpl.updated_at_ms));
        assert!(tpl_val.get("defaultAgent").is_none());
        assert!(tpl_val["steps"][0].get("agentType").is_none());
        assert_eq!(tpl_val["steps"][0]["kind"], "agent_prompt");
        assert_eq!(tpl_val["steps"][1]["kind"], "checkpoint");
        assert_eq!(tpl_val["steps"][2]["kind"], "update_task_status");

        let go_run_json = r#"{
            "id": "wfr-legacy-1",
            "templateId": "wft-legacy-1",
            "templateName": "Code & Review",
            "name": "Run 1",
            "nodeId": "mac-mini-local",
            "projectName": "agent-desk",
            "workspacePath": "/ws/agent-desk",
            "defaultAgent": "",
            "autoApprove": false,
            "status": "waiting_checkpoint",
            "currentStepIndex": 1,
            "currentSessionId": "sess-1",
            "sessionIds": ["sess-1"],
            "steps": [
                {
                    "id": "step-1",
                    "title": "Implement",
                    "kind": "agent_prompt",
                    "prompt": "Build",
                    "sessionMode": "continue",
                    "agentType": "",
                    "status": "completed",
                    "renderedPrompt": "Build task",
                    "sessionId": "sess-1",
                    "outputSummary": "Done",
                    "pendingRetryMode": "",
                    "attempts": 1,
                    "startedAt": "2026-12-10T08:00:01Z",
                    "finishedAt": "2026-12-10T08:01:00Z"
                }
            ],
            "createdAt": "2026-12-10T08:00:00Z",
            "updatedAt": "2026-12-10T08:05:00Z",
            "finishedAt": "0001-01-01T00:00:00Z"
        }"#;

        let run: WorkflowRun = serde_json::from_str(go_run_json).unwrap();
        assert_eq!(run.default_agent, AgentType::Antigravity);
        assert_eq!(run.status, WorkflowRunStatus::WaitingCheckpoint);
        assert!(run.status.is_active());
        assert_eq!(run.finished_at_ms, None);
        assert_eq!(run.steps[0].status, WorkflowStepStatus::Completed);
        assert_eq!(run.steps[0].pending_retry_mode, None);
        assert_eq!(run.steps[0].spec.agent_type, None);
        assert_eq!(
            run.steps[0].started_at_ms,
            Some(parse_rfc3339_to_millis("2026-12-10T08:00:01Z").unwrap())
        );
        assert_eq!(
            run.steps[0].finished_at_ms,
            Some(parse_rfc3339_to_millis("2026-12-10T08:01:00Z").unwrap())
        );

        let run_val = serde_json::to_value(&run).unwrap();
        assert_eq!(run_val["createdAt"].as_i64(), Some(run.created_at_ms));
        assert_eq!(run_val["updatedAt"].as_i64(), Some(run.updated_at_ms));
        assert!(run_val.get("finishedAt").is_none());
        assert_eq!(
            run_val["steps"][0]["startedAt"].as_i64(),
            run.steps[0].started_at_ms
        );
        assert_eq!(
            run_val["steps"][0]["finishedAt"].as_i64(),
            run.steps[0].finished_at_ms
        );

        assert!(WorkflowRunStatus::Running.is_active());
        assert!(WorkflowRunStatus::WaitingCheckpoint.is_active());
        assert!(WorkflowRunStatus::Paused.is_active());
        assert!(!WorkflowRunStatus::Completed.is_active());
        assert!(!WorkflowRunStatus::Failed.is_active());
        assert!(!WorkflowRunStatus::Cancelled.is_active());
    }

    #[test]
    fn validate_workflow_step_specs_allows_attachment_only_agent_prompt_and_rejects_bad_attachments()
     {
        let steps = vec![WorkflowStepSpec {
            id: String::new(),
            title: "Attach only".into(),
            kind: WorkflowStepKind::AgentPrompt,
            prompt: "   ".into(),
            attachments: vec![PromptAttachment {
                id: String::new(),
                kind: "workspace".into(),
                name: String::new(),
                rel_path: "docs/spec.md".into(),
                mime_type: String::new(),
                size_bytes: 0,
                is_image: false,
            }],
            ..Default::default()
        }];
        let normalized = validate_workflow_step_specs(&steps, false, false, false).unwrap();
        assert_eq!(normalized.len(), 1);
        assert_eq!(normalized[0].prompt, "   ");
        assert_eq!(normalized[0].attachments.len(), 1);
        assert_eq!(normalized[0].attachments[0].kind, "workspace");
        assert_eq!(normalized[0].attachments[0].rel_path, "docs/spec.md");

        let too_many = vec![WorkflowStepSpec {
            kind: WorkflowStepKind::AgentPrompt,
            prompt: "p".into(),
            attachments: (0..11)
                .map(|i| PromptAttachment {
                    kind: "workspace".into(),
                    rel_path: format!("f{i}.md"),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }];
        let err = validate_workflow_step_specs(&too_many, false, false, false).unwrap_err();
        assert_eq!(err.code(), Some("too_many_attachments"));

        let template_upload = vec![WorkflowStepSpec {
            kind: WorkflowStepKind::AgentPrompt,
            prompt: "p".into(),
            attachments: vec![PromptAttachment {
                id: "att-1".into(),
                kind: "upload".into(),
                ..Default::default()
            }],
            ..Default::default()
        }];
        let err = validate_workflow_step_specs(&template_upload, false, true, false).unwrap_err();
        assert_eq!(err.code(), Some("invalid_attachment"));

        let bad_owner = vec![WorkflowStepSpec {
            kind: WorkflowStepKind::Checkpoint,
            attachments: vec![PromptAttachment {
                kind: "workspace".into(),
                rel_path: "a.md".into(),
                ..Default::default()
            }],
            ..Default::default()
        }];
        let err = validate_workflow_step_specs(&bad_owner, false, false, false).unwrap_err();
        assert_eq!(err.code(), Some("invalid_step"));
    }

    #[test]
    fn validate_workflow_step_specs_enforces_template_existing_rejection_and_step_ids() {
        assert!(validate_workflow_step_specs(&[], true, true, true).is_ok());
        assert!(matches!(
            validate_workflow_step_specs(&[], false, true, true),
            Err(WorkflowError::InvalidInput { .. })
        ));

        let existing_step = WorkflowStepSpec {
            id: "s1".to_string(),
            title: "Use existing".to_string(),
            kind: WorkflowStepKind::AgentPrompt,
            prompt: "Continue work".to_string(),
            session_mode: Some(WorkflowSessionMode::Existing),
            target_session_id: "  sess-99  ".to_string(),
            agent_type: Some(AgentType::Codex),
            model: "o3".to_string(),
            ..Default::default()
        };

        // Templates must reject SessionMode::Existing.
        let tpl_err =
            validate_workflow_step_specs(std::slice::from_ref(&existing_step), false, true, true)
                .expect_err("template must reject existing mode");
        assert!(matches!(tpl_err, WorkflowError::InvalidInput { .. }));

        // Runs allow Existing when target_session_id is non-empty, clearing agent_type & model.
        let run_steps = validate_workflow_step_specs(&[existing_step], false, false, true)
            .expect("run allows existing");
        assert_eq!(run_steps.len(), 1);
        assert_eq!(run_steps[0].target_session_id, "sess-99");
        assert_eq!(run_steps[0].agent_type, None);
        assert!(run_steps[0].model.is_empty());

        // Existing without target_session_id fails.
        let missing_target = WorkflowStepSpec {
            kind: WorkflowStepKind::AgentPrompt,
            prompt: "Continue".to_string(),
            session_mode: Some(WorkflowSessionMode::Existing),
            target_session_id: "   ".to_string(),
            ..Default::default()
        };
        assert!(matches!(
            validate_workflow_step_specs(&[missing_target], false, false, true),
            Err(WorkflowError::InvalidInput { .. })
        ));

        // Empty or duplicate step IDs are replaced with unique `wfs-...` IDs.
        let dup_steps = vec![
            WorkflowStepSpec {
                id: String::new(),
                kind: WorkflowStepKind::AgentPrompt,
                prompt: "First".to_string(),
                ..Default::default()
            },
            WorkflowStepSpec {
                id: "dup-id".to_string(),
                kind: WorkflowStepKind::Checkpoint,
                ..Default::default()
            },
            WorkflowStepSpec {
                id: "dup-id".to_string(),
                kind: WorkflowStepKind::AgentPrompt,
                prompt: "Third".to_string(),
                ..Default::default()
            },
        ];
        let normalized = validate_workflow_step_specs(&dup_steps, false, false, true).unwrap();
        assert!(normalized[0].id.starts_with("wfs-"));
        assert_eq!(normalized[1].id, "dup-id");
        assert!(normalized[2].id.starts_with("wfs-"));
        assert_ne!(normalized[0].id, normalized[2].id);
        assert_eq!(
            normalized[0].session_mode,
            Some(WorkflowSessionMode::Continue)
        );

        // Non-Antigravity agents are accepted regardless of the legacy flag.
        let codex_step = WorkflowStepSpec {
            kind: WorkflowStepKind::AgentPrompt,
            prompt: "Run codex".to_string(),
            session_mode: Some(WorkflowSessionMode::New),
            agent_type: Some(AgentType::Codex),
            ..Default::default()
        };
        assert!(
            validate_workflow_step_specs(std::slice::from_ref(&codex_step), false, false, true)
                .is_ok()
        );
        assert!(validate_workflow_step_specs(&[codex_step], false, false, false).is_ok());

        // NUL bytes in secondary step fields are rejected.
        let bad_target = WorkflowStepSpec {
            kind: WorkflowStepKind::AgentPrompt,
            prompt: "Run".to_string(),
            session_mode: Some(WorkflowSessionMode::Existing),
            target_session_id: "sess\0bad".to_string(),
            ..Default::default()
        };
        let bad_model = WorkflowStepSpec {
            kind: WorkflowStepKind::AgentPrompt,
            prompt: "Run".to_string(),
            model: "sonnet\0bad".to_string(),
            ..Default::default()
        };
        let bad_ctx = WorkflowStepSpec {
            kind: WorkflowStepKind::AgentPrompt,
            prompt: "Run".to_string(),
            hidden_context: "ctx\0bad".to_string(),
            ..Default::default()
        };
        let bad_sub = WorkflowStepSpec {
            kind: WorkflowStepKind::AgentPrompt,
            prompt: "Run".to_string(),
            subagent_id: "sub\0bad".to_string(),
            ..Default::default()
        };
        let bad_status = WorkflowStepSpec {
            kind: WorkflowStepKind::UpdateTaskStatus,
            target_status: "done\0bad".to_string(),
            ..Default::default()
        };
        for bad in [bad_target, bad_model, bad_ctx, bad_sub, bad_status] {
            assert!(matches!(
                validate_workflow_step_specs(&[bad], false, false, true),
                Err(WorkflowError::InvalidInput {
                    code: "invalid_step",
                    ..
                })
            ));
        }
    }

    #[test]
    fn truncate_and_tail_chars_respect_utf8_char_boundaries() {
        let viet = "Xin chào ăâêôơưđ";
        assert_eq!(truncate_chars(viet, 0), "");
        assert_eq!(truncate_chars(viet, 8), "Xin chào");
        assert_eq!(truncate_chars(viet, 100), viet);

        assert_eq!(tail_chars(viet, 0), "");
        assert_eq!(tail_chars(viet, 7), "ăâêôơưđ");
        assert_eq!(tail_chars(viet, 100), viet);
    }

    #[test]
    fn workflow_feature_fields_and_failed_task_status_roundtrip() {
        assert_eq!(
            VALID_WORKFLOW_TASK_STATUSES,
            ["todo", "reopen", "doing", "review", "done", "failed"]
        );

        let step = WorkflowStepSpec {
            id: "s-task".to_string(),
            title: "Fail task".to_string(),
            kind: WorkflowStepKind::UpdateTaskStatus,
            target_status: "FAILED".to_string(),
            task_id: "  task-123  ".to_string(),
            ..Default::default()
        };
        let normalized = validate_workflow_step_specs(&[step], false, false, true).unwrap();
        assert_eq!(normalized[0].target_status, "failed");
        assert_eq!(normalized[0].task_id, "task-123");

        let nul_task = WorkflowStepSpec {
            kind: WorkflowStepKind::AgentPrompt,
            prompt: "Do work".to_string(),
            task_id: "task\0bad".to_string(),
            ..Default::default()
        };
        assert!(matches!(
            validate_workflow_step_specs(&[nul_task], false, false, true),
            Err(WorkflowError::InvalidInput {
                code: "invalid_step",
                ..
            })
        ));

        let run = WorkflowRun {
            id: "wfr-feat-1".to_string(),
            feature_id: "feat-42".to_string(),
            is_feature_planning: true,
            ..Default::default()
        };
        let val = serde_json::to_value(&run).unwrap();
        assert_eq!(val["featureId"], "feat-42");
        assert_eq!(val["isFeaturePlanning"], true);
        let decoded: WorkflowRun = serde_json::from_value(val).unwrap();
        assert_eq!(decoded.feature_id, "feat-42");
        assert!(decoded.is_feature_planning);
    }

    #[test]
    fn test_legacy_workflow_template_json_defaults_execution_policy_and_dag_fields() {
        let legacy_tpl_json = r#"{
            "id": "wft-legacy",
            "name": "Legacy Template",
            "steps": [
                {
                    "id": "s1",
                    "title": "Step 1",
                    "kind": "agent_prompt",
                    "prompt": "Do work"
                }
            ],
            "createdAt": 1700000000000,
            "updatedAt": 1700000000000
        }"#;

        let tpl: WorkflowTemplate = serde_json::from_str(legacy_tpl_json).unwrap();
        assert!(tpl.steps[0].depends_on.is_empty());
        assert!(tpl.steps[0].fallback_agents.is_empty());
        assert!(!tpl.steps[0].worktree_isolated);
        assert_eq!(tpl.steps[0].layout, None);
        assert!(!tpl.steps[0].injected_by_supervisor);
        assert_eq!(tpl.execution_policy.autonomy_level, AutonomyLevel::Bounded);
        assert_eq!(
            tpl.execution_policy.failure_policy,
            FailurePolicy::ContinueIndependent
        );
        assert_eq!(tpl.execution_policy.max_concurrency, 3);
        assert_eq!(tpl.execution_policy.max_retries_per_step, 2);
        assert_eq!(tpl.execution_policy.max_fix_steps, 2);
        assert!(tpl.execution_policy.allow_auto_resolve_minor_conflicts);
        assert!(tpl.execution_policy.enable_ai_review);

        // Null values for ExecutionPolicy fields must still use policy defaults.
        let null_policy_json = r#"{
            "autonomyLevel": null,
            "failurePolicy": null,
            "maxConcurrency": null,
            "maxRetriesPerStep": null,
            "maxFixSteps": null,
            "fallbackAgents": null,
            "allowAutoResolveMinorConflicts": null,
            "evaluateCommands": null,
            "enableAiReview": null
        }"#;
        let policy: ExecutionPolicy = serde_json::from_str(null_policy_json).unwrap();
        assert_eq!(policy, ExecutionPolicy::default());

        // Legacy WorkflowRun JSON defaults & round-trip of new DAG/Supervisor fields.
        let legacy_run_json = r#"{
            "id": "wfr-legacy",
            "name": "Legacy Run",
            "steps": [
                {
                    "id": "s1",
                    "kind": "agent_prompt",
                    "prompt": "Run",
                    "status": "pending"
                }
            ],
            "createdAt": 1700000000000,
            "updatedAt": 1700000000000
        }"#;
        let legacy_run: WorkflowRun = serde_json::from_str(legacy_run_json).unwrap();
        assert_eq!(legacy_run.execution_policy, ExecutionPolicy::default());
        assert!(legacy_run.base_branch.is_empty());
        assert!(legacy_run.feature_branch.is_empty());
        assert!(legacy_run.supervisor_events.is_empty());
        assert_eq!(legacy_run.fix_steps_used, 0);
        assert!(legacy_run.evaluation_report.is_empty());
        assert!(legacy_run.steps[0].worktree_path.is_empty());
        assert!(legacy_run.steps[0].worktree_branch.is_empty());
        assert!(!legacy_run.steps[0].merged_into_feature);

        let legacy_run_val = serde_json::to_value(&legacy_run).unwrap();
        assert!(legacy_run_val.get("executionPolicy").is_none());
        assert!(legacy_run_val.get("baseBranch").is_none());
        assert!(legacy_run_val.get("supervisorEvents").is_none());
        assert!(legacy_run_val.get("fixStepsUsed").is_none());

        let populated_run = WorkflowRun {
            id: "wfr-dag".to_string(),
            execution_policy: ExecutionPolicy {
                autonomy_level: AutonomyLevel::High,
                failure_policy: FailurePolicy::FailFast,
                max_concurrency: 4,
                max_retries_per_step: 3,
                max_fix_steps: 1,
                fallback_agents: vec![AgentType::Codex, AgentType::OpenCode],
                allow_auto_resolve_minor_conflicts: false,
                evaluate_commands: vec!["cargo test".to_string()],
                enable_ai_review: false,
            },
            base_branch: "main".to_string(),
            feature_branch: "feat/dag".to_string(),
            supervisor_events: vec![SupervisorEvent {
                id: "ev-1".to_string(),
                step_id: "s2".to_string(),
                kind: SupervisorEventKind::InjectFixStep,
                message: "Injected fix step".to_string(),
                created_at_ms: 1_700_000_001_000,
            }],
            fix_steps_used: 1,
            evaluation_report: "All checks passed".to_string(),
            steps: vec![WorkflowStepRun {
                spec: WorkflowStepSpec {
                    id: "s1".to_string(),
                    kind: WorkflowStepKind::AgentPrompt,
                    prompt: "Implement".to_string(),
                    depends_on: vec!["s0".to_string()],
                    fallback_agents: vec![AgentType::Codex],
                    worktree_isolated: true,
                    layout: Some(WorkflowNodeLayout { x: 120, y: 240 }),
                    injected_by_supervisor: true,
                    ..Default::default()
                },
                worktree_path: "/tmp/wt/s1".to_string(),
                worktree_branch: "ad/s1".to_string(),
                merged_into_feature: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        let encoded = serde_json::to_value(&populated_run).unwrap();
        assert_eq!(encoded["executionPolicy"]["autonomyLevel"], "high");
        assert_eq!(encoded["executionPolicy"]["failurePolicy"], "fail_fast");
        assert_eq!(encoded["supervisorEvents"][0]["kind"], "inject_fix_step");
        assert_eq!(encoded["steps"][0]["layout"]["x"], 120);
        assert_eq!(encoded["steps"][0]["layout"]["y"], 240);
        let roundtripped: WorkflowRun = serde_json::from_value(encoded).unwrap();
        assert_eq!(roundtripped, populated_run);
    }

    #[test]
    fn test_execution_policy_normalized_clamps_concurrency() {
        let zero = ExecutionPolicy {
            max_concurrency: 0,
            ..Default::default()
        };
        assert_eq!(zero.normalized().max_concurrency, 1);

        let too_high = ExecutionPolicy {
            max_concurrency: 99,
            ..Default::default()
        };
        assert_eq!(too_high.normalized().max_concurrency, 6);

        let in_range = ExecutionPolicy {
            max_concurrency: 4,
            ..Default::default()
        };
        assert_eq!(in_range.normalized().max_concurrency, 4);
    }

    #[test]
    fn test_evaluate_result_step_kind_wire_format() {
        assert_eq!(WorkflowStepKind::EvaluateResult.as_str(), "evaluate_result");
        let serialized = serde_json::to_string(&WorkflowStepKind::EvaluateResult).unwrap();
        assert_eq!(serialized, "\"evaluate_result\"");
        let deserialized: WorkflowStepKind = serde_json::from_str(&serialized).unwrap();
        assert_eq!(deserialized, WorkflowStepKind::EvaluateResult);
    }

    #[test]
    fn test_validate_workflow_step_specs_preserves_evaluate_result_model() {
        let specs = vec![WorkflowStepSpec {
            id: "eval".into(),
            title: "Evaluate".into(),
            kind: WorkflowStepKind::EvaluateResult,
            model: "  gpt-5-mini  ".into(),
            ..Default::default()
        }];
        let normalized = validate_workflow_step_specs(&specs, false, false, false).unwrap();
        assert_eq!(normalized[0].model, "gpt-5-mini");
    }

    #[test]
    fn test_run_script_step_kind_wire_format_and_validation() {
        assert_eq!(WorkflowStepKind::RunScript.as_str(), "run_script");
        let serialized = serde_json::to_string(&WorkflowStepKind::RunScript).unwrap();
        assert_eq!(serialized, "\"run_script\"");
        let deserialized: WorkflowStepKind = serde_json::from_str(&serialized).unwrap();
        assert_eq!(deserialized, WorkflowStepKind::RunScript);

        let legacy: WorkflowStepSpec =
            serde_json::from_str(r#"{"id":"s1","kind":"agent_prompt","prompt":"hi"}"#).unwrap();
        assert!(legacy.script_id.is_empty());
        assert!(legacy.script_command.is_empty());
        assert!(legacy.script_timeout_secs.is_none());

        let empty_script = vec![WorkflowStepSpec {
            id: "scr".into(),
            title: "Push".into(),
            kind: WorkflowStepKind::RunScript,
            ..Default::default()
        }];
        assert!(validate_workflow_step_specs(&empty_script, false, false, false).is_err());

        let valid_script = vec![WorkflowStepSpec {
            id: "scr".into(),
            title: "Push".into(),
            kind: WorkflowStepKind::RunScript,
            script_command: "  git status  ".into(),
            script_timeout_secs: Some(99_999),
            ..Default::default()
        }];
        let normalized = validate_workflow_step_specs(&valid_script, false, false, false).unwrap();
        assert_eq!(normalized[0].script_command, "git status");
        assert_eq!(normalized[0].script_timeout_secs, Some(3600));
    }
}
