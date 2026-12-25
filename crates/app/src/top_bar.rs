//! Pure model and GPUI rendering for the full-width top bar and centered navigation tabs.

use agent_desk_core::tunnel::TunnelState;
use agent_desk_core::workflow::WorkflowRunStatus;
use agent_desk_server::ServerRuntimeStatus;
use gpui::{Context, Div, FontWeight, Rgba, WindowControlArea, div, prelude::*, px};

use crate::icons::{IconName, icon};
use crate::remote_access_state::SettingsTab;
use crate::shell_layout::{TITLEBAR_BAND_HEIGHT, TRAFFIC_LIGHT_RESERVED_WIDTH};
use crate::shortcuts::{ShortcutActionId, format_binding_mac, resolve_effective_bindings};
use crate::sidebar_view::{SettingsIndicator, settings_indicator};
use crate::state::{ActiveModal, ChatViewMode};
use crate::theme::ThemeTokens;
use crate::ui_kit;
use crate::view::AgentDeskView;
use crate::workflow_state::WorkflowTab;

/// Identifiers for the five top-level navigation tabs in the centered top bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopBarTabId {
    Chat,
    Features,
    Workflows,
    PullRequests,
    Extensions,
}

impl TopBarTabId {
    pub fn shortcut_action(self) -> Option<ShortcutActionId> {
        match self {
            Self::Chat => None,
            Self::Features => Some(ShortcutActionId::OpenFeatures),
            Self::Workflows => Some(ShortcutActionId::OpenWorkflows),
            Self::PullRequests => Some(ShortcutActionId::OpenPullRequests),
            Self::Extensions => Some(ShortcutActionId::OpenExtensions),
        }
    }
}

/// Visual tone for the status dot on a navigation tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolDotKind {
    None,
    Muted,
    Positive,
    Amber,
}

/// One tab inside the centered top-bar navigation pill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopBarTabItem {
    pub id: TopBarTabId,
    pub label: &'static str,
    pub icon: IconName,
    pub active: bool,
    pub dot: ToolDotKind,
    pub count_label: Option<String>,
}

/// Pure inputs needed to compute the centered top-bar navigation tabs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopBarNavInput {
    pub chat_view_mode: ChatViewMode,
    pub features_offline: bool,
    pub active_feature_count: usize,
    pub has_waiting_feature_confirm: bool,
    pub has_running_feature: bool,
    pub workflows_offline: bool,
    pub active_workflow_runs: usize,
    pub has_waiting_checkpoint: bool,
    pub open_pr_count: usize,
}

/// Formats open PR/MR count for compact badges; hides `0` and caps above `99`.
pub fn format_pr_badge(count: usize) -> Option<String> {
    if count == 0 {
        None
    } else if count > 99 {
        Some("99+".to_string())
    } else {
        Some(count.to_string())
    }
}

/// Builds the five centered top-bar navigation tabs from current workspace flags.
pub fn build_top_bar_nav_tabs(input: TopBarNavInput) -> [TopBarTabItem; 5] {
    let feat_dot = if input.has_waiting_feature_confirm {
        ToolDotKind::Amber
    } else if input.features_offline {
        ToolDotKind::Muted
    } else if input.has_running_feature {
        ToolDotKind::Positive
    } else {
        ToolDotKind::None
    };

    let wf_dot = if input.has_waiting_checkpoint {
        ToolDotKind::Amber
    } else if input.workflows_offline {
        ToolDotKind::Muted
    } else if input.active_workflow_runs > 0 {
        ToolDotKind::Positive
    } else {
        ToolDotKind::None
    };

    let feat_active = input.chat_view_mode == ChatViewMode::Features;
    let wf_active = input.chat_view_mode == ChatViewMode::Workflows;
    let pr_active = input.chat_view_mode == ChatViewMode::PullRequests;
    let ext_active = input.chat_view_mode == ChatViewMode::Extensions;
    let chat_active = !(feat_active || wf_active || pr_active || ext_active);

    [
        TopBarTabItem {
            id: TopBarTabId::Chat,
            label: "Chat",
            icon: IconName::MessageSquare,
            active: chat_active,
            dot: ToolDotKind::None,
            count_label: None,
        },
        TopBarTabItem {
            id: TopBarTabId::Features,
            label: "Features",
            icon: IconName::Layers,
            active: feat_active,
            dot: feat_dot,
            count_label: (input.active_feature_count > 0)
                .then(|| input.active_feature_count.to_string()),
        },
        TopBarTabItem {
            id: TopBarTabId::Workflows,
            label: "Workflows",
            icon: IconName::Workflow,
            active: wf_active,
            dot: wf_dot,
            count_label: (input.active_workflow_runs > 0)
                .then(|| input.active_workflow_runs.to_string()),
        },
        TopBarTabItem {
            id: TopBarTabId::PullRequests,
            label: "PR / MR",
            icon: IconName::GitPullRequest,
            active: pr_active,
            dot: ToolDotKind::None,
            count_label: format_pr_badge(input.open_pr_count),
        },
        TopBarTabItem {
            id: TopBarTabId::Extensions,
            label: "Extensions",
            icon: IconName::Blocks,
            active: ext_active,
            dot: ToolDotKind::None,
            count_label: None,
        },
    ]
}

