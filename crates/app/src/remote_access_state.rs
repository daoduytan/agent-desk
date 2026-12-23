use std::path::Path;

use agent_desk_core::hooks::AntigravityHooksStatus;
use agent_desk_core::network::{AccessEndpoint, AccessUrlKind, access_url_priority};
use agent_desk_core::qr::{QrMatrix, build_phone_access_url};
use agent_desk_core::settings_store::{RemoteServerSettings, parse_roots_list};
use agent_desk_core::tunnel::TunnelState;
use agent_desk_server::LiveServerSettings;

use crate::icons::IconName;

/// Sidebar navigation group inside the unified Settings modal (mirrors Go `SettingsScreen`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsNavGroup {
    Workspace,
    Experience,
    Integrations,
}

impl SettingsNavGroup {
    pub const ALL: [Self; 3] = [Self::Workspace, Self::Experience, Self::Integrations];

    pub fn label(self) -> &'static str {
        match self {
            Self::Workspace => "WORKSPACE",
            Self::Experience => "ALERTS & INPUT",
            Self::Integrations => "INTEGRATIONS",
        }
    }

    pub fn tabs(self) -> &'static [SettingsTab] {
        match self {
            Self::Workspace => &[SettingsTab::General, SettingsTab::Agents],
            Self::Experience => &[SettingsTab::Notifications, SettingsTab::Voice],
            Self::Integrations => &[
                SettingsTab::Git,
                SettingsTab::Shortcuts,
                SettingsTab::RemoteAccess,
                SettingsTab::Server,
            ],
        }
    }
}

/// Tab inside the unified Settings modal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SettingsTab {
    #[default]
    General,
    Agents,
    Notifications,
    Voice,
    Git,
    Shortcuts,
    RemoteAccess,
    Server,
}

impl SettingsTab {
    #[cfg(test)]
    pub const ALL: [Self; 8] = [
        Self::General,
        Self::Agents,
        Self::Notifications,
        Self::Voice,
        Self::Git,
        Self::Shortcuts,
        Self::RemoteAccess,
        Self::Server,
    ];

    /// Short label shown in the Settings sidebar navigation.
    pub fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Agents => "Coding Agents",
            Self::Notifications => "Notifications",
            Self::Voice => "Voice",
            Self::Git => "Git Integration",
            Self::Shortcuts => "Keyboard Shortcuts",
            Self::RemoteAccess => "Remote Access & QR",
            Self::Server => "Server & Hooks",
        }
    }

    /// Heading shown in the active Settings pane header.
    pub fn title(self) -> &'static str {
        self.label()
    }

    /// Subtitle shown below the active Settings pane heading.
    pub fn description(self) -> &'static str {
        match self {
            Self::General => {
                "Appearance, command approvals, workspace defaults, and host system controls."
            }
            Self::Agents => {
                "Integrated coding agents, embedded logos, and discovered model catalogs."
            }
            Self::Notifications => {
                "macOS desktop alerts when Agent Desk is unfocused, plus Mobile Web Push readiness."
            }
            Self::Voice => {
                "Spoken responses (macOS say), voice selection, and saved speech input preferences."
            }
            Self::Git => {
                "Connect GitHub or GitLab accounts and track pull requests across repositories."
            }
            Self::Shortcuts => {
                "Customize global key bindings for navigation, chat, and workspace panes."
            }
            Self::RemoteAccess => {
                "Pair your phone via QR code, copy LAN/Tailscale links, and manage ngrok HTTPS tunnel."
            }
            Self::Server => {
                "Access PIN, machine identity, listen port, allowed roots, and Antigravity hooks."
            }
        }
    }

    /// Lucide icon displayed next to the tab label in the sidebar navigation.
    pub fn icon(self) -> IconName {
        match self {
            Self::General => IconName::Sliders,
            Self::Agents => IconName::Terminal,
            Self::Notifications => IconName::Bell,
            Self::Voice => IconName::Mic,
            Self::Git => IconName::GitPullRequest,
            Self::Shortcuts => IconName::Command,
            Self::RemoteAccess => IconName::Smartphone,
            Self::Server => IconName::Server,
        }
    }
}

