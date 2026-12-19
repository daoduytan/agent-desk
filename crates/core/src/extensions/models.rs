use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::models::{
    AgentType, deserialize_null_default, deserialize_opt_timestamp_ms, deserialize_timestamp_ms,
};

/// Returns the current Unix epoch time in milliseconds.
pub fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

/// Computes a deterministic 12-hex-character identifier using FNV-1a (64-bit) without extra crates.
pub(crate) fn stable_short_hex_id(input: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in input.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{:012x}", hash & 0x0000_ffff_ffff_ffff)
}

/// Typed error surface returned by `agent_desk_core::extensions`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtensionsError {
    StoreUnavailable(String),
    NotFound(String),
    Conflict(String),
    InvalidInput(String),
    ForbiddenPath(String),
    Io(String),
    Probe(String),
}

impl fmt::Display for ExtensionsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StoreUnavailable(msg)
            | Self::NotFound(msg)
            | Self::Conflict(msg)
            | Self::InvalidInput(msg)
            | Self::ForbiddenPath(msg)
            | Self::Io(msg)
            | Self::Probe(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for ExtensionsError {}

/// Storage/sync scope for an extension record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExtensionScope {
    #[default]
    Global,
    Project,
}

impl ExtensionScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Project => "project",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "global" => Some(Self::Global),
            "project" => Some(Self::Project),
            _ => None,
        }
    }
}

/// Target CLI toggles for syncing an extension item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionSyncTargets {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub antigravity: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub opencode: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub codex: bool,
}

impl ExtensionSyncTargets {
    pub fn all_enabled() -> Self {
        Self {
            antigravity: true,
            opencode: true,
            codex: true,
        }
    }

    pub fn for_scope(scope: ExtensionScope, is_mcp: bool) -> Self {
        Self {
            antigravity: !(is_mcp && scope == ExtensionScope::Project),
            opencode: true,
            codex: true,
        }
    }
}

/// Sync state for a single CLI target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionSyncState {
    Synced,
    #[default]
    Disabled,
    Unsupported,
    Conflict,
    Error,
    AutoLoaded,
}

/// Sync status entry for one CLI target.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionCLISyncEntry {
    #[serde(default)]
    pub state: ExtensionSyncState,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub path: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub message: String,
}

/// Aggregated sync status across Antigravity, OpenCode, and Codex.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionSyncStatus {
    #[serde(default)]
    pub antigravity: ExtensionCLISyncEntry,
    #[serde(default)]
    pub opencode: ExtensionCLISyncEntry,
    #[serde(default)]
    pub codex: ExtensionCLISyncEntry,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_timestamp_ms"
    )]
    pub updated_at: Option<i64>,
}

/// Model-selection mode for a custom subagent or skill overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionModelMode {
    #[default]
    Inherit,
    PerAgent,
    Pinned,
}

/// Optional model binding attached to a custom subagent or skill.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionModelBinding {
    #[serde(default)]
    pub mode: ExtensionModelMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_agent: Option<AgentType>,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub pinned_model: String,
    #[serde(
        default,
        skip_serializing_if = "HashMap::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub models_by_agent: HashMap<AgentType, String>,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub antigravity_subagent_tier: String,
}

/// Persisted custom subagent definition.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomSubagent {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub handle: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub name: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub description: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub instructions: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub permission_mode: String,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub skill_names: Vec<String>,
    #[serde(default)]
    pub model_binding: ExtensionModelBinding,
    #[serde(default)]
    pub scope: ExtensionScope,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub project_id: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub workspace_path: String,
    #[serde(default)]
    pub sync_targets: ExtensionSyncTargets,
    #[serde(default)]
    pub sync_status: ExtensionSyncStatus,
    #[serde(default, deserialize_with = "deserialize_timestamp_ms")]
    pub created_at: i64,
    #[serde(default, deserialize_with = "deserialize_timestamp_ms")]
    pub updated_at: i64,
}

/// SQLite overlay attaching model binding and sync target preferences onto any skill.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedSkillOverlay {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub overlay_key: String,
    #[serde(default)]
    pub scope: ExtensionScope,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub project_id: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub workspace_path: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub slug: String,
    #[serde(default)]
    pub model_binding: ExtensionModelBinding,
    #[serde(default)]
    pub sync_targets: ExtensionSyncTargets,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub managed: bool,
    #[serde(default, deserialize_with = "deserialize_timestamp_ms")]
    pub updated_at: i64,
}

/// Origin classification for a discovered skill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExtensionSkillOrigin {
    Custom,
    #[default]
    External,
    Plugin,
    Builtin,
}

