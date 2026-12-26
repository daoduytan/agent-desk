use std::fmt;

use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize, Serializer};

use crate::time_parse::{epoch_float_to_millis, epoch_int_to_millis, parse_flexible_timestamp_ms};

/// Errors returned by read-only storage, transcript loaders, and ACP transport in `agent-desk-core`.
#[derive(Debug)]
pub enum CoreError {
    Io(std::io::Error),
    Sqlite(String),
    Acp(String),
    Git(String),
    Parse(String),
    Ls(String),
}

impl fmt::Display for CoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "I/O error: {err}"),
            Self::Sqlite(msg) => write!(f, "SQLite error: {msg}"),
            Self::Acp(msg) => write!(f, "{msg}"),
            Self::Git(msg) => write!(f, "Git error: {msg}"),
            Self::Parse(msg) => write!(f, "Parse error: {msg}"),
            Self::Ls(msg) => write!(f, "Language Server error: {msg}"),
        }
    }
}

impl std::error::Error for CoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            Self::Sqlite(_) | Self::Acp(_) | Self::Git(_) | Self::Parse(_) | Self::Ls(_) => None,
        }
    }
}

impl From<std::io::Error> for CoreError {
    fn from(err: std::io::Error) -> Self {
        Self::Io(err)
    }
}

/// Supported coding agent backends, preserving unknown future identifiers via `Other`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub enum AgentType {
    #[default]
    Antigravity,
    OpenCode,
    Codex,
    Cline,
    Cursor,
    Devin,
    Other(String),
}

impl AgentType {
    /// Returns the wire-format identifier used in `hub.db` and protocol JSON.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Antigravity => "antigravity",
            Self::OpenCode => "opencode",
            Self::Codex => "codex",
            Self::Cline => "cline",
            Self::Cursor => "cursor",
            Self::Devin => "devin",
            Self::Other(raw) => raw.as_str(),
        }
    }

    /// Returns the user-facing display label (`Cursor` renders as `"Grok Build"`).
    pub fn display_name(&self) -> &str {
        match self {
            Self::Antigravity => "Antigravity",
            Self::OpenCode => "OpenCode",
            Self::Codex => "Codex",
            Self::Cline => "Cline",
            Self::Cursor => "Grok Build",
            Self::Devin => "Devin",
            Self::Other(raw) => raw.as_str(),
        }
    }
    /// Parses a trimmed non-empty agent identifier, returning `None` when blank.
    pub fn from_non_empty_str(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        Some(match trimmed.to_ascii_lowercase().as_str() {
            "antigravity" => Self::Antigravity,
            "opencode" => Self::OpenCode,
            "codex" => Self::Codex,
            "cline" => Self::Cline,
            "cursor" => Self::Cursor,
            "devin" => Self::Devin,
            _ => Self::Other(trimmed.to_string()),
        })
    }
}

impl Serialize for AgentType {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for AgentType {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let Some(raw) = Option::<String>::deserialize(deserializer)? else {
            return Ok(Self::Antigravity);
        };
        Ok(Self::from_non_empty_str(&raw).unwrap_or(Self::Antigravity))
    }
}

/// Live execution status of a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Running,
    WaitingPermission,
    #[default]
    Idle,
    Error,
}

impl SessionStatus {
    /// Returns the wire-format status string.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::WaitingPermission => "waiting_permission",
            Self::Idle => "idle",
            Self::Error => "error",
        }
    }
}

impl<'de> Deserialize<'de> for SessionStatus {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserialize_enum_or_default(deserializer, |s| match s {
            "running" => Self::Running,
            "waiting_permission" => Self::WaitingPermission,
            "idle" => Self::Idle,
            "error" => Self::Error,
            _ => Self::Idle,
        })
    }
}

/// User-assigned workflow lifecycle state for a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionLifecycleState {
    #[default]
    Active,
    OnHold,
    Complete,
    Dropped,
}

impl SessionLifecycleState {
    /// Returns the wire-format lifecycle state string.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::OnHold => "on_hold",
            Self::Complete => "complete",
            Self::Dropped => "dropped",
        }
    }
}

impl<'de> Deserialize<'de> for SessionLifecycleState {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserialize_enum_or_default(deserializer, |s| match s {
            "active" => Self::Active,
            "on_hold" => Self::OnHold,
            "complete" => Self::Complete,
            "dropped" => Self::Dropped,
            _ => Self::Active,
        })
    }
}

