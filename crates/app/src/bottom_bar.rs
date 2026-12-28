//! Pure model and GPUI rendering for the full-width bottom status bar.

use std::path::Path;

use agent_desk_core::auto_approve::AutoApproveScope;
use agent_desk_core::context_usage::{
    ContextUsageSource, SessionContextUsage, format_context_usage_badge,
};
use gpui::{Context, Div, FontWeight, Rgba, Stateful, div, prelude::*, px};

use crate::icons::{IconName, icon};
use crate::inbox_state::collect_needs_approval_items;
use crate::remote_access_state::SettingsTab;
use crate::shell_layout::RightPaneTab;
use crate::shortcuts::ShortcutActionId;
use crate::state::{ChatViewMode, WorkspaceState};
use crate::theme::{ThemeMode, ThemeTokens};
use crate::ui_kit;
use crate::view::AgentDeskView;

struct BottomBarContextTooltip {
    text: String,
    bg: Rgba,
    border: Rgba,
    fg: Rgba,
}

impl Render for BottomBarContextTooltip {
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

/// Height of the full-width bottom status bar.
pub const BOTTOM_BAR_HEIGHT: f32 = 28.0;
/// Height of the unified `Diff | Files` tab header inside the right split pane.
pub const RIGHT_PANE_TAB_BAR_HEIGHT: f32 = 30.0;

/// State of the active session's Auto approve chip in the bottom bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutoApproveChipState {
    pub label: &'static str,
    pub enabled: bool,
    pub inherited: bool,
    pub pending: bool,
}

/// Pure inputs required to build the bottom status bar model.
#[derive(Debug, Clone, PartialEq)]
pub struct BottomBarInput {
    pub sidebar_collapsed: bool,
    pub show_session_controls: bool,
    pub project_label: Option<String>,
    pub branch_label: Option<String>,
    pub diff_stats: Option<(usize, usize)>,
    pub need_you_count: usize,
    pub auto_approve: Option<AutoApproveChipState>,
    pub context_usage: Option<SessionContextUsage>,
    pub theme_mode: ThemeMode,
    pub app_version: &'static str,
    pub update_available: bool,
    pub right_pane_open: bool,
    pub right_pane_available: bool,
}

/// Computed display model for the bottom status bar.
#[derive(Debug, Clone, PartialEq)]
pub struct BottomBarModel {
    pub sidebar_collapsed: bool,
    pub project_label: Option<String>,
    pub branch_label: Option<String>,
    pub diff_stats: Option<(usize, usize)>,
    pub need_you_label: Option<String>,
    pub auto_approve: Option<AutoApproveChipState>,
    pub context_usage: Option<SessionContextUsage>,
    pub theme_label: &'static str,
    pub theme_mode: ThemeMode,
    pub version_label: String,
    pub update_available: bool,
    pub right_pane_open: bool,
    pub right_pane_available: bool,
}

/// Formats the "need you" attention count; hides `0` and caps above `99`.
pub fn format_need_you_label(count: usize) -> Option<String> {
    if count == 0 {
        None
    } else if count > 99 {
        Some("99+ need you".to_string())
    } else {
        Some(format!("{count} need you"))
    }
}

/// Human-readable label for the current theme mode.
pub fn theme_mode_label(mode: ThemeMode) -> &'static str {
    match mode {
        ThemeMode::Dark => "Dark",
        ThemeMode::Light => "Light",
    }
}

/// Ensures the displayed app version is prefixed with `v`.
pub fn format_version_label(version: &str) -> String {
    let trimmed = version.trim();
    if trimmed.starts_with('v') {
        trimmed.to_string()
    } else {
        format!("v{trimmed}")
    }
}