/// Skill record enriched with overlay metadata and CLI sync status.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionSkillRecord {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub overlay_key: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub slug: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub description: String,
    #[serde(default)]
    pub scope: ExtensionScope,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub project_id: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub workspace_path: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub path: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub source: String,
    #[serde(default)]
    pub origin: ExtensionSkillOrigin,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub editable: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub has_supporting_files: bool,
    #[serde(default)]
    pub model_binding: ExtensionModelBinding,
    #[serde(default)]
    pub sync_targets: ExtensionSyncTargets,
    #[serde(default)]
    pub sync_status: ExtensionSyncStatus,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_timestamp_ms"
    )]
    pub updated_at: Option<i64>,
}

/// Transport protocol used by an MCP server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MCPTransport {
    #[default]
    Stdio,
    Http,
}

impl MCPTransport {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "stdio" | "local" => Some(Self::Stdio),
            "http" | "remote" | "sse" | "streamable-http" => Some(Self::Http),
            _ => None,
        }
    }
}

/// Summary of the most recent MCP probe persisted on an `MCPServerRecord`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MCPTestSummary {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub ok: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub duration_ms: i64,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub tool_count: usize,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub server_name: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub server_version: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub error: String,
    #[serde(default, deserialize_with = "deserialize_timestamp_ms")]
    pub tested_at: i64,
}

/// Internal persisted MCP server record holding plaintext env/headers strictly inside the backend.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MCPServerRecord {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub name: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub description: String,
    #[serde(default)]
    pub transport: MCPTransport,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub command: String,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub args: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "HashMap::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub env: HashMap<String, String>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub secret_env_keys: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub url: String,
    #[serde(
        default,
        skip_serializing_if = "HashMap::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub headers: HashMap<String, String>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub secret_header_keys: Vec<String>,
    #[serde(default)]
    pub scope: ExtensionScope,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub project_id: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub workspace_path: String,
    #[serde(default)]
    pub sync_targets: ExtensionSyncTargets,
    #[serde(default)]
    pub sync_status: ExtensionSyncStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_test: Option<MCPTestSummary>,
    #[serde(default, deserialize_with = "deserialize_timestamp_ms")]
    pub created_at: i64,
    #[serde(default, deserialize_with = "deserialize_timestamp_ms")]
    pub updated_at: i64,
}

/// Client-safe key/value row with secret values redacted.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretKVEntry {
    pub key: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub value: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub is_secret: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub has_value: bool,
}

/// Incoming key/value row supporting `preserveExisting` for unchanged secrets.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretKVInput {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub key: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub value: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub is_secret: bool,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub preserve_existing: bool,
}

/// Client-safe MCP server representation with secret values stripped.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MCPServerPublic {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    pub transport: MCPTransport,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub command: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_entries: Vec<SecretKVEntry>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub header_entries: Vec<SecretKVEntry>,
    pub scope: ExtensionScope,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub project_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub workspace_path: String,
    pub sync_targets: ExtensionSyncTargets,
    pub sync_status: ExtensionSyncStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_test: Option<MCPTestSummary>,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Tool schema metadata returned from an MCP `tools/list` probe.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MCPToolInfo {
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parameters: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub summary: String,
}

/// Full result returned by an on-demand MCP handshake & tool inspection.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MCPTestResult {
    pub ok: bool,
    pub duration_ms: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub protocol_version: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub server_name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub server_version: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<MCPToolInfo>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub stderr: String,
    pub tested_at: i64,
}

/// Discovered unmanaged subagent file from OpenCode, Codex, or Claude.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalSubagentItem {
    pub id: String,
    pub source_cli: AgentType,
    pub source_path: String,
    pub scope: ExtensionScope,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub project_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub workspace_path: String,
    pub handle: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub instructions: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub permission_mode: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skill_names: Vec<String>,
}

/// Discovered unmanaged MCP server entry with secret values redacted.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalMCPItem {
    pub id: String,
    pub source_cli: AgentType,
    pub source_path: String,
    pub scope: ExtensionScope,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub project_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub workspace_path: String,
    pub name: String,
    pub transport: MCPTransport,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub command: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env_entries: Vec<SecretKVEntry>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub header_entries: Vec<SecretKVEntry>,
}

/// Full extensions snapshot returned by `GET /api/extensions` and `POST /api/extensions/rescan`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionsSnapshot {
    pub subagents: Vec<CustomSubagent>,
    pub skills: Vec<ExtensionSkillRecord>,
    pub mcp_servers: Vec<MCPServerPublic>,
    pub external_subagents: Vec<ExternalSubagentItem>,
    pub external_mcp_servers: Vec<ExternalMCPItem>,
}

/// Compact extensions summary included in `GET /api/state`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionsSummary {
    pub subagents: Vec<CustomSubagent>,
    pub skill_overlays: Vec<ManagedSkillOverlay>,
    pub mcp_count: usize,
    pub external_count: usize,
}