/// Canonical `Project::source` constants shared across `core`, `server`, `web`, and `app`.
pub const PROJECT_SOURCE_LOCAL_IMPORT: &str = "local_import";
pub const PROJECT_SOURCE_LOCAL_NEW: &str = "local_new";
pub const PROJECT_SOURCE_GITHUB: &str = "github";
pub const PROJECT_SOURCE_GITLAB: &str = "gitlab";
pub const PROJECT_SOURCE_GIT_CLONE: &str = "git_clone";
pub const PROJECT_SOURCE_INFERRED: &str = "inferred";

/// Workspace project entry stored in `hub.db`/`state.db` or derived from active sessions.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Project {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub id: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub name: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub path: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub node_id: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub source: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub git_account_id: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub remote_full_name: String,
    #[serde(
        rename = "createdAt",
        alias = "createdAtMs",
        alias = "created_at_ms",
        deserialize_with = "deserialize_timestamp_ms"
    )]
    pub created_at_ms: i64,
}

/// Directory entry returned by the `$HOME`-jailed folder browser.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DirEntry {
    pub name: String,
    pub path: String,
    pub is_git_repo: bool,
    pub imported: bool,
}

/// Directory listing returned by `ProjectFsService::list_dirs`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DirListing {
    pub path: String,
    pub parent: String,
    pub entries: Vec<DirEntry>,
}

/// Lifecycle state of an asynchronous `git clone` job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectCloneStatus {
    #[default]
    Cloning,
    Done,
    Failed,
}

/// Live status record for an asynchronous Git repository clone job.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProjectCloneJob {
    pub id: String,
    pub provider: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub git_account_id: String,
    pub remote_url: String,
    pub remote_full_name: String,
    pub target_path: String,
    pub status: ProjectCloneStatus,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<Project>,
    #[serde(
        rename = "startedAt",
        alias = "startedAtMs",
        deserialize_with = "deserialize_timestamp_ms"
    )]
    pub started_at_ms: i64,
    #[serde(
        rename = "finishedAt",
        alias = "finishedAtMs",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub finished_at_ms: Option<i64>,
}

/// Metadata describing one detected local GUI editor.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EditorInfo {
    pub id: String,
    pub name: String,
    pub supports_line_jump: bool,
}

/// Snapshot of locally detected editors and the configured default editor ID.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EditorsSnapshot {
    pub local_supported: bool,
    pub default_editor: String,
    pub editors: Vec<EditorInfo>,
}

/// Color-coded session label definition.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionLabel {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub id: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub name: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub color: String,
}

/// Named session group scoped to a project.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionGroup {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub id: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub project_id: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub name: String,
}

/// File or image attachment bound to a chat message.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PromptAttachment {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub id: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub kind: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub name: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub rel_path: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub mime_type: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub size_bytes: i64,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub is_image: bool,
}

/// Provenance metadata recorded for a session branched from an earlier conversation step.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionBranchOrigin {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub source_session_id: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub source_session_title: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub source_step_index: i64,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub snapshot_count: usize,
    #[serde(
        rename = "createdAt",
        alias = "createdAtMs",
        alias = "created_at_ms",
        deserialize_with = "deserialize_timestamp_ms"
    )]
    pub created_at_ms: i64,
}

/// Compact reference to a subagent spawned at a specific chat message step.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SpawnedSubagentRef {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub id: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub name: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub role: String,
}

/// Runtime subagent metadata rolled up onto a root Antigravity [`Session`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SubagentInfo {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub id: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub parent_id: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub name: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub role: String,
    pub status: SessionStatus,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub summary: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub activity: String,
    #[serde(
        default,
        skip_serializing_if = "is_zero_usize",
        deserialize_with = "deserialize_null_default"
    )]
    pub nesting_depth: usize,
    #[serde(
        default,
        skip_serializing_if = "is_false",
        deserialize_with = "deserialize_null_default"
    )]
    pub has_pending_permission: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_step_index: Option<i64>,
    #[serde(
        default,
        skip_serializing_if = "is_zero_usize",
        deserialize_with = "deserialize_null_default"
    )]
    pub spawn_order: usize,
    #[serde(
        rename = "updatedAt",
        alias = "updatedAtMs",
        alias = "updated_at_ms",
        deserialize_with = "deserialize_timestamp_ms"
    )]
    pub updated_at_ms: i64,
}

