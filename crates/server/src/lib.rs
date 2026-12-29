mod attachments;
pub mod auth;
mod automation_bridge;
pub mod extensions_bridge;
mod extensions_routes;
mod feature_routes;
pub mod gitforge_bridge;
mod gitforge_routes;
mod gitops_routes;
pub mod hook_bridge;
pub mod live;
pub mod ls_poller;
mod notification_routes;
pub mod notifications;
pub mod pr_review_runner;
pub mod push;
pub mod quota_refresher;
pub mod routes;
pub mod runtime;
pub mod static_ui;
pub mod update_bridge;
mod workflow_bridge;

use std::path::{Path, PathBuf};

use agent_desk_core::AppInfo;
use agent_desk_core::network::slugify_node_id;
use agent_desk_core::settings_store::{RemoteServerSettings, parse_roots_list};

pub use agent_desk_core::antigravity_ls::is_ls_permission_id;
pub use agent_desk_core::tunnel::{TunnelBackend, TunnelState};
pub use hook_bridge::{
    DEFAULT_HOOK_DECISION_TIMEOUT, HOOK_PERM_ID_PREFIX, HookBridge, HookDecision,
};
pub use ls_poller::{
    DEFAULT_LS_POLL_INTERVAL_MS, LsPermissionHooks, LsPermissionManager, LsPollStats,
    is_external_permission_id,
};
pub use notifications::{ServerNotificationHub, build_push_payload_for_notification};
pub use pr_review_runner::{
    PRAgentReviewRequest, PrAgentReviewRunner, PrAgentReviewRunnerConfig,
    PrReviewStartupSweepReport,
};
pub use push::{
    DEFAULT_VAPID_SUBJECT, PushPayload, PushSendReport, PushService, PushSubscription,
    PushSubscriptionKeys, VapidKeyPair,
};
pub use routes::{AppServerState, ServerUiEvent, StopSubagentOutcome, build_router};
pub use runtime::{
    EmbeddedServerHandle, start_embedded_server, start_embedded_server_on_ephemeral_port,
    start_embedded_server_on_ephemeral_port_for_extensions_test,
    start_embedded_server_on_ephemeral_port_for_gitforge_test,
    start_embedded_server_on_ephemeral_port_for_stage5_test,
    start_embedded_server_on_ephemeral_port_with_tunnel,
};
pub use update_bridge::ReqwestUpdateTransport;

pub const DEFAULT_HOST: &str = "0.0.0.0";
pub const DEFAULT_PORT: u16 = 7420;

/// Configuration for the embedded HTTP/WebSocket server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub access_token: Option<String>,
    pub allowed_roots: Option<Vec<PathBuf>>,
    pub home_dir: Option<PathBuf>,
    pub node_name: Option<String>,
    pub auto_start_tunnel: bool,
    pub enable_ls_permission_poller: bool,
    pub ls_poll_interval_ms: u64,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: DEFAULT_HOST.to_string(),
            port: DEFAULT_PORT,
            access_token: None,
            allowed_roots: None,
            home_dir: None,
            node_name: None,
            auto_start_tunnel: false,
            enable_ls_permission_poller: false,
            ls_poll_interval_ms: DEFAULT_LS_POLL_INTERVAL_MS,
        }
    }
}

/// Optional CLI launch overrides applied above persisted settings and environment variables.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerConfigOverrides {
    pub port: Option<u16>,
    pub token: Option<String>,
    pub roots: Option<Vec<String>>,
    pub name: Option<String>,
    pub tunnel: bool,
}

/// Mutable server settings applied live without restarting the HTTP listener or engines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveServerSettings {
    pub access_token: Option<String>,
    pub allowed_roots: Option<Vec<PathBuf>>,
    pub node_name: String,
    pub node_id: String,
    pub configured_port: u16,
    pub auto_start_tunnel: bool,
}

impl LiveServerSettings {
    /// Initializes live settings from a startup [`ServerConfig`] and optional fallback machine name.
    pub fn from_config(cfg: &ServerConfig, fallback_machine_name: Option<&str>) -> Self {
        let access_token = cfg.normalized_access_token().map(ToString::to_string);
        let node_name = cfg
            .node_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                fallback_machine_name
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or("Mac")
            .to_string();
        let node_id = slugify_node_id(&node_name);
        let configured_port = if cfg.port > 0 { cfg.port } else { DEFAULT_PORT };
        Self {
            access_token,
            allowed_roots: cfg.allowed_roots.clone(),
            node_name,
            node_id,
            configured_port,
            auto_start_tunnel: cfg.auto_start_tunnel,
        }
    }
}

