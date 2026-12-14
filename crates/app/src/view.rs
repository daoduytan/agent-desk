use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use agent_desk_core::AppInfo;
use agent_desk_core::models::{
    ChatMessage, PromptAttachment, Session, SessionLabel, SessionLifecycleState, SessionStatus,
};
use agent_desk_core::workspace::{WorkspacePaths, load_session_messages, load_workspace_snapshot};
use gpui::{
    AnyElement, Context, Div, ElementId, Entity, FocusHandle, FontWeight, IntoElement,
    ListAlignment, ListState, Render, Rgba, ScrollHandle, SharedString, Stateful, Window, div,
    list, prelude::*, px, rgb, rgba,
};

use crate::state::{
    ChatRow, InboxRow, WorkspaceState, chat_load_more_splice, format_relative_time,
};

gpui::actions!(
    agent_desk,
    [Quit, CloseWindow, ReloadWorkspace, ToggleSidebar]
);

const TOOL_SUMMARY_MAX_CHARS: usize = 80;
const THINKING_PREVIEW_MAX_CHARS: usize = 96;
const MAX_DISPLAYED_WARNINGS: usize = 3;
const MSG_LOAD_ERR_PREFIX: &str = "Không thể tải tin nhắn:";

/// Maps a label color name (`ValidLabelColors`) to a 24-bit RGB hex color.
pub fn label_color_rgb(color: &str) -> u32 {
    match color.trim().to_ascii_lowercase().as_str() {
        "blue" => 0x3b82f6,
        "red" => 0xef4444,
        "purple" => 0xa855f7,
        "amber" => 0xf59e0b,
        "green" => 0x22c55e,
        "teal" => 0x14b8a6,
        "pink" => 0xec4899,
        "slate" => 0x64748b,
        _ => 0x71717a,
    }
}

/// Returns the Vietnamese status label and accent RGB color for a session status.
pub fn status_badge_meta(status: &SessionStatus) -> (&'static str, u32) {
    match status {
        SessionStatus::Running => ("Đang chạy", 0x22c55e),
        SessionStatus::WaitingPermission => ("Cần duyệt", 0xf59e0b),
        SessionStatus::Idle => ("Sẵn sàng", 0x71717a),
        SessionStatus::Error => ("Lỗi", 0xef4444),
    }
}

/// Returns the Vietnamese display label for a session lifecycle state.
pub fn lifecycle_label(state: SessionLifecycleState) -> &'static str {
    match state {
        SessionLifecycleState::Active => "Đang làm",
        SessionLifecycleState::OnHold => "Tạm dừng",
        SessionLifecycleState::Complete => "Hoàn tất",
        SessionLifecycleState::Dropped => "Đã hủy",
    }
}

/// Formats a compact one-line `[Tool] <tool_name>` summary with UTF-8 char-safe arg truncation.
pub fn tool_summary_text(tool_name: &str, tool_args: &str) -> String {
    let name = tool_name.trim();
    let display_name = if name.is_empty() { "tool" } else { name };
    let compact_args = truncate_chars(tool_args, TOOL_SUMMARY_MAX_CHARS);
    if compact_args.is_empty() {
        format!("[Tool] {display_name}")
    } else {
        format!("[Tool] {display_name} — {compact_args}")
    }
}

fn truncate_chars(raw: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut out = String::with_capacity(max_chars.min(raw.len()));
    let mut count = 0usize;
    let mut truncated = false;

    for word in raw.split_whitespace() {
        if count > 0 {
            if count == max_chars {
                truncated = true;
                break;
            }
            out.push(' ');
            count += 1;
        }
        for ch in word.chars() {
            if count == max_chars {
                truncated = true;
                break;
            }
            out.push(ch);
            count += 1;
        }
        if truncated {
            break;
        }
    }

    if truncated {
        out.push('…');
    }
    out
}

fn rgb_alpha(hex_rgb: u32, alpha: u8) -> Rgba {
    rgba((hex_rgb << 8) | u32::from(alpha))
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

fn session_subtitle(session: &Session) -> String {
    let mut parts = Vec::new();
    let project = session.project_name.trim();
    if !project.is_empty() {
        parts.push(project);
    }
    parts.push(session.agent_type.display_name());
    let model = session.model.trim();
    if !model.is_empty() {
        parts.push(model);
    }
    parts.join(" · ")
}

fn role_display_name(role: &str) -> &str {
    match role.trim().to_ascii_lowercase().as_str() {
        "user" => "Bạn",
        "assistant" => "Assistant",
        "system" => "System",
        other if !other.is_empty() => role.trim(),
        _ => "Message",
    }
}

fn attachment_display_name(att: &PromptAttachment) -> &str {
    let name = att.name.trim();
    if !name.is_empty() {
        return name;
    }
    let rel_path = att.rel_path.trim();
    if !rel_path.is_empty() {
        return rel_path;
    }
    "attachment"
}

fn header_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
) -> Stateful<Div> {
    let bg = if active { rgb(0x2563eb) } else { rgb(0x27272a) };
    let hover_bg = if active { rgb(0x1d4ed8) } else { rgb(0x3f3f46) };
    let text_color = if active { rgb(0xffffff) } else { rgb(0xe4e4e7) };

    div()
        .id(id)
        .px(px(8.0))
        .py(px(4.0))
        .rounded(px(6.0))
        .bg(bg)
        .hover(move |style| style.bg(hover_bg))
        .cursor_pointer()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(text_color)
        .flex_shrink_0()
        .child(label.into())
}

