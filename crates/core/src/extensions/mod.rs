pub mod jsonc_patch;
pub mod manager;
pub mod mcp_probe;
pub mod mcp_sync;
pub mod models;
pub mod skills;
pub mod store;
pub mod subagents;
pub mod toml_patch;

pub use manager::{
    ExtensionsManager, ExtensionsNotifier, NoopExtensionsNotifier, ProjectsProvider,
    WorkspaceRootsProvider,
};
pub use mcp_probe::{
    DEFAULT_MCP_PROBE_TIMEOUT, MAX_MCP_PROBE_RESPONSE_BYTES, MAX_MCP_PROBE_STDERR_BYTES,
    MCP_PROBE_PROTOCOL_VERSION, McpHttpRequest, McpHttpResponse, McpHttpTransport,
    UnavailableMcpHttpTransport, probe_mcp_server,
};
pub use mcp_sync::{
    discover_external_mcp_servers, parse_mcp_import_json, sync_mcp_servers_for_scope,
};
pub use models::{
    CustomSubagent, ExtensionCLISyncEntry, ExtensionModelBinding, ExtensionModelMode,
    ExtensionScope, ExtensionSkillOrigin, ExtensionSkillRecord, ExtensionSyncState,
    ExtensionSyncStatus, ExtensionSyncTargets, ExtensionsError, ExtensionsSnapshot,
    ExtensionsSummary, ExternalMCPItem, ExternalSubagentItem, ImportExternalSubagentInput,
    MCPImportExternalInput, MCPImportJSONInput, MCPImportJSONResult, MCPServerInput,
    MCPServerPublic, MCPServerRecord, MCPTestDraftInput, MCPTestResult, MCPTestSummary,
    MCPToolInfo, MCPTransport, ManagedFileManifest, ManagedSkillOverlay,
    SUBAGENT_READ_ONLY_CONSTRAINT, SecretKVEntry, SecretKVInput, SkillContentResult,
    SkillCreateInput, SkillDuplicateInput, SkillOverlayInput, SkillUpdateInput, SubagentInput,
    build_subagent_hidden_context, derive_antigravity_subagent_tier,
    derive_project_mcp_env_var_name, get_scoped_subagents, is_likely_secret_key,
    is_supported_extension_agent, parse_leading_subagent_mention, sanitize_mcp_server_public,
    skill_overlay_key, validate_mcp_server_name, validate_model_binding, validate_skill_slug,
    validate_subagent_handle,
};
pub use store::{
    BUCKET_DELETED_EXT_MCP_SERVERS, BUCKET_DELETED_EXT_SKILL_OVERLAYS,
    BUCKET_DELETED_EXT_SUBAGENTS, BUCKET_DELETED_EXT_SYNC_MANIFEST, BUCKET_EXT_MCP_SERVERS,
    BUCKET_EXT_SKILL_OVERLAYS, BUCKET_EXT_SUBAGENTS, BUCKET_EXT_SYNC_MANIFEST,
    ExtensionsPersistedSnapshot, ExtensionsStore,
};
