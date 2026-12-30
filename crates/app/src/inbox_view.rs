//! Column 2 (Session Inbox) GPUI rendering and overlay interactions.
//!
//! All colors come exclusively from `crate::theme::ThemeTokens` and
//! `crate::theme::label_color_tokens` — zero hardcoded hex literals.

use std::collections::HashSet;

use agent_desk_core::models::{Session, SessionLabel, SessionLifecycleState, SessionStatus};
use gpui::{
    AnimationExt, AnyElement, Context, Div, ElementId, Entity, FontWeight, MouseButton,
    MouseDownEvent, Pixels, Point, Rgba, SharedString, Stateful, Window, div, list, prelude::*, px,
    size,
};

use crate::icons::{IconName, agent_logo, icon};
use crate::inbox_state::{
    ActiveFilterPill, INTEGRATED_AGENT_FILTER_ORDER, InboxApprovalItem, InboxHeaderLeading,
    SessionContextMenuState, SessionMenuAction, SessionMenuItem, SessionMenuSource,
    active_filter_count, active_filter_pills, build_inbox_header_model,
    build_inbox_view_switcher_model, build_session_context_menu_items,
    collect_needs_approval_items, format_single_line_activity, session_menu_height_px,
    strip_markdown_summary, switcher_popover_estimate_height,
};
use crate::sidebar_view::{
    LifecycleColor, lifecycle_meta_en, project_color_name, project_icon_name,
};
use crate::split_layout::SplitDirection;
use crate::state::{InboxRow, SessionStatusFilter, format_relative_time};
use crate::theme::{self, ContentSurfaces, ThemeMode, ThemeTokens, label_color_tokens};
use crate::ui_kit;
use crate::view::{AgentDeskView, inbox_active_subagents_summary};
use crate::workflow_state::WorkflowTab;

#[allow(dead_code)]
const FILTER_POPOVER_WIDTH_PX: f32 = 304.0;

/// Outcome of stepping keyboard focus inside Column 2 (Inbox).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InboxNavStep {
    Select { row_ix: usize, session_id: String },
    LoadMore,
    None,
}

/// Finds the virtualized `InboxRow` index of the currently selected session.
pub fn find_selected_inbox_row(
    rows: &[InboxRow],
    sessions: &[Session],
    selected_session_id: Option<&str>,
) -> Option<usize> {
    let selected_id = selected_session_id?;
    rows.iter().enumerate().find_map(|(row_ix, row)| match row {
        InboxRow::Session { session_index, .. } => sessions
            .get(*session_index)
            .filter(|s| s.id == selected_id)
            .map(|_| row_ix),
        _ => None,
    })
}

/// Computes the next session row to select when navigating the Inbox with `↑`/`↓`/`j`/`k`.
pub fn step_inbox_session_row(
    rows: &[InboxRow],
    sessions: &[Session],
    selected_session_id: Option<&str>,
    delta: isize,
) -> InboxNavStep {
    let session_entries: Vec<(usize, &str)> = rows
        .iter()
        .enumerate()
        .filter_map(|(row_ix, row)| match row {
            InboxRow::Session { session_index, .. } => sessions
                .get(*session_index)
                .map(|s| (row_ix, s.id.as_str())),
            _ => None,
        })
        .collect();
    if session_entries.is_empty() {
        return InboxNavStep::None;
    }
    let has_show_more = rows
        .iter()
        .any(|row| matches!(row, InboxRow::ShowMore { .. }));
    let current_pos =
        selected_session_id.and_then(|sel| session_entries.iter().position(|(_, id)| *id == sel));

    let target_pos = match current_pos {
        None => {
            if delta < 0 {
                session_entries.len() - 1
            } else {
                0
            }
        }
        Some(pos) => {
            if delta > 0 {
                if pos + 1 >= session_entries.len() {
                    if has_show_more {
                        return InboxNavStep::LoadMore;
                    }
                    session_entries.len() - 1
                } else {
                    pos + 1
                }
            } else if delta < 0 {
                pos.saturating_sub(1)
            } else {
                pos
            }
        }
    };

    let (row_ix, session_id) = session_entries[target_pos];
    InboxNavStep::Select {
        row_ix,
        session_id: session_id.to_string(),
    }
}
const FILTER_POPOVER_MAX_HEIGHT_PX: f32 = 460.0;
const SESSION_MENU_WIDTH_PX: f32 = 228.0;
const VIEW_SWITCHER_WIDTH_PX: f32 = 264.0;
const VIEW_SWITCHER_MAX_HEIGHT_PX: f32 = 420.0;

const INBOX_HEADER_TITLE_SIZE_PX: f32 = 13.5;
const SESSION_CARD_TITLE_SIZE_PX: f32 = 13.0;
const SESSION_CARD_TITLE_LINE_HEIGHT_PX: f32 = 18.0;
const SUB_SESSION_TITLE_SIZE_PX: f32 = 12.0;
const SUB_SESSION_TITLE_LINE_HEIGHT_PX: f32 = 17.0;
const SESSION_CARD_SUMMARY_SIZE_PX: f32 = 11.5;

/// Returns `(font_size_px, line_height_px)` for a session row title in Column 2.
fn session_title_typography(is_child: bool) -> (f32, f32) {
    if is_child {
        (SUB_SESSION_TITLE_SIZE_PX, SUB_SESSION_TITLE_LINE_HEIGHT_PX)
    } else {
        (
            SESSION_CARD_TITLE_SIZE_PX,
            SESSION_CARD_TITLE_LINE_HEIGHT_PX,
        )
    }
}

fn tinted(color: Rgba, alpha: f32) -> Rgba {
    Rgba { a: alpha, ..color }
}

/// Computes `(bg, border, hover_bg)` for a session card from theme tokens only,
/// matching Go `.session-card` / `.session-card-active` (left accent bar is
/// rendered separately as a 3px rail inside the card).
pub(crate) fn session_card_palette(
    status: SessionStatus,
    is_selected: bool,
    mode: ThemeMode,
    p: &ThemeTokens,
) -> (Rgba, Rgba, Rgba) {
    if is_selected {
        return match status {
            SessionStatus::WaitingPermission => (
                p.accent_amber_surface,
                p.accent_amber_border,
                p.accent_amber_hover,
            ),
            SessionStatus::Error => (
                p.status_negative_surface,
                p.status_negative_border,
                tinted(p.status_negative, 0.22),
            ),
            SessionStatus::Running | SessionStatus::Idle => match mode {
                ThemeMode::Light => (p.bg_card, p.border_strong, p.bg_card),
                ThemeMode::Dark => (p.bg_raised, p.border_strong, p.bg_raised),
            },
        };
    }
    match status {
        SessionStatus::WaitingPermission => (
            p.accent_amber_surface,
            p.accent_amber_border,
            p.accent_amber_hover,
        ),
        SessionStatus::Error => (
            p.status_negative_surface,
            p.status_negative_border,
            tinted(p.status_negative, 0.22),
        ),
        SessionStatus::Running => (p.bg_card, p.status_positive_border, p.bg_session_hover),
        SessionStatus::Idle => (p.bg_card, p.border_hairline, p.bg_session_hover),
    }
}

fn format_uncommitted_badge_label(count: usize) -> String {
    format!("{count} uncommitted")
}

fn format_uncommitted_badge_tooltip(count: usize) -> String {
    let noun = if count == 1 { "file" } else { "files" };
    format!("{count} {noun} modified/generated in this session not yet committed")
}