/// Git worktree metadata attached to an isolated regular session.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SessionWorktreeInfo {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub repo_root: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub worktree_path: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub worktree_branch: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub base_branch: String,
}

/// Unified coding agent session after merging `hub.db` overlays and Antigravity summaries.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Session {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub id: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub node_id: String,
    pub agent_type: AgentType,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub workspace_path: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub project_name: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub title: String,
    pub status: SessionStatus,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub summary: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub activity: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub parent_session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_origin: Option<SessionBranchOrigin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<SessionWorktreeInfo>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub subagents: Vec<SubagentInfo>,
    #[serde(
        default,
        skip_serializing_if = "is_false",
        deserialize_with = "deserialize_null_default"
    )]
    pub waiting_subagents: bool,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub label_ids: Vec<String>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub group_id: String,
    #[serde(
        rename = "pinnedAt",
        alias = "pinnedAtMs",
        alias = "pinned_at_ms",
        deserialize_with = "deserialize_opt_timestamp_ms"
    )]
    pub pinned_at_ms: Option<i64>,
    #[serde(default)]
    pub lifecycle_state: Option<SessionLifecycleState>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub model: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub is_multi_agent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_usage: Option<crate::context_usage::SessionContextUsage>,
    #[serde(
        rename = "lastCompletedAt",
        alias = "lastCompletedAtMs",
        alias = "last_completed_at_ms",
        deserialize_with = "deserialize_opt_timestamp_ms"
    )]
    pub last_completed_at_ms: Option<i64>,
    #[serde(
        rename = "updatedAt",
        alias = "updatedAtMs",
        alias = "updated_at_ms",
        deserialize_with = "deserialize_timestamp_ms"
    )]
    pub updated_at_ms: i64,
}

impl Session {
    /// Returns `true` if any attached runtime subagent is currently running or awaiting permission.
    pub fn has_active_subagent(&self) -> bool {
        self.subagents.iter().any(|sub| {
            matches!(
                sub.status,
                SessionStatus::Running | SessionStatus::WaitingPermission
            ) || sub.has_pending_permission
        })
    }

    /// Returns `true` if this session or any attached subagent is currently active.
    pub fn is_status_or_subagent_active(&self) -> bool {
        matches!(
            self.status,
            SessionStatus::Running | SessionStatus::WaitingPermission
        ) || self.has_active_subagent()
    }
}

/// Normalized chat message from `hub.db` or Antigravity `transcript.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ChatMessage {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub id: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub session_id: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub step_index: i64,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub role: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub content: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub attachments: Vec<PromptAttachment>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub thinking: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub tool_name: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub tool_args: String,
    pub agent_type: Option<AgentType>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub model: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub backend_session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_step_index: Option<i64>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub is_branch_context: bool,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub spawned_subagents: Vec<SpawnedSubagentRef>,
    #[serde(
        rename = "createdAt",
        alias = "createdAtMs",
        alias = "created_at_ms",
        deserialize_with = "deserialize_timestamp_ms"
    )]
    pub created_at_ms: i64,
}

/// Read-only snapshot loaded for the desktop workspace view.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkspaceSnapshot {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub projects: Vec<Project>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub labels: Vec<SessionLabel>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub groups: Vec<SessionGroup>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub sessions: Vec<Session>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub warnings: Vec<String>,
}

fn is_zero_usize(value: &usize) -> bool {
    *value == 0
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn deserialize_enum_or_default<'de, D, T>(
    deserializer: D,
    map_str: fn(&str) -> T,
) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default,
{
    let Some(raw) = Option::<String>::deserialize(deserializer)? else {
        return Ok(T::default());
    };
    Ok(map_str(&raw.trim().to_ascii_lowercase()))
}

pub(crate) fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

pub(crate) fn deserialize_opt_agent_type<'de, D>(
    deserializer: D,
) -> Result<Option<AgentType>, D::Error>
where
    D: Deserializer<'de>,
{
    let Some(raw) = Option::<String>::deserialize(deserializer)? else {
        return Ok(None);
    };
    Ok(AgentType::from_non_empty_str(&raw))
}