/// Persisted manifest tracking keys/paths written by sync into a target config file or directory.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManagedFileManifest {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub target_path: String,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub managed_keys: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "deserialize_null_default"
    )]
    pub managed_paths: Vec<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_opt_timestamp_ms"
    )]
    pub backed_up_at: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_timestamp_ms")]
    pub updated_at: i64,
}

/// Input payload for creating or updating a custom subagent.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentInput {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub handle: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub description: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub instructions: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub permission_mode: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub skill_names: Vec<String>,
    #[serde(default)]
    pub model_binding: ExtensionModelBinding,
    #[serde(default)]
    pub scope: ExtensionScope,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub project_id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub workspace_path: String,
    #[serde(default)]
    pub sync_targets: Option<ExtensionSyncTargets>,
    #[serde(default)]
    pub force_adopt: bool,
}

/// Input payload for importing an external subagent file.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportExternalSubagentInput {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub external_id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub source_path: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub handle: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub permission_mode: String,
    #[serde(default)]
    pub model_binding: Option<ExtensionModelBinding>,
    #[serde(default)]
    pub sync_targets: Option<ExtensionSyncTargets>,
    #[serde(default)]
    pub force_adopt: Option<bool>,
}

/// Input payload for creating a new canonical `SKILL.md`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillCreateInput {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub slug: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub description: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub body: String,
    #[serde(default)]
    pub scope: ExtensionScope,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub project_id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub workspace_path: String,
    #[serde(default)]
    pub model_binding: ExtensionModelBinding,
    #[serde(default)]
    pub sync_targets: Option<ExtensionSyncTargets>,
}

/// Input payload for updating an existing editable `SKILL.md`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillUpdateInput {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub path: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub description: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub body: String,
    #[serde(default)]
    pub model_binding: ExtensionModelBinding,
    #[serde(default)]
    pub sync_targets: Option<ExtensionSyncTargets>,
}

/// Input payload for updating a skill overlay (`modelBinding` / `syncTargets`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillOverlayInput {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub overlay_key: String,
    #[serde(default)]
    pub scope: ExtensionScope,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub project_id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub workspace_path: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub slug: String,
    #[serde(default)]
    pub model_binding: ExtensionModelBinding,
    #[serde(default)]
    pub sync_targets: Option<ExtensionSyncTargets>,
}

/// Input payload for duplicating a skill into a custom editable directory.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillDuplicateInput {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub source_path: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub source_slug: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub target_slug: String,
    #[serde(default)]
    pub target_scope: ExtensionScope,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub target_project_id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub target_workspace_path: String,
}

/// Parsed contents of a `SKILL.md` file.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SkillContentResult {
    pub path: String,
    pub description: String,
    pub body: String,
    pub raw: String,
}

/// Input payload for creating or updating an MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MCPServerInput {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub description: String,
    #[serde(default)]
    pub transport: MCPTransport,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub command: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub args: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub env_entries: Vec<SecretKVInput>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub env: HashMap<String, String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub secret_env_keys: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub url: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub header_entries: Vec<SecretKVInput>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub headers: HashMap<String, String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub secret_header_keys: Vec<String>,
    #[serde(default)]
    pub scope: ExtensionScope,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub project_id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub workspace_path: String,
    #[serde(default)]
    pub sync_targets: Option<ExtensionSyncTargets>,
    #[serde(default)]
    pub force_adopt: bool,
    #[serde(default)]
    pub force_adopt_cli: Option<AgentType>,
}

/// Input payload for previewing or batch-importing an MCP JSON/JSONC snippet.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MCPImportJSONInput {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub raw: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub json: String,
    #[serde(default)]
    pub scope: ExtensionScope,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub project_id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub workspace_path: String,
    #[serde(default)]
    pub sync_targets: Option<ExtensionSyncTargets>,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub preview: bool,
    #[serde(default)]
    pub force_adopt: bool,
}

/// Result of previewing or batch-importing MCP servers from JSON/JSONC.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MCPImportJSONResult {
    pub preview: Vec<MCPServerPublic>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub created: Vec<MCPServerPublic>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_servers: Vec<MCPServerPublic>,
}

/// Input payload for importing a discovered external MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MCPImportExternalInput {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub external_id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub source_path: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub env_entries: Vec<SecretKVInput>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub header_entries: Vec<SecretKVInput>,
    #[serde(default)]
    pub sync_targets: Option<ExtensionSyncTargets>,
}

/// Input payload for probing an unsaved MCP server draft on demand.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MCPTestDraftInput {
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub source_server_id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub name: String,
    #[serde(default)]
    pub transport: MCPTransport,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub command: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub args: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub env_entries: Vec<SecretKVInput>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub url: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub header_entries: Vec<SecretKVInput>,
}

