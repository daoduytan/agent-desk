pub mod controls;
pub mod engine;
pub mod models;
pub mod store;

use std::fmt;

pub use controls::*;
pub use engine::*;
pub use models::*;
pub use store::*;

use crate::models::CoreError;

/// Errors returned by workflow validation, storage overlay, controls, and execution engine.
#[derive(Debug)]
pub enum WorkflowError {
    NotFound { code: &'static str, message: String },
    InvalidInput { code: &'static str, message: String },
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