struct OptTimestampVisitor;

impl<'de> de::Visitor<'de> for OptTimestampVisitor {
    type Value = Option<i64>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("an RFC3339 timestamp string, epoch number, or null")
    }

    fn visit_none<E>(self) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_some<D>(self, deserializer: D) -> Result<Self::Value, D::Error>
    where
        D: Deserializer<'de>,
    {
        deserializer.deserialize_any(self)
    }

    fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
        Ok(parse_flexible_timestamp_ms(v))
    }

    fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
        Ok(epoch_int_to_millis(v))
    }

    fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
        Ok(i64::try_from(v).ok().and_then(epoch_int_to_millis))
    }

    fn visit_f64<E>(self, v: f64) -> Result<Self::Value, E> {
        Ok(epoch_float_to_millis(v))
    }
}

pub(crate) fn deserialize_opt_timestamp_ms<'de, D>(deserializer: D) -> Result<Option<i64>, D::Error>
where
    D: Deserializer<'de>,
{
    deserializer.deserialize_any(OptTimestampVisitor)
}

pub(crate) fn deserialize_timestamp_ms<'de, D>(deserializer: D) -> Result<i64, D::Error>
where
    D: Deserializer<'de>,
{
    Ok(deserialize_opt_timestamp_ms(deserializer)?.unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::error::Error;

    #[test]
    fn agent_type_parses_all_six_and_unknown_strings() {
        let cases = [
            ("\"antigravity\"", AgentType::Antigravity, "Antigravity"),
            ("\"opencode\"", AgentType::OpenCode, "OpenCode"),
            ("\"codex\"", AgentType::Codex, "Codex"),
            ("\"cline\"", AgentType::Cline, "Cline"),
            ("\"cursor\"", AgentType::Cursor, "Grok Build"),
            ("\"devin\"", AgentType::Devin, "Devin"),
            (
                "\"future-bot\"",
                AgentType::Other("future-bot".into()),
                "future-bot",
            ),
        ];
        for (raw, expected, label) in cases {
            let parsed: AgentType = serde_json::from_str(raw).unwrap();
            assert_eq!(parsed, expected);
            assert_eq!(parsed.display_name(), label);
        }
    }

    #[test]
    fn agent_type_handles_empty_null_and_serializes_wire_strings() {
        let empty: AgentType = serde_json::from_str("\"\"").unwrap();
        assert_eq!(empty, AgentType::Antigravity);

        let null_val: AgentType = serde_json::from_str("null").unwrap();
        assert_eq!(null_val, AgentType::Antigravity);

        assert_eq!(AgentType::Cursor.as_str(), "cursor");
        assert_eq!(
            serde_json::to_string(&AgentType::Cursor).unwrap(),
            "\"cursor\""
        );
        assert_eq!(
            serde_json::to_string(&AgentType::Other("future-bot".into())).unwrap(),
            "\"future-bot\""
        );
    }

    #[test]
    fn status_and_lifecycle_deserialize_known_and_fallback_defaults() {
        assert_eq!(
            serde_json::from_str::<SessionStatus>("\"running\"").unwrap(),
            SessionStatus::Running
        );
        assert_eq!(
            serde_json::from_str::<SessionStatus>("\"waiting_permission\"").unwrap(),
            SessionStatus::WaitingPermission
        );
        assert_eq!(
            serde_json::from_str::<SessionStatus>("\"error\"").unwrap(),
            SessionStatus::Error
        );
        assert_eq!(
            serde_json::from_str::<SessionStatus>("\"mystery\"").unwrap(),
            SessionStatus::Idle
        );
        assert_eq!(
            serde_json::from_str::<SessionStatus>("\"\"").unwrap(),
            SessionStatus::Idle
        );
        assert_eq!(
            serde_json::from_str::<SessionStatus>("null").unwrap(),
            SessionStatus::Idle
        );

        assert_eq!(
            serde_json::from_str::<SessionLifecycleState>("\"on_hold\"").unwrap(),
            SessionLifecycleState::OnHold
        );
        assert_eq!(
            serde_json::from_str::<SessionLifecycleState>("\"complete\"").unwrap(),
            SessionLifecycleState::Complete
        );
        assert_eq!(
            serde_json::from_str::<SessionLifecycleState>("\"dropped\"").unwrap(),
            SessionLifecycleState::Dropped
        );
        assert_eq!(
            serde_json::from_str::<SessionLifecycleState>("\"unknown\"").unwrap(),
            SessionLifecycleState::Active
        );
        assert_eq!(
            serde_json::from_str::<SessionLifecycleState>("null").unwrap(),
            SessionLifecycleState::Active
        );
    }

    #[test]
    fn session_and_message_tolerate_missing_and_extra_json_fields() {
        let raw_sess = r#"{"id":"s1","agentType":"cursor","title":"Hello","unknownField":123}"#;
        let sess: Session = serde_json::from_str(raw_sess).unwrap();
        assert_eq!(sess.id, "s1");
        assert_eq!(sess.agent_type, AgentType::Cursor);
        assert_eq!(sess.status, SessionStatus::Idle);
        assert_eq!(sess.lifecycle_state, None);
        assert!(!sess.is_multi_agent);

        let null_lc: Session =
            serde_json::from_str(r#"{"id":"s-lc-null","lifecycleState":null}"#).unwrap();
        assert_eq!(null_lc.lifecycle_state, None);

        let active_lc: Session =
            serde_json::from_str(r#"{"id":"s-lc-active","lifecycleState":"active"}"#).unwrap();
        assert_eq!(
            active_lc.lifecycle_state,
            Some(SessionLifecycleState::Active)
        );

        let multi_sess: Session =
            serde_json::from_str(r#"{"id":"s-m","isMultiAgent":true}"#).unwrap();
        assert!(multi_sess.is_multi_agent);

        let null_multi: Session =
            serde_json::from_str(r#"{"id":"s-n","isMultiAgent":null}"#).unwrap();
        assert!(!null_multi.is_multi_agent);

        let raw_msg = r#"{
            "id":"m1","sessionId":"s1","stepIndex":3,"role":"user","content":"hi",
            "attachments":[{"id":"a1","kind":"upload","name":"spec.png","isImage":true}],
            "isBranchContext":true,"createdAt":"2026-12-09T11:30:00Z"
        }"#;
        let msg: ChatMessage = serde_json::from_str(raw_msg).unwrap();
        assert_eq!(msg.attachments.len(), 1);
        assert_eq!(msg.attachments[0].name, "spec.png");
        assert!(msg.is_branch_context);
        assert_eq!(msg.created_at_ms, 1_796_815_800_000);
    }

    #[test]
    fn domain_structs_parse_flexible_timestamps_and_null_fields() {
        let raw_proj = r#"{
            "id":"p1","name":"agent-desk","path":"/tmp/p1","nodeId":"n1",
            "source":"local_import","createdAt":1796815800
        }"#;
        let proj: Project = serde_json::from_str(raw_proj).unwrap();
        assert_eq!(proj.created_at_ms, 1_796_815_800_000);

        let raw_sess = r#"{
            "id":"s2","labelIds":null,"pinnedAt":"2026-12-09T11:30:00Z",
            "lastCompletedAt":"0001-01-01T00:00:00Z","updatedAt":1796815800123
        }"#;
        let sess: Session = serde_json::from_str(raw_sess).unwrap();
        assert!(sess.label_ids.is_empty());
        assert_eq!(sess.pinned_at_ms, Some(1_796_815_800_000));
        assert_eq!(sess.last_completed_at_ms, None);
        assert_eq!(sess.updated_at_ms, 1_796_815_800_123);

        let label: SessionLabel =
            serde_json::from_str(r#"{"id":"l1","name":"Bug","color":"red"}"#).unwrap();
        assert_eq!(label.color, "red");

        let group: SessionGroup =
            serde_json::from_str(r#"{"id":"g1","projectId":"p1","name":"Sprint"}"#).unwrap();
        assert_eq!(group.project_id, "p1");

        let snapshot = WorkspaceSnapshot::default();
        assert!(snapshot.sessions.is_empty());
        assert!(snapshot.warnings.is_empty());
    }

    #[test]
    fn core_error_formats_display_and_exposes_io_source() {
        let io_err = CoreError::Io(std::io::Error::new(std::io::ErrorKind::NotFound, "missing"));
        assert!(io_err.to_string().contains("missing"));
        assert!(io_err.source().is_some());

        let sql_err = CoreError::Sqlite("database locked".to_string());
        assert!(sql_err.to_string().contains("database locked"));
        assert!(sql_err.source().is_none());

        let acp_err = CoreError::Acp("acp handshake failed".to_string());
        assert_eq!(acp_err.to_string(), "acp handshake failed");
        assert!(acp_err.source().is_none());

        let git_err = CoreError::Git("rev-parse failed".to_string());
        assert!(git_err.to_string().contains("rev-parse failed"));
        assert!(git_err.source().is_none());

        let parse_err = CoreError::Parse("invalid hooks.json".to_string());
        assert!(parse_err.to_string().contains("invalid hooks.json"));
        assert!(parse_err.source().is_none());
    }

    #[test]
    fn session_branch_origin_serde_roundtrips_and_omits_none() {
        let without_origin = Session {
            id: "s-plain".to_string(),
            ..Session::default()
        };
        let plain_json = serde_json::to_value(&without_origin).unwrap();
        assert!(
            plain_json.get("branchOrigin").is_none(),
            "Session.branch_origin == None must omit branchOrigin key: {plain_json}"
        );

        let origin = SessionBranchOrigin {
            source_session_id: "src-1".to_string(),
            source_session_title: "Root Session".to_string(),
            source_step_index: 5,
            snapshot_count: 3,
            created_at_ms: 1_796_815_800_000,
        };
        let with_origin = Session {
            id: "s-branch".to_string(),
            branch_origin: Some(origin.clone()),
            ..Session::default()
        };
        let json_val = serde_json::to_value(&with_origin).unwrap();
        let origin_obj = json_val
            .get("branchOrigin")
            .and_then(|v| v.as_object())
            .expect("branchOrigin object present");
        assert_eq!(
            origin_obj.get("sourceSessionId").and_then(|v| v.as_str()),
            Some("src-1")
        );
        assert_eq!(
            origin_obj
                .get("sourceSessionTitle")
                .and_then(|v| v.as_str()),
            Some("Root Session")
        );
        assert_eq!(
            origin_obj.get("sourceStepIndex").and_then(|v| v.as_i64()),
            Some(5)
        );
        assert_eq!(
            origin_obj.get("snapshotCount").and_then(|v| v.as_u64()),
            Some(3)
        );
        assert_eq!(
            origin_obj.get("createdAt").and_then(|v| v.as_i64()),
            Some(1_796_815_800_000)
        );

        let roundtripped: Session = serde_json::from_value(json_val).unwrap();
        assert_eq!(roundtripped.branch_origin, Some(origin.clone()));

        let from_rfc3339: SessionBranchOrigin = serde_json::from_str(
            r#"{
                "sourceSessionId":"src-1",
                "sourceSessionTitle":"Root Session",
                "sourceStepIndex":5,
                "snapshotCount":3,
                "createdAt":"2026-12-09T11:30:00Z"
            }"#,
        )
        .unwrap();
        assert_eq!(from_rfc3339, origin);
    }

    #[test]
    fn chat_message_backend_and_source_step_serde_roundtrips_and_omits_empty() {
        let plain = ChatMessage {
            id: "s1:0".to_string(),
            session_id: "s1".to_string(),
            step_index: 0,
            role: "user".to_string(),
            content: "hi".to_string(),
            ..ChatMessage::default()
        };
        let plain_json = serde_json::to_value(&plain).unwrap();
        assert!(plain_json.get("backendSessionId").is_none());
        assert!(plain_json.get("sourceStepIndex").is_none());

        let tagged = ChatMessage {
            backend_session_id: "codex-thread-1".to_string(),
            source_step_index: Some(4),
            ..plain
        };
        let tagged_json = serde_json::to_value(&tagged).unwrap();
        assert_eq!(
            tagged_json.get("backendSessionId").and_then(|v| v.as_str()),
            Some("codex-thread-1")
        );
        assert_eq!(
            tagged_json.get("sourceStepIndex").and_then(|v| v.as_i64()),
            Some(4)
        );
        let roundtripped: ChatMessage = serde_json::from_value(tagged_json).unwrap();
        assert_eq!(roundtripped.backend_session_id, "codex-thread-1");
        assert_eq!(roundtripped.source_step_index, Some(4));
    }

    #[test]
    fn subagent_info_and_session_subagents_serde_roundtrip_and_omit_defaults() {
        let ls_err = CoreError::Ls("boom".to_string());
        assert_eq!(ls_err.to_string(), "Language Server error: boom");
        assert!(ls_err.source().is_none());

        let plain = Session {
            id: "s-plain".to_string(),
            ..Session::default()
        };
        let plain_json = serde_json::to_value(&plain).unwrap();
        assert!(plain_json.get("subagents").is_none());
        assert!(plain_json.get("waitingSubagents").is_none());
        assert!(!plain.has_active_subagent());
        assert!(!plain.is_status_or_subagent_active());

        let null_deser: Session =
            serde_json::from_str(r#"{"id":"s-null","subagents":null,"waitingSubagents":null}"#)
                .unwrap();
        assert!(null_deser.subagents.is_empty());
        assert!(!null_deser.waiting_subagents);

        let default_sub = SubagentInfo {
            id: "sub-min".to_string(),
            parent_id: "root-1".to_string(),
            name: "Worker".to_string(),
            status: SessionStatus::Idle,
            updated_at_ms: 1_796_815_800_000,
            ..SubagentInfo::default()
        };
        let min_json = serde_json::to_value(&default_sub).unwrap();
        assert!(min_json.get("role").is_none());
        assert!(min_json.get("summary").is_none());
        assert!(min_json.get("activity").is_none());
        assert!(min_json.get("nestingDepth").is_none());
        assert!(min_json.get("hasPendingPermission").is_none());
        assert_eq!(min_json["updatedAt"], 1_796_815_800_000_i64);

        let from_updated_at_ms: SubagentInfo = serde_json::from_str(
            r#"{
                "id":"sub-ms",
                "parentId":"root-1",
                "name":"Researcher",
                "role":"research",
                "status":"running",
                "summary":"Inspecting files",
                "activity":"read_file: lib.rs",
                "nestingDepth":2,
                "hasPendingPermission":true,
                "updatedAtMs":"2026-12-09T11:30:00Z"
            }"#,
        )
        .unwrap();
        assert_eq!(from_updated_at_ms.role, "research");
        assert_eq!(from_updated_at_ms.status, SessionStatus::Running);
        assert_eq!(from_updated_at_ms.nesting_depth, 2);
        assert!(from_updated_at_ms.has_pending_permission);
        assert_eq!(from_updated_at_ms.updated_at_ms, 1_796_815_800_000);

        let with_subs = Session {
            id: "root-1".to_string(),
            status: SessionStatus::Idle,
            waiting_subagents: true,
            subagents: vec![default_sub.clone(), from_updated_at_ms.clone()],
            ..Session::default()
        };
        assert!(with_subs.has_active_subagent());
        assert!(with_subs.is_status_or_subagent_active());

        let roundtrip_json = serde_json::to_value(&with_subs).unwrap();
        assert_eq!(roundtrip_json["waitingSubagents"], true);
        let roundtripped: Session = serde_json::from_value(roundtrip_json).unwrap();
        assert_eq!(roundtripped, with_subs);

        let idle_subs_only = Session {
            id: "root-idle".to_string(),
            status: SessionStatus::Idle,
            subagents: vec![default_sub],
            ..Session::default()
        };
        assert!(!idle_subs_only.has_active_subagent());
        assert!(!idle_subs_only.is_status_or_subagent_active());

        let running_parent_idle_subs = Session {
            status: SessionStatus::Running,
            ..idle_subs_only
        };
        assert!(!running_parent_idle_subs.has_active_subagent());
        assert!(running_parent_idle_subs.is_status_or_subagent_active());
    }

    #[test]
    fn spawned_subagent_ref_and_step_anchor_fields_serde_roundtrip_and_omit_defaults() {
        let plain_sub = SubagentInfo {
            id: "sub-1".into(),
            ..SubagentInfo::default()
        };
        let plain_sub_json = serde_json::to_value(&plain_sub).unwrap();
        assert!(plain_sub_json.get("parentStepIndex").is_none());
        assert!(plain_sub_json.get("spawnOrder").is_none());

        let anchored_sub = SubagentInfo {
            id: "sub-2".into(),
            parent_step_index: Some(12),
            spawn_order: 2,
            ..SubagentInfo::default()
        };
        let anchored_json = serde_json::to_value(&anchored_sub).unwrap();
        assert_eq!(anchored_json["parentStepIndex"], 12);
        assert_eq!(anchored_json["spawnOrder"], 2);
        let roundtrip_sub: SubagentInfo = serde_json::from_value(anchored_json).unwrap();
        assert_eq!(roundtrip_sub, anchored_sub);

        let null_sub: SubagentInfo =
            serde_json::from_str(r#"{"id":"sub-n","parentStepIndex":null,"spawnOrder":null}"#)
                .unwrap();
        assert_eq!(null_sub.parent_step_index, None);
        assert_eq!(null_sub.spawn_order, 0);

        let plain_msg = ChatMessage::default();
        let plain_msg_json = serde_json::to_value(&plain_msg).unwrap();
        assert!(plain_msg_json.get("spawnedSubagents").is_none());

        let with_refs = ChatMessage {
            id: "m-1".into(),
            spawned_subagents: vec![SpawnedSubagentRef {
                id: "sub-2".into(),
                name: "Researcher".into(),
                role: "research".into(),
            }],
            ..ChatMessage::default()
        };
        let with_refs_json = serde_json::to_value(&with_refs).unwrap();
        assert_eq!(with_refs_json["spawnedSubagents"][0]["id"], "sub-2");
        assert_eq!(with_refs_json["spawnedSubagents"][0]["name"], "Researcher");
        assert_eq!(with_refs_json["spawnedSubagents"][0]["role"], "research");
        let roundtrip_msg: ChatMessage = serde_json::from_value(with_refs_json).unwrap();
        assert_eq!(roundtrip_msg, with_refs);

        let null_msg: ChatMessage =
            serde_json::from_str(r#"{"id":"m-n","spawnedSubagents":null}"#).unwrap();
        assert!(null_msg.spawned_subagents.is_empty());
    }

    #[test]
    fn session_context_usage_serde_roundtrip_and_omits_none() {
        let plain: Session = serde_json::from_str(r#"{"id":"s-no-usage"}"#).unwrap();
        assert_eq!(plain.context_usage, None);
        let plain_json = serde_json::to_value(&plain).unwrap();
        assert!(plain_json.get("contextUsage").is_none());

        let raw = r#"{"id":"s-with-usage","contextUsage":{"source":"exact","inputTokens":1200,"outputTokens":300,"totalTokens":1500}}"#;
        let with_usage: Session = serde_json::from_str(raw).unwrap();
        let usage = with_usage.context_usage.as_ref().unwrap();
        assert_eq!(
            usage.source,
            crate::context_usage::ContextUsageSource::Exact
        );
        assert_eq!(usage.input_tokens, 1200);
        assert_eq!(usage.output_tokens, 300);
        assert_eq!(usage.total_tokens, 1500);

        let serialized = serde_json::to_value(&with_usage).unwrap();
        assert_eq!(serialized["contextUsage"]["source"], "exact");
        assert_eq!(serialized["contextUsage"]["totalTokens"], 1500);
    }

    #[test]
    fn session_worktree_serde_roundtrip_and_omitted_when_none() {
        let plain: Session = serde_json::from_str(r#"{"id":"s-direct"}"#).unwrap();
        assert_eq!(plain.worktree, None);
        let plain_json = serde_json::to_value(&plain).unwrap();
        assert!(plain_json.get("worktree").is_none());

        let wt = SessionWorktreeInfo {
            repo_root: "/tmp/repo".into(),
            worktree_path: "/tmp/repo/.worktrees/ad-session-abc12345".into(),
            worktree_branch: "ad/session-abc12345".into(),
            base_branch: "main".into(),
        };
        let with_wt = Session {
            id: "s-wt".into(),
            worktree: Some(wt.clone()),
            ..Session::default()
        };
        let serialized = serde_json::to_value(&with_wt).unwrap();
        assert_eq!(serialized["worktree"]["repoRoot"], "/tmp/repo");
        assert_eq!(
            serialized["worktree"]["worktreePath"],
            "/tmp/repo/.worktrees/ad-session-abc12345"
        );
        assert_eq!(
            serialized["worktree"]["worktreeBranch"],
            "ad/session-abc12345"
        );
        assert_eq!(serialized["worktree"]["baseBranch"], "main");
        let roundtrip: Session = serde_json::from_value(serialized).unwrap();
        assert_eq!(roundtrip.worktree, Some(wt));
    }
}
