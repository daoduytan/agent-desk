//! Column 2 (Session Inbox) GPUI rendering and overlay interactions.
//!
//! All colors come exclusively from `crate::theme::ThemeTokens` and
//! `crate::theme::label_color_tokens` — zero hardcoded hex literals.

use std::collections::HashSet;

use agent_desk_core::auto_approve::{AutoApproveScope, normalize_project_key};
use agent_desk_core::models::{
    AgentType, Session, SessionLabel, SessionLifecycleState, SessionStatus,
};
use gpui::{
    AnyElement, Context, Div, ElementId, Entity, FontWeight, MouseButton, MouseDownEvent, Pixels,
    Point, Rgba, SharedString, Stateful, Window, WindowControlArea, div, list, prelude::*, px,
    size,
};

use crate::icons::{IconName, icon};
use crate::inbox_state::{
    ActiveFilterPill, INTEGRATED_AGENT_FILTER_ORDER, InboxApprovalItem, InboxHeaderLeading,
    SessionContextMenuState, SessionMenuAction, SessionMenuItem, SessionMenuSource,
    active_filter_count, active_filter_pills, build_inbox_header_model,
    build_session_context_menu_items, collect_needs_approval_items, format_badge_count,
    session_menu_height_px, strip_markdown_summary,
};
use crate::shell_layout::{TITLEBAR_BAND_HEIGHT, TRAFFIC_LIGHT_RESERVED_WIDTH};
use crate::sidebar_view::{LifecycleColor, lifecycle_meta_en, project_color_name};
use crate::split_layout::SplitDirection;
use crate::state::{InboxRow, SessionStatusFilter, format_relative_time};
use crate::theme::{self, ContentSurfaces, ThemeTokens, label_color_tokens};
use crate::ui_kit;
use crate::view::{
    AgentDeskView, inbox_active_subagents_summary, inbox_status_badge_meta, now_epoch_ms,
    project_auto_approve_label,
};
use crate::workflow_state::WorkflowTab;

const FILTER_POPOVER_WIDTH_PX: f32 = 304.0;
const FILTER_POPOVER_MAX_HEIGHT_PX: f32 = 460.0;

fn tinted(color: Rgba, alpha: f32) -> Rgba {
    Rgba { a: alpha, ..color }
}

fn lifecycle_ink(key: LifecycleColor, p: &ThemeTokens) -> Rgba {
    match key {
        LifecycleColor::Active => p.lifecycle_active_ink,
        LifecycleColor::OnHold => p.lifecycle_on_hold_ink,
        LifecycleColor::Complete => p.lifecycle_complete_ink,
        LifecycleColor::Dropped => p.lifecycle_dropped_ink,
    }
}

fn empty_state_copy(has_sessions: bool, has_filters: bool) -> (&'static str, &'static str) {
    if !has_sessions {
        (
            "No sessions yet",
            "Start a new session to assign work to an agent.",
        )
    } else if has_filters {
        (
            "No matching sessions found",
            "Try clearing filters to see more sessions.",
        )
    } else {
        ("No sessions to display", "Check your workspace settings.")
    }
}

fn filter_popover_estimate_height(project_count: usize, label_count: usize) -> f32 {
    let base = 240.0 + (project_count as f32 * 28.0).min(140.0);
    let label_extra = if label_count == 0 {
        0.0
    } else {
        48.0 + ((label_count as f32 / 3.0).ceil() * 26.0).min(90.0)
    };
    (base + label_extra).min(FILTER_POPOVER_MAX_HEIGHT_PX)
}

impl AgentDeskView {
    pub(crate) fn toggle_inbox_filter_popover(
        &mut self,
        anchor: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        if self.inbox_filter_open {
            self.inbox_filter_open = false;
        } else {
            self.close_sidebar_popover(cx);
            self.session_context_menu = None;
            self.inbox_filter_anchor = anchor;
            self.inbox_filter_open = true;
        }
        cx.notify();
    }

    pub(crate) fn close_inbox_filter_popover(&mut self, cx: &mut Context<Self>) {
        if self.inbox_filter_open {
            self.inbox_filter_open = false;
            cx.notify();
        }
    }

    pub(crate) fn handle_show_more_sessions(&mut self, cx: &mut Context<Self>) {
        self.state.load_more_inbox_sessions();
        self.sync_inbox_list(false);
        cx.notify();
    }

