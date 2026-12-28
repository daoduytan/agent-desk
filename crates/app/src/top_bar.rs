//! Pure model and GPUI rendering for the full-width top bar and centered navigation tabs.

use std::cmp::Reverse;
use std::collections::BTreeMap;

use agent_desk_core::coding_agent_quota::{
    CodingAgentQuota, QuotaKind, QuotaSeverity, agent_supports_quota, clamp_fraction,
    current_time_ms, format_bucket_label, format_compact_tokens, format_quota_percent,
    format_reset_time_relative, quota_min_remaining_fraction, quota_severity,
};
use agent_desk_core::coding_agents::{CodingAgentSettings, INTEGRATED_CODING_AGENTS};
use agent_desk_core::models::AgentType;
use agent_desk_core::tunnel::TunnelState;
use agent_desk_core::workflow::WorkflowRunStatus;
use agent_desk_server::ServerRuntimeStatus;
use gpui::{Context, Div, FontWeight, Rgba, WindowControlArea, div, prelude::*, px};

use crate::icons::{IconName, agent_logo, icon};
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
            label: "Conversation",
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

/// Maximum number of coding agent chips shown on the right side of the top bar.
pub const TOP_BAR_AGENT_LIMIT: usize = 4;

/// Visual quota/usage status badge for a coding agent chip in the top bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopBarQuotaBadge {
    Good,
    Warning,
    Critical,
    UsageStats,
    Refreshing,
    Unavailable,
    Unsupported,
}

/// Pure display model for one coding agent chip in the top bar strip.
#[derive(Debug, Clone, PartialEq)]
pub struct TopBarAgentChip {
    pub agent: AgentType,
    pub session_count: usize,
    pub is_default: bool,
    pub badge: TopBarQuotaBadge,
    pub min_remaining: Option<f64>,
}

/// Classifies an agent's quota snapshot into a top-bar badge tone.
pub fn classify_top_bar_quota_badge(
    agent: &AgentType,
    quota: Option<&CodingAgentQuota>,
    is_refreshing: bool,
) -> (TopBarQuotaBadge, Option<f64>) {
    if !agent_supports_quota(agent) {
        return (TopBarQuotaBadge::Unsupported, None);
    }

    match quota {
        Some(q) => match q.kind {
            QuotaKind::Quota => match quota_min_remaining_fraction(q) {
                Some(frac) => {
                    let badge = match quota_severity(frac) {
                        QuotaSeverity::Good => TopBarQuotaBadge::Good,
                        QuotaSeverity::Warning => TopBarQuotaBadge::Warning,
                        QuotaSeverity::Critical => TopBarQuotaBadge::Critical,
                    };
                    (badge, Some(frac))
                }
                None => (TopBarQuotaBadge::Unavailable, None),
            },
            QuotaKind::UsageStats => (TopBarQuotaBadge::UsageStats, None),
            QuotaKind::Unavailable => {
                if is_refreshing {
                    (TopBarQuotaBadge::Refreshing, None)
                } else {
                    (TopBarQuotaBadge::Unavailable, None)
                }
            }
        },
        None => {
            if is_refreshing {
                (TopBarQuotaBadge::Refreshing, None)
            } else {
                (TopBarQuotaBadge::Unavailable, None)
            }
        }
    }
}