fn render_themed_label_chip(label: &SessionLabel, mode: theme::ThemeMode) -> Div {
    let tok = label_color_tokens(&label.color, mode);
    div()
        .flex_shrink_0()
        .max_w(px(96.0))
        .px(px(5.0))
        .py(px(1.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(tok.border)
        .bg(tok.bg)
        .flex()
        .items_center()
        .gap(px(4.0))
        .text_size(px(10.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(tok.ink)
        .child(ui_kit::status_dot(tok.dot, px(5.0)))
        .child(div().min_w(px(0.0)).truncate().child(label.name.clone()))
}

fn render_label_overflow_chip(extra: usize, p: &ThemeTokens) -> Div {
    div()
        .flex_shrink_0()
        .px(px(5.0))
        .py(px(1.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(p.border_hairline)
        .bg(p.bg_raised)
        .text_size(px(10.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.text_muted)
        .child(format!("+{extra}"))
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

#[allow(dead_code)]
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
    pub(crate) fn toggle_inbox_view_switcher(
        &mut self,
        anchor: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.menu_nav_index = None;
        if self.inbox_view_switcher_open {
            self.inbox_view_switcher_open = false;
        } else {
            self.close_sidebar_popover(cx);
            self.inbox_filter_open = false;
            self.session_context_menu = None;
            self.state.close_header_popover();
            self.handle_close_composer_pickers(cx);
            self.inbox_view_switcher_anchor = anchor;
            self.inbox_view_switcher_open = true;
            window.focus(&self.focus_handle);
        }
        cx.notify();
    }

    pub(crate) fn close_inbox_view_switcher(&mut self, cx: &mut Context<Self>) {
        if self.inbox_view_switcher_open {
            self.inbox_view_switcher_open = false;
            self.menu_nav_index = None;
            cx.notify();
        }
    }

    pub(crate) fn activate_inbox_switcher_target(
        &mut self,
        target: crate::inbox_state::InboxSwitcherTarget,
        cx: &mut Context<Self>,
    ) {
        self.inbox_view_switcher_open = false;
        self.menu_nav_index = None;
        match target {
            crate::inbox_state::InboxSwitcherTarget::All => {
                self.update_selection_and_notify(cx, |state| {
                    state.clear_filters();
                });
            }
            crate::inbox_state::InboxSwitcherTarget::Running => {
                self.update_selection_and_notify(cx, |state| {
                    state.clear_filters();
                    state.set_status_filter(SessionStatusFilter::Running);
                });
            }
            crate::inbox_state::InboxSwitcherTarget::RecentlyFinished => {
                self.update_selection_and_notify(cx, |state| {
                    state.clear_filters();
                    state.set_status_filter(SessionStatusFilter::RecentlyFinished);
                });
            }
            crate::inbox_state::InboxSwitcherTarget::Project(name) => {
                self.update_selection_and_notify(cx, move |state| {
                    state.select_project_from_spotlight(&name);
                });
            }
            crate::inbox_state::InboxSwitcherTarget::Group {
                project_name,
                group_id,
            } => {
                self.update_selection_and_notify(cx, move |state| {
                    state.select_group_from_spotlight(&group_id, &project_name);
                });
            }
        }
    }

    #[allow(dead_code)]
    pub(crate) fn toggle_inbox_filter_popover(
        &mut self,
        anchor: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        if self.inbox_filter_open {
            self.inbox_filter_open = false;
        } else {
            self.close_sidebar_popover(cx);
            self.inbox_view_switcher_open = false;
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

    pub(crate) fn handle_inbox_nav_step(&mut self, delta: isize, cx: &mut Context<Self>) -> bool {
        let step = step_inbox_session_row(
            &self.inbox_rows,
            &self.state.snapshot.sessions,
            self.state.selected_session_id.as_deref(),
            delta,
        );
        match step {
            InboxNavStep::Select { row_ix, session_id } => {
                self.update_selection_and_notify(cx, move |state| {
                    state.select_session(session_id);
                });
                self.inbox_list.scroll_to_reveal_item(row_ix);
                true
            }
            InboxNavStep::LoadMore => {
                self.handle_show_more_sessions(cx);
                if let InboxNavStep::Select { row_ix, session_id } = step_inbox_session_row(
                    &self.inbox_rows,
                    &self.state.snapshot.sessions,
                    self.state.selected_session_id.as_deref(),
                    delta,
                ) {
                    self.update_selection_and_notify(cx, move |state| {
                        state.select_session(session_id);
                    });
                    self.inbox_list.scroll_to_reveal_item(row_ix);
                }
                true
            }
            InboxNavStep::None => false,
        }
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
                let target_sid = session_id.clone();
                let parent_sid = parent_session_id.clone();
                self.update_selection_and_notify(cx, move |state| {
                    crate::inbox_state::select_permission_approval_session(
                        state,
                        &target_sid,
                        parent_sid.as_deref(),
                    );
                });
                if let (Some(pid), Some(sid)) = (parent_session_id, subagent_id) {
                    self.handle_open_subagent(pid, sid, window, cx);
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
                        let (hdr_bg, label_color, pill_bg, pill_border, pill_ink) = match *title {
                            "Pinned" => (
                                tinted(palette.accent_amber_surface, 0.55),
                                palette.accent_amber_ink,
                                palette.accent_amber_surface,
                                palette.accent_amber_border,
                                palette.accent_amber_ink,
                            ),
                            "Active" => (
                                tinted(palette.status_positive_surface, 0.55),
                                palette.status_positive_ink,
                                palette.status_positive_surface,
                                palette.status_positive_border,
                                palette.status_positive_ink,
                            ),
                            _ => (
                                palette.bg_raised,
                                palette.text_muted,
                                palette.bg_card,
                                palette.border_hairline,
                                palette.text_muted,
                            ),
                        };
                        let mut hdr = div()
                            .w_full()
                            .mt(px(if *is_first { 0.0 } else { 8.0 }))
                            .py(px(6.0))
                            .px(px(14.0))
                            .bg(hdr_bg)
                            .when(!*is_first, |el| {
                                el.border_t_1().border_color(palette.border_hairline)
                            })
                            .border_b_1()
                            .border_color(palette.border_hairline)
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(6.0));
                        let mut title_row = div().flex().items_center().gap(px(6.0));
                        match *title {
                            "Pinned" => {
                                title_row =
                                    title_row.child(icon(IconName::Pin, label_color, px(12.0)));
                            }
                            "Active" => {
                                title_row = title_row
                                    .child(ui_kit::status_dot(palette.status_positive, px(6.5)));
                            }
                            _ => {
                                title_row =
                                    title_row.child(icon(IconName::Clock, label_color, px(12.0)));
                            }
                        }
                        title_row = title_row.child(
                            div()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(label_color)
                                .child(*title),
                        );
                        hdr = hdr.child(title_row).child(
                            div()
                                .px(px(6.5))
                                .py(px(1.0))
                                .rounded_full()
                                .border_1()
                                .border_color(pill_border)
                                .bg(pill_bg)
                                .text_size(px(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(pill_ink)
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
                    InboxRow::ShowMore { remaining } => view
                        .render_show_more_row(*remaining, &palette, view_entity.clone())
                        .into_any_element(),
                }
            })
            .flex_1()
            .min_h(px(0.0))
            .size_full()
            .px(px(0.0))
            .py(px(0.0))
            .into_any_element()
        };

        let is_focused = self.focused_column == Some(crate::shell_layout::FocusedColumn::Inbox);
        let mut col = div()
            .relative()
            .w(px(inbox_width))
            .h_full()
            .flex_shrink_0()
            .bg(surfaces.col2_bg)
            .text_color(p.text_primary)
            .flex()
            .flex_col()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event, _window, cx| {
                    if this.focused_column.take().is_some()
                        || this.sidebar_nav_item.take().is_some()
                    {
                        cx.notify();
                    }
                }),
            );

        col = col.child(header);
        if let Some(approval) = needs_approval {
            col = col.child(approval);
        }
        col.child(body)
            .when(is_focused, |el| el.child(ui_kit::column_focus_bar(p)))
    }

    fn render_inbox_header(
        &self,
        now_ms: i64,
        p: &ThemeTokens,
        surfaces: &ContentSurfaces,
        cx: &mut Context<Self>,
    ) -> Div {
        let header_model = build_inbox_header_model(&self.state, now_ms);

        let mut title_btn_inner = div().min_w(px(0.0)).flex().items_center().gap(px(6.0));

        match header_model.leading {
            InboxHeaderLeading::Icon {
                icon: icon_name,
                color,
            } => {
                let tint = color
                    .as_deref()
                    .map(|c| label_color_tokens(c, self.state.theme.mode).dot)
                    .unwrap_or(p.text_muted);
                title_btn_inner =
                    title_btn_inner.child(icon(icon_name, tint, px(14.0)).flex_shrink_0());
            }
            InboxHeaderLeading::StatusIcon {
                icon: icon_name,
                active,
                is_finished,
            } => {
                let tint = if !active {
                    p.text_muted
                } else if is_finished {
                    p.accent_primary
                } else {
                    p.status_positive
                };
                title_btn_inner =
                    title_btn_inner.child(icon(icon_name, tint, px(14.0)).flex_shrink_0());
            }
        }

        title_btn_inner = title_btn_inner
            .child(
                div()
                    .min_w(px(0.0))
                    .truncate()
                    .text_size(px(INBOX_HEADER_TITLE_SIZE_PX))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_primary)
                    .child(header_model.title),
            )
            .child(icon(IconName::ChevronDown, p.text_muted, px(13.0)).flex_shrink_0());

        let switcher_open = self.inbox_view_switcher_open;
        let title_wrap = div()
            .id("inbox-view-switcher-btn")
            .max_w_full()
            .min_w(px(0.0))
            .h(px(30.0))
            .px(px(7.0))
            .rounded(px(7.0))
            .bg(if switcher_open {
                p.bg_hover
            } else {
                tinted(p.bg_hover, 0.0)
            })
            .hover(|s| s.bg(p.bg_hover))
            .cursor_pointer()
            .flex()
            .items_center()
            .on_click(cx.listener(|this, event: &gpui::ClickEvent, window, cx| {
                let pos = event.position();
                let anchor = Point::new(
                    px((f32::from(pos.x) - 24.0).max(8.0)),
                    px(f32::from(pos.y) + 18.0),
                );
                this.toggle_inbox_view_switcher(anchor, window, cx);
            }))
            .child(title_btn_inner);

        let new_session_tip = self.shortcut_tooltip(
            "New session",
            crate::shortcuts::ShortcutActionId::NewSession,
        );
        let new_btn = ui_kit::with_tooltip(
            ui_kit::icon_button(
                "inbox-new-session-btn",
                IconName::Plus,
                px(28.0),
                px(16.0),
                self.state.new_session_draft.is_some(),
                p,
            ),
            new_session_tip,
            p,
        )
        .on_click(cx.listener(|this, _event, window, cx| {
            this.handle_begin_new_session_draft(window, cx);
        }));

        div()
            .h(px(50.0))
            .px(px(12.0))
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
                    .child(title_wrap),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .flex_shrink_0()
                    .child(new_btn),
            )
    }

    #[allow(dead_code)]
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
        let section = div()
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

        let mut items_scroll = div()
            .id("inbox-needs-approval-scroll")
            .w_full()
            .max_h(px(220.0))
            .overflow_y_scroll()
            .overflow_x_hidden()
            .flex()
            .flex_col()
            .gap(px(6.0));

        for item in items {
            let (item_id, tag, title, subtitle) = match &item {
                InboxApprovalItem::WorkflowCheckpoint {
                    run_id,
                    template_name,
                    step_label,
                    ..
                } => (
                    format!("inbox-approval-ckpt-{run_id}"),
                    "Checkpoint",
                    template_name.clone(),
                    step_label.clone(),
                ),
                InboxApprovalItem::Permission {
                    perm_id,
                    title,
                    subtitle,
                    ..
                } => (
                    format!("inbox-approval-perm-{perm_id}"),
                    "Permission",
                    title.clone(),
                    subtitle.clone(),
                ),
            };
            items_scroll = items_scroll.child(
                div()
                    .id(ElementId::Name(item_id.into()))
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

        Some(section.child(items_scroll))
    }

    /// Renders the root-overlay Inbox Filter Popover.
    #[allow(dead_code)]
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

        let mut head = div().flex().items_center().justify_between().child(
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
                    .border_color(if active { lc_ink } else { p.border_hairline })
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
                let active = self.state.selected_label_id.as_deref() == Some(label.id.as_str());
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
            .child(crate::motion::with_overlay_enter(
                card,
                "anim-inbox-filter-popover",
            ))
    }

    // ---- Task 6: Session cards, sub-sessions, ShowMore & context menu ----

    /// Renders the root-overlay Inbox View Switcher dropdown (`All`, `Running`,
    /// `Recently finished`, and Projects with nested Groups).
    pub(crate) fn render_inbox_view_switcher_popover(
        &self,
        now_ms: i64,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let mode = self.state.theme.mode;
        let model = build_inbox_view_switcher_model(&self.state, now_ms);
        let est_h = switcher_popover_estimate_height(&model);
        let (x, y) = ui_kit::clamp_menu_position(
            self.inbox_view_switcher_anchor,
            window.viewport_size(),
            size(px(VIEW_SWITCHER_WIDTH_PX), px(est_h)),
        );

        let highlighted_idx = self.menu_nav_index;
        let quick_row = |id: &'static str,
                         leading_icon: IconName,
                         label: &'static str,
                         selected: bool,
                         highlighted: bool,
                         dot: Option<Rgba>,
                         count: usize| {
            let mut trailing = div().flex().items_center().gap(px(6.0)).flex_shrink_0();
            if let Some(dot_color) = dot {
                trailing = trailing.child(ui_kit::status_dot(dot_color, px(6.0)));
            }
            trailing = trailing.child(
                div()
                    .text_size(px(11.0))
                    .text_color(p.text_muted)
                    .child(count.to_string()),
            );
            if selected {
                trailing = trailing.child(icon(IconName::Check, p.accent_primary, px(13.0)));
            }
            ui_kit::with_menu_focus_highlight(
                div()
                    .id(id)
                    .w_full()
                    .h(px(30.0))
                    .px(px(8.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(tinted(p.menu_hover_bg, 0.0))
                    .bg(if selected {
                        p.menu_active_bg
                    } else {
                        tinted(p.menu_hover_bg, 0.0)
                    })
                    .hover(|s| s.bg(p.menu_hover_bg))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                icon(
                                    leading_icon,
                                    if selected {
                                        p.text_primary
                                    } else {
                                        p.text_muted
                                    },
                                    px(14.0),
                                )
                                .flex_shrink_0(),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_size(px(12.5))
                                    .font_weight(if selected {
                                        FontWeight::SEMIBOLD
                                    } else {
                                        FontWeight::MEDIUM
                                    })
                                    .text_color(p.text_primary)
                                    .child(label),
                            ),
                    )
                    .child(trailing),
                highlighted,
                p,
            )
        };

        let mut card = div()
            .id("inbox-view-switcher-card")
            .occlude()
            .absolute()
            .left(x)
            .top(y)
            .w(px(VIEW_SWITCHER_WIDTH_PX))
            .max_h(px(VIEW_SWITCHER_MAX_HEIGHT_PX))
            .overflow_y_scroll()
            .track_scroll(&self.inbox_view_switcher_scroll)
            .p(px(5.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(p.menu_border)
            .bg(ui_kit::popover_menu_bg(p))
            .text_color(p.text_primary)
            .flex()
            .flex_col()
            .gap(px(1.0))
            .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                cx.stop_propagation();
            })
            .on_click(|_event, _window, cx| {
                cx.stop_propagation();
            })
            .child(
                quick_row(
                    "switcher-all-sessions",
                    IconName::MessageSquare,
                    "All sessions",
                    model.is_all_selected,
                    highlighted_idx == Some(0),
                    None,
                    model.all_count,
                )
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.activate_inbox_switcher_target(
                        crate::inbox_state::InboxSwitcherTarget::All,
                        cx,
                    );
                })),
            )
            .child(
                quick_row(
                    "switcher-running-sessions",
                    IconName::Activity,
                    "Running sessions",
                    model.is_running_selected,
                    highlighted_idx == Some(1),
                    (model.active_count > 0).then_some(p.status_positive),
                    model.active_count,
                )
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.activate_inbox_switcher_target(
                        crate::inbox_state::InboxSwitcherTarget::Running,
                        cx,
                    );
                })),
            )
            .child(
                quick_row(
                    "switcher-finished-sessions",
                    IconName::Clock,
                    "Recently finished",
                    model.is_finished_selected,
                    highlighted_idx == Some(2),
                    model.has_unread_finished.then_some(p.accent_primary),
                    model.finished_count,
                )
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.activate_inbox_switcher_target(
                        crate::inbox_state::InboxSwitcherTarget::RecentlyFinished,
                        cx,
                    );
                })),
            )
            .child(ui_kit::menu_divider(p))
            .child(
                div()
                    .px(px(8.0))
                    .pt(px(4.0))
                    .pb(px(3.0))
                    .text_size(px(10.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_muted)
                    .child("Projects"),
            );

        if model.projects.is_empty() {
            card = card.child(
                div()
                    .px(px(8.0))
                    .py(px(6.0))
                    .text_size(px(12.0))
                    .text_color(p.text_muted)
                    .child("No projects yet"),
            );
        } else {
            let mut flat_target_idx = 3usize;
            for (p_idx, proj) in model.projects.into_iter().enumerate() {
                let proj_target_idx = flat_target_idx;
                flat_target_idx = flat_target_idx.saturating_add(1);
                let proj_highlighted = highlighted_idx == Some(proj_target_idx);
                let icon_tint = proj
                    .color
                    .as_deref()
                    .map(|c| label_color_tokens(c, mode).dot)
                    .unwrap_or(p.text_muted);
                let status_dot = if proj.has_waiting {
                    Some(p.accent_amber)
                } else if proj.has_running {
                    Some(p.status_positive)
                } else {
                    None
                };
                let mut trailing = div().flex().items_center().gap(px(6.0)).flex_shrink_0();
                if let Some(dot_color) = status_dot {
                    trailing = trailing.child(ui_kit::status_dot(dot_color, px(6.0)));
                }
                trailing = trailing.child(
                    div()
                        .text_size(px(11.0))
                        .text_color(p.text_muted)
                        .child(proj.session_count.to_string()),
                );
                if proj.is_selected {
                    trailing = trailing.child(icon(IconName::Check, p.accent_primary, px(13.0)));
                }

                let target_proj_name = proj.name.clone();
                card = card.child(ui_kit::with_menu_focus_highlight(
                    div()
                        .id(ElementId::named_usize("switcher-project", p_idx))
                        .w_full()
                        .h(px(30.0))
                        .px(px(8.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(tinted(p.menu_hover_bg, 0.0))
                        .bg(if proj.is_selected {
                            p.menu_active_bg
                        } else {
                            tinted(p.menu_hover_bg, 0.0)
                        })
                        .hover(|s| s.bg(p.menu_hover_bg))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.activate_inbox_switcher_target(
                                crate::inbox_state::InboxSwitcherTarget::Project(
                                    target_proj_name.clone(),
                                ),
                                cx,
                            );
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .child(icon(proj.icon, icon_tint, px(14.0)).flex_shrink_0())
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .truncate()
                                        .text_size(px(12.5))
                                        .font_weight(if proj.is_selected {
                                            FontWeight::SEMIBOLD
                                        } else {
                                            FontWeight::MEDIUM
                                        })
                                        .text_color(p.text_primary)
                                        .child(proj.name.clone()),
                                ),
                        )
                        .child(trailing),
                    proj_highlighted,
                    p,
                ));

                for (g_idx, grp) in proj.groups.into_iter().enumerate() {
                    let grp_target_idx = flat_target_idx;
                    flat_target_idx = flat_target_idx.saturating_add(1);
                    let grp_highlighted = highlighted_idx == Some(grp_target_idx);
                    let g_proj_name = proj.name.clone();
                    let g_id = grp.id.clone();
                    let mut g_trailing = div().flex().items_center().gap(px(6.0)).flex_shrink_0();
                    g_trailing = g_trailing.child(
                        div()
                            .text_size(px(10.5))
                            .text_color(p.text_muted)
                            .child(grp.session_count.to_string()),
                    );
                    if grp.is_selected {
                        g_trailing =
                            g_trailing.child(icon(IconName::Check, p.accent_primary, px(12.5)));
                    }

                    card = card.child(ui_kit::with_menu_focus_highlight(
                        div()
                            .id(SharedString::from(format!(
                                "switcher-proj-{p_idx}-grp-{g_idx}"
                            )))
                            .w_full()
                            .h(px(26.0))
                            .pl(px(14.5))
                            .pr(px(8.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(tinted(p.menu_hover_bg, 0.0))
                            .bg(if grp.is_selected {
                                p.menu_active_bg
                            } else {
                                tinted(p.menu_hover_bg, 0.0)
                            })
                            .hover(|s| s.bg(p.menu_hover_bg))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                this.activate_inbox_switcher_target(
                                    crate::inbox_state::InboxSwitcherTarget::Group {
                                        project_name: g_proj_name.clone(),
                                        group_id: g_id.clone(),
                                    },
                                    cx,
                                );
                            }))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .h_full()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.0))
                                    .border_l_1()
                                    .border_color(p.border_hairline)
                                    .pl(px(14.5))
                                    .child(
                                        icon(
                                            IconName::Layers,
                                            if grp.is_selected {
                                                p.accent_primary
                                            } else {
                                                p.text_muted
                                            },
                                            px(12.5),
                                        )
                                        .flex_shrink_0(),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .truncate()
                                            .text_size(px(12.0))
                                            .font_weight(if grp.is_selected {
                                                FontWeight::SEMIBOLD
                                            } else {
                                                FontWeight::NORMAL
                                            })
                                            .text_color(if grp.is_selected || grp_highlighted {
                                                p.text_primary
                                            } else {
                                                p.text_secondary
                                            })
                                            .child(grp.name),
                                    ),
                            )
                            .child(g_trailing),
                        grp_highlighted,
                        p,
                    ));
                }
            }
        }

        div()
            .id("inbox-view-switcher-overlay")
            .occlude()
            .absolute()
            .inset_0()
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.close_inbox_view_switcher(cx);
            }))
            .child(crate::motion::with_overlay_enter(
                card,
                "anim-inbox-view-switcher",
            ))
    }

    pub(crate) fn open_session_context_menu(
        &mut self,
        session_id: String,
        position: Point<Pixels>,
        source: SessionMenuSource,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_sidebar_popover(cx);
        self.inbox_view_switcher_open = false;
        self.inbox_filter_open = false;
        self.state.close_header_popover();
        self.handle_close_composer_pickers(cx);
        self.menu_nav_index = None;
        self.session_context_menu = Some(SessionContextMenuState {
            session_id,
            position,
            source,
        });
        window.focus(&self.focus_handle);
        cx.notify();
    }

    pub(crate) fn close_session_context_menu(&mut self, cx: &mut Context<Self>) {
        if self.session_context_menu.take().is_some() {
            self.menu_nav_index = None;
            cx.notify();
        }
    }

    pub(crate) fn close_inbox_overlays(&mut self, cx: &mut Context<Self>) {
        let had_switcher = self.inbox_view_switcher_open;
        self.inbox_view_switcher_open = false;
        let had_filter = self.inbox_filter_open;
        self.inbox_filter_open = false;
        let had_menu = self.session_context_menu.take().is_some();
        if had_switcher || had_filter || had_menu {
            self.menu_nav_index = None;
            cx.notify();
        }
    }

    pub(crate) fn handle_session_menu_action(
        &mut self,
        session_id: String,
        action: SessionMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let menu_anchor = self
            .session_context_menu
            .as_ref()
            .map(|m| m.position)
            .unwrap_or_default();
        self.session_context_menu = None;
        match action {
            SessionMenuAction::Open => {
                self.update_selection_and_notify(cx, move |state| {
                    state.select_session(session_id);
                });
            }
            SessionMenuAction::CreateSubSession => {
                self.handle_begin_sub_session_draft(session_id, window, cx);
            }
            SessionMenuAction::DetachFromParent => {
                self.mutate_session_parent(session_id, None, false, window, cx);
            }
            SessionMenuAction::SplitRight => {
                self.handle_open_session_in_split(session_id, SplitDirection::Column, cx);
            }
            SessionMenuAction::SplitDown => {
                self.handle_open_session_in_split(session_id, SplitDirection::Row, cx);
            }
            SessionMenuAction::TogglePin => {
                if let Some(sess) = self
                    .state
                    .snapshot
                    .sessions
                    .iter()
                    .find(|s| s.id == session_id)
                {
                    let existing_pin = sess.pinned_at_ms;
                    let next_pinned = existing_pin.is_none();
                    self.mutate_session_pin(
                        session_id,
                        next_pinned,
                        existing_pin,
                        false,
                        window,
                        cx,
                    );
                }
            }
            SessionMenuAction::Status => {
                self.open_session_lifecycle_popover(session_id, menu_anchor, window, cx);
            }
            SessionMenuAction::Rename => {
                self.open_session_and_start_rename(session_id, window, cx);
            }
            SessionMenuAction::MoveProject => {
                self.open_move_project_modal(session_id, window, cx);
            }
            SessionMenuAction::AttachParent => {
                self.open_attach_parent_modal(session_id, window, cx);
            }
            SessionMenuAction::DeleteSession => {
                self.open_delete_session_modal(session_id, window, cx);
            }
        }
    }

    /// Renders the root-overlay right-click / `⋯` Session Context Menu.
    pub(crate) fn render_session_context_menu(
        &self,
        menu_state: &SessionContextMenuState,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let p = theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let items = build_session_context_menu_items(&self.state, &menu_state.session_id);
        let menu_size = size(
            px(SESSION_MENU_WIDTH_PX),
            px(session_menu_height_px(&items)),
        );
        let (x, y) =
            ui_kit::clamp_menu_position(menu_state.position, window.viewport_size(), menu_size);
        let sid = menu_state.session_id.clone();

        let mut card = div()
            .id("session-context-menu-card")
            .occlude()
            .absolute()
            .left(x)
            .top(y)
            .w(px(SESSION_MENU_WIDTH_PX))
            .flex()
            .flex_col()
            .p(px(4.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(p.menu_border)
            .bg(ui_kit::popover_menu_bg(p))
            .text_color(p.text_primary)
            .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                cx.stop_propagation();
            })
            .on_mouse_down(MouseButton::Right, |_event, _window, cx| {
                cx.stop_propagation();
            })
            .on_click(|_event, _window, cx| {
                cx.stop_propagation();
            });

        for (idx, item) in items.iter().enumerate() {
            match item {
                SessionMenuItem::Divider => {
                    card = card.child(ui_kit::menu_divider(p));
                }
                SessionMenuItem::Action {
                    action,
                    icon: icon_name,
                    label,
                    danger,
                    disabled,
                    locked_reason,
                } => {
                    if *disabled {
                        let row = div()
                            .id(ElementId::named_usize("session-menu-item-disabled", idx))
                            .w_full()
                            .h(px(30.0))
                            .px(px(8.0))
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .rounded(px(6.0))
                            .opacity(0.55)
                            .child(icon(*icon_name, p.text_muted, px(15.0)).flex_shrink_0())
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_size(px(12.5))
                                    .text_color(p.text_muted)
                                    .child(match locked_reason {
                                        Some(reason) => format!("{label} ({reason})"),
                                        None => (*label).to_string(),
                                    }),
                            )
                            .child(icon(IconName::Lock, p.text_muted, px(13.0)).flex_shrink_0());
                        card = card.child(row);
                    } else {
                        let action = *action;
                        let target_sid = sid.clone();
                        let highlighted = self.menu_nav_index == Some(idx);
                        card = card.child(
                            ui_kit::with_menu_focus_highlight(
                                ui_kit::menu_item_row(
                                    ElementId::named_usize("session-menu-item", idx),
                                    Some(*icon_name),
                                    *label,
                                    *danger,
                                    false,
                                    false,
                                    p,
                                ),
                                highlighted,
                                p,
                            )
                            .on_click(cx.listener(
                                move |this, _event, window, cx| {
                                    this.handle_session_menu_action(
                                        target_sid.clone(),
                                        action,
                                        window,
                                        cx,
                                    );
                                },
                            )),
                        );
                    }
                }
            }
        }

        div()
            .id("session-context-menu-overlay")
            .occlude()
            .absolute()
            .inset_0()
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _event, _window, cx| {
                    this.close_session_context_menu(cx);
                }),
            )
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.close_session_context_menu(cx);
            }))
            .child(crate::motion::with_overlay_enter(
                card,
                "anim-session-context-menu",
            ))
    }

    #[allow(clippy::too_many_arguments)]
    fn render_session_card_v2(
        &self,
        section_prefix: &'static str,
        idx: usize,
        sess: &Session,
        child_count: usize,
        children_collapsed: bool,
        now_ms: i64,
        p: &ThemeTokens,
        mode: theme::ThemeMode,
        view_entity: Entity<Self>,
    ) -> Stateful<Div> {
        let is_selected = self.state.new_session_draft.is_none()
            && self.state.selected_session_id.as_deref() == Some(sess.id.as_str());
        let is_menu_open = self
            .session_context_menu
            .as_ref()
            .is_some_and(|m| m.session_id == sess.id);
        let is_split_open = !is_selected
            && self
                .state
                .split_workspace
                .layout_for_scope(&self.state.active_split_scope())
                .is_some_and(|l| l.is_split() && l.contains_session(&sess.id));
        let card_group = SharedString::from(format!("inbox-card-{section_prefix}-{idx}"));
        let effective_status = self.state.effective_session_status(sess);
        let waiting_subagents = self.state.effective_waiting_subagents(sess);
        let is_unread = effective_status == SessionStatus::Idle
            && self.state.is_session_unread_completed(&sess.id);
        let (card_bg, _card_border, hover_bg) =
            if is_unread && effective_status == SessionStatus::Idle {
                if is_selected {
                    (
                        p.status_positive_surface,
                        p.status_positive_border,
                        p.status_positive_surface,
                    )
                } else {
                    (
                        tinted(p.status_positive_surface, 0.74),
                        tinted(p.status_positive_border, 0.65),
                        p.status_positive_surface,
                    )
                }
            } else {
                let (bg, border, hover) =
                    session_card_palette(effective_status, is_selected, self.state.theme.mode, p);
                // Active/running cards get a soft surface wash; idle Recent items sit flush.
                let flat_bg = if is_split_open {
                    tinted(p.accent_primary, 0.08)
                } else if is_menu_open && !is_selected {
                    p.bg_session_hover
                } else if !is_selected && effective_status == SessionStatus::Running {
                    tinted(p.status_positive_surface, 0.42)
                } else if !is_selected && effective_status == SessionStatus::Idle {
                    gpui::Rgba { a: 0.0, ..bg }
                } else {
                    bg
                };
                (flat_bg, border, hover)
            };
        let accent_bar_color = if is_selected {
            Some(match effective_status {
                SessionStatus::WaitingPermission => p.accent_amber_ink,
                SessionStatus::Error => p.status_negative_ink,
                _ if is_unread => p.status_positive,
                _ => p.accent_primary,
            })
        } else if is_split_open {
            Some(tinted(p.accent_primary, 0.55))
        } else if effective_status == SessionStatus::WaitingPermission {
            Some(p.accent_amber_ink)
        } else if effective_status == SessionStatus::Running {
            Some(p.status_positive)
        } else if effective_status == SessionStatus::Error {
            Some(p.status_negative)
        } else if section_prefix == "pin" {
            Some(tinted(p.accent_amber, 0.45))
        } else {
            None
        };

        let title = if sess.title.trim().is_empty() {
            sess.id.clone()
        } else {
            sess.title.clone()
        };
        let rel_time = format_relative_time(sess.updated_at_ms, now_ms);
        let active_subagents_summary = inbox_active_subagents_summary(&sess.subagents);
        let emphasize_title = is_selected
            || is_unread
            || effective_status == SessionStatus::Running
            || effective_status == SessionStatus::WaitingPermission;

        let mut top_left = div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .items_center()
            .gap(px(7.0));
        if let Some(lc_state) = sess.lifecycle_state {
            let lc_meta = lifecycle_meta_en(lc_state);
            let lc_color = lifecycle_ink(lc_meta.color_key, p);
            let lc_sid = sess.id.clone();
            let lc_entity = view_entity.clone();
            let lc_hover_bg = p.bg_hover;
            top_left = top_left.child(
                div()
                    .id(SharedString::from(format!(
                        "session-lc-btn-{section_prefix}-{idx}-{}",
                        sess.id
                    )))
                    .flex_shrink_0()
                    .w(px(18.0))
                    .h(px(18.0))
                    .rounded(px(4.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(move |s| s.bg(lc_hover_bg))
                    .on_click(move |event: &gpui::ClickEvent, window, cx| {
                        cx.stop_propagation();
                        let sid = lc_sid.clone();
                        let pos = event.position();
                        lc_entity.update(cx, |this, cx| {
                            this.open_session_lifecycle_popover(sid, pos, window, cx);
                        });
                    })
                    .child(icon(lc_meta.icon, lc_color, px(13.0)).flex_shrink_0()),
            );
        }
        if is_unread {
            top_left = top_left.child(ui_kit::status_dot(p.status_positive, px(7.0)));
        }
        let (title_size, title_line_height) = session_title_typography(false);
        let is_dropped = sess.lifecycle_state == Some(SessionLifecycleState::Dropped);
        top_left = top_left.child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(title_size))
                .line_height(px(title_line_height))
                .font_weight(if emphasize_title {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(if is_dropped {
                    p.text_muted
                } else {
                    p.text_primary
                })
                .when(is_dropped, |el| el.line_through())
                .child(title),
        );

        let menu_btn_sid = sess.id.clone();
        let menu_btn_entity = view_entity.clone();
        let menu_btn = div()
            .id(SharedString::from(format!(
                "session-menu-btn-{section_prefix}-{idx}-{}",
                sess.id
            )))
            .flex_shrink_0()
            .w(px(22.0))
            .h(px(20.0))
            .rounded(px(5.0))
            .opacity(if is_menu_open { 1.0 } else { 0.0 })
            .group_hover(card_group.clone(), |s| s.opacity(1.0))
            .hover(|s| s.bg(tinted(p.text_primary, 0.10)))
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                cx.stop_propagation();
            })
            .on_click(move |event: &gpui::ClickEvent, window, cx| {
                cx.stop_propagation();
                let sid = menu_btn_sid.clone();
                let pos = event.position();
                menu_btn_entity.update(cx, |this, cx| {
                    this.open_session_context_menu(sid, pos, SessionMenuSource::Button, window, cx);
                });
            })
            .child(icon(IconName::MoreHorizontal, p.text_muted, px(14.0)));

        let top_trailing = div()
            .flex()
            .items_center()
            .gap(px(4.0))
            .flex_shrink_0()
            .child(menu_btn);

        // Row 1 (optional): project label without border — hidden when filtered to a single project.
        let proj = sess.project_name.trim();
        let project_row = if self.state.selected_project.is_none() && !proj.is_empty() {
            let proj_icon = project_icon_name(&self.state.project_appearance, proj);
            let p_dot = match project_color_name(&self.state.project_appearance, proj) {
                Some(c) => label_color_tokens(c, mode).dot,
                None => p.text_muted,
            };
            Some(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.5))
                    .min_w(px(0.0))
                    .child(icon(proj_icon, p_dot, px(11.0)).flex_shrink_0())
                    .child(
                        div()
                            .truncate()
                            .text_size(px(11.0))
                            .line_height(px(14.0))
                            .text_color(p.text_muted)
                            .child(proj.to_string()),
                    ),
            )
        } else {
            None
        };

        let top_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .w_full()
            .child(top_left)
            .child(top_trailing);

        let activity_text =
            format_single_line_activity(self.state.effective_session_activity(sess));
        let summary_text = if activity_text.is_empty() {
            let cleaned = strip_markdown_summary(&sess.summary);
            if !cleaned.is_empty() && !cleaned.eq_ignore_ascii_case(sess.title.trim()) {
                Some(cleaned)
            } else {
                None
            }
        } else {
            None
        };

        // Row 3: Time · Status · optional pin/worktree/group/labels on left; sub count + agent logo on right.
        let mut meta_left = div()
            .flex_1()
            .min_w(px(0.0))
            .overflow_hidden()
            .flex()
            .items_center()
            .gap(px(6.0));

        if !rel_time.is_empty() {
            meta_left = meta_left.child(
                div()
                    .flex_shrink_0()
                    .text_size(px(11.0))
                    .line_height(px(14.0))
                    .text_color(if is_selected {
                        p.text_secondary
                    } else {
                        p.text_muted
                    })
                    .child(rel_time),
            );
        }

        let indicator =
            ui_kit::resolve_session_status_indicator(effective_status, waiting_subagents);
        if let Some(el) = ui_kit::session_status_indicator(
            ElementId::Name(format!("inbox-spin-{section_prefix}-{idx}-{}", sess.id).into()),
            indicator,
            px(13.0),
            false,
            p,
        ) {
            meta_left = meta_left.child(el);
        } else if is_unread {
            meta_left = meta_left.child(
                div()
                    .flex_shrink_0()
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded_full()
                    .border_1()
                    .border_color(p.status_positive_border)
                    .bg(p.status_positive_surface)
                    .text_size(px(10.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.status_positive_ink)
                    .child("Just now"),
            );
        }

        if sess.pinned_at_ms.is_some() {
            let unpin_sid = sess.id.clone();
            let existing_pin = sess.pinned_at_ms;
            let unpin_entity = view_entity.clone();
            meta_left = meta_left.child(
                div()
                    .id(SharedString::from(format!(
                        "inbox-unpin-{section_prefix}-{idx}-{}",
                        sess.id
                    )))
                    .flex_shrink_0()
                    .p(px(2.5))
                    .rounded(px(4.0))
                    .bg(p.accent_amber_surface)
                    .hover(|s| s.bg(p.accent_amber_hover))
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(move |_event, window, cx| {
                        cx.stop_propagation();
                        let sid = unpin_sid.clone();
                        unpin_entity.update(cx, |this, cx| {
                            this.mutate_session_pin(sid, false, existing_pin, false, window, cx);
                        });
                    })
                    .child(icon(IconName::Pin, p.accent_amber_ink, px(11.0))),
            );
        }

        if let Some(wt) = sess.worktree.as_ref() {
            let tooltip = if wt.base_branch.trim().is_empty() {
                format!("Worktree: {}", wt.worktree_path)
            } else {
                format!(
                    "Base branch: {} · Worktree: {}",
                    wt.base_branch, wt.worktree_path
                )
            };
            let badge = div()
                .id(SharedString::from(format!(
                    "inbox-wt-badge-{section_prefix}-{idx}-{}",
                    sess.id
                )))
                .flex_shrink_0()
                .max_w(px(150.0))
                .px(px(5.0))
                .py(px(1.0))
                .rounded(px(4.0))
                .border_1()
                .border_color(p.border_hairline)
                .bg(p.bg_raised)
                .flex()
                .items_center()
                .gap(px(3.5))
                .child(icon(IconName::GitBranch, p.text_muted, px(10.0)).flex_shrink_0())
                .child(
                    div()
                        .truncate()
                        .text_size(px(10.0))
                        .text_color(p.text_secondary)
                        .child(wt.worktree_branch.clone()),
                );
            meta_left = meta_left.child(crate::ui_kit::with_tooltip(badge, tooltip, p));
        }

        let uncommitted_count = self.state.uncommitted_file_count(&sess.id);
        if uncommitted_count > 0 {
            let badge = div()
                .id(SharedString::from(format!(
                    "inbox-uncommitted-badge-{section_prefix}-{idx}-{}",
                    sess.id
                )))
                .flex_shrink_0()
                .px(px(5.0))
                .py(px(1.0))
                .rounded(px(4.0))
                .border_1()
                .border_color(p.accent_amber_border)
                .bg(p.accent_amber_surface)
                .flex()
                .items_center()
                .gap(px(3.0))
                .child(icon(IconName::FileDiff, p.accent_amber_ink, px(10.0)).flex_shrink_0())
                .child(
                    div()
                        .text_size(px(10.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.accent_amber_ink)
                        .child(format_uncommitted_badge_label(uncommitted_count)),
                );
            meta_left = meta_left.child(crate::ui_kit::with_tooltip(
                badge,
                format_uncommitted_badge_tooltip(uncommitted_count),
                p,
            ));
        }

        if let Some(grp) = (!sess.group_id.trim().is_empty())
            .then(|| self.groups_by_id.get(sess.group_id.trim()))
            .flatten()
            .filter(|grp| self.state.selected_group_id.as_deref() != Some(grp.id.as_str()))
        {
            meta_left = meta_left.child(
                div()
                    .flex_shrink_0()
                    .max_w(px(120.0))
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(icon(IconName::Layers, p.text_muted, px(10.5)).flex_shrink_0())
                    .child(
                        div()
                            .truncate()
                            .text_size(px(10.0))
                            .text_color(p.text_secondary)
                            .child(grp.name.clone()),
                    ),
            );
        }

        let mut seen_labels = HashSet::new();
        let resolved_labels: Vec<&SessionLabel> = sess
            .label_ids
            .iter()
            .filter(|id| seen_labels.insert(id.as_str()))
            .filter_map(|id| self.labels_by_id.get(id.as_str()))
            .collect();
        for label in resolved_labels.iter().take(3) {
            meta_left = meta_left.child(render_themed_label_chip(label, mode));
        }
        if resolved_labels.len() > 3 {
            meta_left = meta_left.child(render_label_overflow_chip(
                resolved_labels.len().saturating_sub(3),
                p,
            ));
        }

        let mut meta_trailing = div().flex().items_center().gap(px(5.0)).flex_shrink_0();

        if child_count > 0 {
            let collapse_sid = sess.id.clone();
            let collapse_entity = view_entity.clone();
            let chevron_icon = if children_collapsed {
                IconName::ChevronRight
            } else {
                IconName::ChevronDown
            };
            let collapsed_child_dot = if children_collapsed {
                let children = self.state.child_sessions_of(&sess.id);
                if children.iter().any(|c| {
                    self.state.effective_session_status(c) == SessionStatus::WaitingPermission
                }) {
                    Some(p.accent_amber)
                } else if children
                    .iter()
                    .any(|c| self.state.effective_session_status(c) == SessionStatus::Running)
                    || children
                        .iter()
                        .any(|c| self.state.is_session_unread_completed(&c.id))
                {
                    Some(p.status_positive)
                } else {
                    None
                }
            } else {
                None
            };
            meta_trailing = meta_trailing.child(
                div()
                    .id(SharedString::from(format!(
                        "inbox-collapse-{section_prefix}-{idx}-{}",
                        sess.id
                    )))
                    .flex_shrink_0()
                    .px(px(6.0))
                    .py(px(1.5))
                    .rounded_full()
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .hover(|s| s.bg(p.bg_hover))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(3.0))
                    .text_size(px(10.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_secondary)
                    .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(move |_event, _window, cx| {
                        cx.stop_propagation();
                        let pid = collapse_sid.clone();
                        collapse_entity.update(cx, |this, cx| {
                            this.update_selection_and_notify(cx, move |state| {
                                state.toggle_parent_collapsed(&pid);
                            });
                        });
                    })
                    .when_some(collapsed_child_dot, |el, dot_color| {
                        el.child(ui_kit::status_dot(dot_color, px(6.0)))
                    })
                    .child(icon(chevron_icon, p.text_muted, px(11.0)))
                    .child(format!("{child_count} sub")),
            );
        }

        meta_trailing = meta_trailing.child(
            div()
                .flex_shrink_0()
                .flex()
                .items_center()
                .child(agent_logo(&sess.agent_type, p.text_secondary, px(12.5))),
        );

        let meta_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .w_full()
            .child(meta_left)
            .child(meta_trailing);

        let select_sid = sess.id.clone();
        let select_entity = view_entity.clone();
        let ctx_sid = sess.id.clone();
        let ctx_entity = view_entity;

        let mut card = div()
            .id(SharedString::from(format!(
                "session-{section_prefix}-{idx}-{}",
                sess.id
            )))
            .group(card_group)
            .relative()
            .overflow_hidden()
            .w_full()
            .px(px(12.0))
            .py(px(10.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .bg(card_bg)
            .when_some(accent_bar_color, |el, bar_color| {
                el.child(
                    div()
                        .absolute()
                        .top(px(0.0))
                        .bottom(px(0.0))
                        .left(px(0.0))
                        .w(px(3.0))
                        .bg(bar_color),
                )
            })
            .when(
                sess.lifecycle_state == Some(SessionLifecycleState::Dropped),
                |el| el.opacity(0.65),
            )
            .hover(move |style| style.bg(hover_bg))
            .cursor_pointer()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .on_mouse_down(
                MouseButton::Right,
                move |event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    let sid = ctx_sid.clone();
                    let pos = event.position;
                    ctx_entity.update(cx, |this, cx| {
                        this.open_session_context_menu(
                            sid,
                            pos,
                            SessionMenuSource::Context,
                            window,
                            cx,
                        );
                    });
                },
            )
            .on_click(move |_event, _window, cx| {
                let target_id = select_sid.clone();
                select_entity.update(cx, |this, cx| {
                    this.update_selection_and_notify(cx, move |state| {
                        state.select_session(target_id);
                    });
                });
            })
            .when_some(project_row, |el, row| el.child(row))
            .child(top_row)
            .child(meta_row);

        if !activity_text.is_empty() {
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .w_full()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .child(
                        if crate::motion::should_pulse_running_dot(
                            effective_status == SessionStatus::Running,
                            crate::motion::should_animate_repeating(),
                        ) {
                            let dot_id = ElementId::Name(
                                format!("anim-run-dot-{section_prefix}-{idx}-{}", sess.id).into(),
                            );
                            ui_kit::status_dot(p.status_positive, px(6.0))
                                .with_animation(
                                    dot_id,
                                    crate::motion::running_pulse_animation(),
                                    |el, delta| el.opacity(delta),
                                )
                                .into_any_element()
                        } else {
                            ui_kit::status_dot(p.status_positive, px(6.0)).into_any_element()
                        },
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(SESSION_CARD_SUMMARY_SIZE_PX))
                            .text_color(p.status_positive_ink)
                            .child(activity_text),
                    ),
            );
        } else if let Some(summary) = summary_text {
            card = card.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .truncate()
                    .text_size(px(SESSION_CARD_SUMMARY_SIZE_PX))
                    .text_color(p.text_muted)
                    .child(summary),
            );
        }

        if let Some((sub_summary, has_waiting_perm)) = active_subagents_summary {
            let dot_color = if has_waiting_perm {
                p.accent_amber
            } else {
                p.status_positive
            };
            let text_color = if has_waiting_perm {
                p.accent_amber_ink
            } else {
                p.status_positive_ink
            };
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .min_w(px(0.0))
                    .child(ui_kit::status_dot(dot_color, px(6.0)))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(11.0))
                            .text_color(text_color)
                            .child(sub_summary),
                    ),
            );
        }

        let hover_title = if sess.title.trim().is_empty() {
            sess.id.as_str()
        } else {
            sess.title.as_str()
        };
        let hover_detail = build_session_hover_detail(
            sess,
            effective_status,
            hover_title,
            now_ms,
            self.state.context_usage_for_session(sess),
            self.state
                .snapshot
                .groups
                .iter()
                .find(|g| g.id == sess.group_id)
                .map(|g| g.name.as_str()),
        );
        let popover_bg = p.bg_card;
        let popover_border = p.border_strong;
        let popover_text = p.text_primary;
        let popover_secondary = p.text_secondary;
        let popover_muted = p.text_muted;
        let popover_track = p.border_hairline;
        let popover_status_color = match effective_status {
            SessionStatus::Running => p.status_positive,
            SessionStatus::WaitingPermission => p.accent_amber_ink,
            SessionStatus::Error => p.status_negative_ink,
            SessionStatus::Idle => p.text_muted,
        };
        let popover_bar_color = match hover_detail.context_percent {
            Some(pct) if pct >= 95 => p.status_negative,
            Some(pct) if pct >= 80 => p.accent_amber,
            _ => p.status_positive,
        };
        let hover_agent = sess.agent_type.clone();

        card.tooltip(move |_window, cx| {
            let detail = hover_detail.clone();
            let agent = hover_agent.clone();
            cx.new(move |_| SessionHoverPopover {
                detail,
                agent,
                bg: popover_bg,
                border: popover_border,
                fg: popover_text,
                secondary: popover_secondary,
                muted: popover_muted,
                track: popover_track,
                status_color: popover_status_color,
                bar_color: popover_bar_color,
            })
            .into()
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn render_sub_session_row(
        &self,
        section_prefix: &'static str,
        idx: usize,
        sess: &Session,
        now_ms: i64,
        p: &ThemeTokens,
        mode: theme::ThemeMode,
        view_entity: Entity<Self>,
    ) -> Div {
        let is_branch = sess.branch_origin.is_some();
        let is_selected = self.state.new_session_draft.is_none()
            && self.state.selected_session_id.as_deref() == Some(sess.id.as_str());
        let is_menu_open = self
            .session_context_menu
            .as_ref()
            .is_some_and(|m| m.session_id == sess.id);
        let is_split_open = !is_selected
            && self
                .state
                .split_workspace
                .layout_for_scope(&self.state.active_split_scope())
                .is_some_and(|l| l.is_split() && l.contains_session(&sess.id));
        let card_group = SharedString::from(format!("inbox-sub-{section_prefix}-{idx}"));
        let effective_status = self.state.effective_session_status(sess);
        let waiting_subagents = self.state.effective_waiting_subagents(sess);
        let is_unread = effective_status == SessionStatus::Idle
            && self.state.is_session_unread_completed(&sess.id);
        let (card_bg, _card_border, hover_bg) =
            if is_unread && effective_status == SessionStatus::Idle {
                if is_selected {
                    (
                        p.status_positive_surface,
                        p.status_positive_border,
                        p.status_positive_surface,
                    )
                } else {
                    (
                        tinted(p.status_positive_surface, 0.74),
                        tinted(p.status_positive_border, 0.65),
                        p.status_positive_surface,
                    )
                }
            } else {
                let (bg, border, hover) =
                    session_card_palette(effective_status, is_selected, self.state.theme.mode, p);
                // Active/running cards get a soft surface wash; idle Recent items sit flush.
                let flat_bg = if is_split_open {
                    tinted(p.accent_primary, 0.08)
                } else if is_menu_open && !is_selected {
                    p.bg_session_hover
                } else if !is_selected && effective_status == SessionStatus::Running {
                    tinted(p.status_positive_surface, 0.42)
                } else if !is_selected && effective_status == SessionStatus::Idle {
                    gpui::Rgba { a: 0.0, ..bg }
                } else {
                    bg
                };
                (flat_bg, border, hover)
            };
        let accent_bar_color = if is_selected {
            Some(match effective_status {
                SessionStatus::WaitingPermission => p.accent_amber_ink,
                SessionStatus::Error => p.status_negative_ink,
                _ if is_unread => p.status_positive,
                _ => p.accent_primary,
            })
        } else if is_split_open {
            Some(tinted(p.accent_primary, 0.55))
        } else if effective_status == SessionStatus::WaitingPermission {
            Some(p.accent_amber_ink)
        } else if effective_status == SessionStatus::Running {
            Some(p.status_positive)
        } else if effective_status == SessionStatus::Error {
            Some(p.status_negative)
        } else if section_prefix == "pin" {
            Some(tinted(p.accent_amber, 0.45))
        } else {
            None
        };
        let title = if sess.title.trim().is_empty() {
            sess.id.clone()
        } else {
            sess.title.clone()
        };
        let rel_time = format_relative_time(sess.updated_at_ms, now_ms);

        let mut top_left = div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .items_center()
            .gap(px(5.0))
            .child(
                icon(
                    IconName::GitBranch,
                    if is_branch {
                        p.accent_primary
                    } else {
                        p.text_muted
                    },
                    px(12.0),
                )
                .flex_shrink_0(),
            );
        if let Some(lc_state) = sess.lifecycle_state {
            let lc_meta = lifecycle_meta_en(lc_state);
            top_left = top_left.child(
                icon(lc_meta.icon, lifecycle_ink(lc_meta.color_key, p), px(12.0)).flex_shrink_0(),
            );
        }
        if is_unread {
            top_left = top_left.child(ui_kit::status_dot(p.status_positive, px(6.5)));
        }
        let (sub_title_size, sub_title_line_height) = session_title_typography(true);
        let is_sub_dropped = sess.lifecycle_state == Some(SessionLifecycleState::Dropped);
        top_left = top_left.child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(sub_title_size))
                .line_height(px(sub_title_line_height))
                .font_weight(if is_selected || is_unread {
                    FontWeight::SEMIBOLD
                } else {
                    FontWeight::MEDIUM
                })
                .text_color(if is_sub_dropped {
                    p.text_muted
                } else {
                    p.text_primary
                })
                .when(is_sub_dropped, |el| el.line_through())
                .child(title),
        );

        let menu_btn_sid = sess.id.clone();
        let menu_btn_entity = view_entity.clone();
        let menu_btn = div()
            .id(SharedString::from(format!(
                "sub-menu-btn-{section_prefix}-{idx}-{}",
                sess.id
            )))
            .flex_shrink_0()
            .w(px(20.0))
            .h(px(18.0))
            .rounded(px(4.0))
            .opacity(if is_menu_open { 1.0 } else { 0.0 })
            .group_hover(card_group.clone(), |s| s.opacity(1.0))
            .hover(|s| s.bg(tinted(p.text_primary, 0.10)))
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                cx.stop_propagation();
            })
            .on_click(move |event: &gpui::ClickEvent, window, cx| {
                cx.stop_propagation();
                let sid = menu_btn_sid.clone();
                let pos = event.position();
                menu_btn_entity.update(cx, |this, cx| {
                    this.open_session_context_menu(sid, pos, SessionMenuSource::Button, window, cx);
                });
            })
            .child(icon(IconName::MoreHorizontal, p.text_muted, px(13.0)));

        let mut top_trailing = div()
            .flex()
            .items_center()
            .gap(px(4.0))
            .flex_shrink_0()
            .child(menu_btn);
        if !rel_time.is_empty() {
            top_trailing = top_trailing.child(
                div()
                    .text_size(px(10.5))
                    .text_color(p.text_muted)
                    .child(rel_time),
            );
        }

        let mut meta_left = div()
            .flex_1()
            .min_w(px(0.0))
            .overflow_hidden()
            .flex()
            .items_center()
            .gap(px(4.0))
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .child(agent_logo(&sess.agent_type, p.text_secondary, px(12.0))),
            );

        if sess.pinned_at_ms.is_some() {
            let unpin_sid = sess.id.clone();
            let existing_pin = sess.pinned_at_ms;
            let unpin_entity = view_entity.clone();
            meta_left = meta_left.child(
                div()
                    .id(SharedString::from(format!(
                        "sub-unpin-{section_prefix}-{idx}-{}",
                        sess.id
                    )))
                    .flex_shrink_0()
                    .p(px(2.0))
                    .rounded(px(4.0))
                    .bg(p.accent_amber_surface)
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(move |_event, window, cx| {
                        cx.stop_propagation();
                        let sid = unpin_sid.clone();
                        unpin_entity.update(cx, |this, cx| {
                            this.mutate_session_pin(sid, false, existing_pin, false, window, cx);
                        });
                    })
                    .child(icon(IconName::Pin, p.accent_amber_ink, px(10.0))),
            );
        }

        let mut seen_labels = HashSet::new();
        let resolved_labels: Vec<&SessionLabel> = sess
            .label_ids
            .iter()
            .filter(|id| seen_labels.insert(id.as_str()))
            .filter_map(|id| self.labels_by_id.get(id.as_str()))
            .collect();
        for label in resolved_labels.iter().take(2) {
            meta_left = meta_left.child(render_themed_label_chip(label, mode));
        }
        if resolved_labels.len() > 2 {
            meta_left = meta_left.child(render_label_overflow_chip(
                resolved_labels.len().saturating_sub(2),
                p,
            ));
        }

        let mut meta_trailing = div().flex().items_center().gap(px(4.0)).flex_shrink_0();
        let indicator =
            ui_kit::resolve_session_status_indicator(effective_status, waiting_subagents);
        if let Some(el) = ui_kit::session_status_indicator(
            ElementId::Name(format!("inbox-sub-spin-{}", sess.id).into()),
            indicator,
            px(13.0),
            true,
            p,
        ) {
            meta_trailing = meta_trailing.child(el);
        } else if is_unread {
            meta_trailing = meta_trailing.child(
                div()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded_full()
                    .border_1()
                    .border_color(p.status_positive_border)
                    .bg(p.status_positive_surface)
                    .text_size(px(9.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.status_positive_ink)
                    .child("Just now"),
            );
        }

        let select_sid = sess.id.clone();
        let select_entity = view_entity.clone();
        let ctx_sid = sess.id.clone();
        let ctx_entity = view_entity;

        let activity_text =
            format_single_line_activity(self.state.effective_session_activity(sess));
        let summary_text = if activity_text.is_empty() {
            let cleaned = strip_markdown_summary(&sess.summary);
            if !cleaned.is_empty() && !cleaned.eq_ignore_ascii_case(sess.title.trim()) {
                Some(cleaned)
            } else {
                None
            }
        } else {
            None
        };

        let mut card = div()
            .id(SharedString::from(format!(
                "sub-session-{section_prefix}-{idx}-{}",
                sess.id
            )))
            .group(card_group)
            .relative()
            .overflow_hidden()
            .w_full()
            .pl(px(26.0))
            .pr(px(14.0))
            .py(px(9.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .bg(card_bg)
            .child(
                div()
                    .absolute()
                    .top(px(0.0))
                    .bottom(px(0.0))
                    .left(px(14.0))
                    .w(px(2.0))
                    .bg(if is_branch {
                        tinted(p.accent_primary, 0.45)
                    } else {
                        p.border_hairline
                    }),
            )
            .when_some(accent_bar_color, |el, bar_color| {
                el.child(
                    div()
                        .absolute()
                        .top(px(0.0))
                        .bottom(px(0.0))
                        .left(px(0.0))
                        .w(px(3.0))
                        .bg(bar_color),
                )
            })
            .when(
                sess.lifecycle_state == Some(SessionLifecycleState::Dropped),
                |el| el.opacity(0.65),
            )
            .hover(move |style| style.bg(hover_bg))
            .cursor_pointer()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .on_mouse_down(
                MouseButton::Right,
                move |event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    let sid = ctx_sid.clone();
                    let pos = event.position;
                    ctx_entity.update(cx, |this, cx| {
                        this.open_session_context_menu(
                            sid,
                            pos,
                            SessionMenuSource::Context,
                            window,
                            cx,
                        );
                    });
                },
            )
            .on_click(move |_event, _window, cx| {
                let target_id = select_sid.clone();
                select_entity.update(cx, |this, cx| {
                    this.update_selection_and_notify(cx, move |state| {
                        state.select_session(target_id);
                    });
                });
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(5.0))
                    .w_full()
                    .child(top_left)
                    .child(top_trailing),
            );

        if !activity_text.is_empty() {
            card = card.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .w_full()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .child(
                        if crate::motion::should_pulse_running_dot(
                            effective_status == SessionStatus::Running,
                            crate::motion::should_animate_repeating(),
                        ) {
                            let dot_id =
                                ElementId::Name(format!("anim-sub-run-dot-{}", sess.id).into());
                            ui_kit::status_dot(p.status_positive, px(5.5))
                                .with_animation(
                                    dot_id,
                                    crate::motion::running_pulse_animation(),
                                    |el, delta| el.opacity(delta),
                                )
                                .into_any_element()
                        } else {
                            ui_kit::status_dot(p.status_positive, px(5.5)).into_any_element()
                        },
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(11.0))
                            .text_color(p.status_positive_ink)
                            .child(activity_text),
                    ),
            );
        } else if let Some(summary) = summary_text {
            card = card.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .truncate()
                    .text_size(px(11.0))
                    .text_color(p.text_muted)
                    .child(summary),
            );
        }

        card = card.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(5.0))
                .w_full()
                .child(meta_left)
                .child(meta_trailing),
        );

        div().w_full().child(card)
    }

    fn render_show_more_row(
        &self,
        remaining: usize,
        p: &ThemeTokens,
        view_entity: Entity<Self>,
    ) -> Div {
        div().w_full().px(px(14.0)).py(px(10.0)).child(
            div()
                .id("inbox-show-more-btn")
                .w_full()
                .py(px(7.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(p.border_hairline)
                .bg(p.bg_card)
                .hover(|s| s.bg(p.bg_hover))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text_secondary)
                .on_click(move |_event, _window, cx| {
                    view_entity.update(cx, |this, cx| {
                        this.handle_show_more_sessions(cx);
                    });
                })
                .child(format!("Show more ({remaining} remaining)")),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{ColorSchemeId, ThemeMode, palette};

    #[test]
    fn format_uncommitted_badge_text_singular_and_plural() {
        assert_eq!(format_uncommitted_badge_label(1), "1 uncommitted");
        assert_eq!(format_uncommitted_badge_label(3), "3 uncommitted");
        assert_eq!(
            format_uncommitted_badge_tooltip(1),
            "1 file modified/generated in this session not yet committed"
        );
        assert_eq!(
            format_uncommitted_badge_tooltip(3),
            "3 files modified/generated in this session not yet committed"
        );
    }

    #[test]
    fn inbox_title_typography_hierarchy() {
        let (root_size, root_line_height) = session_title_typography(false);
        let (sub_size, sub_line_height) = session_title_typography(true);

        assert!(
            root_size < INBOX_HEADER_TITLE_SIZE_PX,
            "session card title ({root_size}px) must sit below column header ({INBOX_HEADER_TITLE_SIZE_PX}px)"
        );
        assert_eq!((root_size, root_line_height), (13.0, 18.0));
        assert!(
            sub_size < root_size,
            "sub-session title ({sub_size}px) must sit below root session title ({root_size}px)"
        );
        assert_eq!((sub_size, sub_line_height), (12.0, 17.0));
        assert!(
            sub_size > SESSION_CARD_SUMMARY_SIZE_PX,
            "sub-session title ({sub_size}px) must stay above card summary ({SESSION_CARD_SUMMARY_SIZE_PX}px)"
        );
    }

    #[test]
    fn inbox_filter_popover_height_and_empty_copy() {
        assert_eq!(empty_state_copy(false, false).0, "No sessions yet");
        assert_eq!(empty_state_copy(true, true).0, "No matching sessions found");
        let h_small = filter_popover_estimate_height(2, 0);
        let h_large = filter_popover_estimate_height(30, 30);
        assert!(h_small >= 240.0);
        assert_eq!(h_large, FILTER_POPOVER_MAX_HEIGHT_PX);
    }

    #[test]
    fn session_card_palette_respects_status_and_selection() {
        for mode in [ThemeMode::Dark, ThemeMode::Light] {
            let p = palette(ColorSchemeId::Default, mode);
            let (idle_bg, idle_border, idle_hover) =
                session_card_palette(SessionStatus::Idle, false, mode, p);
            let (sel_bg, sel_border, _) = session_card_palette(SessionStatus::Idle, true, mode, p);
            let (wait_bg, wait_border, _) =
                session_card_palette(SessionStatus::WaitingPermission, false, mode, p);
            let (err_bg, err_border, _) =
                session_card_palette(SessionStatus::Error, false, mode, p);
            let (_, run_border, _) = session_card_palette(SessionStatus::Running, false, mode, p);

            assert_ne!(idle_bg, idle_hover, "{mode:?} idle hover must differ");
            assert_eq!(sel_border, p.border_strong, "{mode:?} selected border");
            if mode == ThemeMode::Light {
                assert_eq!(sel_bg, p.bg_card, "Light selected bg should use bg_card");
                assert_ne!(
                    sel_bg, p.bg_session_list,
                    "Light selected bg must contrast against inbox surface"
                );
            } else {
                assert_eq!(sel_bg, p.bg_raised, "Dark selected bg should use bg_raised");
                assert_ne!(sel_bg, idle_bg, "Dark selected bg must differ");
            }
            assert_eq!(wait_bg, p.accent_amber_surface);
            assert_eq!(wait_border, p.accent_amber_border);
            assert_eq!(err_bg, p.status_negative_surface);
            assert_eq!(err_border, p.status_negative_border);
            assert_eq!(run_border, p.status_positive_border);
            assert_ne!(idle_border, wait_border);
        }
    }

    #[test]
    fn step_inbox_session_row_skips_headers_clamps_and_triggers_load_more() {
        let sessions = vec![
            Session {
                id: "s1".into(),
                ..Session::default()
            },
            Session {
                id: "s2".into(),
                ..Session::default()
            },
        ];
        let rows = vec![
            InboxRow::SectionHeader {
                title: "Active",
                count: 1,
                is_first: true,
            },
            InboxRow::Session {
                section_prefix: "active",
                session_index: 0,
                is_child: false,
                child_count: 0,
                children_collapsed: false,
            },
            InboxRow::SectionHeader {
                title: "Recent",
                count: 1,
                is_first: false,
            },
            InboxRow::Session {
                section_prefix: "recent",
                session_index: 1,
                is_child: false,
                child_count: 0,
                children_collapsed: false,
            },
            InboxRow::ShowMore { remaining: 5 },
        ];

        assert_eq!(
            find_selected_inbox_row(&rows, &sessions, Some("s2")),
            Some(3)
        );
        // Stepping down from s1 skips the "Recent" header and selects s2 at row 3.
        assert_eq!(
            step_inbox_session_row(&rows, &sessions, Some("s1"), 1),
            InboxNavStep::Select {
                row_ix: 3,
                session_id: "s2".into(),
            }
        );
        // Stepping down past s2 when ShowMore exists requests LoadMore.
        assert_eq!(
            step_inbox_session_row(&rows, &sessions, Some("s2"), 1),
            InboxNavStep::LoadMore
        );
        // Stepping up from s1 clamps at s1 (row 1).
        assert_eq!(
            step_inbox_session_row(&rows, &sessions, Some("s1"), -1),
            InboxNavStep::Select {
                row_ix: 1,
                session_id: "s1".into(),
            }
        );
        // Stepping up from s2 jumps back across header to s1 (row 1).
        assert_eq!(
            step_inbox_session_row(&rows, &sessions, Some("s2"), -1),
            InboxNavStep::Select {
                row_ix: 1,
                session_id: "s1".into(),
            }
        );
    }

    #[test]
    fn build_session_hover_detail_populates_fields_without_quota_or_folder() {
        use agent_desk_core::context_usage::{ContextUsageSource, SessionContextUsage};

        let sess = Session {
            id: "s-hover".into(),
            agent_type: agent_desk_core::models::AgentType::Codex,
            title: "Command Palette UX".into(),
            model: "gpt-5-codex".into(),
            project_name: "agent-desk".into(),
            group_id: "grp-1".into(),
            workspace_path: "/Users/dev/secret-folder".into(),
            updated_at_ms: 1_700_000_000_000,
            ..Session::default()
        };
        let exact = SessionContextUsage {
            source: ContextUsageSource::Exact,
            input_tokens: 80_000,
            output_tokens: 10_000,
            total_tokens: 90_000,
            context_window_limit: Some(200_000),
            ..SessionContextUsage::default()
        };
        let detail = build_session_hover_detail(
            &sess,
            SessionStatus::Running,
            "Command Palette UX",
            1_700_000_055_000,
            Some(exact),
            Some("Core UX"),
        );
        assert_eq!(detail.title, "Command Palette UX");
        assert!(detail.status_line.starts_with("Running"));
        assert_eq!(detail.agent_label, "Codex");
        assert_eq!(detail.model_label, "gpt-5-codex");
        assert_eq!(detail.context_percent, Some(45));
        assert_eq!(detail.context_text, "90k / 200k tokens (45% full)");
        assert_eq!(detail.context_note, None);
        assert_eq!(detail.project_label, "agent-desk");
        assert_eq!(detail.group_label, "Core UX");

        let est = SessionContextUsage {
            source: ContextUsageSource::Estimated,
            total_tokens: 18_400,
            context_window_limit: None,
            ..SessionContextUsage::default()
        };
        let est_detail = build_session_hover_detail(
            &sess,
            SessionStatus::Idle,
            "Command Palette UX",
            1_700_000_055_000,
            Some(est),
            None,
        );
        assert_eq!(est_detail.context_percent, None);
        assert_eq!(est_detail.context_text, "~18.4k tokens");
        assert_eq!(
            est_detail.context_note.as_deref(),
            Some("Estimated from loaded messages")
        );
        assert_eq!(est_detail.group_label, "—");
    }
}

/// Pure display model for the desktop sidebar session hover popover.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SessionHoverDetail {
    title: String,
    status_line: String,
    agent_label: String,
    model_label: String,
    context_text: String,
    context_percent: Option<u8>,
    context_note: Option<String>,
    project_label: String,
    group_label: String,
}

fn build_session_hover_detail(
    sess: &Session,
    effective_status: SessionStatus,
    title: &str,
    now_ms: i64,
    context_usage: Option<agent_desk_core::context_usage::SessionContextUsage>,
    group_name: Option<&str>,
) -> SessionHoverDetail {
    use agent_desk_core::context_usage::{ContextUsageSource, format_token_count};

    let status_name = match effective_status {
        SessionStatus::Running => "Running",
        SessionStatus::WaitingPermission => "Waiting permission",
        SessionStatus::Error => "Error",
        SessionStatus::Idle => "Idle",
    };
    let rel = format_relative_time(sess.updated_at_ms, now_ms);
    let status_line = if rel.is_empty() {
        status_name.to_string()
    } else {
        format!("{status_name} · {rel}")
    };

    let model_trimmed = sess.model.trim();
    let model_label = if model_trimmed.is_empty() {
        "—".to_string()
    } else {
        model_trimmed.to_string()
    };

    let (context_text, context_percent, context_note) = match context_usage {
        Some(usage) => {
            let is_est = usage.source == ContextUsageSource::Estimated;
            let prefix = if is_est { "~" } else { "" };
            let note = is_est.then(|| "Estimated from loaded messages".to_string());
            match usage.context_window_limit {
                Some(limit) if limit > 0 => {
                    let pct_raw = (usage.total_tokens as f64 / limit as f64 * 100.0).round();
                    let pct = pct_raw.clamp(0.0, 100.0) as u8;
                    let text = format!(
                        "{prefix}{} / {prefix}{} tokens ({prefix}{pct}% full)",
                        format_token_count(usage.total_tokens),
                        format_token_count(limit)
                    );
                    (text, Some(pct), note)
                }
                _ => (
                    format!("{prefix}{} tokens", format_token_count(usage.total_tokens)),
                    None,
                    note,
                ),
            }
        }
        None => ("Not loaded yet".to_string(), None, None),
    };

    let proj_trimmed = sess.project_name.trim();
    let project_label = if proj_trimmed.is_empty() {
        "—".to_string()
    } else {
        proj_trimmed.to_string()
    };
    let group_label = group_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("—")
        .to_string();

    SessionHoverDetail {
        title: title.to_string(),
        status_line,
        agent_label: sess.agent_type.display_name().to_string(),
        model_label,
        context_text,
        context_percent,
        context_note,
        project_label,
        group_label,
    }
}

struct SessionHoverPopover {
    detail: SessionHoverDetail,
    agent: agent_desk_core::models::AgentType,
    bg: gpui::Rgba,
    border: gpui::Rgba,
    fg: gpui::Rgba,
    secondary: gpui::Rgba,
    muted: gpui::Rgba,
    track: gpui::Rgba,
    status_color: gpui::Rgba,
    bar_color: gpui::Rgba,
}

impl Render for SessionHoverPopover {
    fn render(&mut self, _window: &mut gpui::Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let detail = &self.detail;
        let kv_row = |label: &'static str, value: String, muted: gpui::Rgba, fg: gpui::Rgba| {
            div()
                .flex()
                .items_start()
                .gap(px(10.0))
                .w_full()
                .child(
                    div()
                        .w(px(52.0))
                        .flex_shrink_0()
                        .text_size(px(11.5))
                        .text_color(muted)
                        .child(label),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(11.5))
                        .text_color(fg)
                        .child(value),
                )
        };

        let mut context_col = div().flex_1().min_w(px(0.0)).flex().flex_col().gap(px(3.0));
        if let Some(pct) = detail.context_percent {
            let ratio = f32::from(pct) / 100.0;
            context_col = context_col.child(
                div()
                    .w_full()
                    .h(px(3.0))
                    .rounded_full()
                    .bg(self.track)
                    .overflow_hidden()
                    .child(
                        div()
                            .h_full()
                            .w(gpui::relative(ratio))
                            .rounded_full()
                            .bg(self.bar_color),
                    ),
            );
        }
        context_col = context_col.child(
            div()
                .text_size(px(11.5))
                .text_color(self.fg)
                .child(detail.context_text.clone()),
        );
        if let Some(note) = &detail.context_note {
            context_col = context_col.child(
                div()
                    .text_size(px(10.5))
                    .text_color(self.muted)
                    .child(note.clone()),
            );
        }

        div()
            .w(px(300.0))
            .p(px(12.0))
            .rounded(px(10.0))
            .bg(self.bg)
            .border_1()
            .border_color(self.border)
            .shadow_md()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(8.0))
                    .w_full()
                    .child(div().flex_shrink_0().pt(px(2.0)).child(agent_logo(
                        &self.agent,
                        self.secondary,
                        px(18.0),
                    )))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap(px(1.0))
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(12.5))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(self.fg)
                                    .child(detail.title.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(self.status_color)
                                    .child(detail.status_line.clone()),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .child(kv_row(
                        "Agent",
                        detail.agent_label.clone(),
                        self.muted,
                        self.fg,
                    ))
                    .child(kv_row(
                        "Model",
                        detail.model_label.clone(),
                        self.muted,
                        self.fg,
                    ))
                    .child(
                        div()
                            .flex()
                            .items_start()
                            .gap(px(10.0))
                            .w_full()
                            .child(
                                div()
                                    .w(px(52.0))
                                    .flex_shrink_0()
                                    .text_size(px(11.5))
                                    .text_color(self.muted)
                                    .child("Context"),
                            )
                            .child(context_col),
                    )
                    .child(kv_row(
                        "Project",
                        detail.project_label.clone(),
                        self.muted,
                        self.fg,
                    ))
                    .child(kv_row(
                        "Group",
                        detail.group_label.clone(),
                        self.muted,
                        self.fg,
                    )),
            )
    }
}
