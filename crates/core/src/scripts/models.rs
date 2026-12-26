use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::models::CoreError;

/// `kv_records` bucket holding inline [`ScriptDefinition`] payloads in `state.db`.
pub const SCRIPT_DEFINITIONS_BUCKET: &str = "script_definitions";

/// Default execution timeout for a script when unset or `0`.
pub const DEFAULT_SCRIPT_TIMEOUT_SECS: u64 = 60;

/// Minimum allowed script execution timeout in seconds.
pub const MIN_SCRIPT_TIMEOUT_SECS: u64 = 1;

/// Maximum allowed script execution timeout in seconds.
pub const MAX_SCRIPT_TIMEOUT_SECS: u64 = 3600;

/// Maximum bytes retained for each of `stdout` and `stderr` (tail-preserved).
pub const MAX_SCRIPT_OUTPUT_BYTES: usize = 32 * 1024;

static SCRIPT_ID_SEQ: AtomicU64 = AtomicU64::new(1);

/// Error returned by script validation, persistence, or resolution operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScriptError {
    InvalidInput(String),
    NotFound(String),
    Storage(String),
    Serialization(String),
}

impl fmt::Display for ScriptError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(msg) => write!(f, "invalid script: {msg}"),
            Self::NotFound(msg) => write!(f, "script not found: {msg}"),
            Self::Storage(msg) => write!(f, "script storage error: {msg}"),
            Self::Serialization(msg) => write!(f, "script serialization error: {msg}"),
        }
    }
}

impl std::error::Error for ScriptError {}

impl From<CoreError> for ScriptError {
    fn from(value: CoreError) -> Self {
        Self::Storage(value.to_string())
    }
}

impl From<serde_json::Error> for ScriptError {
    fn from(value: serde_json::Error) -> Self {
        Self::Serialization(value.to_string())
    }
}

/// Reusable inline shell script definition stored in `state.db`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ScriptDefinition {
    pub id: String,
    pub name: String,
    pub description: String,
    pub command: String,
    /// Empty string means global (available in all workspaces); non-empty scopes to one workspace.
    pub workspace_path: String,
    pub timeout_secs: u64,
    pub env: BTreeMap<String, String>,
    pub created_at: String,
    pub updated_at: String,
}

impl Default for ScriptDefinition {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            description: String::new(),
            command: String::new(),
            workspace_path: String::new(),
            timeout_secs: DEFAULT_SCRIPT_TIMEOUT_SECS,
            env: BTreeMap::new(),
            created_at: String::new(),
            updated_at: String::new(),
        }
    }
}

impl ScriptDefinition {
    /// Returns `true` when the script is global (not bound to a specific workspace).
    pub fn is_global(&self) -> bool {
        self.workspace_path.trim().is_empty()
    }

    /// Returns `true` when this script applies to `workspace_path` (either global or exact match).
    pub fn matches_workspace(&self, workspace_path: &str) -> bool {
        if self.is_global() {
            return true;
        }
        let target = normalize_workspace_path(workspace_path);
        !target.is_empty() && normalize_workspace_path(&self.workspace_path) == target
    }

    /// Validates and normalizes fields, clamping `timeout_secs` into `1..=3600` (defaulting `0` to `60`).
    pub fn normalize(&self) -> Result<Self, ScriptError> {
        let name = self.name.trim().to_string();
        if name.is_empty() {
            return Err(ScriptError::InvalidInput(
                "script name must not be empty".to_string(),
            ));
        }

        let command = self.command.trim().to_string();
        if command.is_empty() {
            return Err(ScriptError::InvalidInput(
                "script command must not be empty".to_string(),
            ));
        }

        let timeout_secs = normalize_timeout_secs(self.timeout_secs);
        let workspace_path = normalize_workspace_path(&self.workspace_path);
        let mut env = BTreeMap::new();
        for (k, v) in &self.env {
            let key = k.trim();
            if !key.is_empty() {
                env.insert(key.to_string(), v.clone());
            }
        }

        Ok(Self {
            id: self.id.trim().to_string(),
            name,
            description: self.description.trim().to_string(),
            command,
            workspace_path,
            timeout_secs,
            env,
            created_at: self.created_at.trim().to_string(),
            updated_at: self.updated_at.trim().to_string(),
        })
    }
}