/// Builds the pure bottom status bar model from current UI inputs.
pub fn build_bottom_bar_model(input: BottomBarInput) -> BottomBarModel {
    let diff_stats = if input.show_session_controls {
        input.diff_stats.filter(|&(add, del)| add > 0 || del > 0)
    } else {
        None
    };

    BottomBarModel {
        sidebar_collapsed: input.sidebar_collapsed,
        project_label: input
            .show_session_controls
            .then_some(input.project_label)
            .flatten(),
        branch_label: input
            .show_session_controls
            .then_some(input.branch_label)
            .flatten(),
        diff_stats,
        need_you_label: format_need_you_label(input.need_you_count),
        auto_approve: if input.show_session_controls {
            input.auto_approve
        } else {
            None
        },
        context_usage: if input.show_session_controls {
            input.context_usage
        } else {
            None
        },
        theme_label: theme_mode_label(input.theme_mode),
        theme_mode: input.theme_mode,
        version_label: format_version_label(input.app_version),
        update_available: input.update_available,
        right_pane_open: input.show_session_controls && input.right_pane_open,
        right_pane_available: input.show_session_controls && input.right_pane_available,
    }
}

impl AgentDeskView {
    /// Builds the `BottomBarInput` snapshot from the live view state.
    pub(crate) fn bottom_bar_input(&self) -> (BottomBarInput, Option<(String, bool)>) {
        let is_tool_screen = matches!(
            self.state.chat_view_mode,
            ChatViewMode::Workflows
                | ChatViewMode::PullRequests
                | ChatViewMode::Extensions
                | ChatViewMode::Features
                | ChatViewMode::Subagent { .. }
        );
        let active_session = if is_tool_screen || self.state.new_session_draft.is_some() {
            None
        } else {
            self.state.active_session()
        };
        let show_session_controls = active_session.is_some();

        let (project_label, branch_label, diff_stats, auto_approve, aa_target) =
            if let Some(sess) = active_session {
                let project = (!sess.project_name.trim().is_empty())
                    .then(|| sess.project_name.trim().to_string());
                let summary = self
                    .state
                    .diff_by_session
                    .get(&sess.id)
                    .and_then(|st| st.summary.as_ref());
                let branch = summary
                    .filter(|s| s.is_git_repo && !s.branch.trim().is_empty())
                    .map(|s| s.branch.trim().to_string())
                    .or_else(|| {
                        let ws = sess.workspace_path.trim();
                        (!ws.is_empty()).then(|| {
                            Path::new(ws)
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or(ws)
                                .to_string()
                        })
                    });
                let stats = summary.map(|s| (s.total_additions, s.total_deletions));
                let session_direct = self
                    .state
                    .auto_approve
                    .sessions
                    .iter()
                    .any(|(k, &v)| v && k.trim() == sess.id.trim());
                let session_project =
                    (!sess.project_name.trim().is_empty()).then_some(sess.project_name.as_str());
                let auto_source = self
                    .state
                    .effective_auto_approve_source(&sess.id, session_project);
                let inherited = !session_direct && auto_source.is_some();
                let label = if self.auto_approve_pending {
                    "Updating..."
                } else {
                    crate::view::session_auto_approve_badge(session_direct, auto_source)
                };
                (
                    project,
                    branch,
                    stats,
                    Some(AutoApproveChipState {
                        label,
                        enabled: session_direct || inherited,
                        inherited,
                        pending: self.auto_approve_pending,
                    }),
                    Some((sess.id.clone(), session_direct)),
                )
            } else {
                (None, None, None, None, None)
            };

        let need_you_count = collect_needs_approval_items(&self.state).len();
        let sidebar_collapsed = match self.state.chat_view_mode {
            crate::state::ChatViewMode::PullRequests => self.state.gitforge.sidebar_collapsed,
            crate::state::ChatViewMode::Extensions => self.state.extensions.sidebar_collapsed,
            crate::state::ChatViewMode::Features => self.state.features.sidebar_collapsed,
            crate::state::ChatViewMode::Workflows => self.state.workflows.sidebar_collapsed,
            _ => self.state.sidebar_collapsed,
        };
        let input = BottomBarInput {
            sidebar_collapsed,
            show_session_controls,
            project_label,
            branch_label,
            diff_stats,
            need_you_count,
            auto_approve,
            context_usage: self.state.active_context_usage(),
            theme_mode: self.state.theme.mode,
            app_version: env!("CARGO_PKG_VERSION"),
            update_available: self.update_state.should_show_sidebar_badge(),
            right_pane_open: self.is_right_pane_open(),
            right_pane_available: show_session_controls,
        };
        (input, aa_target)
    }

