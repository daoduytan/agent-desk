use agent_desk_core::AppInfo;

pub const DEFAULT_HOST: &str = "0.0.0.0";
pub const DEFAULT_PORT: u16 = 7420;

/// Configuration for the embedded HTTP/WebSocket server (implemented in Stage 3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: DEFAULT_HOST.to_string(),
            port: DEFAULT_PORT,
        }
    }
}

impl ServerConfig {
    /// Formats `<host>:<port>`, bracketing IPv6 literals when needed.
    pub fn bind_addr(&self) -> String {
        let host = format_host_for_addr(self.host.trim());
        format!("{host}:{}", self.port)
    }

    /// Formats a clickable local URL, normalizing wildcard bind hosts (`0.0.0.0`, `::`) to `localhost`.
    pub fn local_url(&self) -> String {
        let trimmed = self.host.trim();
        let display_host = match trimmed {
            "" | "0.0.0.0" | "::" | "[::]" => "localhost".to_string(),
            other => format_host_for_addr(other),
        };
        format!("http://{display_host}:{}", self.port)
    }

    /// Validates that `host` is non-empty and `port` is non-zero.
    pub fn validate(&self) -> Result<(), String> {
        if self.host.trim().is_empty() {
            return Err("server host must not be empty".to_string());
        }
        if self.port == 0 {
            return Err("server port must be between 1 and 65535".to_string());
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
        assert_eq!(cfg.bind_addr(), "0.0.0.0:7420");
        assert_eq!(cfg.local_url(), "http://localhost:7420");
        assert!(cfg.validate().is_ok());
    }

    #[test]
    fn local_url_handles_wildcard_and_ipv6_hosts() {
        let ipv6_any = ServerConfig {
            host: "::".into(),
            port: 8080,
        };
        assert_eq!(ipv6_any.local_url(), "http://localhost:8080");

        let ipv6_loopback = ServerConfig {
            host: "::1".into(),
            port: 8080,
        };
        assert_eq!(ipv6_loopback.local_url(), "http://[::1]:8080");
        assert_eq!(ipv6_loopback.bind_addr(), "[::1]:8080");

        let lan = ServerConfig {
            host: "127.0.0.1".into(),
            port: 7420,
        };
        assert_eq!(lan.local_url(), "http://127.0.0.1:7420");
    }

    #[test]
    fn validate_rejects_zero_port_and_blank_host() {
        let zero_port = ServerConfig {
            host: "0.0.0.0".into(),
            port: 0,
        };
        assert!(zero_port.validate().is_err());

        let blank_host = ServerConfig {
            host: "   ".into(),
            port: 7420,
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
}