/// Result returned after applying updated server settings live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedServerSettings {
    pub settings: LiveServerSettings,
    pub port_restart_required: bool,
}

/// Resolves effective startup [`ServerConfig`] following precedence:
/// defaults -> persisted `state.db` -> environment variables -> CLI overrides.
pub fn resolve_server_config_with_precedence(
    persisted: Option<&RemoteServerSettings>,
    get: impl Fn(&str) -> Option<String>,
    overrides: &ServerConfigOverrides,
    home_dir: Option<&Path>,
) -> ServerConfig {
    let mut cfg = ServerConfig::default();
    let effective_home = home_dir.map(Path::to_path_buf).or_else(|| {
        get("HOME")
            .map(|h| h.trim().to_string())
            .filter(|h| !h.is_empty())
            .map(PathBuf::from)
    });
    cfg.home_dir = effective_home.clone();

    if let Some(saved) = persisted {
        if saved.port > 0 {
            cfg.port = saved.port;
        }
        cfg.access_token = saved
            .access_token
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(ToString::to_string);
        let trimmed_name = saved.node_name.trim();
        if !trimmed_name.is_empty() {
            cfg.node_name = Some(trimmed_name.to_string());
        }
        let expanded_roots = expand_root_strings(&saved.allowed_roots, effective_home.as_deref());
        if !expanded_roots.is_empty() {
            cfg.allowed_roots = Some(expanded_roots);
        }
        cfg.auto_start_tunnel = saved.auto_start_tunnel;
    }

    apply_env_overrides(&mut cfg, &get);

    if let Some(port) = overrides.port
        && port > 0
    {
        cfg.port = port;
    }
    if let Some(ref raw_token) = overrides.token {
        let trimmed = raw_token.trim();
        cfg.access_token = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
    }
    if let Some(ref raw_roots) = overrides.roots {
        let expanded = expand_root_strings(raw_roots, cfg.home_dir.as_deref());
        cfg.allowed_roots = (!expanded.is_empty()).then_some(expanded);
    }
    if let Some(ref raw_name) = overrides.name {
        let trimmed = raw_name.trim();
        if !trimmed.is_empty() {
            cfg.node_name = Some(trimmed.to_string());
        }
    }
    if overrides.tunnel {
        cfg.auto_start_tunnel = true;
    }

    cfg
}

fn expand_root_strings(raw_roots: &[String], home_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for raw in raw_roots {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let path = if trimmed == "~" {
            home_dir
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from(trimmed))
        } else if let Some(rest) = trimmed.strip_prefix("~/") {
            home_dir
                .map(|home| home.join(rest))
                .unwrap_or_else(|| PathBuf::from(trimmed))
        } else {
            PathBuf::from(trimmed)
        };
        if !out.contains(&path) {
            out.push(path);
        }
    }
    out
}

fn apply_env_overrides(cfg: &mut ServerConfig, get: &impl Fn(&str) -> Option<String>) {
    if let Some(host) = get("AGENT_DESK_HOST") {
        let trimmed = host.trim();
        if !trimmed.is_empty() {
            cfg.host = trimmed.to_string();
        }
    }

    if let Some(raw_port) = get("AGENT_DESK_PORT")
        && let Ok(port) = raw_port.trim().parse::<u16>()
        && port > 0
    {
        cfg.port = port;
    }

    if let Some(token) = get("AGENT_DESK_TOKEN") {
        let trimmed = token.trim();
        if !trimmed.is_empty() {
            cfg.access_token = Some(trimmed.to_string());
        }
    }

    if let Some(home) = get("HOME") {
        let trimmed = home.trim();
        if !trimmed.is_empty() {
            cfg.home_dir = Some(PathBuf::from(trimmed));
        }
    }

    if let Some(raw_roots) = get("AGENT_DESK_ROOTS") {
        let parsed = parse_roots_list(&raw_roots);
        let expanded = expand_root_strings(&parsed, cfg.home_dir.as_deref());
        if !expanded.is_empty() {
            cfg.allowed_roots = Some(expanded);
        }
    }

    if let Some(name) = get("AGENT_DESK_NAME") {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            cfg.node_name = Some(trimmed.to_string());
        }
    }

    if let Some(raw_tunnel) = get("AGENT_DESK_TUNNEL") {
        let lower = raw_tunnel.trim().to_ascii_lowercase();
        if matches!(lower.as_str(), "1" | "true" | "yes" | "on") {
            cfg.auto_start_tunnel = true;
        } else if matches!(lower.as_str(), "0" | "false" | "no" | "off") {
            cfg.auto_start_tunnel = false;
        }
    }

    cfg.enable_ls_permission_poller = !matches!(
        get("AGENT_DESK_LS_POLL")
            .as_deref()
            .map(str::trim)
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("0" | "false" | "no" | "off")
    );
}