/// Pure UI state for the Settings modal (remote access QR, ngrok tunnel,
/// live server settings, Antigravity hooks, inline section toggles).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteAccessModalState {
    pub active_tab: SettingsTab,
    pub selected_kind: Option<AccessUrlKind>,
    pub embed_token_in_qr: bool,
    pub show_pin: bool,
    pub pin_draft: String,
    pub name_draft: String,
    pub port_draft: String,
    pub roots_draft: String,
    pub auto_start_tunnel_draft: bool,
    pub editing_workspace_dir: bool,
    pub show_add_git_account: bool,
    pub open_agent_model_picker: Option<agent_desk_core::models::AgentType>,
    pub expanded_install_agent: Option<agent_desk_core::models::AgentType>,
    pub agent_settings_error: Option<String>,
    pub saving: bool,
    pub tunnel_busy: bool,
    pub hooks_busy: bool,
    pub hooks_status: Option<AntigravityHooksStatus>,
    pub error: Option<String>,
    pub notice: Option<String>,
    pub port_restart_pending: bool,
}

impl Default for RemoteAccessModalState {
    fn default() -> Self {
        Self {
            active_tab: SettingsTab::General,
            selected_kind: None,
            embed_token_in_qr: true,
            show_pin: false,
            pin_draft: String::new(),
            name_draft: String::new(),
            port_draft: "7420".to_string(),
            roots_draft: String::new(),
            auto_start_tunnel_draft: false,
            editing_workspace_dir: false,
            show_add_git_account: false,
            open_agent_model_picker: None,
            expanded_install_agent: None,
            agent_settings_error: None,
            saving: false,
            tunnel_busy: false,
            hooks_busy: false,
            hooks_status: None,
            error: None,
            notice: None,
            port_restart_pending: false,
        }
    }
}

pub const AGENT_MODEL_LIST_MAX_HEIGHT_PX: f32 = 240.0;
const AGENT_MODEL_LIST_ROW_HEIGHT_ESTIMATE_PX: f32 = 29.0;
const AGENT_MODEL_LIST_MIN_THUMB_PX: f32 = 24.0;

/// Returns whether the Coding Agents default model list should occlude scroll
/// events so wheel/trackpad scrolling stays inside the dropdown instead of
/// bubbling to the outer Settings pane.
pub fn agent_model_list_should_occlude_scroll(row_count: usize, tracked_max_offset_y: f32) -> bool {
    if tracked_max_offset_y.is_finite() && tracked_max_offset_y > 0.5 {
        return true;
    }
    (row_count as f32) * AGENT_MODEL_LIST_ROW_HEIGHT_ESTIMATE_PX > AGENT_MODEL_LIST_MAX_HEIGHT_PX
}

/// Computes `(thumb_top_px, thumb_height_px)` for the Coding Agents default
/// model list scrollbar indicator. `offset_y` follows GPUI's convention
/// (`0.0` at top, negative when scrolled down).
pub fn agent_model_list_scrollbar_thumb(
    viewport_height_px: f32,
    max_offset_y_px: f32,
    offset_y_px: f32,
) -> Option<(f32, f32)> {
    if !viewport_height_px.is_finite()
        || !max_offset_y_px.is_finite()
        || viewport_height_px <= 0.0
        || max_offset_y_px <= 0.5
    {
        return None;
    }

    let content_height_px = viewport_height_px + max_offset_y_px;
    let raw_thumb_h = viewport_height_px * (viewport_height_px / content_height_px);
    let thumb_h = raw_thumb_h.clamp(
        AGENT_MODEL_LIST_MIN_THUMB_PX.min(viewport_height_px),
        viewport_height_px,
    );
    let max_thumb_top = (viewport_height_px - thumb_h).max(0.0);
    let scrolled_px = (-offset_y_px).clamp(0.0, max_offset_y_px);
    let progress = scrolled_px / max_offset_y_px;
    let thumb_top = progress * max_thumb_top;
    Some((thumb_top, thumb_h))
}

impl RemoteAccessModalState {
    /// Synchronizes form drafts from the server's active [`LiveServerSettings`].
    pub fn populate_from_live(&mut self, live: &LiveServerSettings, running_port: u16) {
        self.pin_draft = live.access_token.clone().unwrap_or_default();
        self.name_draft = live.node_name.clone();
        self.port_draft = live.configured_port.to_string();
        self.roots_draft = live
            .allowed_roots
            .as_deref()
            .map(|roots| {
                roots
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        self.auto_start_tunnel_draft = live.auto_start_tunnel;
        self.show_pin = false;
        self.error = None;
        self.notice = None;
        self.port_restart_pending = running_port > 0 && live.configured_port != running_port;
    }

    /// Returns the currently selected endpoint, falling back to the highest-priority available URL.
    pub fn selected_endpoint<'a>(
        &self,
        access_urls: &'a [AccessEndpoint],
    ) -> Option<&'a AccessEndpoint> {
        if let Some(kind) = self.selected_kind
            && let Some(matched) = access_urls.iter().find(|ep| ep.kind == kind)
        {
            return Some(matched);
        }
        access_urls
            .iter()
            .min_by_key(|ep| access_url_priority(ep.kind))
    }

