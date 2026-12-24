//! Pure model and GPUI rendering for the full-width top bar and Tools dropdown.

use agent_desk_core::tunnel::TunnelState;
use agent_desk_core::workflow::WorkflowRunStatus;
use agent_desk_server::ServerRuntimeStatus;
use gpui::{Context, Div, MouseButton, Rgba, Stateful, WindowControlArea, div, prelude::*, px};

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

struct ContextUsageTooltip {
    text: String,
    bg: Rgba,
    border: Rgba,
    fg: Rgba,
}

impl Render for ContextUsageTooltip {
    fn render(&mut self, _window: &mut gpui::Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(10.0))
            .py(px(6.0))
            .rounded(px(6.0))
            .bg(self.bg)
            .border_1()
            .border_color(self.border)
            .text_size(px(11.0))
            .text_color(self.fg)
            .child(self.text.clone())
    }
}

/// Identifiers for the four tools exposed in the top-bar dropdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolMenuId {
    Features,
    Workflows,
    PullRequests,
    Extensions,
}

impl ToolMenuId {
    pub fn view_mode(self) -> ChatViewMode {
        match self {
            Self::Features => ChatViewMode::Features,
            Self::Workflows => ChatViewMode::Workflows,
            Self::PullRequests => ChatViewMode::PullRequests,
            Self::Extensions => ChatViewMode::Extensions,
        }
    }
}

/// Visual tone for the status dot on a tool item or the dropdown trigger.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolDotKind {
    None,
    Muted,
    Positive,
    Amber,
}

/// One row inside the top-bar Tools dropdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolMenuItem {
    pub id: ToolMenuId,
    pub label: &'static str,
    pub icon: IconName,
    pub active: bool,
    pub dot: ToolDotKind,
    pub count_label: Option<String>,
}

/// Pure inputs needed to compute the top-bar Tools trigger and menu rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopBarToolsInput {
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

/// Computed state for the top-bar Tools trigger and dropdown menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopBarToolsModel {
    pub trigger_label: &'static str,
    pub trigger_active: bool,
    pub items: [ToolMenuItem; 4],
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

/// Builds the top-bar Tools dropdown model from current workspace flags.
pub fn build_top_bar_tools_model(input: TopBarToolsInput) -> TopBarToolsModel {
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
    let trigger_active = feat_active || wf_active || pr_active || ext_active;

    TopBarToolsModel {
        trigger_label: "…",
        trigger_active,
        items: [
            ToolMenuItem {
                id: ToolMenuId::Features,
                label: "Features",
                icon: IconName::Layers,
                active: feat_active,
                dot: feat_dot,
                count_label: (input.active_feature_count > 0)
                    .then(|| input.active_feature_count.to_string()),
            },
            ToolMenuItem {
                id: ToolMenuId::Workflows,
                label: "Workflows",
                icon: IconName::Workflow,
                active: wf_active,
                dot: wf_dot,
                count_label: (input.active_workflow_runs > 0)
                    .then(|| input.active_workflow_runs.to_string()),
            },
            ToolMenuItem {
                id: ToolMenuId::PullRequests,
                label: "PR / MR",
                icon: IconName::GitPullRequest,
                active: pr_active,
                dot: ToolDotKind::None,
                count_label: format_pr_badge(input.open_pr_count),
            },
            ToolMenuItem {
                id: ToolMenuId::Extensions,
                label: "Extensions",
                icon: IconName::Blocks,
                active: ext_active,
                dot: ToolDotKind::None,
                count_label: None,
            },
        ],
    }
}

/// Computes the destination view mode when clicking a dropdown item.
/// Clicking the currently active tool toggles back to `ChatViewMode::Chat`.
pub fn resolve_tool_click(current: ChatViewMode, target: ToolMenuId) -> ChatViewMode {
    let dest = target.view_mode();
    if current == dest {
        ChatViewMode::Chat
    } else {
        dest
    }
}

/// Returns `true` when `Escape` should dismiss the top-bar Tools dropdown.
///
/// Only active while no modal is open so `Escape` never gets swallowed by a
/// hidden dropdown behind an open modal.
pub fn should_dismiss_tools_dropdown_on_escape(
    active_modal: &ActiveModal,
    tools_dropdown_open: bool,
) -> bool {
    *active_modal == ActiveModal::None && tools_dropdown_open
}