fn sidebar_filter_row(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    count: usize,
    active: bool,
    dot_color: Option<u32>,
) -> Stateful<Div> {
    let bg = if active {
        rgb_alpha(0x2563eb, 0x33)
    } else {
        rgb(0x18181b)
    };
    let border = if active {
        rgb_alpha(0x3b82f6, 0x80)
    } else {
        rgb(0x18181b)
    };
    let hover_bg = if active {
        rgb_alpha(0x2563eb, 0x44)
    } else {
        rgb(0x27272a)
    };
    let text_color = if active { rgb(0xffffff) } else { rgb(0xd4d4d8) };

    let mut left = div()
        .flex()
        .items_center()
        .gap(px(8.0))
        .flex_1()
        .min_w(px(0.0));
    if let Some(color_hex) = dot_color {
        left = left.child(
            div()
                .w(px(8.0))
                .h(px(8.0))
                .rounded_full()
                .flex_shrink_0()
                .bg(rgb(color_hex)),
        );
    }
    left = left.child(div().flex_1().min_w(px(0.0)).truncate().child(label.into()));

    div()
        .id(id)
        .w_full()
        .px(px(8.0))
        .py(px(6.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(border)
        .bg(bg)
        .hover(move |style| style.bg(hover_bg))
        .cursor_pointer()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.0))
        .text_sm()
        .text_color(text_color)
        .child(left)
        .child(
            div()
                .flex_shrink_0()
                .text_xs()
                .text_color(if active { rgb(0xbfdbfe) } else { rgb(0x71717a) })
                .child(count.to_string()),
        )
}

fn section_heading(title: &'static str) -> Div {
    div()
        .px(px(8.0))
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(0x71717a))
        .child(title)
}

fn chat_empty_state_text(load_error: Option<&str>) -> &'static str {
    if load_error.is_some_and(|err| err.starts_with(MSG_LOAD_ERR_PREFIX)) {
        "Không thể tải lịch sử tin nhắn."
    } else {
        "Phiên này chưa có tin nhắn."
    }
}

fn format_warnings_summary(warnings: &[String]) -> Option<String> {
    if warnings.is_empty() {
        return None;
    }
    let shown = warnings.len().min(MAX_DISPLAYED_WARNINGS);
    let joined = warnings[..shown].join(" • ");
    let extra = warnings.len().saturating_sub(shown);
    if extra > 0 {
        Some(format!("{joined} (+{extra} cảnh báo khác)"))
    } else {
        Some(joined)
    }
}

fn ensure_active_session_messages_in(paths: &WorkspacePaths, state: &mut WorkspaceState) {
    // Clear any prior per-session message error before loading or switching to a cached session.
    if state
        .load_error
        .as_deref()
        .is_some_and(|err| err.starts_with(MSG_LOAD_ERR_PREFIX))
    {
        state.load_error = None;
    }

    let Some(session) = state.active_session().cloned() else {
        return;
    };
    if state.messages_by_session.contains_key(&session.id) {
        return;
    }
    match load_session_messages(paths, &session) {
        Ok(messages) => {
            state.set_messages(session.id, messages);
        }
        Err(err) => {
            state.load_error = Some(format!("{MSG_LOAD_ERR_PREFIX} {err}"));
        }
    }
}

fn reload_workspace_state(paths: &WorkspacePaths, state: &mut WorkspaceState, now_ms: i64) {
    match load_workspace_snapshot(paths, now_ms) {
        Ok(snapshot) => {
            state.replace_snapshot(snapshot);
            ensure_active_session_messages_in(paths, state);
        }
        Err(err) => {
            state.load_error = Some(format!("Không thể tải workspace: {err}"));
        }
    }
}

fn empty_state_card(message: &'static str) -> Div {
    div()
        .p(px(16.0))
        .rounded(px(8.0))
        .border_1()
        .border_color(rgb(0x27272a))
        .bg(rgb(0x111113))
        .text_sm()
        .text_color(rgb(0xa1a1aa))
        .child(message)
}

/// Pure-GPUI 3-column desktop workspace view (`Sidebar | Session Inbox | Chat Stream`).
pub struct AgentDeskView {
    paths: WorkspacePaths,
    state: WorkspaceState,
    focus_handle: FocusHandle,
    sidebar_scroll: ScrollHandle,
    inbox_list: ListState,
    chat_list: ListState,
    inbox_rows: Vec<InboxRow>,
    chat_rows: Vec<ChatRow>,
    labels_by_id: HashMap<String, SessionLabel>,
}

impl AgentDeskView {
    /// Initializes the 3-column view, focuses the root handle, and loads initial workspace data.
    pub fn new(paths: WorkspacePaths, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle);

        let state = match load_workspace_snapshot(&paths, now_epoch_ms()) {
            Ok(snapshot) => WorkspaceState::new(snapshot),
            Err(err) => WorkspaceState::from_error(format!("Không thể tải workspace: {err}")),
        };

