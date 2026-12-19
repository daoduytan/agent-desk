use std::collections::HashMap;
use std::fmt;
use std::time::Duration;

use crate::gitforge::models::redact_token;
use crate::models::CoreError;

/// Default timeout for lightweight list and metadata upstream API requests.
pub const LIST_TIMEOUT: Duration = Duration::from_secs(10);
/// Default timeout for detail, diff, merge, and cherry-pick upstream API requests.
pub const ACTION_TIMEOUT: Duration = Duration::from_secs(15);
/// Maximum upstream response payload size accepted by providers (32 MiB).
pub const MAX_RESPONSE_BODY_BYTES: usize = 32 * 1024 * 1024;
/// Maximum upstream error payload bytes retained for diagnostics (64 KiB).
pub const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

/// Structured error classification for GitForge operations so HTTP/UI layers map status codes cleanly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitForgeError {
    Unauthorized(String),
    Forbidden(String),
    NotFound(String),
    Conflict(String),
    RateLimited {
        retry_after_secs: u64,
        message: String,
    },
    NotSupported(String),
    InvalidInput(String),
    Upstream(String),
    Storage(String),
}

impl GitForgeError {
    /// Returns a copy with any occurrence of `secret` replaced by `[REDACTED]`.
    pub fn scrub_secret(self, secret: &str) -> Self {
        if secret.is_empty() {
            return self;
        }
        match self {
            Self::Unauthorized(m) => Self::Unauthorized(redact_token(&m, secret)),
            Self::Forbidden(m) => Self::Forbidden(redact_token(&m, secret)),
            Self::NotFound(m) => Self::NotFound(redact_token(&m, secret)),
            Self::Conflict(m) => Self::Conflict(redact_token(&m, secret)),
            Self::RateLimited {
                retry_after_secs,
                message,
            } => Self::RateLimited {
                retry_after_secs,
                message: redact_token(&message, secret),
            },
            Self::NotSupported(m) => Self::NotSupported(redact_token(&m, secret)),
            Self::InvalidInput(m) => Self::InvalidInput(redact_token(&m, secret)),
            Self::Upstream(m) => Self::Upstream(redact_token(&m, secret)),
            Self::Storage(m) => Self::Storage(redact_token(&m, secret)),
        }
    }

    /// Returns `true` when this error indicates authentication failure (401).
    pub fn is_unauthorized(&self) -> bool {
        matches!(self, Self::Unauthorized(_))
    }

    /// Returns retry-after seconds if this error is a rate-limit response.
    pub fn rate_limit_retry_after_secs(&self) -> Option<u64> {
        match self {
            Self::RateLimited {
                retry_after_secs, ..
            } => Some(*retry_after_secs),
            _ => None,
        }
    }
}

impl fmt::Display for GitForgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unauthorized(msg)
            | Self::Forbidden(msg)
            | Self::NotFound(msg)
            | Self::Conflict(msg)
            | Self::NotSupported(msg)
            | Self::InvalidInput(msg)
            | Self::Upstream(msg)
            | Self::Storage(msg) => write!(f, "{msg}"),
            Self::RateLimited {
                retry_after_secs,
                message,
            } => {
                if message.is_empty() {
                    if *retry_after_secs > 0 {
                        write!(f, "rate limited (retry after {retry_after_secs}s)")
                    } else {
                        write!(f, "rate limited")
                    }
                } else if *retry_after_secs > 0 {
                    write!(f, "{message} (retry after {retry_after_secs}s)")
                } else {
                    write!(f, "{message}")
                }
            }
        }
    }
}

impl std::error::Error for GitForgeError {}

impl From<CoreError> for GitForgeError {
    fn from(err: CoreError) -> Self {
        Self::Storage(err.to_string())
    }
}

/// Outbound HTTP request passed from `crates/core` GitForge providers to the host transport.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitForgeHttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub timeout: Duration,
}

/// Inbound HTTP response returned by [`GitForgeHttpTransport::send`].
#[derive(Debug, Clone, Default)]
pub struct GitForgeHttpResponse {
    pub status: u16,
    /// Lowercase header names mapped to their values.
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

impl GitForgeHttpResponse {
    /// Looks up a response header case-insensitively.
    pub fn header(&self, name: &str) -> Option<&str> {
        let lower = name.to_ascii_lowercase();
        self.headers
            .get(&lower)
            .or_else(|| {
                self.headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(name))
                    .map(|(_, v)| v)
            })
            .map(String::as_str)
    }
}

/// Pure transport abstraction keeping `crates/core` decoupled from `reqwest`/`tokio`/`hyper`.
pub trait GitForgeHttpTransport: Send + Sync {
    fn send(&self, request: GitForgeHttpRequest) -> Result<GitForgeHttpResponse, GitForgeError>;
}

/// Fallback no-op transport used when HTTP access is disabled in tests or offline contexts.
#[derive(Debug, Default)]
pub struct UnavailableGitForgeTransport;

impl GitForgeHttpTransport for UnavailableGitForgeTransport {
    fn send(&self, _request: GitForgeHttpRequest) -> Result<GitForgeHttpResponse, GitForgeError> {
        Err(GitForgeError::Upstream(
            "gitforge HTTP transport is unavailable".to_string(),
        ))
    }
}