    /// Computes the URL shown and copied for phone access, optionally embedding `?token=`.
    pub fn effective_qr_url(
        &self,
        access_urls: &[AccessEndpoint],
        active_token: Option<&str>,
    ) -> Option<String> {
        let ep = self.selected_endpoint(access_urls)?;
        Some(build_phone_access_url(
            &ep.url,
            active_token,
            self.embed_token_in_qr,
        ))
    }

    /// Encodes the effective phone URL into a square QR matrix.
    pub fn qr_matrix(
        &self,
        access_urls: &[AccessEndpoint],
        active_token: Option<&str>,
    ) -> Option<Result<QrMatrix, String>> {
        let url = self.effective_qr_url(access_urls, active_token)?;
        Some(QrMatrix::encode(&url))
    }

    /// Returns `true` when ngrok tunnel is active/starting/auto-start while no PIN is configured.
    pub fn should_warn_unprotected_tunnel(
        &self,
        tunnel_state: &TunnelState,
        active_token: Option<&str>,
    ) -> bool {
        let has_token = active_token.map(str::trim).is_some_and(|t| !t.is_empty());
        if has_token {
            return false;
        }
        self.auto_start_tunnel_draft
            || matches!(
                tunnel_state,
                TunnelState::Starting | TunnelState::Running { .. }
            )
    }

    /// Parses and validates the settings form drafts into a normalized [`RemoteServerSettings`].
    pub fn parse_form_to_settings(&self, home_dir: &Path) -> Result<RemoteServerSettings, String> {
        let trimmed_port = self.port_draft.trim();
        let port = trimmed_port
            .parse::<u16>()
            .map_err(|_| format!("Invalid port: '{trimmed_port}' (enter 1..=65535)."))?;
        let raw_settings = RemoteServerSettings {
            port,
            access_token: Some(self.pin_draft.clone()),
            node_name: self.name_draft.clone(),
            allowed_roots: parse_roots_list(&self.roots_draft),
            auto_start_tunnel: self.auto_start_tunnel_draft,
        };
        raw_settings.validate_and_normalize(home_dir)
    }