const RESERVED_SUBAGENT_HANDLES: [&str; 9] = [
    "agy",
    "antigravity",
    "opencode",
    "oc",
    "codex",
    "cline",
    "cursor",
    "devin",
    "all",
];

const VALID_ANTIGRAVITY_TIERS: [&str; 4] = ["inherit", "flash_lite", "flash", "pro"];

const SECRET_KEY_SUBSTRINGS: [&str; 9] = [
    "KEY",
    "TOKEN",
    "SECRET",
    "PASSWORD",
    "PASS",
    "AUTH",
    "CREDENTIAL",
    "PRIVATE",
    "COOKIE",
];

pub const SUBAGENT_READ_ONLY_CONSTRAINT: &str = "Constraint: Operate in read-only mode. Do not edit files or run destructive/mutating shell commands.";

/// Returns `true` when `agent` is one of the 6 built-in supported coding agents.
pub fn is_supported_extension_agent(agent: &AgentType) -> bool {
    matches!(
        agent,
        AgentType::Antigravity
            | AgentType::OpenCode
            | AgentType::Codex
            | AgentType::Cline
            | AgentType::Cursor
            | AgentType::Devin
    )
}

/// Normalizes and validates a custom subagent handle.
pub fn validate_subagent_handle(handle: &str) -> Result<String, ExtensionsError> {
    let normalized = handle.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return Err(ExtensionsError::InvalidInput(
            "subagent handle is required".to_string(),
        ));
    }
    if RESERVED_SUBAGENT_HANDLES.contains(&normalized.as_str()) {
        return Err(ExtensionsError::InvalidInput(format!(
            "subagent handle \"{normalized}\" is reserved"
        )));
    }
    if normalized.len() > 32 || !is_slug_like(&normalized, false) {
        return Err(ExtensionsError::InvalidInput(
            "subagent handle must be 1-32 lowercase alphanumeric, '-' or '_' characters starting with alphanumeric".to_string(),
        ));
    }
    Ok(normalized)
}

