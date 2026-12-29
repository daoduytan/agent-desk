pub mod acp;
pub mod agent_runtime;
pub mod agent_store;
pub mod antigravity;
pub mod antigravity_ls;
pub mod attachments;
pub mod auto_approve;
pub mod automation;
pub mod branch;
pub mod codex;
pub mod coding_agent_install;
pub mod coding_agent_quota;
pub mod coding_agents;
pub mod context_usage;
pub mod desktop_notifications;
pub mod editors;
pub mod extensions;
pub mod feature;
pub mod gitdiff;
pub mod gitforge;
pub mod gitops;
pub mod handoff;
pub mod hooks;
pub mod hub_reader;
pub mod keepawake;
pub mod message_order;
pub mod metadata;
pub mod model_catalog;
pub mod models;
pub mod network;
pub mod notifications;
pub mod projectfs;
pub mod projects;
pub mod qr;
pub mod questions;
pub mod reply_suggestions;
pub mod review_prompt;
pub mod scripts;
pub mod session_files;
pub mod settings_store;
pub mod shell_env;
pub mod skills;
pub mod spotlight;
pub mod streaming;
pub mod system_metrics;
pub mod time_parse;
pub mod tunnel;
pub mod updater;
pub mod voice;
pub mod workflow;
pub mod workspace;
pub mod workspace_files;
pub mod worktree;

use std::path::{Path, PathBuf};

use serde::Serialize;

/// Basic application identity and storage path metadata shared across crates.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppInfo {
    pub name: &'static str,
    pub version: &'static str,
    pub default_data_dir_name: &'static str,
}

impl Default for AppInfo {
    fn default() -> Self {
        Self {
            name: "Agent Desk",
            version: env!("CARGO_PKG_VERSION"),
            default_data_dir_name: ".agent-manager",
        }
    }
}

impl AppInfo {
    /// Returns the default data directory path under `home_dir`.
    pub fn default_data_dir(&self, home_dir: &Path) -> PathBuf {
        home_dir.join(self.default_data_dir_name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    #[test]
    fn default_app_info_matches_spec() {
        let info = AppInfo::default();
        assert_eq!(info.name, "Agent Desk");
        assert_eq!(info.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(info.default_data_dir_name, ".agent-manager");
    }

    #[test]
    fn default_data_dir_joins_home_cleanly() {
        let info = AppInfo::default();
        assert_eq!(
            info.default_data_dir(Path::new("/Users/dev")),
            PathBuf::from("/Users/dev/.agent-manager")
        );
        assert_eq!(
            info.default_data_dir(Path::new("/Users/dev/")),
            PathBuf::from("/Users/dev/.agent-manager")
        );
        assert_eq!(
            info.default_data_dir(Path::new("")),
            PathBuf::from(".agent-manager")
        );
    }
}
