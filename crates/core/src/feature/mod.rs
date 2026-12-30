pub mod compiler;
pub mod manager;
pub mod models;
pub mod planner;
pub mod store;

use std::fmt;

pub use compiler::{
    build_task_prompt, build_task_retry_prompt, compile_feature_run, compile_single_task_run,
    export_feature_as_template,
};
pub use manager::{
    CreateFeatureInput, CreateTaskInput, DirtyFileEntry, FeatureAggregateDiff,
    FeatureBrainstormLauncher, FeatureManager, UpdateFeatureInput, UpdateTaskInput,
};
pub use models::*;
pub use planner::{
    AgentAvailability, MAX_PLANNED_TASKS, PlannedFeatureDraft, PlannedTaskDraft,
    QUOTA_EXHAUSTED_THRESHOLD, allocate_agents_for_tasks, build_brainstorm_kickoff_prompt,
    build_planning_prompt, build_planning_prompt_from_spec,
    build_planning_prompt_from_spec_with_context, build_planning_prompt_with_context,
    build_spec_draft_prompt, extract_spec_markdown, parse_planned_tasks,
};
pub use store::*;

use crate::models::CoreError;
use crate::workflow::WorkflowError;

/// Errors returned by feature validation, storage, planning, and execution coordination.
#[derive(Debug)]
pub enum FeatureError {
    NotFound { code: &'static str, message: String },
    InvalidInput { code: &'static str, message: String },
    Conflict { code: &'static str, message: String },
    InvalidTransition { code: &'static str, message: String },
    Workflow(WorkflowError),
    Storage(CoreError),
}

impl FeatureError {
    /// Returns the machine-readable error code for API and UI consumers, if any.
    pub fn code(&self) -> Option<&'static str> {
        match self {
            Self::NotFound { code, .. }
            | Self::InvalidInput { code, .. }
            | Self::Conflict { code, .. }
            | Self::InvalidTransition { code, .. } => Some(code),
            Self::Workflow(err) => err.code(),
            Self::Storage(_) => None,
        }
    }
}

impl fmt::Display for FeatureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound { message, .. }
            | Self::InvalidInput { message, .. }
            | Self::Conflict { message, .. }
            | Self::InvalidTransition { message, .. } => f.write_str(message),
            Self::Workflow(err) => err.fmt(f),
            Self::Storage(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for FeatureError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Workflow(err) => Some(err),
            Self::Storage(err) => Some(err),
            Self::NotFound { .. }
            | Self::InvalidInput { .. }
            | Self::Conflict { .. }
            | Self::InvalidTransition { .. } => None,
        }
    }
}

impl From<WorkflowError> for FeatureError {
    fn from(err: WorkflowError) -> Self {
        Self::Workflow(err)
    }
}

impl From<CoreError> for FeatureError {
    fn from(err: CoreError) -> Self {
        Self::Storage(err)
    }
}