        let mut view = Self {
            paths,
            state,
            focus_handle,
            sidebar_scroll: ScrollHandle::new(),
            inbox_list: ListState::new(0, ListAlignment::Top, px(240.0)),
            chat_list: ListState::new(0, ListAlignment::Bottom, px(320.0)),
            inbox_rows: Vec::new(),
            chat_rows: Vec::new(),
            labels_by_id: HashMap::new(),
        };
        view.ensure_active_session_messages();
        view.rebuild_label_index();
        view.sync_inbox_list(true);
        view.sync_chat_list_reset();
        view
    }

    /// Reloads the workspace snapshot from disk, refreshes active session messages, and notifies UI.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        reload_workspace_state(&self.paths, &mut self.state, now_epoch_ms());
        self.rebuild_label_index();
        self.sync_inbox_list(true);
        self.sync_chat_list_reset();
        cx.notify();
    }

    /// Toggles sidebar visibility and schedules a UI re-render.
    pub fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.state.toggle_sidebar();
        cx.notify();
    }

    /// Returns the root focus handle for keyboard dispatch.
    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus_handle
    }

    fn ensure_active_session_messages(&mut self) {
        ensure_active_session_messages_in(&self.paths, &mut self.state);
    }

    fn rebuild_label_index(&mut self) {
        self.labels_by_id = self
            .state
            .snapshot
            .labels
            .iter()
            .map(|label| (label.id.clone(), label.clone()))
            .collect();
    }

    fn sync_inbox_list(&mut self, force_reset: bool) {
        let next_rows = self.state.build_inbox_rows();
        if force_reset || next_rows != self.inbox_rows {
            let count = next_rows.len();
            self.inbox_rows = next_rows;
            self.inbox_list.reset(count);
        }
    }

    fn sync_chat_list_reset(&mut self) {
        let next_rows = self.state.build_chat_rows();
        let count = next_rows.len();
        self.chat_rows = next_rows;
        self.chat_list.reset(count);
    }

    fn handle_load_more_messages(&mut self, cx: &mut Context<Self>) {
        let old_len = self.chat_rows.len();
        self.state.load_more_messages();
        let next_rows = self.state.build_chat_rows();
        let new_len = next_rows.len();
        self.chat_rows = next_rows;
        if let Some((range, count)) = chat_load_more_splice(old_len, new_len) {
            self.chat_list.splice(range, count);
        } else {
            self.chat_list.reset(new_len);
        }
        cx.notify();
    }

    fn handle_toggle_thinking(&mut self, row_ix: usize, msg_id: &str, cx: &mut Context<Self>) {
        self.state.toggle_thinking(msg_id);
        if row_ix < self.chat_rows.len() {
            self.chat_list.splice(row_ix..row_ix + 1, 1);
        }
        cx.notify();
    }

    fn handle_toggle_tool(&mut self, row_ix: usize, msg_id: &str, cx: &mut Context<Self>) {
        self.state.toggle_tool(msg_id);
        if row_ix < self.chat_rows.len() {
            self.chat_list.splice(row_ix..row_ix + 1, 1);
        }
        cx.notify();
    }

    fn handle_toggle_all_thinking(&mut self, cx: &mut Context<Self>) {
        self.state.toggle_all_thinking();
        let count = self.chat_rows.len();
        if count > 0 {
            self.chat_list.splice(0..count, count);
        }
        cx.notify();
    }

    fn update_selection_and_notify(
        &mut self,
        cx: &mut Context<Self>,
        update: impl FnOnce(&mut WorkspaceState),
    ) {
        let prev_session_id = self.state.selected_session_id.clone();
        update(&mut self.state);
        self.ensure_active_session_messages();
        self.sync_inbox_list(false);
        if self.state.selected_session_id != prev_session_id
            || self.state.build_chat_rows().len() != self.chat_rows.len()
        {
            self.sync_chat_list_reset();
        }
        cx.notify();
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> Div {
        let all_row = sidebar_filter_row(
            "filter-all-sessions",
            "Tất cả phiên",
            self.state.snapshot.sessions.len(),
            self.state.selected_project.is_none(),
            None,
        )
        .on_click(cx.listener(|this, _event, _window, cx| {
            this.update_selection_and_notify(cx, |state| state.select_project(None));
        }));

        let scroll_body = div()
            .id("sidebar-scroll")
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .overflow_x_hidden()
            .track_scroll(&self.sidebar_scroll)
            .p(px(10.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .gap(px(14.0))
                    .child(all_row)
                    .child(self.render_sidebar_projects(cx))
                    .child(self.render_sidebar_lifecycles(cx))
                    .child(self.render_sidebar_labels(cx)),
            );

        div()
            .w(px(240.0))
            .h_full()
            .flex_shrink_0()
            .bg(rgb(0x18181b))
            .border_r_1()
            .border_color(rgb(0x27272a))
            .flex()
            .flex_col()
            .child(self.render_sidebar_header(cx))
            .child(scroll_body)
    }

    fn render_sidebar_header(&self, cx: &mut Context<Self>) -> Div {
        div()
            .h(px(52.0))
            .px(px(12.0))
            .border_b_1()
            .border_color(rgb(0x27272a))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .flex_shrink_0()
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(AppInfo::default().name),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .flex_shrink_0()
                    .child(
                        header_button("sidebar-reload-btn", "Tải lại", false).on_click(
                            cx.listener(|this, _event, _window, cx| {
                                this.reload(cx);
                            }),
                        ),
                    )
                    .child(header_button("sidebar-collapse-btn", "«", false).on_click(
                        cx.listener(|this, _event, _window, cx| {
                            this.toggle_sidebar(cx);
                        }),
                    )),
            )
    }

    fn render_sidebar_projects(&self, cx: &mut Context<Self>) -> Div {
        let projects = self.state.project_entries();
        let selected_project_key = self
            .state
            .selected_project
            .as_deref()
            .map(|name| name.trim().to_lowercase());

        let mut section = div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(section_heading("Dự án"));

        if projects.is_empty() {
            return section.child(
                div()
                    .px(px(8.0))
                    .py(px(4.0))
                    .text_xs()
                    .text_color(rgb(0x71717a))
                    .child("Chưa có dự án"),
            );
        }

        for (idx, entry) in projects.into_iter().enumerate() {
            let is_selected = selected_project_key
                .as_deref()
                .is_some_and(|key| key == entry.name.trim().to_lowercase());
            let project_name = entry.name.clone();
            section = section.child(
                sidebar_filter_row(
                    ("sidebar-project", idx),
                    entry.name,
                    entry.session_count,
                    is_selected,
                    None,
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    let project = project_name.clone();
                    this.update_selection_and_notify(cx, move |state| {
                        state.select_project(Some(project));
                    });
                })),
            );
        }
        section
    }

    fn render_sidebar_lifecycles(&self, cx: &mut Context<Self>) -> Div {
        let mut section = div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(section_heading("Vòng đời"));

        for (idx, (lc, count)) in self.state.lifecycle_counts().into_iter().enumerate() {
            let is_selected = self.state.selected_lifecycle == Some(lc);
            section = section.child(
                sidebar_filter_row(
                    ("sidebar-lifecycle", idx),
                    lifecycle_label(lc),
                    count,
                    is_selected,
                    None,
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    this.update_selection_and_notify(cx, move |state| {
                        state.toggle_lifecycle(lc);
                    });
                })),
            );
        }
        section
    }

    fn render_sidebar_labels(&self, cx: &mut Context<Self>) -> Div {
        let labels = self.state.label_counts();
        let mut section = div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(section_heading("Nhãn"));

        if labels.is_empty() {
            return section.child(
                div()
                    .px(px(8.0))
                    .py(px(4.0))
                    .text_xs()
                    .text_color(rgb(0x71717a))
                    .child("Chưa có nhãn"),
            );
        }

        for (idx, (label, count)) in labels.into_iter().enumerate() {
            let is_selected = self.state.selected_label_id.as_deref() == Some(label.id.as_str());
            let label_id = label.id.clone();
            let dot_color = label_color_rgb(&label.color);
            section = section.child(
                sidebar_filter_row(
                    ("sidebar-label", idx),
                    label.name.clone(),
                    count,
                    is_selected,
                    Some(dot_color),
                )
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    let target_id = label_id.clone();
                    this.update_selection_and_notify(cx, move |state| {
                        state.toggle_label(target_id);
                    });
                })),
            );
        }
        section
    }

    fn render_inbox(&self, now_ms: i64, cx: &mut Context<Self>) -> Div {
        let mut left_controls = div().flex().items_center().gap(px(6.0));
        if self.state.sidebar_collapsed {
            left_controls = left_controls.child(
                header_button("inbox-expand-sidebar-btn", "»", false).on_click(cx.listener(
                    |this, _event, _window, cx| {
                        this.toggle_sidebar(cx);
                    },
                )),
            );
        }
        left_controls = left_controls
            .child(
                header_button("filter-all-status", "Tất cả", !self.state.only_active).on_click(
                    cx.listener(|this, _event, _window, cx| {
                        if this.state.only_active {
                            this.update_selection_and_notify(cx, |state| {
                                state.toggle_only_active()
                            });
                        }
                    }),
                ),
            )
            .child(
                header_button("filter-running-status", "Đang chạy", self.state.only_active)
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        if !this.state.only_active {
                            this.update_selection_and_notify(cx, |state| {
                                state.toggle_only_active()
                            });
                        }
                    })),
            );

        let mut header = div()
            .h(px(52.0))
            .px(px(12.0))
            .border_b_1()
            .border_color(rgb(0x27272a))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .flex_shrink_0()
            .child(left_controls);

        if self.state.has_active_filters() {
            header = header.child(
                header_button("clear-filters-btn", "Xóa lọc", false).on_click(cx.listener(
                    |this, _event, _window, cx| {
                        this.update_selection_and_notify(cx, |state| state.clear_filters());
                    },
                )),
            );
        }

        let body: AnyElement = if self.inbox_rows.is_empty() {
            let hint = if self.state.has_active_filters() {
                "Không có phiên nào khớp bộ lọc hiện tại."
            } else {
                "Chưa có phiên nào được nạp từ workspace."
            };
            div()
                .flex_1()
                .min_h(px(0.0))
                .p(px(10.0))
                .child(empty_state_card(hint))
                .into_any_element()
        } else {
            let view_entity = cx.entity().clone();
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
                    } => div()
                        .w_full()
                        .pt(px(if *is_first { 2.0 } else { 10.0 }))
                        .pb(px(6.0))
                        .px(px(4.0))
                        .flex()
                        .items_center()
                        .justify_between()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0x71717a))
                        .child(*title)
                        .child(count.to_string())
                        .into_any_element(),
                    InboxRow::Session {
                        section_prefix,
                        session_index,
                    } => {
                        let Some(sess) = view.state.snapshot.sessions.get(*session_index) else {
                            return div().into_any_element();
                        };
                        div()
                            .w_full()
                            .pb(px(6.0))
                            .child(view.render_session_card(
                                section_prefix,
                                ix,
                                sess,
                                now_ms,
                                view_entity.clone(),
                            ))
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

        div()
            .w(px(320.0))
            .h_full()
            .flex_shrink_0()
            .bg(rgb(0x111113))
            .border_r_1()
            .border_color(rgb(0x27272a))
            .flex()
            .flex_col()
            .child(header)
            .child(body)
    }

    fn render_session_card(
        &self,
        section_prefix: &'static str,
        idx: usize,
        sess: &Session,
        now_ms: i64,
        view_entity: Entity<Self>,
    ) -> Stateful<Div> {
        let is_selected = self.state.selected_session_id.as_deref() == Some(sess.id.as_str());
        let bg = if is_selected {
            rgb(0x1e293b)
        } else {
            rgb(0x18181b)
        };
        let border = if is_selected {
            rgb(0x3b82f6)
        } else {
            rgb(0x27272a)
        };
        let hover_bg = if is_selected {
            rgb(0x1e293b)
        } else {
            rgb(0x27272a)
        };

        let title = if sess.title.trim().is_empty() {
            sess.id.clone()
        } else {
            sess.title.clone()
        };
        let rel_time = format_relative_time(sess.updated_at_ms, now_ms);
        let (status_text, status_color) = status_badge_meta(&sess.status);
        let session_id = sess.id.clone();

        let top_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if is_selected {
                        rgb(0xffffff)
                    } else {
                        rgb(0xf4f4f5)
                    })
                    .child(title),
            )
            .when(!rel_time.is_empty(), |el| {
                el.child(
                    div()
                        .flex_shrink_0()
                        .text_xs()
                        .text_color(rgb(0x71717a))
                        .child(rel_time),
                )
            });

        let mut left_meta = div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .flex_1()
            .min_w(px(0.0));
        let project = sess.project_name.trim();
        if !project.is_empty() {
            left_meta = left_meta.child(
                div()
                    .truncate()
                    .text_xs()
                    .text_color(rgb(0xa1a1aa))
                    .child(project.to_string()),
            );
        }
        left_meta = left_meta.child(
            div()
                .flex_shrink_0()
                .px(px(6.0))
                .py(px(1.0))
                .rounded(px(4.0))
                .bg(rgb(0x27272a))
                .text_xs()
                .text_color(rgb(0xd4d4d8))
                .child(sess.agent_type.display_name().to_string()),
        );

        let meta_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .w_full()
            .child(left_meta)
            .child(
                div()
                    .flex_shrink_0()
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(px(999.0))
                    .border_1()
                    .border_color(rgb_alpha(status_color, 0x55))
                    .bg(rgb_alpha(status_color, 0x26))
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(status_color))
                    .child(status_text),
            );

        let mut seen_labels = HashSet::new();
        let matched_labels: Vec<&SessionLabel> = sess
            .label_ids
            .iter()
            .filter(|id| seen_labels.insert(id.as_str()))
            .filter_map(|id| self.labels_by_id.get(id.as_str()))
            .collect();

        let mut card = div()
            .id(SharedString::from(format!(
                "session-{section_prefix}-{idx}-{}",
                sess.id
            )))
            .w_full()
            .p(px(10.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(border)
            .bg(bg)
            .hover(move |style| style.bg(hover_bg))
            .cursor_pointer()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .on_click(move |_event, _window, cx| {
                let target_id = session_id.clone();
                view_entity.update(cx, |this, cx| {
                    this.update_selection_and_notify(cx, move |state| {
                        state.select_session(target_id);
                    });
                });
            })
            .child(top_row)
            .child(meta_row);

        if !matched_labels.is_empty() {
            let mut chips = div().flex().flex_wrap().gap(px(4.0));
            for label in matched_labels {
                let chip_color = label_color_rgb(&label.color);
                chips = chips.child(
                    div()
                        .px(px(6.0))
                        .py(px(1.0))
                        .rounded(px(999.0))
                        .border_1()
                        .border_color(rgb_alpha(chip_color, 0x50))
                        .bg(rgb_alpha(chip_color, 0x20))
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .text_xs()
                        .text_color(rgb(0xe4e4e7))
                        .child(
                            div()
                                .w(px(6.0))
                                .h(px(6.0))
                                .rounded_full()
                                .bg(rgb(chip_color)),
                        )
                        .child(label.name.clone()),
                );
            }
            card = card.child(chips);
        }

        card
    }

    fn render_chat(&self, now_ms: i64, cx: &mut Context<Self>) -> Div {
        let active_session = self.state.active_session();
        let body: AnyElement = if active_session.is_none() {
            let empty_text = if self.state.snapshot.sessions.is_empty() {
                "Không có phiên nào khả dụng trong workspace."
            } else {
                "Chọn một phiên ở danh sách bên trái để xem nội dung hội thoại."
            };
            div()
                .flex_1()
                .min_h(px(0.0))
                .p(px(16.0))
                .child(empty_state_card(empty_text))
                .into_any_element()
        } else if self.chat_rows.is_empty() {
            div()
                .flex_1()
                .min_h(px(0.0))
                .p(px(16.0))
                .child(empty_state_card(chat_empty_state_text(
                    self.state.load_error.as_deref(),
                )))
                .into_any_element()
        } else {
            let view_entity = cx.entity().clone();
            list(self.chat_list.clone(), move |ix, _window, cx| {
                let view = view_entity.read(cx);
                let Some(row) = view.chat_rows.get(ix) else {
                    return div().into_any_element();
                };
                match row {
                    ChatRow::LoadMore { hidden_older } => {
                        let entity = view_entity.clone();
                        div()
                            .w_full()
                            .pb(px(12.0))
                            .flex()
                            .justify_center()
                            .child(
                                div()
                                    .id("load-more-messages-btn")
                                    .px(px(12.0))
                                    .py(px(6.0))
                                    .rounded(px(8.0))
                                    .border_1()
                                    .border_color(rgb(0x3f3f46))
                                    .bg(rgb(0x18181b))
                                    .hover(|style| style.bg(rgb(0x27272a)))
                                    .cursor_pointer()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(0xe4e4e7))
                                    .on_click(move |_event, _window, cx| {
                                        entity.update(cx, |this, cx| {
                                            this.handle_load_more_messages(cx);
                                        });
                                    })
                                    .child(format!("Tải thêm tin nhắn cũ ({hidden_older})")),
                            )
                            .into_any_element()
                    }
                    ChatRow::Message { message_index } => {
                        let Some(session_id) = view.state.selected_session_id.as_deref() else {
                            return div().into_any_element();
                        };
                        let Some(msg) = view
                            .state
                            .messages_by_session
                            .get(session_id)
                            .and_then(|msgs| msgs.get(*message_index))
                        else {
                            return div().into_any_element();
                        };
                        div()
                            .w_full()
                            .pb(px(12.0))
                            .child(view.render_message_item(ix, msg, now_ms, view_entity.clone()))
                            .into_any_element()
                    }
                    ChatRow::StreamingTurn => div().into_any_element(),
                }
            })
            .flex_1()
            .min_h(px(0.0))
            .size_full()
            .px(px(16.0))
            .py(px(14.0))
            .into_any_element()
        };

        let mut col = div()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .bg(rgb(0x09090b))
            .flex()
            .flex_col()
            .child(self.render_chat_header(active_session, cx));

        if let Some(banner) = self.render_status_banners() {
            col = col.child(banner);
        }

        col.child(body)
    }

    fn render_chat_header(&self, active_session: Option<&Session>, cx: &mut Context<Self>) -> Div {
        let mut header_left = div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(2.0));

        if let Some(sess) = active_session {
            let title = if sess.title.trim().is_empty() {
                sess.id.clone()
            } else {
                sess.title.clone()
            };
            header_left = header_left
                .child(
                    div()
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(title),
                )
                .child(
                    div()
                        .truncate()
                        .text_xs()
                        .text_color(rgb(0xa1a1aa))
                        .child(session_subtitle(sess)),
                );
        } else {
            header_left = header_left.child(
                div()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0xa1a1aa))
                    .child("Chưa chọn phiên"),
            );
        }

        let mut header_right = div().flex().items_center().gap(px(8.0)).flex_shrink_0();
        if let Some(sess) = active_session {
            header_right = header_right.child(
                div()
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(999.0))
                    .border_1()
                    .border_color(rgb(0x3f3f46))
                    .bg(rgb(0x18181b))
                    .text_xs()
                    .text_color(rgb(0xd4d4d8))
                    .child(lifecycle_label(sess.lifecycle_state)),
            );
        }

        let thinking_label = if self.state.show_all_thinking {
            "Thinking: Hiện"
        } else {
            "Thinking: Ẩn"
        };
        header_right = header_right.child(
            header_button(
                "toggle-all-thinking-btn",
                thinking_label,
                self.state.show_all_thinking,
            )
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.handle_toggle_all_thinking(cx);
            })),
        );

        div()
            .h(px(52.0))
            .px(px(16.0))
            .border_b_1()
            .border_color(rgb(0x27272a))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .flex_shrink_0()
            .child(header_left)
            .child(header_right)
    }

    fn render_status_banners(&self) -> Option<Div> {
        let error = self.state.load_error.as_deref();
        let warnings_summary = format_warnings_summary(&self.state.snapshot.warnings);
        if error.is_none() && warnings_summary.is_none() {
            return None;
        }

        let mut strip = div()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .flex_shrink_0();
        if let Some(err) = error {
            strip = strip.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .px(px(16.0))
                    .py(px(8.0))
                    .border_b_1()
                    .border_color(rgb(0x7f1d1d))
                    .bg(rgb(0x2a1215))
                    .text_xs()
                    .text_color(rgb(0xfca5a5))
                    .child(format!("Lỗi: {err}")),
            );
        }
        if let Some(summary) = warnings_summary {
            strip = strip.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .px(px(16.0))
                    .py(px(8.0))
                    .border_b_1()
                    .border_color(rgb(0x78350f))
                    .bg(rgb(0x271c0c))
                    .text_xs()
                    .text_color(rgb(0xfcd34d))
                    .child(format!("Cảnh báo: {summary}")),
            );
        }
        Some(strip)
    }

    fn render_message_item(
        &self,
        row_ix: usize,
        msg: &ChatMessage,
        now_ms: i64,
        view_entity: Entity<Self>,
    ) -> Div {
        let role_key = msg.role.trim().to_ascii_lowercase();
        let is_user = role_key == "user";
        let is_system = role_key == "system";

        let (bubble_bg, bubble_border, role_color) = if is_user {
            (rgb(0x172554), rgb(0x1e40af), rgb(0x93c5fd))
        } else if is_system {
            (rgb(0x111113), rgb(0x27272a), rgb(0x71717a))
        } else {
            (rgb(0x18181b), rgb(0x27272a), rgb(0xa1a1aa))
        };

        let rel_time = format_relative_time(msg.created_at_ms, now_ms);
        let mut meta_left = div().flex().items_center().gap(px(8.0)).child(
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(role_color)
                .child(role_display_name(&msg.role).to_string()),
        );
        if !msg.model.trim().is_empty() {
            meta_left = meta_left.child(
                div()
                    .text_xs()
                    .text_color(rgb(0x71717a))
                    .child(msg.model.clone()),
            );
        }
        if msg.is_branch_context {
            meta_left = meta_left.child(
                div()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .bg(rgb(0x27272a))
                    .text_xs()
                    .text_color(rgb(0xa1a1aa))
                    .child("Nhánh cha"),
            );
        }

        let meta_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .w_full()
            .child(meta_left)
            .when(!rel_time.is_empty(), |el| {
                el.child(div().text_xs().text_color(rgb(0x71717a)).child(rel_time))
            });

        let mut bubble = div()
            .w_full()
            .max_w(px(if is_user { 720.0 } else { 860.0 }))
            .p(px(12.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(bubble_border)
            .bg(bubble_bg)
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(meta_row);

        if !msg.attachments.is_empty() {
            let mut chips = div().flex().flex_wrap().gap(px(6.0));
            for att in &msg.attachments {
                chips = chips.child(
                    div()
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(rgb(0x3f3f46))
                        .bg(rgb(0x27272a))
                        .text_xs()
                        .text_color(rgb(0xd4d4d8))
                        .child(format!("[file] {}", attachment_display_name(att))),
                );
            }
            bubble = bubble.child(chips);
        }

        if !msg.thinking.trim().is_empty() {
            bubble = bubble.child(self.render_message_thinking(row_ix, msg, view_entity.clone()));
        }

        if !msg.content.trim().is_empty() {
            bubble = bubble.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .text_sm()
                    .text_color(if is_system {
                        rgb(0xa1a1aa)
                    } else {
                        rgb(0xf4f4f5)
                    })
                    .child(msg.content.clone()),
            );
        }

        if !msg.tool_name.trim().is_empty() {
            bubble = bubble.child(self.render_message_tool(row_ix, msg, view_entity));
        }

        div()
            .w_full()
            .flex()
            .when(is_user, |el| el.justify_end())
            .child(bubble)
    }

    fn render_message_thinking(
        &self,
        row_ix: usize,
        msg: &ChatMessage,
        view_entity: Entity<Self>,
    ) -> Stateful<Div> {
        let expanded = self.state.is_thinking_expanded(&msg.id);
        let msg_id = msg.id.clone();
        let header_text = if expanded {
            "Thinking ▾".to_string()
        } else {
            format!(
                "Thinking ▸ {}",
                truncate_chars(&msg.thinking, THINKING_PREVIEW_MAX_CHARS)
            )
        };

        let mut box_el = div()
            .id(SharedString::from(format!("think-{row_ix}-{}", msg.id)))
            .w_full()
            .p(px(8.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(rgb(0x27272a))
            .bg(rgb(0x111113))
            .hover(|style| style.bg(rgb(0x1f1f23)))
            .cursor_pointer()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .on_click(move |_event, _window, cx| {
                let id = msg_id.clone();
                view_entity.update(cx, |this, cx| {
                    this.handle_toggle_thinking(row_ix, &id, cx);
                });
            })
            .child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .text_xs()
                    .text_color(rgb(0xa1a1aa))
                    .child(header_text),
            );

        if expanded {
            box_el = box_el.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .text_xs()
                    .text_color(rgb(0xd4d4d8))
                    .child(msg.thinking.clone()),
            );
        }
        box_el
    }

    fn render_message_tool(
        &self,
        row_ix: usize,
        msg: &ChatMessage,
        view_entity: Entity<Self>,
    ) -> Stateful<Div> {
        let expanded = self.state.is_tool_expanded(&msg.id);
        let msg_id = msg.id.clone();
        let summary = tool_summary_text(&msg.tool_name, &msg.tool_args);
        let indicator = if expanded { "▾" } else { "▸" };

        let mut tool_card = div()
            .id(SharedString::from(format!("tool-{row_ix}-{}", msg.id)))
            .w_full()
            .p(px(8.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(rgb(0x3f3f46))
            .bg(rgb(0x111113))
            .hover(|style| style.bg(rgb(0x1f1f23)))
            .cursor_pointer()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .on_click(move |_event, _window, cx| {
                let id = msg_id.clone();
                view_entity.update(cx, |this, cx| {
                    this.handle_toggle_tool(row_ix, &id, cx);
                });
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(0x93c5fd))
                            .child(summary),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_xs()
                            .text_color(rgb(0x71717a))
                            .child(indicator),
                    ),
            );

        if expanded {
            let args_text = if msg.tool_args.trim().is_empty() {
                "(không có đối số)".to_string()
            } else {
                msg.tool_args.clone()
            };
            tool_card = tool_card.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .p(px(8.0))
                    .rounded(px(4.0))
                    .bg(rgb(0x09090b))
                    .border_1()
                    .border_color(rgb(0x27272a))
                    .text_xs()
                    .text_color(rgb(0xd4d4d8))
                    .child(args_text),
            );
        }
        tool_card
    }
}