/// Normalizes a requested timeout value into `MIN_SCRIPT_TIMEOUT_SECS..=MAX_SCRIPT_TIMEOUT_SECS`.
pub fn normalize_timeout_secs(raw: u64) -> u64 {
    if raw == 0 {
        DEFAULT_SCRIPT_TIMEOUT_SECS
    } else {
        raw.clamp(MIN_SCRIPT_TIMEOUT_SECS, MAX_SCRIPT_TIMEOUT_SECS)
    }
}

/// Generates a unique script identifier.
pub fn next_script_id() -> String {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map_or(0, |d| d.as_millis());
    let seq = SCRIPT_ID_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("scr_{ms}_{seq}")
}

/// Returns the current UTC timestamp formatted as RFC 3339 (`YYYY-MM-DDTHH:MM:SSZ`).
pub fn now_rfc3339() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map_or(0, |d| d.as_secs());
    format_unix_secs_rfc3339(secs)
}

fn format_unix_secs_rfc3339(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let sod = unix_secs % 86_400;
    let hour = sod / 3_600;
    let minute = (sod % 3_600) / 60;
    let second = sod % 60;

    // Howard Hinnant's civil_from_days algorithm (UTC).
    let z = days.saturating_add(719_468);
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

fn normalize_workspace_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let without_trailing = trimmed.trim_end_matches('/');
    if without_trailing.is_empty() {
        "/".to_string()
    } else {
        without_trailing.to_string()
    }
}

/// Terminal outcome status of a script execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScriptRunStatus {
    #[default]
    Succeeded,
    Failed,
    TimedOut,
    SpawnError,
}

impl ScriptRunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::TimedOut => "timed_out",
            Self::SpawnError => "spawn_error",
        }
    }
}

/// Parameters for executing a single shell script command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptRunRequest {
    pub script_id: Option<String>,
    pub command_override: Option<String>,
    pub cwd: PathBuf,
    pub timeout_secs: u64,
    pub extra_env: BTreeMap<String, String>,
}

impl Default for ScriptRunRequest {
    fn default() -> Self {
        Self {
            script_id: None,
            command_override: None,
            cwd: PathBuf::new(),
            timeout_secs: DEFAULT_SCRIPT_TIMEOUT_SECS,
            extra_env: BTreeMap::new(),
        }
    }
}

/// Result produced by running a script via `runner::run_script`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ScriptRunResult {
    pub script_id: String,
    pub command: String,
    pub cwd: String,
    pub status: ScriptRunStatus,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
    pub duration_ms: u64,
    pub started_at: String,
    pub finished_at: String,
}

impl ScriptRunResult {
    /// Returns `true` when the script exited with status `Succeeded`.
    pub fn is_success(&self) -> bool {
        self.status == ScriptRunStatus::Succeeded
    }

    /// Formats a concise prompt for handing a failed script run off to an agent chat session.
    pub fn format_agent_handoff_prompt(&self, script_name: &str) -> String {
        let name = if script_name.trim().is_empty() {
            "Script"
        } else {
            script_name.trim()
        };
        let exit_label = match self.exit_code {
            Some(code) => code.to_string(),
            None => "none".to_string(),
        };

        let mut out = format!(
            "Script `{name}` failed ({status}, exit code: {exit_label}) in `{cwd}`.\n\n\
             Command:\n```sh\n{cmd}\n```",
            status = self.status.as_str(),
            cwd = self.cwd,
            cmd = self.command,
        );

        if !self.stdout.trim().is_empty() {
            out.push_str("\n\nStdout:\n```\n");
            out.push_str(self.stdout.trim_end());
            out.push_str("\n```");
        }
        if !self.stderr.trim().is_empty() {
            out.push_str("\n\nStderr:\n```\n");
            out.push_str(self.stderr.trim_end());
            out.push_str("\n```");
        }
        if self.truncated {
            out.push_str("\n\n(Output was truncated to the trailing 32 KiB per stream.)");
        }
        out.push_str("\n\nPlease diagnose the failure and help fix it.");
        out
    }