    pub(crate) fn handle_open_approval_item(
        &mut self,
        item: InboxApprovalItem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match item {
            InboxApprovalItem::WorkflowCheckpoint { run_id, .. } => {
                self.handle_open_workflows(WorkflowTab::Runs, Some(run_id), window, cx);
            }
            InboxApprovalItem::Permission {
                session_id,
                parent_session_id,
                subagent_id,
                ..
            } => {
                if let (Some(pid), Some(sid)) = (parent_session_id, subagent_id) {
                    self.handle_open_subagent(pid, sid, window, cx);
                } else {
                    self.update_selection_and_notify(cx, move |state| {
                        state.select_session(session_id);
                    });
                }
            }
        }
    }

    /// Renders the redesigned Column 2 (Session Inbox) on `ThemeTokens`.
    pub(crate) fn render_inbox_panel(
        &self,
        now_ms: i64,
        inbox_width: f32,
        p: &ThemeTokens,
        surfaces: &ContentSurfaces,
        cx: &mut Context<Self>,
    ) -> Div {
        let header = self.render_inbox_header(now_ms, p, surfaces, cx);
        let active_pills = self.render_inbox_active_filters(p, surfaces, cx);
        let project_subbar = self.render_inbox_project_auto_approve_bar(p, surfaces, cx);
        let needs_approval = self.render_inbox_needs_approval(p, surfaces, cx);

        let body: AnyElement = if self.inbox_rows.is_empty() {
            let (title, subtitle) = empty_state_copy(
                !self.state.snapshot.sessions.is_empty(),
                self.state.has_active_filters(),
            );
            let mut card = div()
                .w_full()
                .p(px(18.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(p.border_hairline)
                .bg(p.bg_card)
                .flex()
                .flex_col()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_primary)
                        .child(title),
                )
                .child(
                    div()
                        .text_size(px(12.0))
                        .text_color(p.text_muted)
                        .child(subtitle),
                );
            if self.state.snapshot.sessions.is_empty() {
                card = card.child(
                    div()
                        .id("inbox-empty-new-session")
                        .mt(px(4.0))
                        .px(px(12.0))
                        .py(px(6.0))
                        .rounded(px(7.0))
                        .bg(p.btn_primary_bg)
                        .hover(|s| s.bg(p.btn_primary_hover))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.btn_primary_ink)
                        .on_click(cx.listener(|this, _event, window, cx| {
                            this.handle_begin_new_session_draft(window, cx);
                        }))
                        .child(icon(IconName::Plus, p.btn_primary_ink, px(14.0)))
                        .child("New session"),
                );
            } else if self.state.has_active_filters() {
                card = card.child(
                    div()
                        .id("inbox-empty-clear-filters")
                        .mt(px(4.0))
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(p.border_hairline)
                        .bg(p.bg_raised)
                        .hover(|s| s.bg(p.bg_hover))
                        .cursor_pointer()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text_secondary)
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.update_selection_and_notify(cx, |state| state.clear_filters());
                        }))
                        .child("Clear filters"),
                );
            }
            div()
                .flex_1()
                .min_h(px(0.0))
                .p(px(12.0))
                .child(card)
                .into_any_element()
        } else {
            let view_entity = cx.entity().clone();
            let palette = *p;
            let theme_mode = self.state.theme.mode;
            list(self.inbox_list.clone(), move |ix, _window, cx| {
                let view = view_entity.read(cx);
                let Some(row) = view.inbox_rows.get(ix) else {
                    return div().into_any_element();
                };
                match row {
                    InboxRow::SectionHeader {
                        title,
                        count,
                        is_first,
                    } => {
                        let mut hdr = div()
                            .w_full()
                            .pt(px(if *is_first { 2.0 } else { 10.0 }))
                            .pb(px(5.0))
                            .px(px(4.0))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0));
                        let mut title_row = div().flex().items_center().gap(px(5.0));
                        if *title == "Pinned" {
                            title_row = title_row.child(icon(
                                IconName::Pin,
                                palette.text_muted,
                                px(12.0),
                            ));
                        }
                        title_row = title_row.child(
                            div()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_muted)
                                .child(*title),
                        );
                        hdr = hdr.child(title_row).child(
                            div()
                                .text_size(px(11.0))
                                .text_color(palette.text_muted)
                                .child(count.to_string()),
                        );
                        hdr.into_any_element()
                    }
                    InboxRow::Session {
                        section_prefix,
                        session_index,
                        is_child,
                        child_count,
                        children_collapsed,
                    } => {
                        let Some(sess) = view.state.snapshot.sessions.get(*session_index) else {
                            return div().into_any_element();
                        };
                        if *is_child {
                            view.render_sub_session_row(
                                section_prefix,
                                ix,
                                sess,
                                now_ms,
                                &palette,
                                theme_mode,
                                view_entity.clone(),
                            )
                            .into_any_element()
                        } else {
                            div()
                                .w_full()
                                .pb(px(6.0))
                                .child(view.render_session_card_v2(
                                    section_prefix,
                                    ix,
                                    sess,
                                    *child_count,
                                    *children_collapsed,
                                    now_ms,
                                    &palette,
                                    theme_mode,
                                    view_entity.clone(),
                                ))
                                .into_any_element()
                        }
                    }
                    InboxRow::ShowMore { remaining } => {
                        view.render_show_more_row(*remaining, &palette, view_entity.clone())
                            .into_any_element()
                    }
                }
            })
            .flex_1()
            .min_h(px(0.0))
            .size_full()
            .px(px(10.0))
            .py(px(8.0))
            .into_any_element()
        };

        let mut col = div()
            .w(px(inbox_width))
            .h_full()
            .flex_shrink_0()
            .bg(surfaces.col2_bg)
            .text_color(p.text_primary)
            .border_r_1()
            .border_color(surfaces.col2_border)
            .flex()
            .flex_col();

        if self.state.sidebar_collapsed {
            col = col.child(
                div()
                    .h(px(TITLEBAR_BAND_HEIGHT))
                    .w_full()
                    .flex_shrink_0()
                    .bg(p.bg_deep)
                    .pl(px(TRAFFIC_LIGHT_RESERVED_WIDTH))
                    .window_control_area(WindowControlArea::Drag),
            );
        }

        col = col.child(header);
        if let Some(pills) = active_pills {
            col = col.child(pills);
        }
        if let Some(subbar) = project_subbar {
            col = col.child(subbar);
        }
        if let Some(approval) = needs_approval {
            col = col.child(approval);
        }
        col.child(body)
    }

    fn render_inbox_header(
        &self,
        now_ms: i64,
        p: &ThemeTokens,
        surfaces: &ContentSurfaces,
        cx: &mut Context<Self>,
    ) -> Div {
        let header_model = build_inbox_header_model(&self.state, now_ms);
        let filter_count = active_filter_count(&self.state);
        let collapsed = self.state.sidebar_collapsed;

        let sidebar_btn = ui_kit::icon_button(
            "inbox-toggle-sidebar-btn",
            if collapsed {
                IconName::PanelLeft
            } else {
                IconName::PanelLeftClose
            },
            px(28.0),
            px(16.0),
            collapsed,
            p,
        )
        .on_click(cx.listener(|this, _event, _window, cx| {
            this.toggle_sidebar(cx);
        }));

        let mut title_wrap = div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .items_center()
            .gap(px(7.0));

        match header_model.leading {
            InboxHeaderLeading::None => {}
            InboxHeaderLeading::ProjectIcon {
                icon: icon_name,
                color,
            } => {
                let tint = color
                    .as_deref()
                    .map(|c| label_color_tokens(c, self.state.theme.mode).dot)
                    .unwrap_or(p.text_muted);
                title_wrap = title_wrap.child(icon(icon_name, tint, px(15.0)).flex_shrink_0());
            }
            InboxHeaderLeading::StatusDot {
                active,
                is_finished,
            } => {
                let dot_color = if !active {
                    p.text_muted
                } else if is_finished {
                    p.accent_primary
                } else {
                    p.status_positive
                };
                title_wrap = title_wrap.child(ui_kit::status_dot(dot_color, px(7.0)));
            }
        }

        title_wrap = title_wrap.child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(13.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(p.text_primary)
                .child(header_model.title),
        );

        let filter_active = filter_count > 0 || self.inbox_filter_open;
        let filter_btn = div()
            .id("inbox-filter-toggle-btn")
            .h(px(28.0))
            .px(px(if filter_count > 0 { 7.0 } else { 6.0 }))
            .rounded(px(7.0))
            .bg(if filter_active {
                tinted(p.text_primary, 0.10)
            } else {
                tinted(p.text_primary, 0.0)
            })
            .hover(|s| s.bg(tinted(p.text_primary, 0.08)))
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(px(5.0))
            .on_click(cx.listener(|this, event: &gpui::ClickEvent, _window, cx| {
                this.toggle_inbox_filter_popover(event.position(), cx);
            }))
            .child(icon(
                IconName::Sliders,
                if filter_active {
                    p.text_primary
                } else {
                    p.text_muted
                },
                px(15.0),
            ))
            .when(filter_count > 0, |el| {
                el.child(
                    div()
                        .px(px(5.0))
                        .py(px(1.0))
                        .rounded_full()
                        .bg(tinted(p.accent_primary, 0.22))
                        .text_size(px(10.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.accent_primary)
                        .child(format_badge_count(filter_count)),
                )
            });

        let new_btn = ui_kit::icon_button(
            "inbox-new-session-btn",
            IconName::Plus,
            px(28.0),
            px(16.0),
            self.state.new_session_draft.is_some(),
            p,
        )
        .on_click(cx.listener(|this, _event, window, cx| {
            this.handle_begin_new_session_draft(window, cx);
        }));

        div()
            .h(px(50.0))
            .px(px(10.0))
            .border_b_1()
            .border_color(surfaces.col2_border)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .flex_shrink_0()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(sidebar_btn)
                    .child(title_wrap),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .flex_shrink_0()
                    .child(filter_btn)
                    .child(new_btn),
            )
    }

    fn render_inbox_active_filters(
        &self,
        p: &ThemeTokens,
        surfaces: &ContentSurfaces,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let pills = active_filter_pills(&self.state);
        if pills.is_empty() {
            return None;
        }
        let mode = self.state.theme.mode;
        let mut row = div()
            .w_full()
            .px(px(10.0))
            .py(px(7.0))
            .border_b_1()
            .border_color(surfaces.col2_border)
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(5.0))
            .flex_shrink_0();

        for (idx, pill) in pills.into_iter().enumerate() {
            let (bg, border, ink, leading_dot, label_text, on_clear_kind) = match pill {
                ActiveFilterPill::Status(sf) => {
                    let (label, dot) = match sf {
                        SessionStatusFilter::Running => ("Running", p.status_positive),
                        SessionStatusFilter::RecentlyFinished => ("Finished", p.accent_primary),
                        SessionStatusFilter::All => continue,
                    };
                    (
                        p.bg_raised,
                        p.border_hairline,
                        p.text_secondary,
                        Some(dot),
                        label.to_string(),
                        0u8,
                    )
                }
                ActiveFilterPill::Project(name) => {
                    if let Some(c) = project_color_name(&self.state.project_appearance, &name) {
                        let tok = label_color_tokens(c, mode);
                        (tok.bg, tok.border, tok.ink, Some(tok.dot), name, 1u8)
                    } else {
                        (
                            p.bg_raised,
                            p.border_hairline,
                            p.text_secondary,
                            None,
                            name,
                            1u8,
                        )
                    }
                }
                ActiveFilterPill::Group { name, .. } => (
                    p.bg_raised,
                    p.border_hairline,
                    p.text_secondary,
                    None,
                    name,
                    2u8,
                ),
                ActiveFilterPill::Agent(agent) => (
                    p.bg_raised,
                    p.border_hairline,
                    p.text_secondary,
                    None,
                    agent.display_name().to_string(),
                    3u8,
                ),
                ActiveFilterPill::Lifecycle(lc) => {
                    let meta = lifecycle_meta_en(lc);
                    let lc_ink = lifecycle_ink(meta.color_key, p);
                    (
                        tinted(lc_ink, 0.12),
                        tinted(lc_ink, 0.36),
                        lc_ink,
                        Some(lc_ink),
                        meta.label.to_string(),
                        4u8,
                    )
                }
                ActiveFilterPill::Label { name, color, .. } => {
                    let tok = label_color_tokens(&color, mode);
                    (tok.bg, tok.border, tok.ink, Some(tok.dot), name, 5u8)
                }
            };

            let mut chip = div()
                .flex()
                .items_center()
                .gap(px(5.0))
                .px(px(7.0))
                .py(px(2.0))
                .rounded_full()
                .border_1()
                .border_color(border)
                .bg(bg)
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(ink);

            if let Some(dot) = leading_dot {
                chip = chip.child(ui_kit::status_dot(dot, px(6.0)));
            }
            chip = chip.child(label_text).child(
                div()
                    .id(ElementId::named_usize("inbox-active-pill-clear", idx))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.update_selection_and_notify(cx, |state| match on_clear_kind {
                            0 => state.set_status_filter(SessionStatusFilter::All),
                            1 => state.select_project(None),
                            2 => state.select_group(None),
                            3 => state.set_agent_filter(None),
                            4 => {
                                state.selected_lifecycle = None;
                                state.reset_visible_recent_count();
                                state.select_default_session();
                            }
                            _ => {
                                state.selected_label_id = None;
                                state.reset_visible_recent_count();
                                state.select_default_session();
                            }
                        });
                    }))
                    .child(icon(IconName::X, ink, px(11.0))),
            );
            row = row.child(chip);
        }

        row = row.child(
            div()
                .id("inbox-active-clear-all")
                .cursor_pointer()
                .px(px(5.0))
                .py(px(2.0))
                .rounded(px(5.0))
                .hover(|s| s.bg(tinted(p.text_primary, 0.06)))
                .text_size(px(11.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text_muted)
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.update_selection_and_notify(cx, |state| state.clear_filters());
                }))
                .child("Clear filters"),
        );

        Some(row)
    }

    fn render_inbox_project_auto_approve_bar(
        &self,
        p: &ThemeTokens,
        surfaces: &ContentSurfaces,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let proj = self
            .state
            .selected_project
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())?;
        let proj_key = normalize_project_key(proj);
        let proj_enabled = self
            .state
            .auto_approve
            .projects
            .iter()
            .any(|(k, &v)| v && normalize_project_key(k) == proj_key);
        let target_proj = proj.to_string();
        let pill_label = if self.auto_approve_pending {
            "Saving...".to_string()
        } else {
            project_auto_approve_label(proj, proj_enabled)
        };
        let (pill_bg, pill_border, pill_ink) = if self.auto_approve_pending {
            (p.bg_raised, p.border_hairline, p.text_muted)
        } else if proj_enabled {
            (
                p.status_positive_surface,
                p.status_positive_border,
                p.status_positive_ink,
            )
        } else {
            (p.bg_raised, p.border_hairline, p.text_secondary)
        };

        let pill = div()
            .id("inbox-project-auto-approve-toggle")
            .flex_shrink_0()
            .px(px(8.0))
            .py(px(2.5))
            .rounded_full()
            .border_1()
            .border_color(pill_border)
            .bg(pill_bg)
            .flex()
            .items_center()
            .gap(px(5.0))
            .text_size(px(11.0))
            .font_weight(FontWeight::MEDIUM)
            .text_color(pill_ink)
            .when(!self.auto_approve_pending, |el| {
                el.cursor_pointer()
                    .hover(|s| {
                        s.bg(if proj_enabled {
                            p.status_positive_hover
                        } else {
                            p.bg_hover
                        })
                    })
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.toggle_auto_approve(
                            AutoApproveScope::Project,
                            Some(target_proj.clone()),
                            !proj_enabled,
                            cx,
                        );
                    }))
            })
            .child(icon(IconName::ShieldCheck, pill_ink, px(12.0)))
            .child(pill_label);

        Some(
            div()
                .w_full()
                .flex_shrink_0()
                .px(px(10.0))
                .py(px(6.0))
                .border_b_1()
                .border_color(surfaces.col2_border)
                .bg(tinted(p.bg_card, 0.55))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(11.0))
                        .text_color(p.text_muted)
                        .child("Project Auto-Approve"),
                )
                .child(pill),
        )
    }

    fn render_inbox_needs_approval(
        &self,
        p: &ThemeTokens,
        surfaces: &ContentSurfaces,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let items = collect_needs_approval_items(&self.state);
        if items.is_empty() {
            return None;
        }
        let mut section = div()
            .w_full()
            .flex_shrink_0()
            .px(px(10.0))
            .py(px(8.0))
            .border_b_1()
            .border_color(surfaces.col2_border)
            .bg(tinted(p.accent_amber_surface, 0.45))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(2.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(ui_kit::status_dot(p.accent_amber, px(7.0)))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.accent_amber_ink)
                                    .child("Needs approval"),
                            ),
                    )
                    .child(
                        div()
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded(px(5.0))
                            .border_1()
                            .border_color(p.accent_amber_border)
                            .bg(p.accent_amber_surface)
                            .text_size(px(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.accent_amber_ink)
                            .child(items.len().to_string()),
                    ),
            );

        for (idx, item) in items.into_iter().enumerate() {
            let (tag, title, subtitle) = match &item {
                InboxApprovalItem::WorkflowCheckpoint {
                    template_name,
                    step_label,
                    ..
                } => ("Checkpoint", template_name.clone(), step_label.clone()),
                InboxApprovalItem::Permission {
                    title, subtitle, ..
                } => ("Permission", title.clone(), subtitle.clone()),
            };
            section = section.child(
                div()
                    .id(ElementId::named_usize("inbox-approval-item", idx))
                    .w_full()
                    .px(px(9.0))
                    .py(px(7.0))
                    .rounded(px(8.0))
                    .border_1()
                    .border_color(p.accent_amber_border)
                    .bg(p.bg_card)
                    .hover(|s| s.bg(p.bg_session_hover))
                    .cursor_pointer()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.handle_open_approval_item(item.clone(), window, cx);
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.text_primary)
                                    .child(title),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(5.0))
                                    .py(px(1.0))
                                    .rounded(px(4.0))
                                    .bg(p.accent_amber_surface)
                                    .text_size(px(10.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.accent_amber_ink)
                                    .child(tag),
                            ),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(11.0))
                            .text_color(p.text_muted)
                            .child(subtitle),
                    ),
            );
        }

        Some(section)
    }

    /// Renders the root-overlay Inbox Filter Popover.
    pub(crate) fn render_inbox_filter_popover(
        &self,
        now_ms: i64,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let mode = self.state.theme.mode;
        let projects = self.state.project_entries();
        let labels = self.state.label_counts();
        let est_h = filter_popover_estimate_height(projects.len(), labels.len());
        let (x, y) = ui_kit::clamp_menu_position(
            self.inbox_filter_anchor,
            window.viewport_size(),
            size(px(FILTER_POPOVER_WIDTH_PX), px(est_h)),
        );

        let without_status = self.state.filtered_sessions_without_status();
        let all_count = without_status.len();
        let running_count = without_status
            .iter()
            .filter(|s| {
                matches!(
                    self.state.effective_session_status(s),
                    SessionStatus::Running | SessionStatus::WaitingPermission
                )
            })
            .count();
        let finished_count = without_status
            .iter()
            .filter(|s| {
                crate::state::is_recently_finished_session(
                    self.state.effective_session_status(s),
                    s.last_completed_at_ms,
                    now_ms,
                )
            })
            .count();
        let cur_status = self.state.status_filter();
        let cur_filters = active_filter_count(&self.state);

        let mut head = div()
            .flex()
            .items_center()
            .justify_between()
            .child(
                div()
                    .text_size(px(12.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .child("Filters"),
            );
        if cur_filters > 0 {
            head = head.child(
                div()
                    .id("filter-popover-clear-all")
                    .cursor_pointer()
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .hover(|s| s.bg(p.menu_hover_bg))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_muted)
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.update_selection_and_notify(cx, |state| state.clear_filters());
                    }))
                    .child("Clear"),
            );
        }

        let seg_chip = |id: &'static str,
                        label: &'static str,
                        count: usize,
                        active: bool,
                        target: SessionStatusFilter| {
            div()
                .id(id)
                .flex_1()
                .cursor_pointer()
                .px(px(7.0))
                .py(px(5.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(if active {
                    p.accent_primary
                } else {
                    p.border_hairline
                })
                .bg(if active {
                    tinted(p.accent_primary, 0.14)
                } else {
                    p.bg_raised
                })
                .hover(|s| {
                    s.bg(if active {
                        tinted(p.accent_primary, 0.20)
                    } else {
                        p.bg_hover
                    })
                })
                .flex()
                .items_center()
                .justify_center()
                .gap(px(4.0))
                .text_size(px(11.0))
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
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.update_selection_and_notify(cx, |state| {
                        state.set_status_filter(target);
                    });
                }))
                .child(label)
                .child(
                    div()
                        .text_size(px(10.0))
                        .text_color(p.text_muted)
                        .child(count.to_string()),
                )
        };

        let status_section = div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_muted)
                    .child("Status"),
            )
            .child(
                div()
                    .flex()
                    .gap(px(5.0))
                    .child(seg_chip(
                        "fp-status-all",
                        "All",
                        all_count,
                        cur_status == SessionStatusFilter::All,
                        SessionStatusFilter::All,
                    ))
                    .child(seg_chip(
                        "fp-status-running",
                        "Running",
                        running_count,
                        cur_status == SessionStatusFilter::Running,
                        SessionStatusFilter::Running,
                    ))
                    .child(seg_chip(
                        "fp-status-finished",
                        "Finished",
                        finished_count,
                        cur_status == SessionStatusFilter::RecentlyFinished,
                        SessionStatusFilter::RecentlyFinished,
                    )),
            );

        let mut project_list = div().flex().flex_wrap().gap(px(5.0));
        let all_proj_active = self.state.selected_project.is_none();
        project_list = project_list.child(
            div()
                .id("fp-project-all")
                .cursor_pointer()
                .px(px(8.0))
                .py(px(3.5))
                .rounded(px(6.0))
                .border_1()
                .border_color(if all_proj_active {
                    p.accent_primary
                } else {
                    p.border_hairline
                })
                .bg(if all_proj_active {
                    tinted(p.accent_primary, 0.14)
                } else {
                    p.bg_raised
                })
                .text_size(px(11.0))
                .text_color(if all_proj_active {
                    p.text_primary
                } else {
                    p.text_secondary
                })
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.update_selection_and_notify(cx, |state| state.select_project(None));
                }))
                .child("All projects"),
        );
        for (idx, entry) in projects.into_iter().enumerate() {
            let active = self
                .state
                .selected_project
                .as_deref()
                .is_some_and(|sel| sel.eq_ignore_ascii_case(&entry.name));
            let name = entry.name.clone();
            project_list = project_list.child(
                div()
                    .id(ElementId::named_usize("fp-project", idx))
                    .cursor_pointer()
                    .px(px(8.0))
                    .py(px(3.5))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(if active {
                        p.accent_primary
                    } else {
                        p.border_hairline
                    })
                    .bg(if active {
                        tinted(p.accent_primary, 0.14)
                    } else {
                        p.bg_raised
                    })
                    .hover(|s| s.bg(p.bg_hover))
                    .text_size(px(11.0))
                    .text_color(if active {
                        p.text_primary
                    } else {
                        p.text_secondary
                    })
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        let target = if active { None } else { Some(name.clone()) };
                        this.update_selection_and_notify(cx, move |state| {
                            state.select_project(target);
                        });
                    }))
                    .child(format!("{} ({})", entry.name, entry.session_count)),
            );
        }
        let project_section = div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_muted)
                    .child("Project"),
            )
            .child(project_list);

        let mut agent_chips = div().flex().flex_wrap().gap(px(5.0));
        let all_agent_active = self.state.selected_agent.is_none();
        agent_chips = agent_chips.child(
            div()
                .id("fp-agent-all")
                .cursor_pointer()
                .px(px(8.0))
                .py(px(3.5))
                .rounded(px(6.0))
                .border_1()
                .border_color(if all_agent_active {
                    p.accent_primary
                } else {
                    p.border_hairline
                })
                .bg(if all_agent_active {
                    tinted(p.accent_primary, 0.14)
                } else {
                    p.bg_raised
                })
                .text_size(px(11.0))
                .text_color(if all_agent_active {
                    p.text_primary
                } else {
                    p.text_secondary
                })
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.update_selection_and_notify(cx, |state| state.set_agent_filter(None));
                }))
                .child("All agents"),
        );
        for (idx, agent) in INTEGRATED_AGENT_FILTER_ORDER.iter().enumerate() {
            let active = self.state.selected_agent.as_ref() == Some(agent);
            let target = agent.clone();
            agent_chips = agent_chips.child(
                div()
                    .id(ElementId::named_usize("fp-agent", idx))
                    .cursor_pointer()
                    .px(px(8.0))
                    .py(px(3.5))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(if active {
                        p.accent_primary
                    } else {
                        p.border_hairline
                    })
                    .bg(if active {
                        tinted(p.accent_primary, 0.14)
                    } else {
                        p.bg_raised
                    })
                    .hover(|s| s.bg(p.bg_hover))
                    .text_size(px(11.0))
                    .text_color(if active {
                        p.text_primary
                    } else {
                        p.text_secondary
                    })
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        let next = (!active).then(|| target.clone());
                        this.update_selection_and_notify(cx, move |state| {
                            state.set_agent_filter(next);
                        });
                    }))
                    .child(agent.display_name().to_string()),
            );
        }
        let agent_section = div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_muted)
                    .child("Agent"),
            )
            .child(agent_chips);

        let mut lc_chips = div().flex().flex_wrap().gap(px(5.0));
        for (idx, lc) in [
            SessionLifecycleState::Active,
            SessionLifecycleState::OnHold,
            SessionLifecycleState::Complete,
            SessionLifecycleState::Dropped,
        ]
        .into_iter()
        .enumerate()
        {
            let active = self.state.selected_lifecycle == Some(lc);
            let meta = lifecycle_meta_en(lc);
            let lc_ink = lifecycle_ink(meta.color_key, p);
            lc_chips = lc_chips.child(
                div()
                    .id(ElementId::named_usize("fp-lifecycle", idx))
                    .cursor_pointer()
                    .px(px(8.0))
                    .py(px(3.5))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(if active {
                        lc_ink
                    } else {
                        p.border_hairline
                    })
                    .bg(if active {
                        tinted(lc_ink, 0.16)
                    } else {
                        p.bg_raised
                    })
                    .hover(|s| s.bg(tinted(lc_ink, 0.12)))
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .text_size(px(11.0))
                    .text_color(if active { lc_ink } else { p.text_secondary })
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.update_selection_and_notify(cx, move |state| {
                            state.toggle_lifecycle(lc);
                        });
                    }))
                    .child(icon(meta.icon, lc_ink, px(12.0)))
                    .child(meta.label),
            );
        }
        let lc_section = div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_muted)
                    .child("Session state"),
            )
            .child(lc_chips);

        let mut card = div()
            .id("inbox-filter-popover-card")
            .absolute()
            .left(x)
            .top(y)
            .w(px(FILTER_POPOVER_WIDTH_PX))
            .max_h(px(FILTER_POPOVER_MAX_HEIGHT_PX))
            .overflow_y_scroll()
            .track_scroll(&self.inbox_filter_scroll)
            .p(px(12.0))
            .rounded(px(12.0))
            .border_1()
            .border_color(p.menu_border)
            .bg(ui_kit::popover_menu_bg(p))
            .text_color(p.text_primary)
            .flex()
            .flex_col()
            .gap(px(12.0))
            .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                cx.stop_propagation();
            })
            .on_click(|_event, _window, cx| {
                cx.stop_propagation();
            })
            .child(head)
            .child(status_section)
            .child(project_section)
            .child(agent_section)
            .child(lc_section);

        if !labels.is_empty() {
            let mut label_chips = div().flex().flex_wrap().gap(px(5.0));
            for (idx, (label, _count)) in labels.into_iter().enumerate() {
                let active =
                    self.state.selected_label_id.as_deref() == Some(label.id.as_str());
                let tok = label_color_tokens(&label.color, mode);
                let label_id = label.id.clone();
                label_chips = label_chips.child(
                    div()
                        .id(ElementId::named_usize("fp-label", idx))
                        .cursor_pointer()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded_full()
                        .border_1()
                        .border_color(if active { tok.dot } else { tok.border })
                        .bg(if active {
                            tinted(tok.dot, 0.24)
                        } else {
                            tok.bg
                        })
                        .flex()
                        .items_center()
                        .gap(px(5.0))
                        .text_size(px(11.0))
                        .font_weight(if active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(tok.ink)
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            let id = label_id.clone();
                            this.update_selection_and_notify(cx, move |state| {
                                state.toggle_label(id);
                            });
                        }))
                        .child(ui_kit::status_dot(tok.dot, px(6.0)))
                        .child(label.name.clone()),
                );
            }
            card = card.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_muted)
                            .child("Labels"),
                    )
                    .child(label_chips),
            );
        }

        div()
            .id("inbox-filter-popover-overlay")
            .absolute()
            .inset_0()
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.close_inbox_filter_popover(cx);
            }))
            .child(card)
    }

    // ---- Stubs completed in Task 6 ----

    #[allow(clippy::too_many_arguments)]
    fn render_session_card_v2(
        &self,
        _section_prefix: &'static str,
        _idx: usize,
        sess: &Session,
        _child_count: usize,
        _children_collapsed: bool,
        _now_ms: i64,
        p: &ThemeTokens,
        _mode: theme::ThemeMode,
        _view_entity: Entity<Self>,
    ) -> Stateful<Div> {
        let _ = (
            strip_markdown_summary,
            inbox_active_subagents_summary,
            inbox_status_badge_meta,
            format_relative_time,
            HashSet::<&str>::new(),
            SessionLabel::default(),
            AgentType::Antigravity,
            now_epoch_ms,
            SplitDirection::Column,
            SessionMenuSource::Button,
            SessionMenuAction::Open,
            SessionMenuItem::Divider,
            build_session_context_menu_items,
            session_menu_height_px,
            SessionContextMenuState {
                session_id: String::new(),
                position: Point::default(),
                source: SessionMenuSource::Button,
            },
        );
        div()
            .id(SharedString::from(format!("stub-card-{}", sess.id)))
            .text_color(p.text_primary)
            .child(sess.title.clone())
    }

    #[allow(clippy::too_many_arguments)]
    fn render_sub_session_row(
        &self,
        _section_prefix: &'static str,
        _idx: usize,
        sess: &Session,
        _now_ms: i64,
        p: &ThemeTokens,
        _mode: theme::ThemeMode,
        _view_entity: Entity<Self>,
    ) -> Div {
        div()
            .pl(px(14.0))
            .text_color(p.text_secondary)
            .child(sess.title.clone())
    }

    fn render_show_more_row(
        &self,
        remaining: usize,
        p: &ThemeTokens,
        _view_entity: Entity<Self>,
    ) -> Div {
        div()
            .text_color(p.text_muted)
            .child(format!("Show more ({remaining} remaining)"))
    }

    #[allow(dead_code)]
    fn _unused_mouse_down(_e: &MouseDownEvent) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inbox_filter_popover_height_and_empty_copy() {
        assert_eq!(empty_state_copy(false, false).0, "No sessions yet");
        assert_eq!(
            empty_state_copy(true, true).0,
            "No matching sessions found"
        );
        let h_small = filter_popover_estimate_height(2, 0);
        let h_large = filter_popover_estimate_height(30, 30);
        assert!(h_small >= 240.0);
        assert_eq!(h_large, FILTER_POPOVER_MAX_HEIGHT_PX);
    }
}
