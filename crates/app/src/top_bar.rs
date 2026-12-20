//! Pure model and GPUI rendering for the full-width top bar and Tools dropdown.

use agent_desk_core::tunnel::TunnelState;
use agent_desk_core::workflow::WorkflowRunStatus;
use agent_desk_server::ServerRuntimeStatus;
use gpui::{
    Context, Div, FontWeight, MouseButton, Rgba, Stateful, WindowControlArea, div, prelude::*, px,
    rgba,
};

use crate::icons::{IconName, icon};
use crate::remote_access_state::SettingsTab;
use crate::shell_layout::{TITLEBAR_BAND_HEIGHT, TRAFFIC_LIGHT_RESERVED_WIDTH};
use crate::sidebar_view::{SettingsIndicator, settings_indicator};
use crate::state::{ActiveModal, ChatViewMode};
use crate::theme::ThemeTokens;
use crate::ui_kit;
use crate::view::AgentDeskView;
use crate::workflow_state::WorkflowTab;

/// Identifiers for the three tools exposed in the top-bar dropdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolMenuId {
    Workflows,
    PullRequests,
    Extensions,
}

impl ToolMenuId {
    pub fn view_mode(self) -> ChatViewMode {
        match self {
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
    pub workflows_offline: bool,
    pub active_workflow_runs: usize,
    pub has_waiting_checkpoint: bool,
    pub open_pr_count: usize,
}

/// Computed state for the top-bar Tools trigger and dropdown menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopBarToolsModel {
    pub trigger_label: &'static str,
    pub trigger_icon: IconName,
    pub trigger_active: bool,
    pub aggregate_dot: ToolDotKind,
    pub items: [ToolMenuItem; 3],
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
    let wf_dot = if input.has_waiting_checkpoint {
        ToolDotKind::Amber
    } else if input.workflows_offline {
        ToolDotKind::Muted
    } else if input.active_workflow_runs > 0 {
        ToolDotKind::Positive
    } else {
        ToolDotKind::None
    };

    let wf_active = input.chat_view_mode == ChatViewMode::Workflows;
    let pr_active = input.chat_view_mode == ChatViewMode::PullRequests;
    let ext_active = input.chat_view_mode == ChatViewMode::Extensions;

    let (trigger_label, trigger_icon, trigger_active) = if wf_active {
        ("Workflows", IconName::Workflow, true)
    } else if pr_active {
        ("PR / MR", IconName::GitPullRequest, true)
    } else if ext_active {
        ("Extensions", IconName::Blocks, true)
    } else {
        ("Tools", IconName::Layers, false)
    };

    TopBarToolsModel {
        trigger_label,
        trigger_icon,
        trigger_active,
        aggregate_dot: wf_dot,
        items: [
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
    fn top_bar_tools_model(&self) -> TopBarToolsModel {
        let has_waiting_checkpoint = self
            .state
            .workflows
            .runs
            .iter()
            .any(|run| run.status == WorkflowRunStatus::WaitingCheckpoint);
        build_top_bar_tools_model(TopBarToolsInput {
            chat_view_mode: self.state.chat_view_mode.clone(),
            workflows_offline: self.state.workflows.offline_unavailable,
            active_workflow_runs: self.state.active_workflow_runs_count(),
            has_waiting_checkpoint,
            open_pr_count: self.state.gitforge.open_pr_count,
        })
    }

    /// Full-width 38px top bar hosting macOS traffic-light space (when Sidebar
    /// is expanded), Toggle Sidebar, drag region, Tools dropdown, and Settings.
    pub(crate) fn render_top_bar(&self, p: &ThemeTokens, cx: &mut Context<Self>) -> Div {
        let collapsed = self.state.sidebar_collapsed;
        let left_pad = if collapsed {
            px(10.0)
        } else {
            px(TRAFFIC_LIGHT_RESERVED_WIDTH)
        };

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
        let trigger_bg = if tools_lit {
            p.bg_raised
        } else {
            rgba(0x0000_0000)
        };
        let trigger_border = if tools_lit {
            p.border_strong
        } else {
            rgba(0x0000_0000)
        };
        let trigger_ink = if tools_lit {
            p.text_primary
        } else {
            p.text_secondary
        };

        let mut tools_btn = div()
            .id("top-bar-tools-btn")
            .h(px(26.0))
            .px(px(8.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(trigger_border)
            .bg(trigger_bg)
            .flex()
            .items_center()
            .gap(px(5.0))
            .cursor_pointer()
            .hover(|style| style.bg(p.bg_hover))
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            })
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.state.tools_dropdown_open = !this.state.tools_dropdown_open;
                if this.state.tools_dropdown_open {
                    this.close_sidebar_popover(cx);
                    this.close_inbox_overlays(cx);
                }
                cx.notify();
            }))
            .child(icon(tools_model.trigger_icon, trigger_ink, px(14.0)).flex_shrink_0())
            .child(
                div()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(trigger_ink)
                    .child(tools_model.trigger_label),
            );
        if let Some(dot_color) = tool_dot_color(tools_model.aggregate_dot, p) {
            tools_btn = tools_btn.child(ui_kit::status_dot(dot_color, px(6.0)));
        }
        tools_btn =
            tools_btn.child(icon(IconName::ChevronDown, p.text_muted, px(13.0)).flex_shrink_0());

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

        div()
            .h(px(TITLEBAR_BAND_HEIGHT))
            .w_full()
            .flex_shrink_0()
            .bg(p.bg_deep)
            .border_b_1()
            .border_color(p.border_hairline)
            .pl(left_pad)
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
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .flex_shrink_0()
                    .child(tools_btn)
                    .child(settings_btn),
            )
    }

    /// Root-level overlay menu for the top-bar Tools dropdown.
    pub(crate) fn render_tools_dropdown_overlay(
        &self,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let model = self.top_bar_tools_model();
        let mut menu = div()
            .id("top-bar-tools-menu")
            .absolute()
            .top(px(TITLEBAR_BAND_HEIGHT + 4.0))
            .right(px(10.0))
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
            // Pass `checked: false` so we control trailing order: [dot] [count] [check].
            let mut row = ui_kit::menu_item_row(
                gpui::ElementId::named_usize("top-bar-tool-item", idx),
                Some(item.icon),
                item.label,
                false,
                false,
                item.active,
                p,
            );
            if !slots.is_empty() {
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
                row = row.child(trailing);
            }
            let tool_id = item.id;
            row = row.on_click(cx.listener(move |this, _event, window, cx| {
                this.state.tools_dropdown_open = false;
                let dest = resolve_tool_click(this.state.chat_view_mode.clone(), tool_id);
                if dest == ChatViewMode::Chat {
                    this.handle_set_chat_view_mode(ChatViewMode::Chat, cx);
                } else {
                    match tool_id {
                        ToolMenuId::Workflows => {
                            this.handle_open_workflows(WorkflowTab::Runs, None, window, cx);
                        }
                        ToolMenuId::PullRequests => {
                            this.open_pull_requests_view(true, cx);
                        }
                        ToolMenuId::Extensions => {
                            this.open_extensions_view(this.state.extensions.active_tab, false, cx);
                        }
                    }
                }
                cx.notify();
            }));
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
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .child(menu)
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
    fn build_model_defaults_to_idle_tools_trigger_and_three_items() {
        let model = build_top_bar_tools_model(TopBarToolsInput {
            chat_view_mode: ChatViewMode::Chat,
            workflows_offline: false,
            active_workflow_runs: 0,
            has_waiting_checkpoint: false,
            open_pr_count: 0,
        });
        assert_eq!(model.trigger_label, "Tools");
        assert_eq!(model.trigger_icon, IconName::Layers);
        assert!(!model.trigger_active);
        assert_eq!(model.aggregate_dot, ToolDotKind::None);
        assert_eq!(model.items.len(), 3);
        assert_eq!(model.items[0].id, ToolMenuId::Workflows);
        assert_eq!(model.items[1].id, ToolMenuId::PullRequests);
        assert_eq!(model.items[2].id, ToolMenuId::Extensions);
        assert!(model.items.iter().all(|item| !item.active));
        assert!(model.items.iter().all(|item| item.count_label.is_none()));
    }

    #[test]
    fn build_model_prioritizes_waiting_checkpoint_over_offline_and_active() {
        let waiting = build_top_bar_tools_model(TopBarToolsInput {
            chat_view_mode: ChatViewMode::Workflows,
            workflows_offline: true,
            active_workflow_runs: 2,
            has_waiting_checkpoint: true,
            open_pr_count: 150,
        });
        assert_eq!(waiting.trigger_label, "Workflows");
        assert_eq!(waiting.trigger_icon, IconName::Workflow);
        assert!(waiting.trigger_active);
        assert_eq!(waiting.aggregate_dot, ToolDotKind::Amber);
        assert_eq!(waiting.items[0].dot, ToolDotKind::Amber);
        assert_eq!(waiting.items[0].count_label.as_deref(), Some("2"));
        assert!(waiting.items[0].active);
        assert_eq!(waiting.items[1].count_label.as_deref(), Some("99+"));

        let offline = build_top_bar_tools_model(TopBarToolsInput {
            chat_view_mode: ChatViewMode::Chat,
            workflows_offline: true,
            active_workflow_runs: 0,
            has_waiting_checkpoint: false,
            open_pr_count: 0,
        });
        assert_eq!(offline.aggregate_dot, ToolDotKind::Muted);
        assert_eq!(offline.items[0].dot, ToolDotKind::Muted);

        let running = build_top_bar_tools_model(TopBarToolsInput {
            chat_view_mode: ChatViewMode::PullRequests,
            workflows_offline: false,
            active_workflow_runs: 3,
            has_waiting_checkpoint: false,
            open_pr_count: 4,
        });
        assert_eq!(running.trigger_label, "PR / MR");
        assert_eq!(running.trigger_icon, IconName::GitPullRequest);
        assert!(running.trigger_active);
        assert_eq!(running.aggregate_dot, ToolDotKind::Positive);
        assert_eq!(running.items[0].dot, ToolDotKind::Positive);
        assert_eq!(running.items[1].count_label.as_deref(), Some("4"));
        assert!(running.items[1].active);
    }

    #[test]
    fn resolve_tool_click_toggles_active_tool_back_to_chat() {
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
