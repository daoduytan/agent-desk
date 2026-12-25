pub mod controls;
pub mod dag;
pub mod engine;
pub mod models;
pub mod store;
pub mod supervisor;

use std::fmt;

pub use controls::*;
pub use dag::*;
pub use engine::*;
pub use models::*;
pub use store::*;
pub use supervisor::*;

use crate::models::CoreError;

/// Errors returned by workflow validation, storage overlay, controls, and execution engine.
#[derive(Debug)]
pub enum WorkflowError {
    NotFound { code: &'static str, message: String },
    InvalidInput { code: &'static str, message: String },
    Forbidden { code: &'static str, message: String },
    TooLarge { code: &'static str, message: String },
    Conflict { code: &'static str, message: String },
    InvalidTransition { code: &'static str, message: String },
    RunnerUnavailable(String),
    Storage(CoreError),
}

impl WorkflowError {
    /// Returns the machine-readable error code for API and UI consumers, if any.
    pub fn code(&self) -> Option<&'static str> {
        match self {
            Self::NotFound { code, .. }
            | Self::InvalidInput { code, .. }
            | Self::Forbidden { code, .. }
            | Self::TooLarge { code, .. }
            | Self::Conflict { code, .. }
            | Self::InvalidTransition { code, .. } => Some(code),
            Self::RunnerUnavailable(_) | Self::Storage(_) => None,
        }
    }
}

impl fmt::Display for WorkflowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound { message, .. }
            | Self::InvalidInput { message, .. }
            | Self::Forbidden { message, .. }
            | Self::TooLarge { message, .. }
            | Self::Conflict { message, .. }
            | Self::InvalidTransition { message, .. }
            | Self::RunnerUnavailable(message) => f.write_str(message),
            Self::Storage(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for WorkflowError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(err) => Some(err),
            Self::NotFound { .. }
            | Self::InvalidInput { .. }
            | Self::Forbidden { .. }
            | Self::TooLarge { .. }
            | Self::Conflict { .. }
            | Self::InvalidTransition { .. }
            | Self::RunnerUnavailable(_) => None,
        }
    }
}

impl From<CoreError> for WorkflowError {
    fn from(err: CoreError) -> Self {
        Self::Storage(err)
    }
}

/// Maps attachment-domain errors into workflow errors for workflow run/template flows.
pub fn map_attachment_error_to_workflow(err: crate::attachments::AttachmentError) -> WorkflowError {
    use crate::attachments::AttachmentError;
    match err {
        AttachmentError::NotFound { code, message } => WorkflowError::NotFound { code, message },
        AttachmentError::Invalid { code, message } => WorkflowError::InvalidInput { code, message },
        AttachmentError::Forbidden { code, message } => WorkflowError::Forbidden { code, message },
        AttachmentError::TooLarge { code, message } => WorkflowError::TooLarge { code, message },
        AttachmentError::Conflict { code, message } => WorkflowError::Conflict { code, message },
        AttachmentError::Storage(err) => WorkflowError::Storage(err),
    }
}