    /// Returns `true` when Antigravity hooks are installed for a different port than `target_port`.
    pub fn hooks_port_mismatch(&self, target_port: u16) -> bool {
        let Some(status) = self.hooks_status.as_ref() else {
            return false;
        };
        if !status.installed {
            return false;
        }
        matches!(status.configured_port, Some(port) if port != target_port)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn ep(kind: AccessUrlKind, label: &str, url: &str) -> AccessEndpoint {
        AccessEndpoint {
            kind,
            label: label.to_string(),
            url: url.to_string(),
        }
    }

    #[test]
    fn selected_endpoint_prefers_tunnel_then_tailscale_lan_bonjour_local_and_honors_choice() {
        let state = RemoteAccessModalState::default();
        let urls = vec![
            ep(AccessUrlKind::Local, "Local", "http://127.0.0.1:7420"),
            ep(AccessUrlKind::Bonjour, "Bonjour", "http://mac.local:7420"),
            ep(AccessUrlKind::Lan, "LAN", "http://192.168.1.5:7420"),
            ep(
                AccessUrlKind::Tailscale,
                "Tailscale",
                "http://100.64.0.9:7420",
            ),
            ep(
                AccessUrlKind::Tunnel,
                "Tunnel (ngrok)",
                "https://abc.ngrok-free.app",
            ),
        ];
        assert_eq!(
            state.selected_endpoint(&urls).map(|e| e.kind),
            Some(AccessUrlKind::Tunnel)
        );

        let mut picked = RemoteAccessModalState {
            selected_kind: Some(AccessUrlKind::Lan),
            ..Default::default()
        };
        assert_eq!(
            picked.selected_endpoint(&urls).map(|e| e.kind),
            Some(AccessUrlKind::Lan)
        );

        // If selected kind disappears (e.g. tunnel stopped), falls back to highest priority.
        picked.selected_kind = Some(AccessUrlKind::Tunnel);
        let no_tunnel = vec![urls[0].clone(), urls[2].clone()];
        assert_eq!(
            picked.selected_endpoint(&no_tunnel).map(|e| e.kind),
            Some(AccessUrlKind::Lan)
        );
    }

    #[test]
    fn effective_qr_url_and_matrix_embed_encoded_token_when_enabled() {
        let urls = vec![ep(
            AccessUrlKind::Tunnel,
            "Tunnel (ngrok)",
            "https://abc.ngrok-free.app",
        )];
        let mut state = RemoteAccessModalState::default();
        assert!(state.embed_token_in_qr);
        assert_eq!(
            state.effective_qr_url(&urls, Some("a+b=c&1")).as_deref(),
            Some("https://abc.ngrok-free.app?token=a%2Bb%3Dc%261")
        );
        let matrix = state
            .qr_matrix(&urls, Some("a+b=c&1"))
            .expect("some matrix")
            .expect("valid matrix");
        assert!(matrix.size >= 21);

        state.embed_token_in_qr = false;
        assert_eq!(
            state.effective_qr_url(&urls, Some("a+b=c&1")).as_deref(),
            Some("https://abc.ngrok-free.app")
        );
    }

    #[test]
    fn should_warn_unprotected_tunnel_triggers_only_without_active_token() {
        let mut state = RemoteAccessModalState::default();
        assert!(!state.should_warn_unprotected_tunnel(&TunnelState::Stopped, None));
        assert!(state.should_warn_unprotected_tunnel(&TunnelState::Starting, None));
        assert!(state.should_warn_unprotected_tunnel(
            &TunnelState::Running {
                public_url: "https://x.ngrok-free.app".to_string()
            },
            None
        ));
        assert!(!state.should_warn_unprotected_tunnel(
            &TunnelState::Running {
                public_url: "https://x.ngrok-free.app".to_string()
            },
            Some("AB23CD45")
        ));

        state.auto_start_tunnel_draft = true;
        assert!(state.should_warn_unprotected_tunnel(&TunnelState::Stopped, None));
        assert!(!state.should_warn_unprotected_tunnel(&TunnelState::Stopped, Some("AB23CD45")));
    }

    #[test]
    fn parse_form_to_settings_validates_port_pin_and_expands_roots() {
        let home = PathBuf::from("/Users/tester");
        let mut state = RemoteAccessModalState {
            pin_draft: "  PIN99  ".to_string(),
            name_draft: "  Mac Mini  ".to_string(),
            port_draft: "8420".to_string(),
            roots_draft: " ~/work , /opt/repos \n".to_string(),
            auto_start_tunnel_draft: true,
            ..Default::default()
        };
        let parsed = state.parse_form_to_settings(&home).unwrap();
        assert_eq!(parsed.port, 8420);
        assert_eq!(parsed.access_token.as_deref(), Some("PIN99"));
        assert_eq!(parsed.node_name, "Mac Mini");
        assert_eq!(
            parsed.allowed_roots,
            vec!["/Users/tester/work", "/opt/repos"]
        );
        assert!(parsed.auto_start_tunnel);

        state.port_draft = "0".to_string();
        assert!(state.parse_form_to_settings(&home).is_err());

        state.port_draft = "abc".to_string();
        let err = state.parse_form_to_settings(&home).unwrap_err();
        assert!(err.contains("Invalid port"), "unexpected error: {err}");

        state.port_draft = "7420".to_string();
        state.pin_draft = "bad;token".to_string();
        assert!(state.parse_form_to_settings(&home).is_err());
    }

    #[test]
    fn settings_tab_defaults_and_groups_match_go_settings_screen() {
        assert_eq!(SettingsTab::default(), SettingsTab::General);
        assert_eq!(
            SettingsNavGroup::ALL,
            [
                SettingsNavGroup::Workspace,
                SettingsNavGroup::Experience,
                SettingsNavGroup::Integrations,
            ]
        );
        assert_eq!(SettingsNavGroup::Workspace.label(), "WORKSPACE");
        assert_eq!(SettingsNavGroup::Experience.label(), "ALERTS & INPUT");
        assert_eq!(SettingsNavGroup::Integrations.label(), "INTEGRATIONS");
        assert_eq!(
            SettingsTab::ALL,
            [
                SettingsTab::General,
                SettingsTab::Agents,
                SettingsTab::Notifications,
                SettingsTab::Voice,
                SettingsTab::Git,
                SettingsTab::Shortcuts,
                SettingsTab::RemoteAccess,
                SettingsTab::Server,
            ]
        );
        assert_eq!(SettingsTab::General.label(), "General");
        assert_eq!(SettingsTab::Agents.label(), "Coding Agents");
        assert_eq!(SettingsTab::Notifications.label(), "Notifications");
        assert_eq!(SettingsTab::Voice.label(), "Voice");
        assert_eq!(SettingsTab::Git.label(), "Git Integration");
        assert_eq!(SettingsTab::Shortcuts.label(), "Keyboard Shortcuts");
        assert_eq!(SettingsTab::RemoteAccess.label(), "Remote Access & QR");
        assert_eq!(SettingsTab::Server.label(), "Server & Hooks");

        assert_eq!(
            SettingsNavGroup::Workspace.tabs(),
            &[SettingsTab::General, SettingsTab::Agents]
        );
        assert_eq!(
            SettingsNavGroup::Experience.tabs(),
            &[SettingsTab::Notifications, SettingsTab::Voice]
        );
        assert_eq!(
            SettingsNavGroup::Integrations.tabs(),
            &[
                SettingsTab::Git,
                SettingsTab::Shortcuts,
                SettingsTab::RemoteAccess,
                SettingsTab::Server,
            ]
        );
        for tab in SettingsTab::ALL {
            assert!(!tab.title().is_empty());
            assert!(!tab.description().is_empty());
        }
        let state = RemoteAccessModalState::default();
        assert_eq!(state.active_tab, SettingsTab::General);
        assert!(!state.editing_workspace_dir);
        assert!(!state.show_add_git_account);
    }

    #[test]
    fn hooks_port_mismatch_detects_installed_port_difference() {
        let mut state = RemoteAccessModalState::default();
        assert!(!state.hooks_port_mismatch(7420));

        state.hooks_status = Some(AntigravityHooksStatus {
            installed: false,
            configured_port: None,
            command_preview: None,
            hooks_path: PathBuf::from("/tmp/hooks.json"),
        });
        assert!(!state.hooks_port_mismatch(7420));

        state.hooks_status = Some(AntigravityHooksStatus {
            installed: true,
            configured_port: Some(7420),
            command_preview: Some("agent-desk hook PreToolUse".to_string()),
            hooks_path: PathBuf::from("/tmp/hooks.json"),
        });
        assert!(!state.hooks_port_mismatch(7420));
        assert!(state.hooks_port_mismatch(8420));
    }

    #[test]
    fn agent_model_list_scroll_helpers_detect_overflow_and_compute_thumb() {
        assert!(!agent_model_list_should_occlude_scroll(3, 0.0));
        assert!(agent_model_list_should_occlude_scroll(10, 0.0));
        assert!(agent_model_list_should_occlude_scroll(3, 42.0));

        assert_eq!(agent_model_list_scrollbar_thumb(240.0, 0.0, 0.0), None);
        assert_eq!(agent_model_list_scrollbar_thumb(0.0, 120.0, 0.0), None);

        let (top_start, height) =
            agent_model_list_scrollbar_thumb(240.0, 240.0, 0.0).expect("thumb expected");
        assert!((top_start - 0.0).abs() < 0.01);
        assert!((height - 120.0).abs() < 0.01);

        let (top_end, height_end) =
            agent_model_list_scrollbar_thumb(240.0, 240.0, -240.0).expect("thumb expected");
        assert!((height_end - 120.0).abs() < 0.01);
        assert!((top_end + height_end - 240.0).abs() < 0.01);

        // Very long list clamps thumb to minimum visible height.
        let (top_clamped, height_clamped) =
            agent_model_list_scrollbar_thumb(240.0, 4000.0, -9999.0).expect("thumb expected");
        assert!(height_clamped >= 24.0);
        assert!((top_clamped + height_clamped - 240.0).abs() < 0.01);
    }

    #[test]
    fn notifications_tab_description_covers_desktop_and_mobile_alerts() {
        let desc = SettingsTab::Notifications.description();
        assert!(desc.contains("macOS"));
        assert!(desc.contains("Web Push"));
    }
}