    /// Renders the full-width 28px bottom status bar.
    pub(crate) fn render_bottom_bar(
        &self,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let (input, aa_target) = self.bottom_bar_input();
        let model = build_bottom_bar_model(input);
        let hover_bg = p.bg_raised;

        let sep = || {
            div()
                .w(px(1.0))
                .h(px(14.0))
                .flex_shrink_0()
                .bg(p.border_hairline)
        };

        // ----- Left group: toggle sidebar | project / branch / +add -del -----
        let toggle_sidebar_tip = self.shortcut_tooltip(
            if model.sidebar_collapsed {
                "Show sidebar"
            } else {
                "Hide sidebar"
            },
            ShortcutActionId::ToggleSidebar,
        );
        let toggle_sidebar_btn = ui_kit::with_tooltip(
            ui_kit::icon_button(
                "bottom-bar-toggle-sidebar-btn",
                if model.sidebar_collapsed {
                    IconName::PanelLeft
                } else {
                    IconName::PanelLeftClose
                },
                px(24.0),
                px(14.0),
                model.sidebar_collapsed,
                p,
            ),
            toggle_sidebar_tip,
            p,
        )
        .on_click(cx.listener(|this, _event, _window, cx| {
            this.toggle_sidebar(cx);
        }));

        let mut left = div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .min_w(px(0.0))
            .overflow_hidden()
            .child(toggle_sidebar_btn);

        let has_git_group = model.project_label.is_some()
            || model.branch_label.is_some()
            || model.diff_stats.is_some();
        if has_git_group {
            let mut git_btn = div()
                .id("bottom-bar-git-chip")
                .h(px(22.0))
                .px(px(6.0))
                .rounded(px(5.0))
                .min_w(px(0.0))
                .overflow_hidden()
                .flex()
                .items_center()
                .gap(px(6.0))
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.select_right_pane_tab(RightPaneTab::Diff, cx);
                }));

            if let Some(proj) = model.project_label {
                git_btn = git_btn
                    .child(ui_kit::status_dot(p.status_positive, px(6.0)))
                    .child(
                        div()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_primary)
                            .child(proj),
                    );
            }
            if let Some(branch) = model.branch_label {
                git_btn = git_btn
                    .child(icon(IconName::GitBranch, p.text_muted, px(12.0)))
                    .child(
                        div()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(11.5))
                            .text_color(p.text_secondary)
                            .child(branch),
                    );
            }
            if let Some((add, del)) = model.diff_stats {
                git_btn = git_btn
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family("Menlo")
                            .text_size(px(11.0))
                            .text_color(p.diff_add_ink)
                            .child(format!("+{add}")),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .font_family("Menlo")
                            .text_size(px(11.0))
                            .text_color(p.diff_del_ink)
                            .child(format!("-{del}")),
                    );
            }
            left = left.child(sep()).child(git_btn);
        }

        // ----- Center group: need you -----
        let mut center = div().flex().items_center().gap(px(6.0)).flex_shrink_0();
        if let Some(need_label) = model.need_you_label {
            center = center.child(
                div()
                    .id("bottom-bar-need-you-btn")
                    .h(px(22.0))
                    .px(px(7.0))
                    .rounded(px(5.0))
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .flex_shrink_0()
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.open_need_you_item(window, cx);
                    }))
                    .child(icon(IconName::AlertTriangle, p.accent_amber_ink, px(12.0)))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.accent_amber_ink)
                            .whitespace_nowrap()
                            .child(need_label),
                    ),
            );
        }

        // ----- Right group: Auto approve | context usage | theme | version | right pane toggle -----
        let mut right = div().flex().items_center().gap(px(6.0)).flex_shrink_0();
        if let Some(aa) = model.auto_approve
            && let Some((sid, direct_on)) = aa_target
        {
            let aa_color = if aa.pending {
                p.text_muted
            } else if aa.enabled {
                p.status_positive_ink
            } else {
                p.text_secondary
            };
            let aa_icon_color = if aa.enabled && !aa.pending {
                p.status_positive_ink
            } else {
                p.text_muted
            };
            right = right.child(
                div()
                    .id("bottom-bar-auto-approve-btn")
                    .h(px(22.0))
                    .px(px(7.0))
                    .rounded(px(5.0))
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .flex_shrink_0()
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover_bg))
                    .when(aa.inherited && !direct_on, |el| el.opacity(0.85))
                    .when(!aa.pending, |el| {
                        el.on_click(cx.listener(move |this, _event, _window, cx| {
                            this.toggle_auto_approve(
                                AutoApproveScope::Session,
                                Some(sid.clone()),
                                !direct_on,
                                cx,
                            );
                        }))
                    })
                    .child(icon(IconName::ShieldCheck, aa_icon_color, px(12.0)))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(aa_color)
                            .whitespace_nowrap()
                            .child(aa.label),
                    ),
            );
        }
        if let Some(usage) = model.context_usage {
            let label = format_context_usage_badge(&usage);
            let is_exact = usage.source == ContextUsageSource::Exact;
            let text_color = if is_exact {
                p.text_secondary
            } else {
                p.text_muted
            };
            let breakdown = WorkspaceState::format_context_usage_breakdown(&usage);
            let tooltip_bg = p.bg_card;
            let tooltip_border = p.border_strong;
            let tooltip_text = p.text_primary;
            right = right.child(
                div()
                    .id("bottom-bar-context-usage-pill")
                    .h(px(20.0))
                    .px(px(7.0))
                    .rounded_full()
                    .bg(p.bg_card)
                    .border_1()
                    .border_color(p.border_hairline)
                    .flex()
                    .items_center()
                    .text_size(px(11.0))
                    .text_color(text_color)
                    .whitespace_nowrap()
                    .flex_shrink_0()
                    .tooltip(move |_window, cx| {
                        let text = breakdown.clone();
                        cx.new(move |_| BottomBarContextTooltip {
                            text,
                            bg: tooltip_bg,
                            border: tooltip_border,
                            fg: tooltip_text,
                        })
                        .into()
                    })
                    .child(label),
            );
        }

        let theme_icon = match model.theme_mode {
            ThemeMode::Dark => IconName::Moon,
            ThemeMode::Light => IconName::Sun,
        };
        let theme_tip = self.shortcut_tooltip("Switch theme", ShortcutActionId::ToggleTheme);
        right = right.child(ui_kit::with_tooltip(
            div()
                .id("bottom-bar-theme-btn")
                .h(px(22.0))
                .px(px(6.0))
                .rounded(px(5.0))
                .flex()
                .items_center()
                .gap(px(5.0))
                .flex_shrink_0()
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.toggle_theme_mode(cx);
                }))
                .child(icon(theme_icon, p.text_secondary, px(12.0)))
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(p.text_secondary)
                        .whitespace_nowrap()
                        .child(model.theme_label),
                ),
            theme_tip,
            p,
        ));

        let mut version_btn = div()
            .id("bottom-bar-version-btn")
            .h(px(22.0))
            .px(px(6.0))
            .rounded(px(5.0))
            .flex()
            .items_center()
            .gap(px(4.0))
            .flex_shrink_0()
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .on_click(cx.listener(|this, _event, window, cx| {
                this.open_settings_modal(SettingsTab::General, window, cx);
            }))
            .child(
                div()
                    .font_family("Menlo")
                    .text_size(px(10.5))
                    .text_color(p.text_muted)
                    .whitespace_nowrap()
                    .child(model.version_label),
            );
        if model.update_available {
            version_btn = version_btn.child(ui_kit::status_dot(p.accent_primary, px(6.0)));
        }
        right = right.child(version_btn);

        if model.right_pane_available {
            let right_tip = self.shortcut_tooltip(
                if model.right_pane_open {
                    "Hide right pane"
                } else {
                    "Show Diff / Files pane"
                },
                ShortcutActionId::ToggleRightPane,
            );
            right = right.child(
                ui_kit::with_tooltip(
                    ui_kit::icon_button(
                        "bottom-bar-toggle-right-pane-btn",
                        if model.right_pane_open {
                            IconName::PanelRightClose
                        } else {
                            IconName::PanelRight
                        },
                        px(24.0),
                        px(14.0),
                        model.right_pane_open,
                        p,
                    ),
                    right_tip,
                    p,
                )
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.toggle_right_pane(cx);
                })),
            );
        }

        div()
            .id("app-bottom-bar")
            .h(px(BOTTOM_BAR_HEIGHT))
            .w_full()
            .flex_shrink_0()
            .bg(p.bg_deep)
            .border_t_1()
            .border_color(p.border_hairline)
            .px(px(8.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .child(left)
            .child(center)
            .child(right)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_desk_core::context_usage::ContextUsageSource;

    fn sample_input() -> BottomBarInput {
        BottomBarInput {
            sidebar_collapsed: false,
            show_session_controls: true,
            project_label: Some("agent-desk".to_string()),
            branch_label: Some("main".to_string()),
            diff_stats: Some((12, 3)),
            need_you_count: 2,
            auto_approve: Some(AutoApproveChipState {
                label: "Auto-approve",
                enabled: true,
                inherited: false,
                pending: false,
            }),
            context_usage: Some(SessionContextUsage {
                source: ContextUsageSource::Exact,
                input_tokens: 40_000,
                output_tokens: 2_000,
                reasoning_tokens: 0,
                cache_read_tokens: 0,
                total_tokens: 42_000,
                context_window_limit: Some(200_000),
                model: None,
                updated_at_ms: None,
            }),
            theme_mode: ThemeMode::Dark,
            app_version: "1.2.3",
            update_available: true,
            right_pane_open: false,
            right_pane_available: true,
        }
    }

    #[test]
    fn format_need_you_label_hides_zero_and_caps_above_99() {
        assert_eq!(format_need_you_label(0), None);
        assert_eq!(format_need_you_label(1), Some("1 need you".to_string()));
        assert_eq!(format_need_you_label(12), Some("12 need you".to_string()));
        assert_eq!(format_need_you_label(99), Some("99 need you".to_string()));
        assert_eq!(format_need_you_label(150), Some("99+ need you".to_string()));
    }

    #[test]
    fn theme_mode_label_returns_dark_or_light() {
        assert_eq!(theme_mode_label(ThemeMode::Dark), "Dark");
        assert_eq!(theme_mode_label(ThemeMode::Light), "Light");
    }

    #[test]
    fn format_version_label_prefixes_v() {
        assert_eq!(format_version_label("1.2.3"), "v1.2.3");
        assert_eq!(format_version_label("v1.2.3"), "v1.2.3");
        assert_eq!(format_version_label("  2.0.0 "), "v2.0.0");
    }

    #[test]
    fn build_model_hides_session_controls_when_unavailable() {
        let mut input = sample_input();
        input.show_session_controls = false;
        let model = build_bottom_bar_model(input);
        assert_eq!(model.project_label, None);
        assert_eq!(model.branch_label, None);
        assert_eq!(model.diff_stats, None);
        assert_eq!(model.auto_approve, None);
        assert_eq!(model.context_usage, None);
        assert!(!model.right_pane_available);
        assert_eq!(model.need_you_label, Some("2 need you".to_string()));
        assert_eq!(model.theme_label, "Dark");
        assert_eq!(model.version_label, "v1.2.3");
    }

    #[test]
    fn build_model_omits_zero_diff_stats() {
        let mut input = sample_input();
        input.diff_stats = Some((0, 0));
        let model = build_bottom_bar_model(input);
        assert_eq!(model.diff_stats, None);

        let mut input = sample_input();
        input.diff_stats = Some((12, 3));
        let model = build_bottom_bar_model(input);
        assert_eq!(model.diff_stats, Some((12, 3)));
    }
}