/// Live startup status of the embedded server surfaced to the desktop UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerRuntimeStatus {
    Running {
        local_url: String,
        bind_addr: String,
        auth_enabled: bool,
    },
    Failed(String),
}

impl ServerConfig {
    /// Builds server configuration from process environment variables.
    pub fn from_env() -> Self {
        Self::from_env_lookup(|key| std::env::var(key).ok())
    }

    /// Pure helper for `from_env()` so tests do not mutate global process state.
    pub(crate) fn from_env_lookup(get: impl Fn(&str) -> Option<String>) -> Self {
        let mut cfg = Self::default();
        apply_env_overrides(&mut cfg, &get);
        cfg
    }

    /// Returns the trimmed non-empty access token, if configured.
    pub fn normalized_access_token(&self) -> Option<&str> {
        self.access_token
            .as_deref()
            .map(str::trim)
            .filter(|token| !token.is_empty())
    }

    /// Returns `true` when PIN/token authentication is enabled.
    pub fn has_auth_token(&self) -> bool {
        self.normalized_access_token().is_some()
    }

    /// Formats `<host>:<port>`, bracketing IPv6 literals when needed.
    pub fn bind_addr(&self) -> String {
        let host = format_host_for_addr(self.host.trim());
        format!("{host}:{}", self.port)
    }

    /// Formats a clickable local URL for an explicit port, normalizing wildcard bind hosts (`0.0.0.0`, `::`) to `localhost`.
    pub fn local_url_for_port(&self, port: u16) -> String {
        let trimmed = self.host.trim();
        let display_host = match trimmed {
            "" | "0.0.0.0" | "::" | "[::]" => "localhost".to_string(),
            other => format_host_for_addr(other),
        };
        format!("http://{display_host}:{port}")
    }

    /// Formats a clickable local URL using `self.port`.
    pub fn local_url(&self) -> String {
        self.local_url_for_port(self.port)
    }

    /// Validates that `host` is non-empty, `port` is non-zero, and `access_token` is safe for HTTP headers.
    pub fn validate(&self) -> Result<(), String> {
        self.validate_for_bind(false)
    }

    /// Validates bind configuration, optionally allowing ephemeral port `0` (used by tests).
    pub(crate) fn validate_for_bind(&self, allow_ephemeral_port: bool) -> Result<(), String> {
        if self.host.trim().is_empty() {
            return Err("server host must not be empty".to_string());
        }
        if !allow_ephemeral_port && self.port == 0 {
            return Err("server port must be between 1 and 65535".to_string());
        }
        if let Some(token) = self.access_token.as_deref()
            && token.contains(['\r', '\n', ';'])
        {
            return Err(
                "server access token must not contain CR, LF, or semicolon characters".to_string(),
            );
        }
        Ok(())
    }

    /// Formats a short startup banner combining app identity and local URL.
    pub fn banner(&self, app_info: &AppInfo) -> String {
        format!(
            "{} v{} — {}",
            app_info.name,
            app_info.version,
            self.local_url()
        )
    }
}