impl Render for AgentDeskView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now_ms = now_epoch_ms();

        let mut root = div()
            .flex()
            .flex_row()
            .size_full()
            .bg(rgb(0x09090b))
            .text_color(rgb(0xf4f4f5))
            .key_context("AgentDesk")
            .track_focus(self.focus_handle())
            .on_action(cx.listener(|this, _: &ReloadWorkspace, _, cx| this.reload(cx)))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| this.toggle_sidebar(cx)))
            .on_action(|_: &CloseWindow, window, _| window.remove_window());

        if !self.state.sidebar_collapsed {
            root = root.child(self.render_sidebar(cx));
        }

        root.child(self.render_inbox(now_ms, cx))
            .child(self.render_chat(now_ms, cx))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_desk_core::models::{SessionLifecycleState, SessionStatus};
    use std::collections::HashSet;

    #[test]
    fn label_color_rgb_maps_all_eight_palette_colors_and_fallback() {
        let palette = [
            "blue", "red", "purple", "amber", "green", "teal", "pink", "slate",
        ];
        let mut seen = HashSet::new();
        for name in palette {
            let color = label_color_rgb(name);
            assert!(color <= 0x00ff_ffff, "{name} exceeded 24-bit RGB");
            assert!(seen.insert(color), "duplicate RGB for {name}");
        }
        assert_eq!(seen.len(), 8);
        assert_eq!(label_color_rgb(" Blue "), label_color_rgb("blue"));

        let fallback = label_color_rgb("unknown-color");
        assert!(fallback <= 0x00ff_ffff);
        assert_eq!(label_color_rgb(""), fallback);
        assert!(!seen.contains(&fallback));
    }

    #[test]
    fn status_badge_meta_returns_vietnamese_labels_and_distinct_colors() {
        let cases = [
            (SessionStatus::Running, "Đang chạy"),
            (SessionStatus::WaitingPermission, "Cần duyệt"),
            (SessionStatus::Idle, "Sẵn sàng"),
            (SessionStatus::Error, "Lỗi"),
        ];
        let mut colors = HashSet::new();
        for (status, expected_label) in cases {
            let (label, color) = status_badge_meta(&status);
            assert_eq!(label, expected_label);
            assert!(color <= 0x00ff_ffff);
            assert!(colors.insert(color), "duplicate status color for {label}");
        }
        assert_eq!(colors.len(), 4);
    }

    #[test]
    fn lifecycle_label_returns_all_four_vietnamese_labels() {
        assert_eq!(lifecycle_label(SessionLifecycleState::Active), "Đang làm");
        assert_eq!(lifecycle_label(SessionLifecycleState::OnHold), "Tạm dừng");
        assert_eq!(lifecycle_label(SessionLifecycleState::Complete), "Hoàn tất");
        assert_eq!(lifecycle_label(SessionLifecycleState::Dropped), "Đã hủy");
    }

    #[test]
    fn tool_summary_text_formats_and_truncates_vietnamese_utf8_safely() {
        assert_eq!(tool_summary_text("read_file", ""), "[Tool] read_file");
        assert_eq!(
            tool_summary_text("read_file", "  \n\t "),
            "[Tool] read_file"
        );
        assert_eq!(
            tool_summary_text("read_file", r#"{"Path":"/tmp/main.rs"}"#),
            r#"[Tool] read_file — {"Path":"/tmp/main.rs"}"#
        );
        assert_eq!(
            tool_summary_text("run_command", "{\n  \"cmd\":  \"cargo test\"\n}"),
            r#"[Tool] run_command — { "cmd": "cargo test" }"#
        );

        // Multi-byte Vietnamese text crossing typical byte-slicing boundary (80 bytes vs 80 chars).
        let vietnamese_long = format!(
            r#"{{"query":"Kiểm tra tiếng Việt có dấu ă â đ ê ô ơ ư {}"}}"#,
            "ệ".repeat(60)
        );
        let summary = tool_summary_text("search_docs", &vietnamese_long);
        assert!(summary.starts_with("[Tool] search_docs — "));
        assert!(summary.ends_with('…'));
        assert!(summary.chars().count() < vietnamese_long.chars().count() + 25);

        // Boundary check: multi-byte char sitting right at the truncation limit stays intact.
        let boundary = format!("{}ệưxyz", "a".repeat(78));
        let boundary_summary = tool_summary_text("grep", &boundary);
        assert!(boundary_summary.ends_with("ệư…"));
        assert!(!boundary_summary.contains("xyz"));
    }

    #[test]
    fn subtitle_role_and_attachment_helpers_handle_empty_fields() {
        let full = Session {
            project_name: "agent-desk".into(),
            agent_type: agent_desk_core::models::AgentType::Cursor,
            model: "grok-4".into(),
            ..Default::default()
        };
        assert_eq!(session_subtitle(&full), "agent-desk · Grok Build · grok-4");

        let minimal = Session {
            agent_type: agent_desk_core::models::AgentType::Antigravity,
            ..Default::default()
        };
        assert_eq!(session_subtitle(&minimal), "Antigravity");

        assert_eq!(role_display_name("USER"), "Bạn");
        assert_eq!(role_display_name("assistant"), "Assistant");
        assert_eq!(role_display_name("system"), "System");
        assert_eq!(role_display_name(""), "Message");

        assert_eq!(
            attachment_display_name(&PromptAttachment {
                name: "spec.md".into(),
                rel_path: "docs/spec.md".into(),
                ..Default::default()
            }),
            "spec.md"
        );
        assert_eq!(
            attachment_display_name(&PromptAttachment {
                rel_path: "docs/spec.md".into(),
                ..Default::default()
            }),
            "docs/spec.md"
        );
        assert_eq!(
            attachment_display_name(&PromptAttachment::default()),
            "attachment"
        );
    }

    #[test]
    fn agent_desk_actions_have_distinct_names_under_namespace() {
        use gpui::Action;

        let names = [
            Quit::name_for_type(),
            CloseWindow::name_for_type(),
            ReloadWorkspace::name_for_type(),
            ToggleSidebar::name_for_type(),
        ];
        let unique: HashSet<&str> = names.into_iter().collect();
        assert_eq!(unique.len(), 4);
        for name in names {
            assert!(
                name.starts_with("agent_desk::"),
                "unexpected action namespace in {name}"
            );
        }
    }

    #[test]
    fn chat_empty_state_text_distinguishes_message_load_errors() {
        assert_eq!(chat_empty_state_text(None), "Phiên này chưa có tin nhắn.");
        assert_eq!(
            chat_empty_state_text(Some("Không thể tải workspace: SQLite error: corrupt")),
            "Phiên này chưa có tin nhắn."
        );
        assert_eq!(
            chat_empty_state_text(Some(
                "Không thể tải tin nhắn: SQLite error: database is malformed"
            )),
            "Không thể tải lịch sử tin nhắn."
        );
    }

    #[test]
    fn format_warnings_summary_caps_at_three_warnings() {
        assert_eq!(format_warnings_summary(&[]), None);
        assert_eq!(
            format_warnings_summary(&["w1".into()]),
            Some("w1".to_string())
        );
        assert_eq!(
            format_warnings_summary(&["w1".into(), "w2".into(), "w3".into()]),
            Some("w1 • w2 • w3".to_string())
        );
        assert_eq!(
            format_warnings_summary(&[
                "w1".into(),
                "w2".into(),
                "w3".into(),
                "w4".into(),
                "w5".into(),
            ]),
            Some("w1 • w2 • w3 (+2 cảnh báo khác)".to_string())
        );
    }

    #[test]
    fn reload_workspace_state_preserves_workspace_error_when_hub_is_corrupt() {
        struct TempDir(std::path::PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let dir = TempDir(
            std::env::temp_dir().join(format!("agent-desk-view-reload-{}", std::process::id())),
        );
        let _ = std::fs::remove_dir_all(&dir.0);
        let paths = WorkspacePaths::from_home(&dir.0);
        std::fs::create_dir_all(paths.hub_db.parent().unwrap()).unwrap();

        let mut state = WorkspaceState::new(agent_desk_core::models::WorkspaceSnapshot {
            sessions: vec![Session {
                id: "s1".into(),
                agent_type: agent_desk_core::models::AgentType::Cursor,
                title: "Session 1".into(),
                ..Default::default()
            }],
            ..Default::default()
        });
        assert_eq!(state.selected_session_id.as_deref(), Some("s1"));
        assert!(!state.messages_by_session.contains_key("s1"));

        // Corrupt hub.db so both load_workspace_snapshot and load_hub_messages fail.
        std::fs::write(&paths.hub_db, b"not a sqlite file").unwrap();

        reload_workspace_state(&paths, &mut state, 1_796_816_200_000);
        let err = state
            .load_error
            .as_deref()
            .expect("expected workspace reload error");
        assert!(
            err.starts_with("Không thể tải workspace:"),
            "expected workspace error to be preserved, got: {err}"
        );
    }
}