/// Ranks enabled integrated coding agents for the top bar:
/// default agent first, then session count descending, then canonical order.
pub fn build_top_bar_agent_chips(
    settings: &CodingAgentSettings,
    session_agents: &[AgentType],
    quotas: &BTreeMap<String, CodingAgentQuota>,
    quotas_refreshing: bool,
    refreshing_agent: Option<&AgentType>,
    limit: usize,
) -> Vec<TopBarAgentChip> {
    if limit == 0 {
        return Vec::new();
    }

    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for agent in session_agents {
        if INTEGRATED_CODING_AGENTS.contains(agent) {
            let entry = counts.entry(agent.as_str()).or_insert(0);
            *entry = entry.saturating_add(1);
        }
    }

    let mut ranked: Vec<(usize, TopBarAgentChip)> = INTEGRATED_CODING_AGENTS
        .iter()
        .enumerate()
        .filter(|(_, agent)| !settings.disabled_agents.contains(agent))
        .map(|(canonical_idx, agent)| {
            let is_default = settings.default_agent == *agent;
            let session_count = counts.get(agent.as_str()).copied().unwrap_or(0);
            let is_refreshing =
                quotas_refreshing || refreshing_agent.is_some_and(|target| target == agent);
            let quota = quotas.get(agent.as_str());
            let (badge, min_remaining) = classify_top_bar_quota_badge(agent, quota, is_refreshing);
            (
                canonical_idx,
                TopBarAgentChip {
                    agent: agent.clone(),
                    session_count,
                    is_default,
                    badge,
                    min_remaining,
                },
            )
        })
        .collect();

    ranked.sort_by_key(|(canonical_idx, chip)| {
        (
            !chip.is_default,
            Reverse(chip.session_count),
            *canonical_idx,
        )
    });
    ranked.truncate(limit);
    ranked.into_iter().map(|(_, chip)| chip).collect()
}

fn quota_badge_color(badge: TopBarQuotaBadge, p: &ThemeTokens) -> Rgba {
    match badge {
        TopBarQuotaBadge::Good => p.status_positive,
        TopBarQuotaBadge::Warning => p.accent_amber,
        TopBarQuotaBadge::Critical => p.status_negative,
        TopBarQuotaBadge::UsageStats => p.accent_primary,
        TopBarQuotaBadge::Refreshing
        | TopBarQuotaBadge::Unavailable
        | TopBarQuotaBadge::Unsupported => p.text_muted,
    }
}

struct AgentQuotaTooltipView {
    chip: TopBarAgentChip,
    quota: Option<CodingAgentQuota>,
    is_refreshing: bool,
    theme: ThemeTokens,
    now_ms: i64,
}

