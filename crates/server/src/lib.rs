mod attachments;
pub mod auth;
mod automation_bridge;
pub mod hook_bridge;
pub mod live;
pub mod ls_poller;
pub mod push;
pub mod routes;
pub mod runtime;
pub mod static_ui;
mod workflow_bridge;

use std::path::PathBuf;

use agent_desk_core::AppInfo;

pub use hook_bridge::{
    DEFAULT_HOOK_DECISION_TIMEOUT, HOOK_PERM_ID_PREFIX, HookBridge, HookDecision,
};
pub use ls_poller::{
    DEFAULT_LS_POLL_INTERVAL_MS, LsPermissionHooks, LsPermissionManager, LsPollStats,
    is_external_permission_id,
};
pub use agent_desk_core::antigravity_ls::is_ls_permission_id;
pub use push::{
    DEFAULT_VAPID_SUBJECT, PushPayload, PushSendReport, PushService, PushSubscription,
    PushSubscriptionKeys, VapidKeyPair,
};
pub use routes::{AppServerState, ServerUiEvent, StopSubagentOutcome, build_router};
pub use runtime::{
    EmbeddedServerHandle, start_embedded_server, start_embedded_server_on_ephemeral_port,
};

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
            enable_ls_permission_poller: false,
            ls_poll_interval_ms: DEFAULT_LS_POLL_INTERVAL_MS,
        }
    }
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

        cfg.enable_ls_permission_poller = match get("AGENT_DESK_LS_POLL")
            .as_deref()
            .map(str::trim)
            .map(|s| s.to_ascii_lowercase())
            .as_deref()
        {
            Some("0" | "false" | "no" | "off") => false,
            _ => true,
        };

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
        let enabled = ServerConfig::from_env_lookup(|k| {
            (k == "AGENT_DESK_LS_POLL").then(|| "1".to_string())
        });
        assert!(enabled.enable_ls_permission_poller);
    }
}