    /// Formats a compact single-block summary suitable for workflow/automation run logs.
    pub fn format_summary(&self) -> String {
        let exit_label = match self.exit_code {
            Some(code) => format!("exit {code}"),
            None => self.status.as_str().to_string(),
        };
        let tag = if self.is_success() { "PASS" } else { "FAIL" };
        let mut sections = vec![format!(
            "[{tag}] `{}` ({exit_label}, {}ms)",
            self.command, self.duration_ms
        )];
        if !self.stdout.trim().is_empty() {
            sections.push(self.stdout.trim_end().to_string());
        }
        if !self.stderr.trim().is_empty() {
            sections.push(format!("stderr:\n{}", self.stderr.trim_end()));
        }
        sections.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_rejects_empty_name_or_command() {
        let empty_name = ScriptDefinition {
            name: "   ".to_string(),
            command: "git status".to_string(),
            ..Default::default()
        };
        assert!(matches!(
            empty_name.normalize(),
            Err(ScriptError::InvalidInput(_))
        ));

        let empty_cmd = ScriptDefinition {
            name: "Push".to_string(),
            command: "\n\t ".to_string(),
            ..Default::default()
        };
        assert!(matches!(
            empty_cmd.normalize(),
            Err(ScriptError::InvalidInput(_))
        ));
    }

    #[test]
    fn normalize_defaults_and_clamps_timeout_and_workspace() {
        let zero_timeout = ScriptDefinition {
            name: "  Check & Push  ".to_string(),
            command: "  git push  ".to_string(),
            workspace_path: "  /repo/app/  ".to_string(),
            timeout_secs: 0,
            ..Default::default()
        }
        .normalize()
        .unwrap();
        assert_eq!(zero_timeout.name, "Check & Push");
        assert_eq!(zero_timeout.command, "git push");
        assert_eq!(zero_timeout.workspace_path, "/repo/app");
        assert_eq!(zero_timeout.timeout_secs, DEFAULT_SCRIPT_TIMEOUT_SECS);

        let huge_timeout = ScriptDefinition {
            name: "Long".to_string(),
            command: "echo hi".to_string(),
            timeout_secs: 99_999,
            ..Default::default()
        }
        .normalize()
        .unwrap();
        assert_eq!(huge_timeout.timeout_secs, MAX_SCRIPT_TIMEOUT_SECS);
    }

    #[test]
    fn workspace_matching_handles_global_and_scoped_scripts() {
        let global = ScriptDefinition {
            name: "Global".to_string(),
            command: "echo ok".to_string(),
            workspace_path: String::new(),
            ..Default::default()
        };
        assert!(global.is_global());
        assert!(global.matches_workspace("/any/repo"));

        let scoped = ScriptDefinition {
            name: "Scoped".to_string(),
            command: "echo ok".to_string(),
            workspace_path: "/repo/a/".to_string(),
            ..Default::default()
        };
        assert!(!scoped.is_global());
        assert!(scoped.matches_workspace("/repo/a"));
        assert!(!scoped.matches_workspace("/repo/b"));
    }

    #[test]
    fn format_agent_handoff_prompt_includes_diagnostics() {
        let result = ScriptRunResult {
            script_id: "scr_1".to_string(),
            command: "git push".to_string(),
            cwd: "/repo/demo".to_string(),
            status: ScriptRunStatus::Failed,
            exit_code: Some(1),
            stdout: "To origin".to_string(),
            stderr: "error: failed to push some refs".to_string(),
            truncated: true,
            duration_ms: 420,
            started_at: "2026-12-26T00:00:00Z".to_string(),
            finished_at: "2026-12-26T00:00:00Z".to_string(),
        };
        let prompt = result.format_agent_handoff_prompt("Check & Push");
        assert!(prompt.contains("Check & Push"));
        assert!(prompt.contains("exit code: 1"));
        assert!(prompt.contains("/repo/demo"));
        assert!(prompt.contains("git push"));
        assert!(prompt.contains("To origin"));
        assert!(prompt.contains("error: failed to push some refs"));
        assert!(prompt.contains("truncated"));
    }

    #[test]
    fn format_unix_secs_rfc3339_epoch_and_known_date() {
        assert_eq!(format_unix_secs_rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(
            format_unix_secs_rfc3339(1_766_707_200),
            "2025-12-26T00:00:00Z"
        );
    }
}