fn tool_dot_color(dot: ToolDotKind, p: &ThemeTokens) -> Option<Rgba> {
    match dot {
        ToolDotKind::None => None,
        ToolDotKind::Muted => Some(p.text_muted),
        ToolDotKind::Positive => Some(p.status_positive),
        ToolDotKind::Amber => Some(p.accent_amber),
    }
}

impl AgentDeskView {
    pub(crate) fn top_bar_nav_tabs(&self) -> [TopBarTabItem; 5] {
        let has_waiting_checkpoint = self
            .state
            .workflows
            .runs
            .iter()
            .any(|run| run.status == WorkflowRunStatus::WaitingCheckpoint);
        let feat_summary =
            crate::feature_state::top_bar_feature_indicators(&self.state.features.features);
        build_top_bar_nav_tabs(TopBarNavInput {
            chat_view_mode: self.state.chat_view_mode.clone(),
            features_offline: self.state.features.offline_unavailable,
            active_feature_count: feat_summary.active_count,
            has_waiting_feature_confirm: feat_summary.has_waiting_confirm,
            has_running_feature: feat_summary.has_running,
            workflows_offline: self.state.workflows.offline_unavailable,
            active_workflow_runs: self.state.active_workflow_runs_count(),
            has_waiting_checkpoint,
            open_pr_count: self.state.gitforge.open_pr_count,
        })
    }

    pub(crate) fn activate_top_bar_tab(
        &mut self,
        tab_id: TopBarTabId,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        self.menu_nav_index = None;
        match tab_id {
            TopBarTabId::Chat => {
                self.handle_set_chat_view_mode(ChatViewMode::Chat, cx);
            }
            TopBarTabId::Features => {
                self.handle_open_features(None, window, cx);
            }
            TopBarTabId::Workflows => {
                self.handle_open_workflows(WorkflowTab::Runs, None, window, cx);
            }
            TopBarTabId::PullRequests => {
                self.open_pull_requests_view(true, cx);
            }
            TopBarTabId::Extensions => {
                self.open_extensions_view(self.state.extensions.active_tab, false, cx);
            }
        }
        cx.notify();
    }

    /// Formats a tooltip label with the user's effective macOS shortcut hint.
    pub(crate) fn shortcut_tooltip(&self, label: &str, action: ShortcutActionId) -> String {
        let effective = resolve_effective_bindings(&self.state.shortcut_overrides);
        let hint = format_binding_mac(effective.get(&action).and_then(|o| o.as_deref()));
        ui_kit::format_tooltip_with_shortcut(label, hint.as_deref())
    }