/// Trims and validates an MCP server name.
pub fn validate_mcp_server_name(name: &str) -> Result<String, ExtensionsError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(ExtensionsError::InvalidInput(
            "MCP server name is required".to_string(),
        ));
    }
    let bytes = trimmed.as_bytes();
    let valid_first = bytes[0].is_ascii_alphanumeric();
    let valid_rest = bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'));
    if trimmed.len() > 64 || !valid_first || !valid_rest {
        return Err(ExtensionsError::InvalidInput(
            "MCP server name must be 1-64 alphanumeric, '.', '-' or '_' characters starting with alphanumeric".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

/// Normalizes and validates a skill directory slug.
pub fn validate_skill_slug(slug: &str) -> Result<String, ExtensionsError> {
    let normalized = slug.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return Err(ExtensionsError::InvalidInput(
            "skill slug is required".to_string(),
        ));
    }
    if normalized.len() > 64 || !is_slug_like(&normalized, false) {
        return Err(ExtensionsError::InvalidInput(
            "skill slug must be 1-64 lowercase alphanumeric, '-' or '_' characters starting with alphanumeric".to_string(),
        ));
    }
    Ok(normalized)
}

fn is_slug_like(s: &str, allow_dot: bool) -> bool {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let first_ok = bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit();
    if !first_ok {
        return false;
    }
    bytes.iter().all(|b| {
        b.is_ascii_lowercase()
            || b.is_ascii_digit()
            || *b == b'-'
            || *b == b'_'
            || (allow_dot && *b == b'.')
    })
}

/// Validates an [`ExtensionModelBinding`], accepting any of the 6 built-in [`AgentType`] variants.
pub fn validate_model_binding(b: &ExtensionModelBinding) -> Result<(), ExtensionsError> {
    if b.mode == ExtensionModelMode::Pinned {
        let Some(agent) = &b.pinned_agent else {
            return Err(ExtensionsError::InvalidInput(
                "pinned model binding requires a valid pinnedAgent".to_string(),
            ));
        };
        if !is_supported_extension_agent(agent) {
            return Err(ExtensionsError::InvalidInput(format!(
                "pinned model binding requires a valid pinnedAgent, got \"{}\"",
                agent.as_str()
            )));
        }
        if b.pinned_model.trim().is_empty() {
            return Err(ExtensionsError::InvalidInput(
                "pinned model binding requires a non-empty pinnedModel".to_string(),
            ));
        }
    }

    for agent in b.models_by_agent.keys() {
        if !is_supported_extension_agent(agent) {
            return Err(ExtensionsError::InvalidInput(format!(
                "invalid agent type \"{}\" in modelsByAgent",
                agent.as_str()
            )));
        }
    }

    let tier = b.antigravity_subagent_tier.trim();
    if !tier.is_empty() && !VALID_ANTIGRAVITY_TIERS.contains(&tier) {
        return Err(ExtensionsError::InvalidInput(format!(
            "invalid antigravitySubagentTier \"{tier}\""
        )));
    }
    Ok(())
}

/// Resolves an Antigravity subagent tier from an explicit override or model ID.
///
/// Matches `mini` only as a delimited token so `"gemini"` does not classify as `"flash"`.
pub fn derive_antigravity_subagent_tier(model_id: &str, explicit_tier: &str) -> String {
    let explicit = explicit_tier.trim();
    if VALID_ANTIGRAVITY_TIERS.contains(&explicit) {
        return explicit.to_string();
    }
    let lower = model_id.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return "inherit".to_string();
    }
    if lower.contains("lite") {
        return "flash_lite".to_string();
    }
    if lower.contains("flash") || contains_delimited_token(&lower, "mini") {
        return "flash".to_string();
    }
    "pro".to_string()
}

fn contains_delimited_token(haystack: &str, token: &str) -> bool {
    let bytes = haystack.as_bytes();
    let needle = token.as_bytes();
    if needle.is_empty() || needle.len() > bytes.len() {
        return false;
    }
    let is_alnum = |b: u8| b.is_ascii_alphanumeric();
    for i in 0..=bytes.len() - needle.len() {
        if &bytes[i..i + needle.len()] == needle {
            let left_ok = i == 0 || !is_alnum(bytes[i - 1]);
            let right_idx = i + needle.len();
            let right_ok = right_idx == bytes.len() || !is_alnum(bytes[right_idx]);
            if left_ok && right_ok {
                return true;
            }
        }
    }
    false
}

/// Reports whether an env/header key name suggests sensitive credentials.
pub fn is_likely_secret_key(key: &str) -> bool {
    let upper = key.trim().to_ascii_uppercase();
    if upper.is_empty() {
        return false;
    }
    SECRET_KEY_SUBSTRINGS.iter().any(|sub| upper.contains(sub))
}

/// Constructs a deterministic uppercase env-var name for project-scoped MCP headers.
pub fn derive_project_mcp_env_var_name(server_name: &str, header_name: &str) -> String {
    let srv = sanitize_env_segment(server_name);
    let hdr = sanitize_env_segment(header_name);
    match (!srv.is_empty(), !hdr.is_empty()) {
        (true, true) => format!("MCP_{srv}_{hdr}"),
        (true, false) => format!("MCP_{srv}"),
        (false, true) => format!("MCP_{hdr}"),
        (false, false) => "MCP_SECRET".to_string(),
    }
}

fn sanitize_env_segment(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_underscore = false;
    for ch in raw.trim().to_ascii_uppercase().chars() {
        if ch.is_ascii_uppercase() || ch.is_ascii_digit() {
            out.push(ch);
            prev_underscore = false;
        } else if !prev_underscore && !out.is_empty() {
            out.push('_');
            prev_underscore = true;
        }
    }
    out.trim_matches('_').to_string()
}

/// Cleans a path lexically (resolving `.` and redundant separators without touching disk).
pub fn clean_path_lexical(raw: &str) -> PathBuf {
    let path = Path::new(raw);
    let mut out = PathBuf::new();
    let is_abs = path.is_absolute();
    for comp in path.components() {
        match comp {
            Component::Prefix(p) => out.push(p.as_os_str()),
            Component::RootDir => out.push(comp.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else if !is_abs {
                    out.push("..");
                }
            }
            Component::Normal(s) => out.push(s),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// Computes the stable SQLite overlay key for a skill in global or project scope.
pub fn skill_overlay_key(scope: ExtensionScope, workspace_path: &str, slug: &str) -> String {
    let lower_slug = slug.trim().to_ascii_lowercase();
    if scope == ExtensionScope::Project {
        let trimmed = workspace_path.trim();
        let clean = if trimmed.is_empty() {
            String::new()
        } else {
            clean_path_lexical(trimmed).to_string_lossy().into_owned()
        };
        format!("project::{clean}::{lower_slug}")
    } else {
        format!("global::skill:{lower_slug}")
    }
}

/// Converts an internal [`MCPServerRecord`] into a client-safe [`MCPServerPublic`] without secret values.
pub fn sanitize_mcp_server_public(rec: &MCPServerRecord) -> MCPServerPublic {
    MCPServerPublic {
        id: rec.id.clone(),
        name: rec.name.clone(),
        description: rec.description.clone(),
        transport: rec.transport,
        command: rec.command.clone(),
        args: rec.args.clone(),
        env_entries: sanitize_secret_kv_map(&rec.env, &rec.secret_env_keys),
        url: rec.url.clone(),
        header_entries: sanitize_secret_kv_map(&rec.headers, &rec.secret_header_keys),
        scope: rec.scope,
        project_id: rec.project_id.clone(),
        workspace_path: rec.workspace_path.clone(),
        sync_targets: rec.sync_targets,
        sync_status: rec.sync_status.clone(),
        last_test: rec.last_test.clone(),
        created_at: rec.created_at,
        updated_at: rec.updated_at,
    }
}

/// Converts a KV map and secret key list into deterministically sorted [`SecretKVEntry`] items.
pub fn sanitize_secret_kv_map(
    values: &HashMap<String, String>,
    secret_keys: &[String],
) -> Vec<SecretKVEntry> {
    if values.is_empty() {
        return Vec::new();
    }
    let secret_set: HashSet<&str> = secret_keys.iter().map(|s| s.as_str()).collect();
    let mut keys: Vec<&str> = values.keys().map(|s| s.as_str()).collect();
    keys.sort_unstable();
    keys.into_iter()
        .map(|k| {
            let val = values.get(k).map(|s| s.as_str()).unwrap_or_default();
            let is_secret = secret_set.contains(k);
            SecretKVEntry {
                key: k.to_string(),
                value: if is_secret {
                    String::new()
                } else {
                    val.to_string()
                },
                is_secret,
                has_value: !val.is_empty(),
            }
        })
        .collect()
}

/// Builds redacted [`SecretKVEntry`] entries for external MCP discovery,
/// auto-marking keys matching [`is_likely_secret_key`] as secret.
pub fn build_redacted_secret_kv_entries(
    values: &HashMap<String, String>,
    forced_secret_keys: &[String],
) -> Vec<SecretKVEntry> {
    let forced_set: HashSet<&str> = forced_secret_keys.iter().map(|s| s.as_str()).collect();
    let mut all_keys: HashSet<&str> = values.keys().map(|s| s.as_str()).collect();
    all_keys.extend(forced_set.iter().copied());
    if all_keys.is_empty() {
        return Vec::new();
    }
    let mut keys: Vec<&str> = all_keys.into_iter().collect();
    keys.sort_unstable();
    keys.into_iter()
        .map(|k| {
            let val = values.get(k).map(|s| s.as_str()).unwrap_or_default();
            let is_sec = forced_set.contains(k) || is_likely_secret_key(k);
            SecretKVEntry {
                key: k.to_string(),
                value: if is_sec {
                    String::new()
                } else {
                    val.to_string()
                },
                is_secret: is_sec,
                has_value: !val.is_empty(),
            }
        })
        .collect()
}

/// Formats the hidden context directive injected when invoking a custom subagent.
pub fn build_subagent_hidden_context(sub: &CustomSubagent) -> String {
    let clean_handle = sub
        .handle
        .trim()
        .trim_start_matches('@')
        .to_ascii_lowercase();
    let handle = if clean_handle.is_empty() {
        if sub.id.trim().is_empty() {
            "subagent".to_string()
        } else {
            sub.id.trim().to_string()
        }
    } else {
        clean_handle
    };
    let display_name = if sub.name.trim().is_empty() {
        handle.as_str()
    } else {
        sub.name.trim()
    };

    let mut lines = vec![format!(
        "[Custom Subagent Role: {display_name} (@{handle})]"
    )];
    let instructions = sub.instructions.trim();
    if !instructions.is_empty() {
        lines.push(instructions.to_string());
    }
    if sub.permission_mode.trim().eq_ignore_ascii_case("read_only") {
        lines.push(SUBAGENT_READ_ONLY_CONSTRAINT.to_string());
    }
    let skills: Vec<String> = sub
        .skill_names
        .iter()
        .map(|s| s.trim().trim_start_matches(['/', '$']).trim().to_string())
        .filter(|s| !s.is_empty())
        .map(|s| format!("/{s}"))
        .collect();
    if !skills.is_empty() {
        lines.push(format!(
            "Preferred skills to apply when relevant: {}",
            skills.join(", ")
        ));
    }
    lines.join("\n")
}

/// Returns global subagents merged with matching project subagents (project overrides global on handle match).
pub fn get_scoped_subagents<'a>(
    subagents: &'a [CustomSubagent],
    workspace_path: &str,
    project_id: &str,
) -> Vec<&'a CustomSubagent> {
    let norm_ws = workspace_path.trim().trim_end_matches('/');
    let clean_pid = project_id.trim();
    let mut by_key: HashMap<String, &'a CustomSubagent> = HashMap::new();
    let mut order: Vec<String> = Vec::new();

    let mut insert = |key: String, sub: &'a CustomSubagent| {
        if !by_key.contains_key(&key) {
            order.push(key.clone());
        }
        by_key.insert(key, sub);
    };

    for sub in subagents {
        if sub.scope != ExtensionScope::Global {
            continue;
        }
        let handle = sub
            .handle
            .trim()
            .trim_start_matches('@')
            .to_ascii_lowercase();
        let key = if handle.is_empty() {
            format!("id:{}", sub.id)
        } else {
            handle
        };
        insert(key, sub);
    }

    if !norm_ws.is_empty() || !clean_pid.is_empty() {
        for sub in subagents {
            if sub.scope != ExtensionScope::Project {
                continue;
            }
            let pid_match = !clean_pid.is_empty()
                && !sub.project_id.trim().is_empty()
                && sub.project_id.trim() == clean_pid;
            let ws_match = !norm_ws.is_empty()
                && !sub.workspace_path.trim().is_empty()
                && sub.workspace_path.trim().trim_end_matches('/') == norm_ws;
            if !pid_match && !ws_match {
                continue;
            }
            let handle = sub
                .handle
                .trim()
                .trim_start_matches('@')
                .to_ascii_lowercase();
            let key = if handle.is_empty() {
                format!("id:{}", sub.id)
            } else {
                handle
            };
            insert(key, sub);
        }
    }

    order
        .into_iter()
        .filter_map(|k| by_key.remove(&k))
        .collect()
}

/// Extracts a leading `@handle` custom subagent mention from `prompt`,
/// returning `(matched_subagent, prompt_body_without_mention)`.
///
/// Reserved agent handles (e.g. `@codex`, `@opencode`) are never treated as custom subagents.
pub fn parse_leading_subagent_mention<'a>(
    prompt: &str,
    scoped_subagents: &[&'a CustomSubagent],
) -> Option<(&'a CustomSubagent, String)> {
    let trimmed = prompt.trim_start();
    let rest = trimmed.strip_prefix('@')?;
    let end_idx = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .unwrap_or(rest.len());
    if end_idx == 0 {
        return None;
    }
    let handle = rest[..end_idx].to_ascii_lowercase();
    if RESERVED_SUBAGENT_HANDLES.contains(&handle.as_str()) {
        return None;
    }
    // Require whitespace or end-of-string immediately after `@handle`.
    let after = &rest[end_idx..];
    if !after.is_empty() && !after.starts_with(char::is_whitespace) {
        return None;
    }
    let matched = scoped_subagents
        .iter()
        .copied()
        .find(|sub| sub.handle.trim().eq_ignore_ascii_case(&handle))?;
    let body = after.trim().to_string();
    Some((matched, body))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_handles_names_and_slugs() {
        assert_eq!(
            validate_subagent_handle("  Code_Reviewer-1 ").unwrap(),
            "code_reviewer-1"
        );
        assert!(validate_subagent_handle("antigravity").is_err());
        assert!(validate_subagent_handle("codex").is_err());
        assert!(validate_subagent_handle("cline").is_err());
        assert!(validate_subagent_handle("cursor").is_err());
        assert!(validate_subagent_handle("devin").is_err());
        assert!(validate_subagent_handle("all").is_err());
        assert!(validate_subagent_handle("-bad").is_err());
        assert!(validate_subagent_handle("").is_err());

        assert_eq!(
            validate_mcp_server_name("github.mcp-1").unwrap(),
            "github.mcp-1"
        );
        assert!(validate_mcp_server_name(".leading-dot").is_err());
        assert!(validate_mcp_server_name("has space").is_err());

        assert_eq!(validate_skill_slug(" My-Skill_01 ").unwrap(), "my-skill_01");
        assert!(validate_skill_slug("bad.slug").is_err());
    }

    #[test]
    fn validates_model_binding_for_all_six_agents() {
        for agent in [
            AgentType::Antigravity,
            AgentType::OpenCode,
            AgentType::Codex,
            AgentType::Cline,
            AgentType::Cursor,
            AgentType::Devin,
        ] {
            let b = ExtensionModelBinding {
                mode: ExtensionModelMode::Pinned,
                pinned_agent: Some(agent.clone()),
                pinned_model: "model-x".to_string(),
                models_by_agent: HashMap::new(),
                antigravity_subagent_tier: "pro".to_string(),
            };
            assert!(validate_model_binding(&b).is_ok(), "failed for {agent:?}");
        }

        let unknown = ExtensionModelBinding {
            mode: ExtensionModelMode::Pinned,
            pinned_agent: Some(AgentType::Other("bogus".to_string())),
            pinned_model: "m".to_string(),
            ..Default::default()
        };
        assert!(validate_model_binding(&unknown).is_err());

        let missing_model = ExtensionModelBinding {
            mode: ExtensionModelMode::Pinned,
            pinned_agent: Some(AgentType::Codex),
            pinned_model: "   ".to_string(),
            ..Default::default()
        };
        assert!(validate_model_binding(&missing_model).is_err());

        let bad_tier = ExtensionModelBinding {
            antigravity_subagent_tier: "ultra".to_string(),
            ..Default::default()
        };
        assert!(validate_model_binding(&bad_tier).is_err());
    }

    #[test]
    fn derives_antigravity_tier_without_matching_gemini_as_flash() {
        assert_eq!(
            derive_antigravity_subagent_tier("gemini-2.5-pro", ""),
            "pro"
        );
        assert_eq!(
            derive_antigravity_subagent_tier("gemini-2.5-flash", ""),
            "flash"
        );
        assert_eq!(derive_antigravity_subagent_tier("gpt-5-mini", ""), "flash");
        assert_eq!(
            derive_antigravity_subagent_tier("gemini-flash-lite", ""),
            "flash_lite"
        );
        assert_eq!(
            derive_antigravity_subagent_tier("gemini-2.5-pro", "flash_lite"),
            "flash_lite"
        );
        assert_eq!(derive_antigravity_subagent_tier("", ""), "inherit");
    }

    #[test]
    fn secret_key_detection_and_sanitization_strip_plaintext() {
        assert!(is_likely_secret_key("GITHUB_TOKEN"));
        assert!(is_likely_secret_key("Authorization"));
        assert!(is_likely_secret_key("api_key"));
        assert!(!is_likely_secret_key("NODE_ENV"));
        assert_eq!(
            derive_project_mcp_env_var_name("my-server", "Authorization"),
            "MCP_MY_SERVER_AUTHORIZATION"
        );

        let rec = MCPServerRecord {
            id: "mcp_1".to_string(),
            name: "srv".to_string(),
            transport: MCPTransport::Http,
            url: "https://example.com/mcp".to_string(),
            headers: HashMap::from([
                (
                    "Authorization".to_string(),
                    "Bearer super-secret".to_string(),
                ),
                ("X-Env".to_string(), "prod".to_string()),
            ]),
            secret_header_keys: vec!["Authorization".to_string()],
            ..Default::default()
        };
        let pub_view = sanitize_mcp_server_public(&rec);
        let auth = pub_view
            .header_entries
            .iter()
            .find(|e| e.key == "Authorization")
            .unwrap();
        assert!(auth.is_secret);
        assert!(auth.has_value);
        assert!(auth.value.is_empty());
        let env = pub_view
            .header_entries
            .iter()
            .find(|e| e.key == "X-Env")
            .unwrap();
        assert!(!env.is_secret);
        assert_eq!(env.value, "prod");
    }

    #[test]
    fn parses_leading_subagent_mention_and_builds_hidden_context() {
        let global = CustomSubagent {
            id: "sub_g".to_string(),
            handle: "reviewer".to_string(),
            name: "Global Reviewer".to_string(),
            instructions: "Review carefully".to_string(),
            permission_mode: "read_only".to_string(),
            skill_names: vec!["/tdd".to_string(), "debug".to_string()],
            scope: ExtensionScope::Global,
            ..Default::default()
        };
        let project = CustomSubagent {
            id: "sub_p".to_string(),
            handle: "reviewer".to_string(),
            name: "Project Reviewer".to_string(),
            instructions: "Focus on Rust".to_string(),
            scope: ExtensionScope::Project,
            workspace_path: "/ws/app".to_string(),
            ..Default::default()
        };
        let all = [global, project];
        let scoped = get_scoped_subagents(&all, "/ws/app/", "");
        assert_eq!(scoped.len(), 1);
        assert_eq!(scoped[0].name, "Project Reviewer");

        let (matched, body) =
            parse_leading_subagent_mention("@reviewer check this PR", &scoped).unwrap();
        assert_eq!(matched.id, "sub_p");
        assert_eq!(body, "check this PR");

        assert!(parse_leading_subagent_mention("@reviewer_extra hi", &scoped).is_none());
        assert!(parse_leading_subagent_mention("@codex hi", &scoped).is_none());

        let ctx = build_subagent_hidden_context(&all[0]);
        assert!(ctx.contains("[Custom Subagent Role: Global Reviewer (@reviewer)]"));
        assert!(ctx.contains("Review carefully"));
        assert!(ctx.contains(SUBAGENT_READ_ONLY_CONSTRAINT));
        assert!(ctx.contains("/tdd, /debug"));
    }

    #[test]
    fn deserializes_legacy_go_rfc3339_and_null_fields() {
        let raw = r#"{
            "id": "sub_1",
            "handle": "helper",
            "name": "Helper",
            "description": null,
            "instructions": "Help",
            "permissionMode": "default",
            "skillNames": null,
            "modelBinding": {
                "mode": "per_agent",
                "modelsByAgent": null,
                "antigravitySubagentTier": null
            },
            "scope": "global",
            "syncTargets": {"antigravity": true, "opencode": true, "codex": false},
            "syncStatus": {"updatedAt": "2026-12-10T08:00:00Z"},
            "createdAt": "2026-12-10T08:00:00Z",
            "updatedAt": "2026-12-10T09:00:00Z"
        }"#;
        let sub: CustomSubagent = serde_json::from_str(raw).unwrap();
        assert_eq!(sub.id, "sub_1");
        assert!(sub.skill_names.is_empty());
        assert!(sub.created_at > 0);
        assert!(sub.updated_at > sub.created_at);
    }
}