impl Render for AgentQuotaTooltipView {
    fn render(&mut self, _window: &mut gpui::Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let p = &self.theme;
        let badge_color = quota_badge_color(self.chip.badge, p);
        let sessions_label = if self.chip.session_count == 1 {
            "1 session".to_string()
        } else {
            format!("{} sessions", self.chip.session_count)
        };

        let mut header_meta = div()
            .flex()
            .items_center()
            .gap(px(5.0))
            .flex_shrink_0()
            .child(
                div()
                    .text_size(px(10.5))
                    .text_color(p.text_muted)
                    .child(sessions_label),
            );
        if self.chip.is_default {
            header_meta = header_meta.child(
                div()
                    .px(px(4.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .bg(p.bg_raised)
                    .border_1()
                    .border_color(p.border_hairline)
                    .text_size(px(9.5))
                    .text_color(p.text_secondary)
                    .child("Default"),
            );
        }

        let mut card = div()
            .w(px(236.0))
            .bg(p.bg_card)
            .border_1()
            .border_color(p.border_strong)
            .rounded(px(8.0))
            .p(px(10.0))
            .shadow_md()
            .flex()
            .flex_col()
            .gap(px(7.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .min_w_0()
                            .child(agent_logo(&self.chip.agent, p.text_primary, px(14.0)))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .truncate()
                                    .child(self.chip.agent.display_name().to_string()),
                            )
                            .child(ui_kit::status_dot(badge_color, px(6.0))),
                    )
                    .child(header_meta),
            );

        match (self.chip.badge, &self.quota) {
            (
                TopBarQuotaBadge::Good | TopBarQuotaBadge::Warning | TopBarQuotaBadge::Critical,
                Some(q),
            ) if q.kind == QuotaKind::Quota && !q.groups.is_empty() => {
                for group in &q.groups {
                    let mut group_col = div().flex().flex_col().gap(px(5.0)).child(
                        div()
                            .text_size(px(10.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_secondary)
                            .child(group.name.clone()),
                    );
                    for bucket in &group.buckets {
                        let frac = clamp_fraction(bucket.remaining_fraction) as f32;
                        let fill_color = match quota_severity(bucket.remaining_fraction) {
                            QuotaSeverity::Good => p.status_positive,
                            QuotaSeverity::Warning => p.accent_amber,
                            QuotaSeverity::Critical => p.status_negative,
                        };
                        let reset_text = bucket
                            .reset_time
                            .as_deref()
                            .and_then(|ts| format_reset_time_relative(ts, self.now_ms));

                        let mut label_row = div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(p.text_muted)
                                    .truncate()
                                    .child(format_bucket_label(bucket)),
                            )
                            .child(
                                div()
                                    .font_family("Menlo")
                                    .text_size(px(10.5))
                                    .text_color(p.text_primary)
                                    .child(format_quota_percent(bucket.remaining_fraction)),
                            );
                        if let Some(reset) = reset_text {
                            label_row = label_row.child(
                                div()
                                    .text_size(px(9.5))
                                    .text_color(p.text_muted)
                                    .flex_shrink_0()
                                    .child(format!("· {reset}")),
                            );
                        }

                        let bar = div()
                            .w_full()
                            .h(px(4.0))
                            .rounded(px(2.0))
                            .bg(p.bg_raised)
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(gpui::relative(frac))
                                    .rounded(px(2.0))
                                    .bg(fill_color),
                            );

                        group_col = group_col.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.5))
                                .child(label_row)
                                .child(bar),
                        );
                    }
                    card = card.child(group_col);
                }
                if self.is_refreshing {
                    card = card.child(
                        div()
                            .text_size(px(10.0))
                            .text_color(p.text_muted)
                            .child("Refreshing…"),
                    );
                }
            }
            (TopBarQuotaBadge::UsageStats, Some(q)) => {
                if let Some(stats) = &q.usage_stats {
                    let total_tokens = stats
                        .input_tokens
                        .saturating_add(stats.output_tokens)
                        .saturating_add(stats.reasoning_tokens);
                    let row = |label: &'static str, value: String| {
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .text_size(px(10.5))
                            .child(div().text_color(p.text_muted).child(label))
                            .child(
                                div()
                                    .font_family("Menlo")
                                    .text_color(p.text_primary)
                                    .child(value),
                            )
                    };
                    card = card.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.text_secondary)
                                    .child(format!("Last {} days", stats.period_days.max(1))),
                            )
                            .child(row("Sessions", stats.sessions.to_string()))
                            .child(row("Prompts", stats.prompts.to_string()))
                            .child(row("Tokens", format_compact_tokens(total_tokens)))
                            .child(row("Cost", format!("${:.2}", stats.cost_usd.max(0.0)))),
                    );
                }
                if self.is_refreshing {
                    card = card.child(
                        div()
                            .text_size(px(10.0))
                            .text_color(p.text_muted)
                            .child("Refreshing…"),
                    );
                }
            }
            (TopBarQuotaBadge::Refreshing, _) => {
                card = card.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(p.text_muted)
                        .child("Refreshing quota…"),
                );
            }
            (TopBarQuotaBadge::Unsupported, _) => {
                card = card.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(p.text_muted)
                        .child("Quota not supported yet."),
                );
            }
            (TopBarQuotaBadge::Unavailable, maybe_q) => {
                let msg = maybe_q
                    .as_ref()
                    .and_then(|q| q.error.as_deref())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("Quota unavailable.");
                card = card.child(
                    div()
                        .text_size(px(10.5))
                        .text_color(p.text_muted)
                        .child(msg.to_string()),
                );
            }
            _ => {
                card = card.child(
                    div()
                        .text_size(px(10.5))
                        .text_color(p.text_muted)
                        .child("Quota unavailable."),
                );
            }
        }

        card.child(
            div()
                .pt(px(2.0))
                .border_t_1()
                .border_color(p.border_hairline)
                .text_size(px(10.0))
                .text_color(p.text_muted)
                .child("Click to manage in Settings → Coding Agents"),
        )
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
        self.state.notification_center.close();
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

    /// Compact right-side strip showing top ranked coding agents with quota
    /// status dots, rich hover tooltip cards, and a More button opening
    /// `Settings → Coding Agents`.
    pub(crate) fn render_top_bar_agent_strip(
        &self,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let session_agents: Vec<AgentType> = self
            .state
            .snapshot
            .sessions
            .iter()
            .map(|s| s.agent_type.clone())
            .collect();
        let chips = build_top_bar_agent_chips(
            &self.state.coding_agent_settings,
            &session_agents,
            &self.state.coding_agent_quotas,
            self.state.quotas_refreshing,
            self.state.refreshing_quota_agent.as_ref(),
            TOP_BAR_AGENT_LIMIT,
        );
        let now_ms = current_time_ms();
        let theme = *p;

        let mut strip = div()
            .id("top-bar-coding-agents")
            .p(px(2.0))
            .rounded(px(8.0))
            .bg(p.bg_card)
            .border_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .gap(px(2.0))
            .flex_shrink_0();

        for (idx, chip) in chips.into_iter().enumerate() {
            let dot_color = quota_badge_color(chip.badge, p);
            let agent = chip.agent.clone();
            let quota = self.state.quota_for(&agent).cloned();
            let is_refreshing = self.state.quotas_refreshing
                || self.state.refreshing_quota_agent.as_ref() == Some(&agent);

            let chip_btn = div()
                .id(gpui::ElementId::named_usize("top-bar-agent-chip", idx))
                .h(px(22.0))
                .px(px(5.0))
                .rounded(px(6.0))
                .flex()
                .items_center()
                .gap(px(3.5))
                .flex_shrink_0()
                .cursor_pointer()
                .hover(|s| s.bg(p.bg_hover))
                .child(agent_logo(&agent, p.text_secondary, px(13.0)))
                .child(ui_kit::status_dot(dot_color, px(5.5)))
                .on_click(cx.listener(move |this, _event, window, cx| {
                    this.open_settings_modal(SettingsTab::Agents, window, cx);
                }))
                .tooltip(move |_window, cx| {
                    let chip = chip.clone();
                    let quota = quota.clone();
                    cx.new(move |_| AgentQuotaTooltipView {
                        chip,
                        quota,
                        is_refreshing,
                        theme,
                        now_ms,
                    })
                    .into()
                });
            strip = strip.child(chip_btn);
        }

        let more_btn = div()
            .id("top-bar-coding-agents-more")
            .w(px(22.0))
            .h(px(22.0))
            .rounded(px(6.0))
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .cursor_pointer()
            .hover(|s| s.bg(p.bg_hover))
            .child(icon(IconName::MoreHorizontal, p.text_secondary, px(13.0)))
            .on_click(cx.listener(|this, _event, window, cx| {
                this.open_settings_modal(SettingsTab::Agents, window, cx);
            }));
        strip = strip.child(ui_kit::with_tooltip(more_btn, "Coding Agents & Quota", p));

        strip
    }

    /// Full-width 38px top bar hosting the always-visible macOS traffic-light
    /// space, centered 5-tab navigation pill, drag spacers, coding agent
    /// quota strip, and Settings.
    pub(crate) fn render_top_bar(&self, p: &ThemeTokens, cx: &mut Context<Self>) -> Div {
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

        let agent_strip = self.render_top_bar_agent_strip(p, cx);
        let notification_btn = self.render_top_bar_notification_button(p, cx);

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
            .child(agent_strip)
            .child(notification_btn)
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
            vec![
                "Conversation",
                "Features",
                "Workflows",
                "PR / MR",
                "Extensions"
            ]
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

    fn make_quota_with_fraction(
        fraction: f64,
    ) -> agent_desk_core::coding_agent_quota::CodingAgentQuota {
        use agent_desk_core::coding_agent_quota::{
            CodingAgentQuota, CodingAgentQuotaBucket, CodingAgentQuotaGroup, QuotaKind,
        };
        CodingAgentQuota {
            kind: QuotaKind::Quota,
            summary: None,
            description: None,
            groups: vec![CodingAgentQuotaGroup {
                name: "Primary".to_string(),
                description: None,
                buckets: vec![CodingAgentQuotaBucket {
                    id: "b1".to_string(),
                    name: "5h".to_string(),
                    window: Some("5h".to_string()),
                    remaining_fraction: fraction,
                    reset_time: None,
                    description: None,
                }],
            }],
            usage_stats: None,
            updated_at_ms: Some(1_000),
            error: None,
        }
    }

    fn make_usage_quota() -> agent_desk_core::coding_agent_quota::CodingAgentQuota {
        use agent_desk_core::coding_agent_quota::{
            CodingAgentQuota, CodingAgentUsageStats, QuotaKind,
        };
        CodingAgentQuota {
            kind: QuotaKind::UsageStats,
            summary: None,
            description: None,
            groups: Vec::new(),
            usage_stats: Some(CodingAgentUsageStats::default()),
            updated_at_ms: Some(1_000),
            error: None,
        }
    }

    #[test]
    fn agent_chips_prioritize_default_then_session_count_then_canonical_order() {
        use agent_desk_core::coding_agents::CodingAgentSettings;
        use agent_desk_core::models::AgentType;
        use std::collections::BTreeMap;

        let settings = CodingAgentSettings {
            default_agent: AgentType::Codex,
            disabled_agents: Vec::new(),
            default_models: BTreeMap::new(),
        };
        let session_agents = vec![
            AgentType::OpenCode,
            AgentType::OpenCode,
            AgentType::Cline,
            AgentType::Antigravity,
            AgentType::Antigravity,
            AgentType::Antigravity,
        ];
        let chips = build_top_bar_agent_chips(
            &settings,
            &session_agents,
            &BTreeMap::new(),
            false,
            None,
            TOP_BAR_AGENT_LIMIT,
        );
        assert_eq!(chips.len(), 4);
        assert_eq!(
            chips.iter().map(|c| c.agent.clone()).collect::<Vec<_>>(),
            vec![
                AgentType::Codex,
                AgentType::Antigravity,
                AgentType::OpenCode,
                AgentType::Cline,
            ]
        );
        assert_eq!(
            chips.iter().map(|c| c.session_count).collect::<Vec<_>>(),
            vec![0, 3, 2, 1]
        );
        assert!(chips[0].is_default);
        assert!(chips[1..].iter().all(|c| !c.is_default));
    }

    #[test]
    fn agent_chips_exclude_disabled_agents_and_respect_limit() {
        use agent_desk_core::coding_agents::CodingAgentSettings;
        use agent_desk_core::models::AgentType;
        use std::collections::BTreeMap;

        let settings = CodingAgentSettings {
            default_agent: AgentType::Codex,
            disabled_agents: vec![AgentType::Codex, AgentType::OpenCode],
            default_models: BTreeMap::new(),
        };
        let session_agents = vec![
            AgentType::OpenCode,
            AgentType::OpenCode,
            AgentType::Codex,
            AgentType::Cline,
        ];
        let chips =
            build_top_bar_agent_chips(&settings, &session_agents, &BTreeMap::new(), false, None, 3);
        assert_eq!(chips.len(), 3);
        assert_eq!(
            chips.iter().map(|c| c.agent.clone()).collect::<Vec<_>>(),
            vec![AgentType::Cline, AgentType::Antigravity, AgentType::Cursor]
        );
        assert!(chips.iter().all(|c| !c.is_default));

        let empty =
            build_top_bar_agent_chips(&settings, &session_agents, &BTreeMap::new(), false, None, 0);
        assert!(empty.is_empty());
    }

    #[test]
    fn classify_quota_badge_covers_all_states() {
        use agent_desk_core::coding_agent_quota::{CodingAgentQuota, QuotaKind};
        use agent_desk_core::models::AgentType;

        let good = make_quota_with_fraction(0.8);
        assert_eq!(
            classify_top_bar_quota_badge(&AgentType::Antigravity, Some(&good), false),
            (TopBarQuotaBadge::Good, Some(0.8))
        );
        let warn = make_quota_with_fraction(0.3);
        assert_eq!(
            classify_top_bar_quota_badge(&AgentType::Codex, Some(&warn), false),
            (TopBarQuotaBadge::Warning, Some(0.3))
        );
        let crit = make_quota_with_fraction(0.05);
        assert_eq!(
            classify_top_bar_quota_badge(&AgentType::Antigravity, Some(&crit), false),
            (TopBarQuotaBadge::Critical, Some(0.05))
        );

        let empty_groups = CodingAgentQuota {
            kind: QuotaKind::Quota,
            summary: None,
            description: None,
            groups: Vec::new(),
            usage_stats: None,
            updated_at_ms: Some(1_000),
            error: None,
        };
        assert_eq!(
            classify_top_bar_quota_badge(&AgentType::Antigravity, Some(&empty_groups), false),
            (TopBarQuotaBadge::Unavailable, None)
        );

        let usage = make_usage_quota();
        assert_eq!(
            classify_top_bar_quota_badge(&AgentType::OpenCode, Some(&usage), false),
            (TopBarQuotaBadge::UsageStats, None)
        );

        let unavailable = CodingAgentQuota::unavailable("boom", 1_000);
        assert_eq!(
            classify_top_bar_quota_badge(&AgentType::Cline, Some(&unavailable), false),
            (TopBarQuotaBadge::Unavailable, None)
        );
        assert_eq!(
            classify_top_bar_quota_badge(&AgentType::Cline, None, false),
            (TopBarQuotaBadge::Unavailable, None)
        );
        assert_eq!(
            classify_top_bar_quota_badge(&AgentType::Cline, None, true),
            (TopBarQuotaBadge::Refreshing, None)
        );
        assert_eq!(
            classify_top_bar_quota_badge(&AgentType::Cursor, None, true),
            (TopBarQuotaBadge::Unsupported, None)
        );
        assert_eq!(
            classify_top_bar_quota_badge(&AgentType::Devin, None, false),
            (TopBarQuotaBadge::Unsupported, None)
        );
    }

    #[test]
    fn agent_chips_ignore_non_integrated_or_duplicate_ties() {
        use agent_desk_core::coding_agents::CodingAgentSettings;
        use agent_desk_core::models::AgentType;
        use std::collections::BTreeMap;

        let settings = CodingAgentSettings::default();
        let session_agents = vec![
            AgentType::Other("custom-agent".to_string()),
            AgentType::Other("custom-agent".to_string()),
            AgentType::Other("custom-agent".to_string()),
            AgentType::Devin,
            AgentType::Cursor,
        ];
        let chips = build_top_bar_agent_chips(
            &settings,
            &session_agents,
            &BTreeMap::new(),
            false,
            None,
            TOP_BAR_AGENT_LIMIT,
        );
        assert_eq!(
            chips.iter().map(|c| c.agent.clone()).collect::<Vec<_>>(),
            vec![
                AgentType::Antigravity,
                AgentType::Cursor,
                AgentType::Devin,
                AgentType::OpenCode,
            ]
        );
        assert_eq!(
            chips.iter().map(|c| c.session_count).collect::<Vec<_>>(),
            vec![0, 1, 1, 0]
        );
    }

    #[test]
    fn agent_chips_refreshing_preserves_existing_badge_when_quota_present() {
        use agent_desk_core::coding_agents::CodingAgentSettings;
        use agent_desk_core::models::AgentType;
        use std::collections::BTreeMap;

        let settings = CodingAgentSettings::default();
        let mut quotas = BTreeMap::new();
        quotas.insert(
            AgentType::Antigravity.as_str().to_string(),
            make_quota_with_fraction(0.75),
        );
        let chips =
            build_top_bar_agent_chips(&settings, &[], &quotas, true, Some(&AgentType::Codex), 3);
        assert_eq!(chips[0].agent, AgentType::Antigravity);
        assert_eq!(chips[0].badge, TopBarQuotaBadge::Good);
        assert_eq!(chips[0].min_remaining, Some(0.75));
        assert_eq!(chips[1].agent, AgentType::OpenCode);
        assert_eq!(chips[1].badge, TopBarQuotaBadge::Refreshing);
        assert_eq!(chips[2].agent, AgentType::Codex);
        assert_eq!(chips[2].badge, TopBarQuotaBadge::Refreshing);
    }
}