    /// Full-width 38px top bar hosting the always-visible macOS traffic-light
    /// space, Toggle Sidebar, centered 5-tab navigation pill, drag spacers, and Settings.
    pub(crate) fn render_top_bar(&self, p: &ThemeTokens, cx: &mut Context<Self>) -> Div {
        let collapsed = self.state.sidebar_collapsed;

        let toggle_sidebar_tip = self.shortcut_tooltip(
            if collapsed {
                "Show sidebar"
            } else {
                "Hide sidebar"
            },
            ShortcutActionId::ToggleSidebar,
        );
        let toggle_sidebar_btn = ui_kit::with_tooltip(
            ui_kit::icon_button(
                "top-bar-toggle-sidebar-btn",
                if collapsed {
                    IconName::PanelLeft
                } else {
                    IconName::PanelLeftClose
                },
                px(26.0),
                px(15.0),
                collapsed,
                p,
            ),
            toggle_sidebar_tip,
            p,
        )
        .on_click(cx.listener(|this, _event, _window, cx| {
            this.toggle_sidebar(cx);
        }));

        let nav_tabs = self.top_bar_nav_tabs();
        let mut nav_bar = div()
            .id("top-bar-nav-tabs")
            .p(px(2.0))
            .rounded(px(8.0))
            .bg(p.bg_card)
            .border_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .gap(px(2.0))
            .flex_shrink_0();

        for (idx, tab) in nav_tabs.into_iter().enumerate() {
            let dot_color = tool_dot_color(tab.dot, p);
            let active = tab.active;
            let tab_id = tab.id;
            let tip = match tab.id.shortcut_action() {
                Some(action) => self.shortcut_tooltip(tab.label, action),
                None => tab.label.to_string(),
            };
            let mut btn = div()
                .id(gpui::ElementId::named_usize("top-bar-nav-tab", idx))
                .h(px(22.0))
                .px(px(8.0))
                .rounded(px(6.0))
                .flex()
                .items_center()
                .gap(px(5.0))
                .flex_shrink_0()
                .cursor_pointer()
                .bg(if active {
                    p.bg_raised
                } else {
                    gpui::rgba(0x0000_0000)
                })
                .border_1()
                .border_color(if active {
                    p.border_strong
                } else {
                    gpui::rgba(0x0000_0000)
                })
                .hover(|s| if active { s } else { s.bg(p.bg_hover) })
                .child(icon(
                    tab.icon,
                    if active {
                        p.text_primary
                    } else {
                        p.text_secondary
                    },
                    px(13.0),
                ))
                .child(
                    div()
                        .text_size(px(11.5))
                        .font_weight(if active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(if active {
                            p.text_primary
                        } else {
                            p.text_secondary
                        })
                        .whitespace_nowrap()
                        .child(tab.label),
                )
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.activate_top_bar_tab(tab_id, window, cx);
                }));
            if let Some(color) = dot_color {
                btn = btn.child(ui_kit::status_dot(color, px(6.0)));
            }
            if let Some(count) = tab.count_label {
                btn = btn.child(
                    div()
                        .font_family("Menlo")
                        .text_size(px(10.5))
                        .text_color(p.text_muted)
                        .child(count),
                );
            }
            nav_bar = nav_bar.child(ui_kit::with_tooltip(btn, tip, p));
        }

        let settings_active = self.state.active_modal == ActiveModal::Settings;
        let indicator = settings_indicator(
            matches!(self.server_status, ServerRuntimeStatus::Running { .. }),
            matches!(self.server_status, ServerRuntimeStatus::Failed(_)),
            self.keep_awake_enabled,
            self.state.auto_approve.global,
            matches!(self.tunnel_state, TunnelState::Running { .. }),
        );
        let indicator_color = match indicator {
            SettingsIndicator::Danger => p.status_negative,
            SettingsIndicator::Active => p.status_positive,
            SettingsIndicator::None => p.text_muted,
        };
        let settings_tip = self.shortcut_tooltip("Settings", ShortcutActionId::OpenSettings);
        let mut settings_btn = div().relative().flex_shrink_0().child(
            ui_kit::with_tooltip(
                ui_kit::icon_button(
                    "top-bar-settings-btn",
                    IconName::Settings,
                    px(26.0),
                    px(15.0),
                    settings_active,
                    p,
                ),
                settings_tip,
                p,
            )
            .on_click(cx.listener(|this, _event, window, cx| {
                this.open_settings_modal(SettingsTab::General, window, cx);
            })),
        );
        if indicator != SettingsIndicator::None {
            settings_btn = settings_btn.child(
                div()
                    .absolute()
                    .top(px(2.0))
                    .right(px(2.0))
                    .child(ui_kit::status_dot(indicator_color, px(6.0))),
            );
        }

        div()
            .h(px(TITLEBAR_BAND_HEIGHT))
            .w_full()
            .flex_shrink_0()
            .bg(p.bg_deep)
            .border_b_1()
            .border_color(p.border_hairline)
            .pl(px(TRAFFIC_LIGHT_RESERVED_WIDTH))
            .pr(px(10.0))
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(toggle_sidebar_btn)
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .window_control_area(WindowControlArea::Drag),
            )
            .child(nav_bar)
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .window_control_area(WindowControlArea::Drag),
            )
            .child(settings_btn)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_nav_tabs_returns_five_tabs_in_order() {
        let tabs = build_top_bar_nav_tabs(TopBarNavInput {
            chat_view_mode: ChatViewMode::Chat,
            features_offline: false,
            active_feature_count: 0,
            has_waiting_feature_confirm: false,
            has_running_feature: false,
            workflows_offline: false,
            active_workflow_runs: 0,
            has_waiting_checkpoint: false,
            open_pr_count: 0,
        });
        assert_eq!(tabs.len(), 5);
        assert_eq!(
            tabs.iter().map(|t| t.id).collect::<Vec<_>>(),
            vec![
                TopBarTabId::Chat,
                TopBarTabId::Features,
                TopBarTabId::Workflows,
                TopBarTabId::PullRequests,
                TopBarTabId::Extensions,
            ]
        );
        assert_eq!(
            tabs.iter().map(|t| t.label).collect::<Vec<_>>(),
            vec!["Chat", "Features", "Workflows", "PR / MR", "Extensions"]
        );
        assert_eq!(
            tabs.iter().map(|t| t.icon).collect::<Vec<_>>(),
            vec![
                IconName::MessageSquare,
                IconName::Layers,
                IconName::Workflow,
                IconName::GitPullRequest,
                IconName::Blocks,
            ]
        );
        assert!(tabs[0].active);
        assert!(tabs[1..].iter().all(|t| !t.active));
        assert!(tabs.iter().all(|t| t.dot == ToolDotKind::None));
        assert!(tabs.iter().all(|t| t.count_label.is_none()));
    }

    #[test]
    fn chat_tab_stays_active_for_diff_and_subagent_modes() {
        for mode in [
            ChatViewMode::Chat,
            ChatViewMode::Diff,
            ChatViewMode::Subagent {
                parent_session_id: "p".to_string(),
                subagent_id: "s".to_string(),
            },
        ] {
            let tabs = build_top_bar_nav_tabs(TopBarNavInput {
                chat_view_mode: mode,
                features_offline: false,
                active_feature_count: 0,
                has_waiting_feature_confirm: false,
                has_running_feature: false,
                workflows_offline: false,
                active_workflow_runs: 0,
                has_waiting_checkpoint: false,
                open_pr_count: 0,
            });
            assert!(tabs[0].active);
            assert!(tabs[1..].iter().all(|t| !t.active));
        }

        let feat_tabs = build_top_bar_nav_tabs(TopBarNavInput {
            chat_view_mode: ChatViewMode::Features,
            features_offline: false,
            active_feature_count: 0,
            has_waiting_feature_confirm: false,
            has_running_feature: false,
            workflows_offline: false,
            active_workflow_runs: 0,
            has_waiting_checkpoint: false,
            open_pr_count: 0,
        });
        assert!(!feat_tabs[0].active);
        assert!(feat_tabs[1].active);
    }

    #[test]
    fn features_and_workflows_dots_prioritize_amber_over_offline_and_running() {
        let waiting = build_top_bar_nav_tabs(TopBarNavInput {
            chat_view_mode: ChatViewMode::Workflows,
            features_offline: true,
            active_feature_count: 2,
            has_waiting_feature_confirm: true,
            has_running_feature: true,
            workflows_offline: true,
            active_workflow_runs: 3,
            has_waiting_checkpoint: true,
            open_pr_count: 150,
        });
        assert_eq!(waiting[1].dot, ToolDotKind::Amber);
        assert_eq!(waiting[1].count_label.as_deref(), Some("2"));
        assert_eq!(waiting[2].dot, ToolDotKind::Amber);
        assert_eq!(waiting[2].count_label.as_deref(), Some("3"));
        assert!(waiting[2].active);
        assert!(!waiting[0].active);
        assert_eq!(waiting[3].count_label.as_deref(), Some("99+"));

        let offline = build_top_bar_nav_tabs(TopBarNavInput {
            chat_view_mode: ChatViewMode::Chat,
            features_offline: true,
            active_feature_count: 0,
            has_waiting_feature_confirm: false,
            has_running_feature: false,
            workflows_offline: true,
            active_workflow_runs: 0,
            has_waiting_checkpoint: false,
            open_pr_count: 0,
        });
        assert_eq!(offline[1].dot, ToolDotKind::Muted);
        assert_eq!(offline[2].dot, ToolDotKind::Muted);

        let running = build_top_bar_nav_tabs(TopBarNavInput {
            chat_view_mode: ChatViewMode::Chat,
            features_offline: false,
            active_feature_count: 1,
            has_waiting_feature_confirm: false,
            has_running_feature: true,
            workflows_offline: false,
            active_workflow_runs: 4,
            has_waiting_checkpoint: false,
            open_pr_count: 7,
        });
        assert_eq!(running[1].dot, ToolDotKind::Positive);
        assert_eq!(running[2].dot, ToolDotKind::Positive);
        assert_eq!(running[3].count_label.as_deref(), Some("7"));
    }

    #[test]
    fn pr_badge_hides_zero_and_caps_above_99() {
        assert_eq!(format_pr_badge(0), None);
        assert_eq!(format_pr_badge(1), Some("1".to_string()));
        assert_eq!(format_pr_badge(99), Some("99".to_string()));
        assert_eq!(format_pr_badge(150), Some("99+".to_string()));
    }

    #[test]
    fn shortcut_action_maps_only_the_four_tool_tabs() {
        assert_eq!(TopBarTabId::Chat.shortcut_action(), None);
        assert_eq!(
            TopBarTabId::Features.shortcut_action(),
            Some(ShortcutActionId::OpenFeatures)
        );
        assert_eq!(
            TopBarTabId::Workflows.shortcut_action(),
            Some(ShortcutActionId::OpenWorkflows)
        );
        assert_eq!(
            TopBarTabId::PullRequests.shortcut_action(),
            Some(ShortcutActionId::OpenPullRequests)
        );
        assert_eq!(
            TopBarTabId::Extensions.shortcut_action(),
            Some(ShortcutActionId::OpenExtensions)
        );
    }
}
