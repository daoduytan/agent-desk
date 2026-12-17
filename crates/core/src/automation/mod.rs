pub mod engine;
pub mod models;
pub mod schedule;
pub mod store;

pub use engine::*;
pub use models::*;
pub use schedule::*;
pub use store::*;

use std::fmt;

use crate::models::CoreError;

/// Errors returned by automation validation, storage overlay, and the execution engine.
#[derive(Debug)]
pub enum AutomationError {
    NotFound { code: &'static str, message: String },
    InvalidInput { code: &'static str, message: String },
    Conflict { code: &'static str, message: String },
    RunnerUnavailable(String),
    Storage(CoreError),
}

impl AutomationError {
    /// Returns the machine-readable error code for API and UI consumers, if any.
    pub fn code(&self) -> Option<&'static str> {
        match self {
            Self::NotFound { code, .. }
            | Self::InvalidInput { code, .. }
            | Self::Conflict { code, .. } => Some(code),
            Self::RunnerUnavailable(_) | Self::Storage(_) => None,
        }
    }
}

impl fmt::Display for AutomationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound { message, .. }
            | Self::InvalidInput { message, .. }
            | Self::Conflict { message, .. }
            | Self::RunnerUnavailable(message) => f.write_str(message),
            Self::Storage(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for AutomationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Storage(err) => Some(err),
            Self::NotFound { .. }
            | Self::InvalidInput { .. }
            | Self::Conflict { .. }
            | Self::RunnerUnavailable(_) => None,
        }
    }
}

impl From<CoreError> for AutomationError {
    fn from(err: CoreError) -> Self {
        Self::Storage(err)
    }
}