fn format_host_for_addr(host: &str) -> String {
    if host.contains(':') && !(host.starts_with('[') && host.ends_with(']')) {
        format!("[{host}]")
    } else {
        host.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_desk_core::AppInfo;

    #[test]
    fn default_config_uses_port_7420_and_validates() {
        let cfg = ServerConfig::default();
        assert_eq!(cfg.host, "0.0.0.0");
        assert_eq!(cfg.port, 7420);
        assert_eq!(cfg.access_token, None);
        assert_eq!(cfg.allowed_roots, None);
        assert_eq!(cfg.home_dir, None);
        assert!(!cfg.has_auth_token());
        assert_eq!(cfg.normalized_access_token(), None);
        assert_eq!(cfg.bind_addr(), "0.0.0.0:7420");
        assert_eq!(cfg.local_url(), "http://localhost:7420");
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn local_url_handles_wildcard_and_ipv6_hosts() {
        let ipv6_any = ServerConfig {
            host: "::".into(),
            port: 8080,
            ..Default::default()
        };
        assert_eq!(ipv6_any.local_url(), "http://localhost:8080");

        let ipv6_loopback = ServerConfig {
            host: "::1".into(),
            port: 8080,
            ..Default::default()
        };
        assert_eq!(ipv6_loopback.local_url(), "http://[::1]:8080");
        assert_eq!(ipv6_loopback.bind_addr(), "[::1]:8080");

        let lan = ServerConfig {
            host: "127.0.0.1".into(),
            port: 7420,
            ..Default::default()
        };
        assert_eq!(lan.local_url(), "http://127.0.0.1:7420");
    }

    #[test]
    fn validate_rejects_zero_port_and_blank_host() {
        let zero_port = ServerConfig {
            host: "0.0.0.0".into(),
            port: 0,
            ..Default::default()
        };
        assert!(zero_port.validate().is_err());

        let blank_host = ServerConfig {
            host: "   ".into(),
            port: 7420,
            ..Default::default()
        };
        assert!(blank_host.validate().is_err());
    }

    #[test]
    fn banner_includes_app_name_and_local_url() {
        let info = AppInfo::default();
        let cfg = ServerConfig::default();
        let text = cfg.banner(&info);
        assert!(text.contains("Agent Desk"));
        assert!(text.contains("http://localhost:7420"));
    }

    #[test]
    fn from_env_lookup_reads_valid_values() {
        let cfg = ServerConfig::from_env_lookup(|key| match key {
            "AGENT_DESK_HOST" => Some(" 127.0.0.1 ".to_string()),
            "AGENT_DESK_PORT" => Some(" 8899 ".to_string()),
            "AGENT_DESK_TOKEN" => Some("  pin-1234  ".to_string()),
            "HOME" => Some(" /Users/tester ".to_string()),
            _ => None,
        });

        assert_eq!(cfg.host, "127.0.0.1");
        assert_eq!(cfg.port, 8899);
        assert_eq!(cfg.access_token.as_deref(), Some("pin-1234"));
        assert_eq!(cfg.normalized_access_token(), Some("pin-1234"));
        assert!(cfg.has_auth_token());
        assert_eq!(
            cfg.home_dir,
            Some(std::path::PathBuf::from("/Users/tester"))
        );
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn from_env_lookup_falls_back_on_invalid_port_and_blank_values() {
        let cfg_zero = ServerConfig::from_env_lookup(|key| match key {
            "AGENT_DESK_HOST" => Some("   ".to_string()),
            "AGENT_DESK_PORT" => Some("0".to_string()),
            "AGENT_DESK_TOKEN" => Some("   \t  ".to_string()),
            "HOME" => Some("   ".to_string()),
            _ => None,
        });
        assert_eq!(cfg_zero.host, DEFAULT_HOST);
        assert_eq!(cfg_zero.port, DEFAULT_PORT);
        assert_eq!(cfg_zero.access_token, None);
        assert!(!cfg_zero.has_auth_token());
        assert_eq!(cfg_zero.home_dir, None);

        let cfg_bad_port = ServerConfig::from_env_lookup(|key| match key {
            "AGENT_DESK_PORT" => Some("not-a-number".to_string()),
            _ => None,
        });
        assert_eq!(cfg_bad_port.port, DEFAULT_PORT);
    }

    #[test]
    fn validate_rejects_header_unsafe_tokens() {
        for bad in ["abc\rdef", "abc\ndef", "abc;HttpOnly", "\r\n"] {
            let cfg = ServerConfig {
                access_token: Some(bad.to_string()),
                ..Default::default()
            };
            assert!(cfg.validate().is_err(), "expected error for token {bad:?}");
        }

        let ok_token = ServerConfig {
            access_token: Some("pin-1234=ok".to_string()),
            ..Default::default()
        };
        assert!(ok_token.validate().is_ok());

        let blank_token = ServerConfig {
            access_token: Some("   ".to_string()),
            ..Default::default()
        };
        assert!(!blank_token.has_auth_token());
        assert_eq!(blank_token.normalized_access_token(), None);
        assert!(blank_token.validate().is_ok());
    }

    #[test]
    fn validate_for_bind_controls_ephemeral_port_and_still_checks_host_and_token() {
        let ephemeral = ServerConfig {
            port: 0,
            ..Default::default()
        };
        assert!(ephemeral.validate().is_err());
        assert!(ephemeral.validate_for_bind(false).is_err());
        assert!(ephemeral.validate_for_bind(true).is_ok());

        let bad_host = ServerConfig {
            host: "   ".to_string(),
            port: 0,
            ..Default::default()
        };
        assert!(bad_host.validate_for_bind(true).is_err());

        let bad_token = ServerConfig {
            port: 0,
            access_token: Some("bad;token".to_string()),
            ..Default::default()
        };
        assert!(bad_token.validate_for_bind(true).is_err());
    }

    #[test]
    fn local_url_for_port_formats_override_port() {
        let wildcard = ServerConfig {
            host: "0.0.0.0".to_string(),
            port: 0,
            ..Default::default()
        };
        assert_eq!(wildcard.local_url_for_port(54321), "http://localhost:54321");

        let ipv6 = ServerConfig {
            host: "::1".to_string(),
            port: 0,
            ..Default::default()
        };
        assert_eq!(ipv6.local_url_for_port(54321), "http://[::1]:54321");
    }

    #[test]
    fn server_runtime_status_represents_running_and_failed_states() {
        let running = ServerRuntimeStatus::Running {
            local_url: "http://localhost:7420".to_string(),
            bind_addr: "0.0.0.0:7420".to_string(),
            auth_enabled: true,
        };
        let failed = ServerRuntimeStatus::Failed("address in use".to_string());
        assert_ne!(running, failed);
    }

    #[test]
    fn ls_permission_poller_defaults_off_and_env_toggle_works() {
        assert!(!ServerConfig::default().enable_ls_permission_poller);
        assert!(ServerConfig::from_env_lookup(|_| None).enable_ls_permission_poller);
        for val in ["0", "false", "FALSE", "no", "off", " 0 "] {
            let cfg = ServerConfig::from_env_lookup(|k| {
                (k == "AGENT_DESK_LS_POLL").then(|| val.to_string())
            });
            assert!(
                !cfg.enable_ls_permission_poller,
                "expected AGENT_DESK_LS_POLL={val:?} to disable poller"
            );
        }
        let enabled =
            ServerConfig::from_env_lookup(|k| (k == "AGENT_DESK_LS_POLL").then(|| "1".to_string()));
        assert!(enabled.enable_ls_permission_poller);
    }

    #[test]
    fn from_env_lookup_reads_roots_name_and_tunnel_flags() {
        let cfg = ServerConfig::from_env_lookup(|k| match k {
            "HOME" => Some("/Users/dev".to_string()),
            "AGENT_DESK_ROOTS" => Some(" ~/proj , /opt/repos ".to_string()),
            "AGENT_DESK_NAME" => Some("  Mac Mini Lab  ".to_string()),
            "AGENT_DESK_TUNNEL" => Some("true".to_string()),
            _ => None,
        });
        assert_eq!(
            cfg.allowed_roots,
            Some(vec![
                PathBuf::from("/Users/dev/proj"),
                PathBuf::from("/opt/repos"),
            ])
        );
        assert_eq!(cfg.node_name.as_deref(), Some("Mac Mini Lab"));
        assert!(cfg.auto_start_tunnel);
    }

    #[test]
    fn resolve_server_config_applies_default_persisted_env_cli_precedence() {
        let home = PathBuf::from("/Users/dev");
        let persisted = RemoteServerSettings {
            port: 8001,
            access_token: Some("db-pin".to_string()),
            node_name: "DB Mac".to_string(),
            allowed_roots: vec!["/db-root".to_string()],
            auto_start_tunnel: false,
        };
        let cli = ServerConfigOverrides {
            port: Some(9001),
            token: None,
            roots: None,
            name: Some("CLI Mac".to_string()),
            tunnel: true,
        };
        let resolved = resolve_server_config_with_precedence(
            Some(&persisted),
            |k| match k {
                "AGENT_DESK_TOKEN" => Some("env-pin".to_string()),
                "AGENT_DESK_PORT" => Some("8500".to_string()),
                _ => None,
            },
            &cli,
            Some(&home),
        );
        assert_eq!(resolved.port, 9001);
        assert_eq!(resolved.access_token.as_deref(), Some("env-pin"));
        assert_eq!(resolved.node_name.as_deref(), Some("CLI Mac"));
        assert_eq!(
            resolved.allowed_roots,
            Some(vec![PathBuf::from("/db-root")])
        );
        assert!(resolved.auto_start_tunnel);
    }
}