/// Computes the trailing element order for a Tools dropdown row so the active
/// checkmark always sits flush at the right edge after status dot and count.
pub fn tool_row_trailing_order(has_dot: bool, has_count: bool, active: bool) -> Vec<&'static str> {
    let mut order = Vec::with_capacity(3);
    if has_dot {
        order.push("dot");
    }
    if has_count {
        order.push("count");
    }
    if active {
        order.push("check");
    }
    order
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
    pub(crate) fn top_bar_tools_model(&self) -> TopBarToolsModel {
        let has_waiting_checkpoint = self
            .state
            .workflows
            .runs
            .iter()
            .any(|run| run.status == WorkflowRunStatus::WaitingCheckpoint);
        let feat_summary =
            crate::feature_state::top_bar_feature_indicators(&self.state.features.features);
        build_top_bar_tools_model(TopBarToolsInput {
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

    pub(crate) fn activate_top_bar_tool(
        &mut self,
        tool_id: ToolMenuId,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        self.state.tools_dropdown_open = false;
        self.menu_nav_index = None;
        let dest = resolve_tool_click(self.state.chat_view_mode.clone(), tool_id);
        if dest == ChatViewMode::Chat {
            self.handle_set_chat_view_mode(ChatViewMode::Chat, cx);
        } else {
            match tool_id {
                ToolMenuId::Features => {
                    self.handle_open_features(None, window, cx);
                }
                ToolMenuId::Workflows => {
                    self.handle_open_workflows(WorkflowTab::Runs, None, window, cx);
                }
                ToolMenuId::PullRequests => {
                    self.open_pull_requests_view(true, cx);
                }
                ToolMenuId::Extensions => {
                    self.open_extensions_view(self.state.extensions.active_tab, false, cx);
                }
            }
        }
        cx.notify();
    }

    /// Full-width 38px top bar hosting the always-visible macOS traffic-light
    /// space, Toggle Sidebar, drag region, `…` Tools menu, and Settings.
    pub(crate) fn render_top_bar(&self, p: &ThemeTokens, cx: &mut Context<Self>) -> Div {
        let collapsed = self.state.sidebar_collapsed;

        let toggle_sidebar_btn = ui_kit::icon_button(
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
        )
        .on_click(cx.listener(|this, _event, _window, cx| {
            this.toggle_sidebar(cx);
        }));

        let tools_model = self.top_bar_tools_model();
        let tools_open = self.state.tools_dropdown_open;
        let tools_lit = tools_model.trigger_active || tools_open;
        let feat_item = &tools_model.items[0];
        let feat_dot_color = tool_dot_color(feat_item.dot, p);
        let feat_pill_active = feat_item.active;
        let mut features_btn = div()
            .id("top-bar-features-btn")
            .h(px(24.0))
            .px(px(8.0))
            .rounded(px(6.0))
            .flex()
            .items_center()
            .gap(px(5.0))
            .flex_shrink_0()
            .cursor_pointer()
            .bg(if feat_pill_active {
                p.bg_raised
            } else {
                p.bg_card
            })
            .border_1()
            .border_color(if feat_pill_active {
                p.accent_primary
            } else {
                p.border_hairline
            })
            .hover(|s| {
                if feat_pill_active {
                    s
                } else {
                    s.bg(p.bg_hover).border_color(p.border_strong)
                }
            })
            .child(crate::icons::icon(
                IconName::Layers,
                if feat_pill_active {
                    p.text_primary
                } else {
                    p.text_secondary
                },
                px(13.0),
            ))
            .child(
                div()
                    .text_size(px(11.5))
                    .font_weight(if feat_pill_active {
                        gpui::FontWeight::SEMIBOLD
                    } else {
                        gpui::FontWeight::MEDIUM
                    })
                    .text_color(if feat_pill_active {
                        p.text_primary
                    } else {
                        p.text_secondary
                    })
                    .child("Features"),
            )
            .on_click(cx.listener(|this, _event, window, cx| {
                this.activate_top_bar_tool(ToolMenuId::Features, window, cx);
            }));
        if let Some(color) = feat_dot_color {
            features_btn = features_btn.child(ui_kit::status_dot(color, px(6.0)));
        }
        if let Some(count) = feat_item.count_label.clone() {
            features_btn = features_btn.child(
                div()
                    .font_family("Menlo")
                    .text_size(px(10.5))
                    .text_color(p.text_muted)
                    .child(count),
            );
        }

        let tools_btn = ui_kit::icon_button(
            "top-bar-tools-btn",
            IconName::MoreHorizontal,
            px(26.0),
            px(15.0),
            tools_lit,
            p,
        )
        .on_mouse_down(MouseButton::Left, |_, _, cx| {
            cx.stop_propagation();
        })
        .on_click(cx.listener(|this, _event, window, cx| {
            this.state.tools_dropdown_open = !this.state.tools_dropdown_open;
            this.menu_nav_index = None;
            if this.state.tools_dropdown_open {
                this.close_sidebar_popover(cx);
                this.close_inbox_overlays(cx);
                this.state.close_header_popover();
                this.handle_close_composer_pickers(cx);
                window.focus(&this.focus_handle);
            }
            cx.notify();
        }));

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
        let mut settings_btn = div().relative().flex_shrink_0().child(
            ui_kit::icon_button(
                "top-bar-settings-btn",
                IconName::Settings,
                px(26.0),
                px(15.0),
                settings_active,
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

        let context_usage_pill = self.state.active_context_usage().map(|usage| {
            let label = agent_desk_core::context_usage::format_context_usage_badge(&usage);
            let is_exact =
                usage.source == agent_desk_core::context_usage::ContextUsageSource::Exact;
            let text_color = if is_exact {
                p.text_secondary
            } else {
                p.text_muted
            };
            let breakdown = crate::state::WorkspaceState::format_context_usage_breakdown(&usage);
            let tooltip_bg = p.bg_card;
            let tooltip_border = p.border_strong;
            let tooltip_text = p.text_primary;
            div()
                .id("top-bar-context-usage-pill")
                .h(px(22.0))
                .px(px(8.0))
                .flex()
                .items_center()
                .rounded_full()
                .bg(p.bg_card)
                .border_1()
                .border_color(p.border_hairline)
                .text_size(px(11.0))
                .text_color(text_color)
                .whitespace_nowrap()
                .flex_shrink_0()
                .tooltip(move |_window, cx| {
                    let text = breakdown.clone();
                    cx.new(move |_| ContextUsageTooltip {
                        text,
                        bg: tooltip_bg,
                        border: tooltip_border,
                        fg: tooltip_text,
                    })
                    .into()
                })
                .child(label)
        });

        let mut right_controls = div().flex().items_center().gap(px(6.0)).flex_shrink_0();
        if let Some(pill) = context_usage_pill {
            right_controls = right_controls.child(pill);
        }
        right_controls = right_controls
            .child(features_btn)
            .child(tools_btn)
            .child(settings_btn);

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
            .child(right_controls)
    }

    /// Root-level overlay menu for the top-bar Tools dropdown.
    pub(crate) fn render_tools_dropdown_overlay(
        &self,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let model = self.top_bar_tools_model();
        let effective_shortcuts = resolve_effective_bindings(&self.state.shortcut_overrides);
        let mut menu = div()
            .id("top-bar-tools-menu")
            .absolute()
            .top(px(TITLEBAR_BAND_HEIGHT + 4.0))
            .right(px(42.0))
            .w(px(216.0))
            .p(px(4.0))
            .rounded(px(8.0))
            .bg(p.bg_card)
            .border_1()
            .border_color(p.border_strong)
            .shadow_lg()
            .flex()
            .flex_col()
            .gap(px(1.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            });

        for (idx, item) in model.items.into_iter().enumerate() {
            let dot_color = tool_dot_color(item.dot, p);
            let slots = tool_row_trailing_order(
                dot_color.is_some(),
                item.count_label.is_some(),
                item.active,
            );
            let shortcut_label = match item.id {
                ToolMenuId::Features => Some(ShortcutActionId::OpenFeatures),
                ToolMenuId::Workflows => Some(ShortcutActionId::OpenWorkflows),
                ToolMenuId::PullRequests => Some(ShortcutActionId::OpenPullRequests),
                ToolMenuId::Extensions => Some(ShortcutActionId::OpenExtensions),
            }
            .and_then(|action| {
                format_binding_mac(effective_shortcuts.get(&action).and_then(|o| o.as_deref()))
            });
            // Pass `checked: false` so we control trailing order: [dot] [count] [check] [kbd].
            let mut row = ui_kit::menu_item_row(
                gpui::ElementId::named_usize("top-bar-tool-item", idx),
                Some(item.icon),
                item.label,
                false,
                false,
                item.active,
                p,
            );
            if !slots.is_empty() || shortcut_label.is_some() {
                let mut trailing = div().flex().items_center().gap(px(5.0)).flex_shrink_0();
                for slot in slots {
                    match slot {
                        "dot" => {
                            if let Some(color) = dot_color {
                                trailing = trailing.child(ui_kit::status_dot(color, px(6.0)));
                            }
                        }
                        "count" => {
                            if let Some(count) = item.count_label.clone() {
                                trailing = trailing.child(
                                    div()
                                        .flex_shrink_0()
                                        .font_family("Menlo")
                                        .text_size(px(11.0))
                                        .text_color(p.text_muted)
                                        .child(count),
                                );
                            }
                        }
                        "check" => {
                            trailing = trailing.child(
                                icon(IconName::Check, p.text_muted, px(15.0)).flex_shrink_0(),
                            );
                        }
                        _ => {}
                    }
                }
                if let Some(label) = shortcut_label {
                    trailing = trailing.child(ui_kit::kbd_chip(label, p));
                }
                row = row.child(trailing);
            }
            let tool_id = item.id;
            let highlighted = self.menu_nav_index == Some(idx);
            row = ui_kit::with_menu_focus_highlight(row, highlighted, p).on_click(cx.listener(
                move |this, _event, window, cx| {
                    this.activate_top_bar_tool(tool_id, window, cx);
                },
            ));
            menu = menu.child(row);
        }

        div()
            .id("top-bar-tools-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    this.state.tools_dropdown_open = false;
                    this.menu_nav_index = None;
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .child(crate::motion::with_overlay_enter(
                menu,
                "anim-tools-dropdown",
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_pr_badge_hides_zero_and_caps_at_99_plus() {
        assert_eq!(format_pr_badge(0), None);
        assert_eq!(format_pr_badge(1), Some("1".to_string()));
        assert_eq!(format_pr_badge(99), Some("99".to_string()));
        assert_eq!(format_pr_badge(100), Some("99+".to_string()));
    }

    #[test]
    fn build_model_uses_ellipsis_trigger_and_four_items() {
        let model = build_top_bar_tools_model(TopBarToolsInput {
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
        assert_eq!(model.trigger_label, "…");
        assert!(!model.trigger_active);
        assert_eq!(model.items.len(), 4);
        assert_eq!(model.items[0].id, ToolMenuId::Features);
        assert_eq!(model.items[1].id, ToolMenuId::Workflows);
        assert_eq!(model.items[2].id, ToolMenuId::PullRequests);
        assert_eq!(model.items[3].id, ToolMenuId::Extensions);
        assert!(model.items.iter().all(|item| !item.active));
        assert!(model.items.iter().all(|item| item.count_label.is_none()));
    }

    #[test]
    fn top_bar_includes_features_tool_with_active_count_and_amber_dot() {
        let waiting = build_top_bar_tools_model(TopBarToolsInput {
            chat_view_mode: ChatViewMode::Features,
            features_offline: true,
            active_feature_count: 2,
            has_waiting_feature_confirm: true,
            has_running_feature: true,
            workflows_offline: false,
            active_workflow_runs: 0,
            has_waiting_checkpoint: false,
            open_pr_count: 0,
        });
        assert_eq!(waiting.items.len(), 4);
        assert!(waiting.trigger_active);
        assert_eq!(waiting.items[0].id, ToolMenuId::Features);
        assert!(waiting.items[0].active);
        assert_eq!(waiting.items[0].dot, ToolDotKind::Amber);
        assert_eq!(waiting.items[0].count_label.as_deref(), Some("2"));

        let running = build_top_bar_tools_model(TopBarToolsInput {
            chat_view_mode: ChatViewMode::Chat,
            features_offline: false,
            active_feature_count: 1,
            has_waiting_feature_confirm: false,
            has_running_feature: true,
            workflows_offline: false,
            active_workflow_runs: 0,
            has_waiting_checkpoint: false,
            open_pr_count: 0,
        });
        assert_eq!(running.items[0].dot, ToolDotKind::Positive);
        assert_eq!(running.items[0].count_label.as_deref(), Some("1"));

        let offline = build_top_bar_tools_model(TopBarToolsInput {
            chat_view_mode: ChatViewMode::Chat,
            features_offline: true,
            active_feature_count: 0,
            has_waiting_feature_confirm: false,
            has_running_feature: false,
            workflows_offline: false,
            active_workflow_runs: 0,
            has_waiting_checkpoint: false,
            open_pr_count: 0,
        });
        assert_eq!(offline.items[0].dot, ToolDotKind::Muted);
        assert_eq!(offline.items[0].count_label, None);
    }

    #[test]
    fn build_model_prioritizes_waiting_checkpoint_over_offline_and_active() {
        let waiting = build_top_bar_tools_model(TopBarToolsInput {
            chat_view_mode: ChatViewMode::Workflows,
            features_offline: false,
            active_feature_count: 0,
            has_waiting_feature_confirm: false,
            has_running_feature: false,
            workflows_offline: true,
            active_workflow_runs: 2,
            has_waiting_checkpoint: true,
            open_pr_count: 150,
        });
        assert_eq!(waiting.trigger_label, "…");
        assert!(waiting.trigger_active);
        assert_eq!(waiting.items[1].dot, ToolDotKind::Amber);
        assert_eq!(waiting.items[1].count_label.as_deref(), Some("2"));
        assert!(waiting.items[1].active);
        assert_eq!(waiting.items[2].count_label.as_deref(), Some("99+"));

        let offline = build_top_bar_tools_model(TopBarToolsInput {
            chat_view_mode: ChatViewMode::Chat,
            features_offline: false,
            active_feature_count: 0,
            has_waiting_feature_confirm: false,
            has_running_feature: false,
            workflows_offline: true,
            active_workflow_runs: 0,
            has_waiting_checkpoint: false,
            open_pr_count: 0,
        });
        assert_eq!(offline.items[1].dot, ToolDotKind::Muted);

        let running = build_top_bar_tools_model(TopBarToolsInput {
            chat_view_mode: ChatViewMode::PullRequests,
            features_offline: false,
            active_feature_count: 0,
            has_waiting_feature_confirm: false,
            has_running_feature: false,
            workflows_offline: false,
            active_workflow_runs: 3,
            has_waiting_checkpoint: false,
            open_pr_count: 4,
        });
        assert_eq!(running.trigger_label, "…");
        assert!(running.trigger_active);
        assert_eq!(running.items[1].dot, ToolDotKind::Positive);
        assert_eq!(running.items[2].count_label.as_deref(), Some("4"));
        assert!(running.items[2].active);
    }

    #[test]
    fn resolve_tool_click_toggles_active_tool_back_to_chat() {
        assert_eq!(
            resolve_tool_click(ChatViewMode::Chat, ToolMenuId::Features),
            ChatViewMode::Features
        );
        assert_eq!(
            resolve_tool_click(ChatViewMode::Features, ToolMenuId::Features),
            ChatViewMode::Chat
        );
        assert_eq!(
            resolve_tool_click(ChatViewMode::Chat, ToolMenuId::Workflows),
            ChatViewMode::Workflows
        );
        assert_eq!(
            resolve_tool_click(ChatViewMode::Workflows, ToolMenuId::Workflows),
            ChatViewMode::Chat
        );
        assert_eq!(
            resolve_tool_click(ChatViewMode::Workflows, ToolMenuId::Extensions),
            ChatViewMode::Extensions
        );
        assert_eq!(
            resolve_tool_click(ChatViewMode::Extensions, ToolMenuId::Extensions),
            ChatViewMode::Chat
        );
        assert_eq!(
            resolve_tool_click(ChatViewMode::PullRequests, ToolMenuId::PullRequests),
            ChatViewMode::Chat
        );
    }

    #[test]
    fn should_dismiss_tools_dropdown_on_escape_gates_on_no_active_modal() {
        assert!(!should_dismiss_tools_dropdown_on_escape(
            &ActiveModal::None,
            false
        ));
        assert!(should_dismiss_tools_dropdown_on_escape(
            &ActiveModal::None,
            true
        ));
        assert!(!should_dismiss_tools_dropdown_on_escape(
            &ActiveModal::Spotlight,
            true
        ));
        assert!(!should_dismiss_tools_dropdown_on_escape(
            &ActiveModal::Settings,
            true
        ));
    }

    #[test]
    fn open_modal_and_toggle_sidebar_clear_tools_dropdown_open() {
        use agent_desk_core::models::WorkspaceSnapshot;
        let mut state = crate::state::WorkspaceState::new(WorkspaceSnapshot::default());

        state.tools_dropdown_open = true;
        state.open_modal(ActiveModal::Spotlight);
        assert!(!state.tools_dropdown_open);

        state.tools_dropdown_open = true;
        state.open_modal(ActiveModal::Shortcuts);
        assert!(!state.tools_dropdown_open);

        state.tools_dropdown_open = true;
        state.open_modal(ActiveModal::Settings);
        assert!(!state.tools_dropdown_open);

        state.tools_dropdown_open = true;
        state.toggle_sidebar();
        assert!(!state.tools_dropdown_open);
    }

    #[test]
    fn tool_row_trailing_places_check_after_dot_and_count() {
        assert_eq!(
            tool_row_trailing_order(true, true, true),
            vec!["dot", "count", "check"]
        );
        assert_eq!(
            tool_row_trailing_order(false, true, true),
            vec!["count", "check"]
        );
        assert_eq!(tool_row_trailing_order(true, false, false), vec!["dot"]);
        assert_eq!(
            tool_row_trailing_order(false, false, false),
            Vec::<&str>::new()
        );
    }
}
