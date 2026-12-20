//! Themed Chat Header, Markdown Message Stream, StreamingTurn, Thinking/Tool
//! cards, and Subagent panels for Column 3 (Part 3).
//!
//! Uses `ThemeTokens`, Lucide SVG icons, English copy aligned to Go
//! `agent-manager`, and [`crate::markdown::render_markdown`]. Unmigrated
//! sub-surfaces (Composer, Popovers, Permissions, Workflow strips) retain an
//! explicit light-on-dark wrapper in Light mode until Parts 4–5.

use std::collections::HashSet;
use std::path::Path;

use agent_desk_core::auto_approve::AutoApproveScope;
use agent_desk_core::metadata::resolve_root_session_id;
use agent_desk_core::models::{
    AgentType, ChatMessage, PromptAttachment, Session, SessionLabel, SessionStatus, SubagentInfo,
};
use agent_desk_core::workflow::WorkflowRunStatus;
use gpui::{
    AnyElement, ClipboardItem, Context, Div, Entity, ExternalPaths, FontWeight, MouseButton,
    ObjectFit, Rgba, SharedString, Stateful, Styled, div, img, list, prelude::*, px,
};
use serde_json::Value;

use crate::icons::{IconName, icon};
use crate::markdown::render_markdown;
use crate::project_manager_state::ProjectManagerState;
use crate::quote_reply::{quote_from_chat_message, quote_from_tool_output};
use crate::state::{
    ActiveHeaderPopover, ChatRow, ChatViewMode, ComposerEligibility, NewSessionDraft,
    StreamingTurn, format_relative_time,
};
use crate::theme::{ThemeMode, ThemeTokens, label_color_tokens};
use crate::view::{
    AgentDeskView, attachment_display_name, branch_origin_banner_text, branch_preview_snippet,
    chat_empty_state_text, find_session_workspace_path, is_subagent_active, lifecycle_label,
    new_session_header_subtitle, role_display_name, session_auto_approve_badge, session_subtitle,
    status_badge_meta, subagent_display_name, subagent_status_badge_meta, truncate_chars,
};

const THINKING_PREVIEW_MAX_CHARS: usize = 80;
const TOOL_LABEL_MAX_CHARS: usize = 104;

fn tinted(color: Rgba, alpha: f32) -> Rgba {
    Rgba { a: alpha, ..color }
}

fn collapse_one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_with_ellipsis(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let prefix: String = text.chars().take(max_chars).collect();
    format!("{prefix}...")
}

/// Smart one-line tool step label ported from
/// `../agent-manager/web/src/components/chat/ToolGroup.tsx`.
pub fn format_tool_step_label(tool_name: &str, tool_args: &str, content: &str) -> String {
    let name = tool_name.trim();
    let trimmed_args = tool_args.trim();

    if !trimmed_args.is_empty()
        && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(trimmed_args)
    {
        if name == "run_command"
            || map
                .get("command")
                .or_else(|| map.get("CommandLine"))
                .is_some_and(Value::is_string)
        {
            let raw_cmd = map
                .get("command")
                .or_else(|| map.get("CommandLine"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let cmd = collapse_one_line(raw_cmd);
            if !cmd.is_empty() {
                let exit_suffix = map
                    .get("exitCode")
                    .and_then(Value::as_i64)
                    .filter(|&code| code != 0)
                    .map(|code| format!(" (exit {code})"))
                    .unwrap_or_default();
                let label = if name.is_empty() { "run_command" } else { name };
                return format!("{label}: {cmd}{exit_suffix}");
            }
        }

        if name == "file_change" {
            let mut paths: Vec<String> = Vec::new();
            if let Some(arr) = map.get("paths").and_then(Value::as_array) {
                for item in arr {
                    if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        paths.push(s.to_string());
                    }
                }
            } else if let Some(arr) = map.get("changes").and_then(Value::as_array) {
                for item in arr {
                    if let Some(s) = item
                        .get("path")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        paths.push(s.to_string());
                    }
                }
            }
            if !paths.is_empty() {
                let preview = paths.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
                let extra = if paths.len() > 3 {
                    format!(" (+{})", paths.len().saturating_sub(3))
                } else {
                    String::new()
                };
                return format!("file_change: {preview}{extra}");
            }
        }

        if name == "web_search" || map.get("query").is_some_and(Value::is_string) {
            let query = collapse_one_line(map.get("query").and_then(Value::as_str).unwrap_or(""));
            if !query.is_empty() {
                let label = if name.is_empty() { "web_search" } else { name };
                return format!("{label}: {query}");
            }
        }

        if let Some(path_str) = map
            .get("path")
            .or_else(|| map.get("Path"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let label = if name.is_empty() { "tool" } else { name };
            return format!("{label}: {path_str}");
        }

        if !name.is_empty()
            && let Some(status) = map
                .get("status")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            return format!("{name} ({status})");
        }
    }

    if !name.is_empty() {
        return name.to_string();
    }

    content
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| "Tool step".to_string())
}

/// Maps a legacy RGB status hex from `status_badge_meta` / `subagent_status_badge_meta`
/// onto themed ink/bg/border colors so status pills stay legible in Light & Dark modes.
fn status_pill_colors(status_hex: u32, p: &ThemeTokens) -> (Rgba, Rgba, Rgba) {
    let ink = match status_hex {
        0x22c55e => p.status_positive_ink,
        0xf59e0b => p.accent_amber_ink,
        0xef4444 => p.status_negative_ink,
        0x06b6d4 => p.diff_renamed_ink,
        _ => p.text_muted,
    };
    let bg = match status_hex {
        0x22c55e => p.status_positive_surface,
        0xf59e0b => p.accent_amber_surface,
        0xef4444 => p.status_negative_surface,
        0x06b6d4 => tinted(p.diff_renamed_ink, 0.14),
        _ => p.bg_raised,
    };
    let border = match status_hex {
        0x22c55e => p.status_positive_border,
        0xf59e0b => p.accent_amber_border,
        0xef4444 => p.status_negative_border,
        0x06b6d4 => tinted(p.diff_renamed_ink, 0.38),
        _ => p.border_hairline,
    };
    (ink, bg, border)
}

fn themed_header_button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    leading_icon: Option<IconName>,
    active: bool,
    p: &ThemeTokens,
) -> Stateful<Div> {
    let idle_bg = if active {
        tinted(p.accent_primary, 0.16)
    } else {
        p.bg_raised
    };
    let hover_bg = if active {
        tinted(p.accent_primary, 0.24)
    } else {
        p.bg_hover
    };
    let border = if active {
        p.accent_primary
    } else {
        p.border_hairline
    };
    let ink = if active {
        p.text_primary
    } else {
        p.text_secondary
    };

    let mut btn = div()
        .id(id)
        .px(px(8.0))
        .py(px(4.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(border)
        .bg(idle_bg)
        .hover(move |style| style.bg(hover_bg))
        .cursor_pointer()
        .flex()
        .items_center()
        .gap(px(5.0))
        .text_size(px(12.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(ink)
        .flex_shrink_0();
    if let Some(icon_name) = leading_icon {
        btn = btn.child(icon(
            icon_name,
            if active { p.text_primary } else { p.text_muted },
            px(13.0),
        ));
    }
    btn.child(label.into())
}

fn themed_meta_pill(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    leading_icon: Option<IconName>,
    active: bool,
    accent: Option<Rgba>,
    p: &ThemeTokens,
) -> Stateful<Div> {
    let (border, idle_bg, hover_bg, ink) = if let Some(acc) = accent {
        (tinted(acc, 0.45), tinted(acc, 0.14), tinted(acc, 0.22), acc)
    } else if active {
        (
            p.accent_primary,
            tinted(p.accent_primary, 0.14),
            tinted(p.accent_primary, 0.22),
            p.text_primary,
        )
    } else {
        (p.border_hairline, p.bg_raised, p.bg_hover, p.text_secondary)
    };

    let mut pill = div()
        .id(id)
        .flex_shrink_0()
        .px(px(8.0))
        .py(px(3.0))
        .rounded(px(999.0))
        .border_1()
        .border_color(border)
        .bg(idle_bg)
        .hover(move |style| style.bg(hover_bg))
        .cursor_pointer()
        .flex()
        .items_center()
        .gap(px(4.0))
        .text_size(px(11.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(ink);
    if let Some(icon_name) = leading_icon {
        pill = pill.child(icon(icon_name, ink, px(12.0)));
    }
    pill.child(label.into())
}

fn themed_action_chip(
    id: SharedString,
    label: &'static str,
    leading_icon: Option<IconName>,
    p: &ThemeTokens,
) -> Stateful<Div> {
    let hover_bg = p.bg_hover;
    let mut el = div()
        .id(id)
        .flex_shrink_0()
        .px(px(6.0))
        .py(px(2.0))
        .rounded(px(5.0))
        .hover(move |style| style.bg(hover_bg))
        .cursor_pointer()
        .flex()
        .items_center()
        .gap(px(4.0))
        .text_size(px(11.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.text_muted);
    if let Some(icon_name) = leading_icon {
        el = el.child(icon(icon_name, p.text_muted, px(12.0)));
    }
    el.child(label)
}

fn themed_label_chip(label: &SessionLabel, mode: ThemeMode) -> Div {
    let tok = label_color_tokens(&label.color, mode);
    div()
        .flex_shrink_0()
        .px(px(7.0))
        .py(px(2.0))
        .rounded(px(999.0))
        .border_1()
        .border_color(tok.border)
        .bg(tok.bg)
        .flex()
        .items_center()
        .gap(px(5.0))
        .text_size(px(11.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(tok.ink)
        .child(div().w(px(6.0)).h(px(6.0)).rounded_full().bg(tok.dot))
        .child(label.name.clone())
}

fn themed_empty_card(msg: &'static str, p: &ThemeTokens) -> Div {
    div()
        .w_full()
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .max_w(px(460.0))
                .px(px(20.0))
                .py(px(16.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(p.border_hairline)
                .bg(p.bg_card)
                .flex()
                .items_center()
                .gap(px(10.0))
                .text_size(px(13.0))
                .text_color(p.text_muted)
                .child(icon(IconName::MessageSquare, p.text_muted, px(16.0)))
                .child(msg),
        )
}

impl AgentDeskView {
    pub(crate) fn render_chat(&self, now_ms: i64, cx: &mut Context<Self>) -> Div {
        let mode = self.state.theme.mode;
        let p = crate::theme::palette(self.state.theme.scheme, mode);
        let draft = self.state.new_session_draft.as_ref();
        let active_session = if draft.is_some() {
            None
        } else {
            self.state.active_session()
        };

        let body: AnyElement =
            if let Some(draft) = draft {
                self.render_draft_empty_state(draft)
                    .flex_1()
                    .min_h(px(0.0))
                    .bg(p.bg_session_detail)
                    .into_any_element()
            } else if active_session.is_none() {
                let empty_text = if self.state.snapshot.sessions.is_empty() {
                    "No sessions available in this workspace yet."
                } else {
                    "Select a session from the inbox to view its conversation."
                };
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .p(px(16.0))
                    .child(themed_empty_card(empty_text, p))
                    .into_any_element()
            } else if self.state.chat_view_mode == ChatViewMode::Diff {
                self.render_diff_body(p, cx)
            } else if self.chat_rows.is_empty() {
                let empty_msg = match &self.state.chat_view_mode {
                    ChatViewMode::Subagent { subagent_id, .. } => {
                        if self.state.subagent_loading.as_deref() == Some(subagent_id.as_str()) {
                            "Loading subagent progress..."
                        } else if self.state.subagent_error.is_some() {
                            "Failed to load subagent history."
                        } else {
                            "No messages recorded for this subagent yet."
                        }
                    }
                    ChatViewMode::Chat
                    | ChatViewMode::Diff
                    | ChatViewMode::Workflows
                    | ChatViewMode::PullRequests
                    | ChatViewMode::Extensions => {
                        chat_empty_state_text(self.state.load_error.as_deref())
                    }
                };
                div()
                    .flex_1()
                    .min_h(px(0.0))
                    .p(px(16.0))
                    .child(themed_empty_card(empty_msg, p))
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
                            let hover_bg = p.bg_hover;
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
                                        .border_color(p.border_hairline)
                                        .bg(p.bg_card)
                                        .hover(move |style| style.bg(hover_bg))
                                        .cursor_pointer()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.text_secondary)
                                        .on_click(move |_event, _window, cx| {
                                            entity.update(cx, |this, cx| {
                                                this.handle_load_more_messages(cx);
                                            });
                                        })
                                        .child(format!("Load older messages ({hidden_older})")),
                                )
                                .into_any_element()
                        }
                        ChatRow::Message { message_index } => {
                            let msg = match &view.state.chat_view_mode {
                                ChatViewMode::Subagent { subagent_id, .. } => view
                                    .state
                                    .subagent_messages
                                    .get(subagent_id)
                                    .and_then(|msgs| msgs.get(*message_index)),
                                ChatViewMode::Chat
                                | ChatViewMode::Diff
                                | ChatViewMode::Workflows
                                | ChatViewMode::PullRequests
                                | ChatViewMode::Extensions => {
                                    view.state.selected_session_id.as_deref().and_then(
                                        |session_id| {
                                            view.state
                                                .messages_by_session
                                                .get(session_id)
                                                .and_then(|msgs| msgs.get(*message_index))
                                        },
                                    )
                                }
                            };
                            let Some(msg) = msg else {
                                return div().into_any_element();
                            };
                            div()
                                .w_full()
                                .pb(px(18.0))
                                .flex()
                                .justify_center()
                                .child(div().w_full().max_w(px(860.0)).child(
                                    view.render_message_item(
                                        ix,
                                        msg,
                                        now_ms,
                                        p,
                                        view_entity.clone(),
                                    ),
                                ))
                                .into_any_element()
                        }
                        ChatRow::StreamingTurn => {
                            let Some(turn) = view.state.active_streaming_turn() else {
                                return div().into_any_element();
                            };
                            div()
                                .w_full()
                                .pb(px(18.0))
                                .flex()
                                .justify_center()
                                .child(div().w_full().max_w(px(860.0)).child(
                                    view.render_streaming_turn(turn, now_ms, p, &view_entity),
                                ))
                                .into_any_element()
                        }
                    }
                })
                .flex_1()
                .min_h(px(0.0))
                .size_full()
                .px(px(20.0))
                .py(px(16.0))
                .into_any_element()
            };

        let mut col = div()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .bg(p.bg_session_detail)
            .text_color(p.text_primary)
            .flex()
            .flex_col()
            .child(self.render_chat_header(draft, active_session, p, mode, cx));

        if let Some(banner) = self.render_status_banners(cx) {
            col = col.child(banner);
        }
        if let Some(voice_strip) = self.render_voice_status_strip(false, cx) {
            col = col.child(voice_strip);
        }

        if draft.is_none()
            && self.state.chat_view_mode == ChatViewMode::Chat
            && let Some(origin) = active_session.and_then(|sess| sess.branch_origin.as_ref())
        {
            let source_sid = origin.source_session_id.trim().to_string();
            let source_exists = !source_sid.is_empty()
                && self
                    .state
                    .snapshot
                    .sessions
                    .iter()
                    .any(|sess| sess.id == source_sid);
            let mut branch_banner = div()
                .w_full()
                .flex_shrink_0()
                .px(px(16.0))
                .py(px(7.0))
                .border_b_1()
                .border_color(tinted(p.diff_renamed_ink, 0.30))
                .bg(tinted(p.diff_renamed_ink, 0.10))
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(icon(IconName::GitBranchPlus, p.diff_renamed_ink, px(13.0)))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(12.0))
                                .text_color(p.diff_renamed_ink)
                                .child(branch_origin_banner_text(origin)),
                        ),
                );
            if source_exists {
                let hover_bg = tinted(p.diff_renamed_ink, 0.24);
                branch_banner = branch_banner.child(
                    div()
                        .id("chat-branch-source-jump-btn")
                        .flex_shrink_0()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(5.0))
                        .border_1()
                        .border_color(tinted(p.diff_renamed_ink, 0.45))
                        .bg(tinted(p.diff_renamed_ink, 0.16))
                        .hover(move |style| style.bg(hover_bg))
                        .cursor_pointer()
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.diff_renamed_ink)
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            let target_sid = source_sid.clone();
                            this.update_selection_and_notify(cx, move |state| {
                                state.select_session_from_spotlight(&target_sid);
                            });
                        }))
                        .child("Open source"),
                );
            }
            col = col.child(branch_banner);
        }

        if draft.is_none()
            && self.state.chat_view_mode == ChatViewMode::Chat
            && let Some(sess) = active_session
            && let Some(wf_strip) = self.render_chat_workflow_strip(&sess.id, cx)
        {
            col = col.child(wf_strip);
        }

        if draft.is_none()
            && self.state.chat_view_mode == ChatViewMode::Chat
            && let Some(sess) = active_session
            && let Some(subagents_card) = self.render_subagents_card(sess, p, cx)
        {
            col = col.child(subagents_card);
        }

        let mut body_container = div()
            .relative()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .child(body);
        if draft.is_none()
            && !matches!(self.state.chat_view_mode, ChatViewMode::Subagent { .. })
            && let Some(sess) = active_session
            && let Some(popover) = self.render_header_popover(sess, cx)
        {
            body_container = body_container.child(
                div()
                    .absolute()
                    .inset_0()
                    .text_color(p.text_primary)
                    .child(popover),
            );
        }

        col = col.child(body_container);

        if let Some(perms_panel) = self.render_pending_permissions(now_ms, cx) {
            col = col.child(perms_panel);
        }

        if draft.is_none()
            && self.state.chat_view_mode == ChatViewMode::Chat
            && let Some(sess) = active_session
            && let Some(wf_run) = self.state.active_workflow_for_session(&sess.id)
            && wf_run.status == WorkflowRunStatus::WaitingCheckpoint
        {
            col = col.child(
                div()
                    .w_full()
                    .flex_shrink_0()
                    .px(px(16.0))
                    .pt(px(8.0))
                    .pb(px(4.0))
                    .border_t_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_card)
                    .child(self.render_workflow_checkpoint_card(wf_run, true, cx)),
            );
        }

        if matches!(self.state.chat_view_mode, ChatViewMode::Subagent { .. }) {
            col.child(self.render_subagent_readonly_footer(p, cx))
        } else {
            if let Some(queue_strip) = self.render_composer_queue_strip(cx) {
                col = col.child(queue_strip);
            }
            if let Some(picker_popover) = self.render_composer_picker_popover(cx) {
                col = col.child(picker_popover);
            }
            if let Some(popup) = self.render_at_mention_popup(cx) {
                col = col.child(popup);
            }
            if draft.is_none()
                && self.state.composer_eligibility() == ComposerEligibility::DisabledWorkflowLocked
                && let Some(sess) = active_session
                && let Some(lock_notice) = self.render_workflow_locked_notice(&sess.id, cx)
            {
                col = col.child(lock_notice);
            } else if let Some(notice) = self.render_external_running_notice(active_session) {
                col = col.child(notice);
            }

            col.child(self.render_composer_bar(cx)).on_drop(cx.listener(
                |this, paths: &ExternalPaths, _window, cx| {
                    this.handle_external_file_drop(paths.paths(), cx);
                },
            ))
        }
    }

    fn render_subagent_readonly_footer(
        &self,
        p: &'static ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let hover_bg = p.bg_hover;
        div()
            .w_full()
            .flex_shrink_0()
            .px(px(16.0))
            .py(px(10.0))
            .border_t_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .min_w(px(0.0))
                    .child(
                        div()
                            .w(px(7.0))
                            .h(px(7.0))
                            .rounded_full()
                            .flex_shrink_0()
                            .bg(p.diff_renamed_ink),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(12.0))
                            .text_color(p.text_secondary)
                            .child("Viewing subagent progress (read-only)"),
                    ),
            )
            .child(
                div()
                    .id("subagent-footer-back-btn")
                    .flex_shrink_0()
                    .px(px(10.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .hover(move |style| style.bg(hover_bg))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_primary)
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.handle_close_subagent(cx);
                    }))
                    .child(icon(IconName::ArrowLeft, p.text_muted, px(13.0)))
                    .child("Back to parent"),
            )
    }

    fn render_subagents_card(
        &self,
        sess: &Session,
        p: &'static ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        if sess.subagents.is_empty() {
            return None;
        }
        let active: Vec<&SubagentInfo> = sess
            .subagents
            .iter()
            .filter(|sub| is_subagent_active(sub))
            .collect();
        let finished: Vec<&SubagentInfo> = sess
            .subagents
            .iter()
            .filter(|sub| !is_subagent_active(sub))
            .collect();

        if active.is_empty() {
            let expanded = self.expanded_idle_subagents_sessions.contains(&sess.id);
            let toggle_sid = sess.id.clone();
            let hover_bg = p.bg_hover;
            let mut card = div()
                .id("subagents-card")
                .w_full()
                .flex_shrink_0()
                .px(px(16.0))
                .py(px(8.0))
                .border_b_1()
                .border_color(p.border_hairline)
                .bg(p.bg_card)
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "subagents-idle-toggle-{}",
                            sess.id
                        )))
                        .w_full()
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(p.border_hairline)
                        .bg(p.bg_raised)
                        .hover(move |style| style.bg(hover_bg))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.toggle_idle_subagents_card(&toggle_sid, cx);
                        }))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_secondary)
                                .child(icon(
                                    if expanded {
                                        IconName::ChevronDown
                                    } else {
                                        IconName::ChevronRight
                                    },
                                    p.text_muted,
                                    px(13.0),
                                ))
                                .child(format!("Subagents · {} finished", finished.len())),
                        )
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(p.text_muted)
                                .child(if expanded { "Collapse" } else { "Expand" }),
                        ),
                );
            if expanded {
                let mut rows = div()
                    .id("subagents-idle-rows-scroll")
                    .w_full()
                    .max_h(px(200.0))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .flex()
                    .flex_col()
                    .gap(px(4.0));
                for sub in finished {
                    rows = rows.child(self.render_subagent_row(&sess.id, sub, p, cx));
                }
                card = card.child(rows);
            }
            return Some(card);
        }

        let has_waiting_perm = active.iter().any(|sub| {
            sub.has_pending_permission || sub.status == SessionStatus::WaitingPermission
        });
        let (dot_ink, dot_bg, dot_border) =
            status_pill_colors(if has_waiting_perm { 0xf59e0b } else { 0x22c55e }, p);
        let heading = if self.state.effective_waiting_subagents(sess) {
            "Waiting for subagents"
        } else {
            "Active subagents"
        };
        let finished_expanded = self.expanded_finished_subagents_sessions.contains(&sess.id);

        let mut active_rows = div()
            .id("subagents-active-rows-scroll")
            .w_full()
            .max_h(px(200.0))
            .overflow_y_scroll()
            .overflow_x_hidden()
            .flex()
            .flex_col()
            .gap(px(4.0));
        for sub in &active {
            active_rows = active_rows.child(self.render_subagent_row(&sess.id, sub, p, cx));
        }

        let mut card = div()
            .id("subagents-card")
            .w_full()
            .flex_shrink_0()
            .px(px(16.0))
            .py(px(8.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .gap(px(6.0))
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
                            .child(
                                div()
                                    .w(px(7.0))
                                    .h(px(7.0))
                                    .rounded_full()
                                    .flex_shrink_0()
                                    .bg(dot_ink),
                            )
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .child(heading),
                            ),
                    )
                    .child(
                        div()
                            .px(px(7.0))
                            .py(px(1.0))
                            .rounded(px(999.0))
                            .border_1()
                            .border_color(dot_border)
                            .bg(dot_bg)
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(dot_ink)
                            .child(format!("{} running", active.len())),
                    ),
            )
            .child(active_rows);

        if !finished.is_empty() {
            let toggle_sid = sess.id.clone();
            let hover_bg = p.bg_hover;
            card = card.child(
                div()
                    .id(SharedString::from(format!(
                        "subagents-finished-toggle-{}",
                        sess.id
                    )))
                    .w_full()
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .bg(p.bg_raised)
                    .hover(move |style| style.bg(hover_bg))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.toggle_finished_subagents_fold(&toggle_sid, cx);
                    }))
                    .child(icon(
                        if finished_expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        },
                        p.text_muted,
                        px(12.0),
                    ))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(p.text_secondary)
                            .child(format!("Finished ({})", finished.len())),
                    ),
            );
            if finished_expanded {
                let mut fin_rows = div()
                    .id("subagents-finished-rows-scroll")
                    .w_full()
                    .max_h(px(160.0))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .flex()
                    .flex_col()
                    .gap(px(4.0));
                for sub in finished {
                    fin_rows = fin_rows.child(self.render_subagent_row(&sess.id, sub, p, cx));
                }
                card = card.child(fin_rows);
            }
        }

        Some(card)
    }

    fn render_subagent_row(
        &self,
        parent_id: &str,
        sub: &SubagentInfo,
        p: &'static ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let active = is_subagent_active(sub);
        let is_stopping = self.state.subagent_stopping_ids.contains(&sub.id);
        let (status_label, status_hex) = subagent_status_badge_meta(sub);
        let (status_ink, status_bg, status_border) = status_pill_colors(status_hex, p);
        let detail_raw = if sub.status == SessionStatus::Running && !sub.activity.trim().is_empty()
        {
            sub.activity.trim()
        } else if !sub.summary.trim().is_empty() {
            sub.summary.trim()
        } else {
            sub.activity.trim()
        };
        let detail = truncate_chars(detail_raw, 72);
        let display_name = subagent_display_name(&sub.id, Some(sub));

        let open_pid = parent_id.to_string();
        let open_sid = sub.id.clone();
        let view_pid = parent_id.to_string();
        let view_sid = sub.id.clone();

        let mut left = div().flex_1().min_w(px(0.0)).flex().flex_col().gap(px(2.0));
        let mut title_line = div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .min_w(px(0.0))
            .child(
                div()
                    .truncate()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_primary)
                    .child(display_name),
            );
        if !sub.role.trim().is_empty() {
            title_line = title_line.child(
                div()
                    .flex_shrink_0()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .bg(p.bg_raised)
                    .text_size(px(10.0))
                    .text_color(p.text_muted)
                    .child(sub.role.trim().to_string()),
            );
        }
        left = left.child(title_line);
        if !detail.is_empty() {
            left = left.child(
                div()
                    .truncate()
                    .text_size(px(11.5))
                    .text_color(p.text_muted)
                    .child(detail),
            );
        }

        let hover_bg = p.bg_hover;
        let mut right = div()
            .flex()
            .items_center()
            .gap(px(6.0))
            .flex_shrink_0()
            .child(
                div()
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(px(999.0))
                    .border_1()
                    .border_color(status_border)
                    .bg(status_bg)
                    .text_size(px(10.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(status_ink)
                    .child(status_label),
            )
            .child(
                div()
                    .id(SharedString::from(format!("subagent-view-{}", sub.id)))
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .hover(move |style| style.bg(hover_bg))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(11.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_primary)
                    .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        cx.stop_propagation();
                        this.handle_open_subagent_in_split(
                            view_pid.clone(),
                            view_sid.clone(),
                            window,
                            cx,
                        );
                    }))
                    .child(icon(IconName::Eye, p.text_muted, px(11.0)))
                    .child("View"),
            );

        if active {
            let stop_pid = parent_id.to_string();
            let stop_sid = sub.id.clone();
            let mut stop_btn = div()
                .id(SharedString::from(format!("subagent-stop-{}", sub.id)))
                .px(px(7.0))
                .py(px(2.0))
                .rounded(px(5.0))
                .border_1()
                .flex()
                .items_center()
                .gap(px(4.0))
                .text_size(px(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                    cx.stop_propagation();
                });
            if is_stopping {
                stop_btn = stop_btn
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .text_color(p.text_muted)
                    .on_click(|_event, _window, cx| {
                        cx.stop_propagation();
                    })
                    .child("Stopping...");
            } else {
                let stop_hover = tinted(p.status_negative, 0.28);
                stop_btn = stop_btn
                    .border_color(p.status_negative_border)
                    .bg(p.status_negative_surface)
                    .hover(move |style| style.bg(stop_hover))
                    .cursor_pointer()
                    .text_color(p.status_negative_ink)
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        cx.stop_propagation();
                        this.handle_stop_subagent(stop_pid.clone(), stop_sid.clone(), cx);
                    }))
                    .child(icon(IconName::Square, p.status_negative_ink, px(9.0)))
                    .child("Stop");
            }
            right = right.child(stop_btn);
        }

        div()
            .id(SharedString::from(format!("subagent-row-{}", sub.id)))
            .w_full()
            .px(px(10.0))
            .py(px(6.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(if active {
                status_border
            } else {
                p.border_hairline
            })
            .bg(p.bg_raised)
            .hover(move |style| style.bg(hover_bg))
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .on_click(cx.listener(move |this, _event, window, cx| {
                this.handle_open_subagent_in_split(open_pid.clone(), open_sid.clone(), window, cx);
            }))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .w(px(7.0))
                            .h(px(7.0))
                            .rounded_full()
                            .flex_shrink_0()
                            .bg(status_ink),
                    )
                    .child(left),
            )
            .child(right)
    }

    fn render_chat_header(
        &self,
        draft: Option<&NewSessionDraft>,
        active_session: Option<&Session>,
        p: &'static ThemeTokens,
        mode: ThemeMode,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut header_left = div()
            .flex_1()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(2.0));

        if let Some(draft) = draft {
            let draft_heading = if draft.branch_source.is_some() {
                "Branch new conversation".to_string()
            } else if draft.parent_session_id.is_some() {
                "New Antigravity sub-session".to_string()
            } else {
                format!("New {} session", draft.agent_type.display_name())
            };
            header_left = header_left
                .child(
                    div()
                        .truncate()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_primary)
                        .child(draft_heading),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(12.0))
                        .text_color(p.text_muted)
                        .child(new_session_header_subtitle(draft)),
                );
            if draft.branch_source.is_none() && draft.parent_session_id.is_none() {
                let entity = cx.entity().clone();
                let make_btn = |label: &'static str, agent: AgentType, active: bool| {
                    let entity = entity.clone();
                    let element_id = match agent {
                        AgentType::Cline => "new-session-agent-cline",
                        AgentType::Cursor => "new-session-agent-cursor",
                        AgentType::Devin => "new-session-agent-devin",
                        AgentType::OpenCode => "new-session-agent-opencode",
                        AgentType::Codex => "new-session-agent-codex",
                        _ => "new-session-agent-antigravity",
                    };
                    div()
                        .id(element_id)
                        .px(px(10.0))
                        .py(px(4.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(if active {
                            p.accent_primary
                        } else {
                            p.border_hairline
                        })
                        .bg(if active {
                            tinted(p.accent_primary, 0.16)
                        } else {
                            p.bg_raised
                        })
                        .cursor_pointer()
                        .text_size(px(12.0))
                        .font_weight(if active {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(if active {
                            p.text_primary
                        } else {
                            p.text_secondary
                        })
                        .child(label)
                        .on_click(move |_event, _window, cx| {
                            entity.update(cx, |this, cx| {
                                this.handle_set_draft_agent_type(agent.clone(), cx);
                            });
                        })
                };
                header_left = header_left.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(6.0))
                        .mt(px(3.0))
                        .child(make_btn(
                            "Antigravity",
                            AgentType::Antigravity,
                            draft.agent_type == AgentType::Antigravity,
                        ))
                        .child(make_btn(
                            "Cline",
                            AgentType::Cline,
                            draft.agent_type == AgentType::Cline,
                        ))
                        .child(make_btn(
                            "Grok Build",
                            AgentType::Cursor,
                            draft.agent_type == AgentType::Cursor,
                        ))
                        .child(make_btn(
                            "Devin",
                            AgentType::Devin,
                            draft.agent_type == AgentType::Devin,
                        ))
                        .child(make_btn(
                            "OpenCode",
                            AgentType::OpenCode,
                            draft.agent_type == AgentType::OpenCode,
                        ))
                        .child(make_btn(
                            "Codex",
                            AgentType::Codex,
                            draft.agent_type == AgentType::Codex,
                        )),
                );
            }
        } else if let ChatViewMode::Subagent {
            parent_session_id,
            subagent_id,
        } = &self.state.chat_view_mode
        {
            let parent_opt = self
                .state
                .active_subagent_info()
                .map(|(p, _)| p)
                .or(active_session);
            let sub_info = self
                .state
                .active_subagent_info()
                .and_then(|(_, s)| s)
                .or_else(|| {
                    self.subagent_info_cache
                        .get(subagent_id)
                        .filter(|cached| cached.parent_id == *parent_session_id)
                });
            let sub_name = subagent_display_name(subagent_id, sub_info);
            let sub_role = sub_info
                .map(|s| s.role.trim())
                .filter(|r| !r.is_empty())
                .map(str::to_string);
            let parent_title = parent_opt
                .map(|sess| {
                    let t = sess.title.trim();
                    if t.is_empty() {
                        sess.id.clone()
                    } else {
                        t.to_string()
                    }
                })
                .unwrap_or_else(|| parent_session_id.clone());
            let sub_activity = sub_info
                .map(|s| s.activity.trim())
                .filter(|a| !a.is_empty())
                .map(str::to_string);
            let subtitle = match sub_activity {
                Some(act) => format!("Subagent of \"{parent_title}\" · {act}"),
                None => format!("Subagent of \"{parent_title}\""),
            };

            let hover_bg = p.bg_hover;
            let mut title_row = div()
                .w_full()
                .min_w(px(0.0))
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .id("subagent-back-btn")
                        .flex_shrink_0()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(p.border_hairline)
                        .bg(p.bg_raised)
                        .hover(move |style| style.bg(hover_bg))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .text_size(px(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text_primary)
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.handle_close_subagent(cx);
                        }))
                        .child(icon(IconName::ArrowLeft, p.text_muted, px(12.0)))
                        .child("Parent"),
                )
                .child(
                    div()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_primary)
                        .child(sub_name),
                );
            if let Some(role) = sub_role {
                title_row = title_row.child(
                    div()
                        .flex_shrink_0()
                        .px(px(6.0))
                        .py(px(1.0))
                        .rounded(px(4.0))
                        .border_1()
                        .border_color(tinted(p.diff_renamed_ink, 0.40))
                        .bg(tinted(p.diff_renamed_ink, 0.14))
                        .text_size(px(10.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.diff_renamed_ink)
                        .child(role),
                );
            }
            header_left = header_left.child(title_row).child(
                div()
                    .truncate()
                    .text_size(px(12.0))
                    .text_color(p.text_muted)
                    .child(subtitle),
            );
        } else if let Some(sess) = active_session {
            let title = if sess.title.trim().is_empty() {
                sess.id.clone()
            } else {
                sess.title.clone()
            };
            let subtitle = {
                let base = session_subtitle(sess);
                let ws = sess.workspace_path.trim();
                if ws.is_empty() {
                    base
                } else {
                    format!("{base} · {ws}")
                }
            };
            let active_rename = self
                .state
                .inline_rename
                .as_ref()
                .filter(|r| r.session_id == sess.id);

            let title_row = if let Some(rename) = active_rename {
                let submitting = rename.submitting || self.state.metadata_pending;
                let mut row = div()
                    .w_full()
                    .min_w(px(0.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(140.0))
                            .max_w(px(380.0))
                            .child(self.rename_input.clone()),
                    );
                let mut save_btn = div()
                    .id("chat-rename-save-btn")
                    .flex_shrink_0()
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD);
                if submitting {
                    save_btn = save_btn
                        .bg(p.bg_raised)
                        .text_color(p.text_muted)
                        .child("Saving...");
                } else {
                    let save_hover = p.btn_primary_hover;
                    save_btn = save_btn
                        .bg(p.btn_primary_bg)
                        .hover(move |style| style.bg(save_hover))
                        .cursor_pointer()
                        .text_color(p.btn_primary_ink)
                        .on_click(cx.listener(|this, _event, window, cx| {
                            let next_title = this.rename_input.read(cx).content().to_string();
                            this.submit_inline_rename(next_title, window, cx);
                        }))
                        .child("Save");
                }
                let cancel_hover = p.bg_hover;
                let cancel_btn = div()
                    .id("chat-rename-cancel-btn")
                    .flex_shrink_0()
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .hover(move |style| style.bg(cancel_hover))
                    .cursor_pointer()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_secondary)
                    .on_click(cx.listener(|this, _event, window, cx| {
                        this.cancel_inline_rename(window, cx);
                    }))
                    .child("Cancel");
                row = row.child(save_btn).child(cancel_btn);
                row
            } else {
                let hover_bg = p.bg_hover;
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child(title),
                    )
                    .child(
                        div()
                            .id("chat-rename-edit-btn")
                            .flex_shrink_0()
                            .w(px(22.0))
                            .h(px(22.0))
                            .rounded(px(5.0))
                            .hover(move |style| style.bg(hover_bg))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_center()
                            .on_click(cx.listener(|this, _event, window, cx| {
                                this.start_inline_rename(window, cx);
                            }))
                            .child(icon(IconName::Pencil, p.text_muted, px(13.0))),
                    )
            };

            header_left = header_left.child(title_row).child(
                div()
                    .truncate()
                    .text_size(px(11.5))
                    .text_color(p.text_muted)
                    .child(subtitle),
            );
        } else {
            header_left = header_left.child(
                div()
                    .text_size(px(13.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_muted)
                    .child("No session selected"),
            );
        }

        let mut header_right = div().flex().items_center().gap(px(6.0)).flex_shrink_0();
        if let Some(draft) = draft {
            let mut cancel_btn =
                themed_header_button("cancel-new-session-btn", "Cancel", None, false, p);
            if !draft.submitting {
                cancel_btn = cancel_btn.on_click(cx.listener(|this, _event, _window, cx| {
                    this.handle_cancel_new_session_draft(cx);
                }));
            }
            header_right = header_right.child(cancel_btn);
        } else if let ChatViewMode::Subagent {
            parent_session_id,
            subagent_id,
        } = &self.state.chat_view_mode
        {
            let sub_info = self
                .state
                .active_subagent_info()
                .and_then(|(_, s)| s)
                .or_else(|| {
                    self.subagent_info_cache
                        .get(subagent_id)
                        .filter(|cached| cached.parent_id == *parent_session_id)
                });
            let has_live_perm = self
                .state
                .pending_permissions
                .values()
                .any(|perm| perm.session_id == *subagent_id);
            let (status_text, status_hex) = if has_live_perm {
                ("Approval", 0xf59e0b)
            } else if let Some(sub) = sub_info {
                subagent_status_badge_meta(sub)
            } else {
                ("Idle", 0x71717a)
            };
            let (status_ink, status_bg, status_border) = status_pill_colors(status_hex, p);
            let can_stop = has_live_perm || sub_info.is_some_and(is_subagent_active);
            let is_stopping = self.state.subagent_stopping_ids.contains(subagent_id);
            let refresh_pid = parent_session_id.clone();
            let refresh_sid = subagent_id.clone();
            let stop_pid = parent_session_id.clone();
            let stop_sid = subagent_id.clone();

            header_right = header_right
                .child(
                    div()
                        .px(px(8.0))
                        .py(px(2.0))
                        .rounded(px(999.0))
                        .border_1()
                        .border_color(status_border)
                        .bg(status_bg)
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(status_ink)
                        .child(status_text),
                )
                .child(
                    themed_header_button(
                        "toggle-all-thinking-btn",
                        "Thinking",
                        Some(IconName::Eye),
                        self.state.show_all_thinking,
                        p,
                    )
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.handle_toggle_all_thinking(cx);
                    })),
                )
                .child(
                    themed_header_button(
                        "subagent-refresh-btn",
                        "Refresh",
                        Some(IconName::RefreshCw),
                        false,
                        p,
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.request_subagent_messages_load(
                            refresh_pid.clone(),
                            refresh_sid.clone(),
                            true,
                            cx,
                        );
                        this.trigger_background_reload(false, cx);
                    })),
                );

            if can_stop {
                let mut stop_btn = div()
                    .id("subagent-stop-header-btn")
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .border_1()
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .flex_shrink_0();
                if is_stopping {
                    stop_btn = stop_btn
                        .border_color(p.border_hairline)
                        .bg(p.bg_raised)
                        .text_color(p.text_muted)
                        .child("Stopping...");
                } else {
                    let stop_hover = tinted(p.status_negative, 0.28);
                    stop_btn = stop_btn
                        .border_color(p.status_negative_border)
                        .bg(p.status_negative_surface)
                        .hover(move |style| style.bg(stop_hover))
                        .cursor_pointer()
                        .text_color(p.status_negative_ink)
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.handle_stop_subagent(stop_pid.clone(), stop_sid.clone(), cx);
                        }))
                        .child(icon(IconName::Square, p.status_negative_ink, px(10.0)))
                        .child("Stop");
                }
                header_right = header_right.child(stop_btn);
            }
        } else if let Some(sess) = active_session {
            let effective_status = self.state.effective_session_status(sess);
            let (status_text, status_hex) = status_badge_meta(&effective_status);
            let (status_ink, status_bg, status_border) = status_pill_colors(status_hex, p);
            header_right = header_right
                .child(
                    div()
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded(px(5.0))
                        .bg(p.bg_raised)
                        .border_1()
                        .border_color(p.border_hairline)
                        .text_size(px(11.0))
                        .text_color(p.text_secondary)
                        .child(sess.agent_type.display_name().to_string()),
                )
                .child(
                    div()
                        .px(px(8.0))
                        .py(px(2.0))
                        .rounded(px(999.0))
                        .border_1()
                        .border_color(status_border)
                        .bg(status_bg)
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(status_ink)
                        .child(status_text),
                );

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
            let inherited_on = !session_direct && auto_source.is_some();
            let aa_label = if self.auto_approve_pending {
                "Updating..."
            } else {
                session_auto_approve_badge(session_direct, auto_source)
            };
            let aa_accent = if self.auto_approve_pending {
                None
            } else if session_direct {
                Some(p.status_positive_ink)
            } else if inherited_on {
                Some(p.accent_amber_ink)
            } else {
                None
            };
            let toggle_session_id = sess.id.clone();
            let session_aa_pill = themed_meta_pill(
                "chat-session-auto-approve-toggle",
                aa_label,
                Some(IconName::ShieldCheck),
                session_direct || inherited_on,
                aa_accent,
                p,
            )
            .when(!self.auto_approve_pending, |pill| {
                pill.on_click(cx.listener(move |this, _event, _window, cx| {
                    this.toggle_auto_approve(
                        AutoApproveScope::Session,
                        Some(toggle_session_id.clone()),
                        !session_direct,
                        cx,
                    );
                }))
            });
            header_right = header_right.child(session_aa_pill);

            if self.state.chat_view_mode == ChatViewMode::Chat {
                header_right = header_right.child(
                    themed_header_button(
                        "toggle-all-thinking-btn",
                        "Thinking",
                        Some(IconName::Eye),
                        self.state.show_all_thinking,
                        p,
                    )
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.handle_toggle_all_thinking(cx);
                    })),
                );
            }

            let is_chat_mode = self.state.chat_view_mode == ChatViewMode::Chat;
            let is_diff_mode = self.state.chat_view_mode == ChatViewMode::Diff;
            let diff_count = self.state.active_diff_file_count().filter(|&n| n > 0);
            let seg_hover = p.bg_hover;
            let active_hover = p.btn_primary_hover;

            let chat_tab = div()
                .id("mode-toggle-chat-btn")
                .px(px(9.0))
                .py(px(3.0))
                .rounded(px(5.0))
                .bg(if is_chat_mode {
                    p.btn_primary_bg
                } else {
                    p.bg_card
                })
                .hover(move |style| {
                    style.bg(if is_chat_mode {
                        active_hover
                    } else {
                        seg_hover
                    })
                })
                .cursor_pointer()
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if is_chat_mode {
                    p.btn_primary_ink
                } else {
                    p.text_secondary
                })
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.handle_set_chat_view_mode(ChatViewMode::Chat, cx);
                }))
                .child("Chat");

            let mut diff_tab = div()
                .id("mode-toggle-diff-btn")
                .px(px(9.0))
                .py(px(3.0))
                .rounded(px(5.0))
                .bg(if is_diff_mode {
                    p.btn_primary_bg
                } else {
                    p.bg_card
                })
                .hover(move |style| {
                    style.bg(if is_diff_mode {
                        active_hover
                    } else {
                        seg_hover
                    })
                })
                .cursor_pointer()
                .flex()
                .items_center()
                .gap(px(5.0))
                .text_size(px(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if is_diff_mode {
                    p.btn_primary_ink
                } else {
                    p.text_secondary
                })
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.handle_set_chat_view_mode(ChatViewMode::Diff, cx);
                }))
                .child(icon(
                    IconName::FileDiff,
                    if is_diff_mode {
                        p.btn_primary_ink
                    } else {
                        p.text_muted
                    },
                    px(12.0),
                ))
                .child("Diff");

            if let Some(count) = diff_count {
                diff_tab = diff_tab.child(
                    div()
                        .px(px(5.0))
                        .py(px(1.0))
                        .rounded(px(999.0))
                        .bg(if is_diff_mode {
                            tinted(p.btn_primary_ink, 0.22)
                        } else {
                            p.bg_raised
                        })
                        .text_size(px(10.5))
                        .text_color(if is_diff_mode {
                            p.btn_primary_ink
                        } else {
                            p.text_secondary
                        })
                        .child(count.to_string()),
                );
            }

            let mode_segment = div()
                .flex()
                .items_center()
                .gap(px(2.0))
                .p(px(2.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(p.border_hairline)
                .bg(p.bg_card)
                .child(chat_tab)
                .child(diff_tab);

            header_right = header_right.child(mode_segment);
            if !sess.workspace_path.trim().is_empty() {
                let ws_for_ed = sess.workspace_path.clone();
                let ws_for_fd = sess.workspace_path.clone();
                if !self.state.editors.editors.is_empty() {
                    let default_ed_name =
                        ProjectManagerState::resolve_default_editor(&self.state.editors)
                            .map(|e| e.name.as_str())
                            .unwrap_or("Editor");
                    header_right = header_right.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(2.0))
                            .child(
                                themed_header_button(
                                    "chat-open-editor-btn",
                                    default_ed_name.to_string(),
                                    Some(IconName::ExternalLink),
                                    false,
                                    p,
                                )
                                .on_click(cx.listener(
                                    move |this, _event, _window, cx| {
                                        this.handle_open_project_in_editor(
                                            ws_for_ed.clone(),
                                            None,
                                            cx,
                                        );
                                    },
                                )),
                            )
                            .when(self.state.editors.editors.len() > 1, |el| {
                                let picker_open = self.state.active_header_popover
                                    == ActiveHeaderPopover::EditorPicker;
                                el.child(
                                    themed_header_button(
                                        "chat-open-editor-picker-btn",
                                        "",
                                        Some(IconName::ChevronDown),
                                        picker_open,
                                        p,
                                    )
                                    .on_click(cx.listener(
                                        |this, _event, _window, cx| {
                                            this.state.toggle_header_popover(
                                                ActiveHeaderPopover::EditorPicker,
                                            );
                                            cx.notify();
                                        },
                                    )),
                                )
                            }),
                    );
                }
                header_right = header_right.child(
                    themed_header_button(
                        "chat-open-finder-btn",
                        "Finder",
                        Some(IconName::FolderOpen),
                        false,
                        p,
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.handle_open_folder(ws_for_fd.clone(), cx);
                    })),
                );
            }
            header_right = header_right.child(self.render_split_header_controls(&sess.id, cx));

            if is_diff_mode {
                let refresh_session_id = sess.id.clone();
                header_right = header_right.child(
                    themed_header_button(
                        "diff-refresh-btn",
                        "Refresh",
                        Some(IconName::RefreshCw),
                        false,
                        p,
                    )
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.request_diff_summary_load(refresh_session_id.clone(), true, cx);
                    })),
                );
            }
        } else {
            header_right = header_right.child(
                themed_header_button(
                    "toggle-all-thinking-btn",
                    "Thinking",
                    Some(IconName::Eye),
                    self.state.show_all_thinking,
                    p,
                )
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.handle_toggle_all_thinking(cx);
                })),
            );
        }

        let top_bar = div()
            .min_h(px(52.0))
            .px(px(16.0))
            .py(px(8.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .child(header_left)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .flex_shrink_0()
                    .child(
                        div()
                            .flex_shrink_0()
                            .child(self.render_voice_header_controls("chat-header", cx)),
                    )
                    .child(header_right),
            );

        let mut header_wrap = div()
            .flex_shrink_0()
            .border_b_1()
            .border_color(p.border_hairline)
            .bg(p.bg_session_detail)
            .flex()
            .flex_col()
            .child(top_bar);

        if draft.is_none()
            && !matches!(self.state.chat_view_mode, ChatViewMode::Subagent { .. })
            && let Some(sess) = active_session
        {
            let is_pinned = sess.pinned_at_ms.is_some();
            let pin_sid = sess.id.clone();
            let existing_pin = sess.pinned_at_ms;
            let pin_btn = themed_meta_pill(
                "chat-header-pin-btn",
                if is_pinned { "Unpin" } else { "Pin" },
                Some(IconName::Pin),
                is_pinned,
                is_pinned.then_some(p.accent_amber_ink),
                p,
            )
            .on_click(cx.listener(move |this, _event, window, cx| {
                this.mutate_session_pin(
                    pin_sid.clone(),
                    !is_pinned,
                    existing_pin,
                    false,
                    window,
                    cx,
                );
            }));

            let lifecycle_open = self.state.active_header_popover == ActiveHeaderPopover::Lifecycle;
            let lifecycle_btn = themed_meta_pill(
                "chat-header-lifecycle-btn",
                lifecycle_label(sess.lifecycle_state),
                None,
                lifecycle_open,
                None,
                p,
            )
            .child(icon(IconName::ChevronDown, p.text_muted, px(11.0)))
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.state
                    .toggle_header_popover(ActiveHeaderPopover::Lifecycle);
                cx.notify();
            }));

            let labels_open = self.state.active_header_popover == ActiveHeaderPopover::Labels;
            let mut seen_labels = HashSet::new();
            let assigned_labels: Vec<&SessionLabel> = sess
                .label_ids
                .iter()
                .filter(|id| seen_labels.insert(id.as_str()))
                .filter_map(|id| self.labels_by_id.get(id.as_str()))
                .collect();
            let labels_btn_text = if assigned_labels.is_empty() {
                "Labels".to_string()
            } else {
                format!("Labels ({})", assigned_labels.len())
            };
            let labels_btn = themed_meta_pill(
                "chat-header-labels-btn",
                labels_btn_text,
                Some(IconName::Tag),
                labels_open,
                None,
                p,
            )
            .child(icon(IconName::ChevronDown, p.text_muted, px(11.0)))
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.state
                    .toggle_header_popover(ActiveHeaderPopover::Labels);
                cx.notify();
            }));

            let is_child = !sess.parent_session_id.trim().is_empty();
            let mut left_meta = div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(pin_btn)
                .child(lifecycle_btn)
                .child(labels_btn);

            if !is_child {
                let group_open = self.state.active_header_popover == ActiveHeaderPopover::Group;
                let assigned_group = (!sess.group_id.trim().is_empty())
                    .then(|| self.groups_by_id.get(sess.group_id.trim()))
                    .flatten();
                let group_btn_text = match assigned_group {
                    Some(grp) => format!("Group: {}", truncate_chars(&grp.name, 20)),
                    None => "Group".to_string(),
                };
                let group_btn = themed_meta_pill(
                    "chat-header-group-btn",
                    group_btn_text,
                    Some(IconName::Layers),
                    group_open || assigned_group.is_some(),
                    (group_open || assigned_group.is_some()).then_some(p.diff_renamed_ink),
                    p,
                )
                .child(icon(IconName::ChevronDown, p.text_muted, px(11.0)))
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.state.toggle_header_popover(ActiveHeaderPopover::Group);
                    cx.notify();
                }));
                left_meta = left_meta.child(group_btn);
            }

            let can_create_sub = sess.agent_type == AgentType::Antigravity
                && (!sess.workspace_path.trim().is_empty()
                    || resolve_root_session_id(&self.state.snapshot.sessions, &sess.id)
                        .and_then(|rid| {
                            self.state
                                .snapshot
                                .sessions
                                .iter()
                                .find(|candidate| candidate.id == rid)
                        })
                        .is_some_and(|root| !root.workspace_path.trim().is_empty()));
            if can_create_sub {
                let sub_sid = sess.id.clone();
                left_meta = left_meta.child(
                    themed_meta_pill(
                        "chat-header-sub-session-btn",
                        "Sub-session",
                        Some(IconName::Plus),
                        false,
                        None,
                        p,
                    )
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.handle_begin_sub_session_draft(sub_sid.clone(), window, cx);
                    })),
                );
            }

            if is_child {
                let parent_id = sess.parent_session_id.trim().to_string();
                let parent_title = self
                    .state
                    .snapshot
                    .sessions
                    .iter()
                    .find(|candidate| candidate.id == parent_id)
                    .map(|parent| {
                        if parent.title.trim().is_empty() {
                            parent.id.clone()
                        } else {
                            parent.title.clone()
                        }
                    })
                    .unwrap_or_else(|| parent_id.clone());
                let jump_pid = parent_id.clone();
                let detach_cid = sess.id.clone();
                left_meta = left_meta
                    .child(
                        themed_meta_pill(
                            "chat-header-parent-jump-btn",
                            format!("Parent: {}", truncate_chars(&parent_title, 20)),
                            Some(IconName::ArrowLeft),
                            true,
                            Some(p.link_ink),
                            p,
                        )
                        .on_click(cx.listener(
                            move |this, _event, _window, cx| {
                                let target_pid = jump_pid.clone();
                                this.update_selection_and_notify(cx, move |state| {
                                    state.select_session_from_spotlight(&target_pid);
                                });
                            },
                        )),
                    )
                    .child(
                        themed_meta_pill(
                            "chat-header-detach-parent-btn",
                            "Detach",
                            None,
                            false,
                            None,
                            p,
                        )
                        .on_click(cx.listener(
                            move |this, _event, window, cx| {
                                this.mutate_session_parent(
                                    detach_cid.clone(),
                                    None,
                                    false,
                                    window,
                                    cx,
                                );
                            },
                        )),
                    );
            } else if self.state.can_attach_parent(&sess.id) {
                let attach_sid = sess.id.clone();
                left_meta = left_meta.child(
                    themed_meta_pill(
                        "chat-header-attach-parent-btn",
                        "Attach parent",
                        Some(IconName::Link),
                        false,
                        None,
                        p,
                    )
                    .on_click(cx.listener(move |this, _event, window, cx| {
                        this.open_attach_parent_modal(attach_sid.clone(), window, cx);
                    })),
                );
            } else {
                let child_count = self.state.child_sessions_of(&sess.id).len();
                if child_count > 0 {
                    let noun = if child_count == 1 {
                        "sub-session"
                    } else {
                        "sub-sessions"
                    };
                    left_meta = left_meta.child(
                        div()
                            .flex_shrink_0()
                            .px(px(7.0))
                            .py(px(2.0))
                            .rounded(px(999.0))
                            .border_1()
                            .border_color(p.border_hairline)
                            .bg(p.bg_raised)
                            .text_size(px(11.0))
                            .text_color(p.text_muted)
                            .child(format!("{child_count} {noun}")),
                    );
                }
            }

            for label in assigned_labels {
                left_meta = left_meta.child(themed_label_chip(label, mode));
            }

            let move_sid = sess.id.clone();
            let delete_sid = sess.id.clone();
            let hover_bg = p.bg_hover;
            let del_hover = tinted(p.status_negative, 0.24);
            let right_meta = div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .flex_shrink_0()
                .child(
                    div()
                        .id("chat-header-move-project-btn")
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(p.border_hairline)
                        .bg(p.bg_raised)
                        .hover(move |style| style.bg(hover_bg))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.text_secondary)
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            this.open_move_project_modal(move_sid.clone(), window, cx);
                        }))
                        .child(icon(IconName::Folder, p.text_muted, px(12.0)))
                        .child("Move"),
                )
                .child(
                    div()
                        .id("chat-header-delete-session-btn")
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(p.status_negative_border)
                        .bg(p.status_negative_surface)
                        .hover(move |style| style.bg(del_hover))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .text_size(px(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.status_negative_ink)
                        .on_click(cx.listener(move |this, _event, window, cx| {
                            this.open_delete_session_modal(delete_sid.clone(), window, cx);
                        }))
                        .child(icon(IconName::Trash, p.status_negative_ink, px(12.0)))
                        .child("Delete"),
                );

            header_wrap = header_wrap.child(
                div()
                    .w_full()
                    .px(px(16.0))
                    .pt(px(0.0))
                    .pb(px(7.0))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(left_meta)
                    .child(right_meta),
            );
        }

        header_wrap
    }

    fn render_message_item(
        &self,
        row_ix: usize,
        msg: &ChatMessage,
        now_ms: i64,
        p: &'static ThemeTokens,
        view_entity: Entity<Self>,
    ) -> Div {
        let role_key = msg.role.trim().to_ascii_lowercase();
        let is_user = role_key == "user";
        let is_system = role_key == "system";
        let is_subagent_mode = matches!(self.state.chat_view_mode, ChatViewMode::Subagent { .. });
        let is_subagent_task_card = is_subagent_mode && is_system;

        let role_color = if is_user {
            p.msg_user_ink
        } else if is_subagent_task_card {
            p.diff_renamed_ink
        } else if is_system {
            p.text_muted
        } else {
            p.text_secondary
        };

        let rel_time = format_relative_time(msg.created_at_ms, now_ms);
        let role_label = if is_subagent_task_card {
            "Subagent Task".to_string()
        } else {
            role_display_name(&msg.role).to_string()
        };
        let mut meta_left = div().flex().items_center().gap(px(7.0)).child(
            div()
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(role_color)
                .child(role_label),
        );
        if is_subagent_task_card {
            meta_left = meta_left.child(
                div()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(tinted(p.diff_renamed_ink, 0.35))
                    .bg(tinted(p.diff_renamed_ink, 0.14))
                    .text_size(px(10.0))
                    .text_color(p.diff_renamed_ink)
                    .child("System task"),
            );
        }
        let show_agent_badge = msg.agent_type.as_ref().is_some_and(|msg_agent| {
            self.state
                .active_session()
                .is_some_and(|sess| sess.is_multi_agent || *msg_agent != sess.agent_type)
        });
        if show_agent_badge && let Some(msg_agent) = &msg.agent_type {
            meta_left = meta_left.child(
                div()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(p.accent_amber_border)
                    .bg(p.accent_amber_surface)
                    .text_size(px(10.0))
                    .text_color(p.accent_amber_ink)
                    .child(msg_agent.display_name().to_string()),
            );
        }
        if !msg.model.trim().is_empty() {
            meta_left = meta_left.child(
                div()
                    .text_size(px(11.0))
                    .text_color(p.text_muted)
                    .child(msg.model.clone()),
            );
        }
        if msg.is_branch_context {
            meta_left = meta_left.child(
                div()
                    .px(px(5.0))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .bg(p.bg_raised)
                    .text_size(px(10.5))
                    .text_color(p.text_muted)
                    .child("Parent branch"),
            );
        }

        let source_session_id = self
            .state
            .selected_session_id
            .clone()
            .unwrap_or_else(|| msg.session_id.clone());
        let can_branch_workspace = !is_subagent_mode
            && self.state.active_session().is_some_and(|sess| {
                if sess.agent_type != AgentType::Antigravity || sess.is_multi_agent {
                    return false;
                }
                let ws = sess.workspace_path.trim();
                !ws.is_empty() && !ws.contains('\0') && Path::new(ws).is_dir()
            });
        let snapshot_count = if can_branch_workspace {
            self.state
                .messages_by_session
                .get(&source_session_id)
                .map(|msgs| {
                    msgs.iter()
                        .filter(|m| m.step_index <= msg.step_index)
                        .count()
                })
                .unwrap_or(0)
        } else {
            0
        };

        let mut actions_row = div().flex().items_center().gap(px(4.0)).flex_shrink_0();
        if !rel_time.is_empty() {
            actions_row = actions_row.child(
                div()
                    .pr(px(4.0))
                    .text_size(px(11.0))
                    .text_color(p.text_muted)
                    .child(rel_time),
            );
        }
        if !msg.content.trim().is_empty() {
            let copy_text = msg.content.clone();
            actions_row = actions_row.child(
                themed_action_chip(
                    SharedString::from(format!("msg-copy-btn-{row_ix}-{}", msg.id)),
                    "Copy",
                    Some(IconName::Copy),
                    p,
                )
                .on_click(move |_event, _window, cx| {
                    cx.stop_propagation();
                    cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
                }),
            );
        }
        if let Some(quote) = quote_from_chat_message(msg, &source_session_id) {
            let quote_entity = view_entity.clone();
            actions_row = actions_row.child(
                themed_action_chip(
                    SharedString::from(format!("msg-quote-btn-{row_ix}-{}", msg.id)),
                    "Quote",
                    None,
                    p,
                )
                .on_click(move |_event, window, cx| {
                    let q = quote.clone();
                    quote_entity.update(cx, |this, cx| {
                        this.handle_set_quote_reply(q, window, cx);
                    });
                }),
            );
        }
        if can_branch_workspace && snapshot_count > 0 {
            let branch_sid = source_session_id.clone();
            let branch_step = msg.step_index;
            let branch_preview = branch_preview_snippet(msg);
            let branch_entity = view_entity.clone();
            actions_row = actions_row.child(
                themed_action_chip(
                    SharedString::from(format!("msg-branch-btn-{row_ix}-{}", msg.id)),
                    "Branch",
                    Some(IconName::GitBranchPlus),
                    p,
                )
                .on_click(move |_event, window, cx| {
                    let sid = branch_sid.clone();
                    let preview = branch_preview.clone();
                    branch_entity.update(cx, |this, cx| {
                        this.handle_begin_branch_session_draft(
                            sid,
                            branch_step,
                            preview,
                            snapshot_count,
                            window,
                            cx,
                        );
                    });
                }),
            );
        }

        let speak_control = if self.state.voice.can_speak_message(msg) {
            let msg_key = if msg.id.trim().is_empty() {
                format!("{row_ix}-{}", msg.step_index)
            } else {
                msg.id.clone()
            };
            Some(
                div()
                    .flex_shrink_0()
                    .child(self.render_message_speak_button(
                        row_ix,
                        msg_key,
                        msg.content.clone(),
                        view_entity.clone(),
                    )),
            )
        } else {
            None
        };

        // Go-style header row for assistant/system only (user bubble omits header inside bubble).
        let meta_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .w_full()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.0))
                    .child(
                        div()
                            .w(px(6.0))
                            .h(px(6.0))
                            .rounded_full()
                            .flex_shrink_0()
                            .bg(if is_subagent_task_card {
                                p.diff_renamed_ink
                            } else if is_system {
                                p.text_muted
                            } else {
                                p.accent_primary
                            }),
                    )
                    .child(meta_left),
            )
            .when_some(speak_control, |el, ctrl| el.child(ctrl));

        // User message: clean right-aligned rounded bubble; actions sit quietly below.
        let mut container = if is_user {
            div()
                .max_w(px(640.0))
                .px(px(14.0))
                .py(px(10.0))
                .rounded(px(14.0))
                .border_1()
                .border_color(p.msg_user_border)
                .bg(p.msg_user_bg)
                .flex()
                .flex_col()
                .gap(px(6.0))
        } else if is_subagent_task_card {
            div()
                .w_full()
                .px(px(14.0))
                .py(px(11.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(tinted(p.diff_renamed_ink, 0.35))
                .bg(tinted(p.diff_renamed_ink, 0.08))
                .flex()
                .flex_col()
                .gap(px(7.0))
                .child(meta_row)
        } else if is_system {
            div()
                .w_full()
                .px(px(12.0))
                .py(px(9.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(p.border_hairline)
                .bg(p.bg_card)
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(meta_row)
        } else {
            div()
                .w_full()
                .py(px(2.0))
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(meta_row)
        };

        if !msg.attachments.is_empty() {
            let ws_path = find_session_workspace_path(&self.state, &source_session_id);
            container = container.child(self.render_message_attachments_themed(
                &msg.attachments,
                ws_path.as_deref(),
                p,
                &view_entity,
            ));
        }

        if !msg.thinking.trim().is_empty() {
            container =
                container.child(self.render_message_thinking(row_ix, msg, p, view_entity.clone()));
        }

        if !msg.content.trim().is_empty() {
            let body_color = if is_user {
                p.msg_user_ink
            } else if is_system && !is_subagent_task_card {
                p.text_secondary
            } else {
                p.text_primary
            };
            container = container.child(render_markdown(
                &msg.content,
                &format!("msg-{row_ix}-{}", msg.id),
                p,
                body_color,
            ));
        }

        if !msg.tool_name.trim().is_empty() {
            container = container.child(self.render_message_tool(row_ix, msg, p, view_entity));
        }

        if is_user {
            div()
                .w_full()
                .flex()
                .flex_col()
                .items_end()
                .gap(px(4.0))
                .child(container)
                .child(actions_row)
        } else {
            div()
                .w_full()
                .flex()
                .flex_col()
                .items_start()
                .gap(px(4.0))
                .child(container)
                .child(actions_row)
        }
    }

    fn render_message_thinking(
        &self,
        row_ix: usize,
        msg: &ChatMessage,
        p: &'static ThemeTokens,
        view_entity: Entity<Self>,
    ) -> Stateful<Div> {
        let expanded = self.state.is_thinking_expanded(&msg.id);
        let msg_id = msg.id.clone();
        let hover_bg = p.bg_hover;
        let preview = if expanded {
            "Thinking".to_string()
        } else {
            format!(
                "Thinking — {}",
                truncate_chars(&msg.thinking, THINKING_PREVIEW_MAX_CHARS)
            )
        };

        let mut box_el = div()
            .id(SharedString::from(format!("think-{row_ix}-{}", msg.id)))
            .w_full()
            .px(px(10.0))
            .py(px(7.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .hover(move |style| style.bg(hover_bg))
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
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(icon(
                        if expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        },
                        p.text_muted,
                        px(13.0),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(12.0))
                            .text_color(p.text_muted)
                            .child(preview),
                    ),
            );

        if expanded {
            box_el = box_el.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .pl(px(19.0))
                    .text_size(px(12.0))
                    .line_height(px(18.0))
                    .text_color(p.text_secondary)
                    .child(msg.thinking.clone()),
            );
        }
        box_el
    }

    fn render_message_tool(
        &self,
        row_ix: usize,
        msg: &ChatMessage,
        p: &'static ThemeTokens,
        view_entity: Entity<Self>,
    ) -> Stateful<Div> {
        let expanded = self.state.is_tool_expanded(&msg.id);
        let msg_id = msg.id.clone();
        let full_label = format_tool_step_label(&msg.tool_name, &msg.tool_args, &msg.content);
        let summary = truncate_with_ellipsis(&full_label, TOOL_LABEL_MAX_CHARS);
        let tool_quote = quote_from_tool_output(msg, &msg.session_id);
        let quote_entity = view_entity.clone();
        let hover_bg = p.bg_hover;

        let mut header_right = div().flex().items_center().gap(px(6.0)).flex_shrink_0();
        if let Some(quote) = tool_quote {
            header_right = header_right.child(
                themed_action_chip(
                    SharedString::from(format!("tool-quote-btn-{row_ix}-{}", msg.id)),
                    "Quote",
                    None,
                    p,
                )
                .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                    cx.stop_propagation();
                })
                .on_click(move |_event, window, cx| {
                    cx.stop_propagation();
                    let q = quote.clone();
                    quote_entity.update(cx, |this, cx| {
                        this.handle_set_quote_reply(q, window, cx);
                    });
                }),
            );
        }
        header_right = header_right.child(icon(
            if expanded {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            },
            p.text_muted,
            px(13.0),
        ));

        let mut tool_card = div()
            .id(SharedString::from(format!("tool-{row_ix}-{}", msg.id)))
            .w_full()
            .px(px(10.0))
            .py(px(7.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .hover(move |style| style.bg(hover_bg))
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
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(icon(IconName::Terminal, p.link_ink, px(13.0)))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .font_family("Menlo")
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.text_secondary)
                                    .child(summary),
                            ),
                    )
                    .child(header_right),
            );

        if expanded {
            let args_text = if msg.tool_args.trim().is_empty() {
                "(no arguments)".to_string()
            } else {
                msg.tool_args.clone()
            };
            tool_card = tool_card.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .p(px(9.0))
                    .rounded(px(5.0))
                    .bg(p.bg_raised)
                    .border_1()
                    .border_color(p.border_hairline)
                    .font_family("Menlo")
                    .text_size(px(11.5))
                    .line_height(px(17.0))
                    .text_color(p.text_primary)
                    .child(args_text),
            );
        }
        tool_card
    }

    fn render_streaming_turn(
        &self,
        turn: &StreamingTurn,
        now_ms: i64,
        p: &'static ThemeTokens,
        view_entity: &Entity<Self>,
    ) -> Div {
        let rel_time = format_relative_time(turn.started_at_ms, now_ms);

        let mut user_prompt_area = div()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(render_markdown(
                &turn.user_prompt,
                "stream-user",
                p,
                p.msg_user_ink,
            ));
        if !turn.attachments.is_empty() {
            let ws_path = self
                .state
                .selected_session_id
                .as_deref()
                .and_then(|sid| find_session_workspace_path(&self.state, sid));
            user_prompt_area = user_prompt_area.child(self.render_message_attachments_themed(
                &turn.attachments,
                ws_path.as_deref(),
                p,
                view_entity,
            ));
        }

        let user_bubble = div()
            .w_full()
            .flex()
            .flex_col()
            .items_end()
            .gap(px(4.0))
            .child(
                div()
                    .max_w(px(640.0))
                    .px(px(14.0))
                    .py(px(10.0))
                    .rounded(px(14.0))
                    .border_1()
                    .border_color(p.msg_user_border)
                    .bg(p.msg_user_bg)
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(user_prompt_area),
            )
            .when(!rel_time.is_empty(), |el| {
                el.child(
                    div()
                        .pr(px(4.0))
                        .text_size(px(11.0))
                        .text_color(p.text_muted)
                        .child(rel_time),
                )
            });

        let mut assistant_meta = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .w_full()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.0))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_secondary)
                            .child("Assistant"),
                    )
                    .child(
                        div()
                            .px(px(7.0))
                            .py(px(1.0))
                            .rounded(px(999.0))
                            .border_1()
                            .border_color(p.status_positive_border)
                            .bg(p.status_positive_surface)
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.status_positive_ink)
                            .child("Running"),
                    ),
            );

        if !turn.activity.trim().is_empty() {
            assistant_meta = assistant_meta.child(
                div()
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .font_family("Menlo")
                    .text_size(px(11.0))
                    .text_color(p.link_ink)
                    .child(truncate_with_ellipsis(&turn.activity, TOOL_LABEL_MAX_CHARS)),
            );
        }

        let mut assistant_area = div()
            .w_full()
            .max_w(px(860.0))
            .px(px(4.0))
            .py(px(4.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(assistant_meta);

        if !turn.thinking_text.trim().is_empty() {
            assistant_area = assistant_area.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .p(px(9.0))
                    .rounded(px(7.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_card)
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_muted)
                            .child("Thinking"),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w(px(0.0))
                            .text_size(px(12.0))
                            .line_height(px(18.0))
                            .text_color(p.text_secondary)
                            .child(turn.thinking_text.clone()),
                    ),
            );
        }

        if !turn.assistant_text.is_empty() {
            assistant_area = assistant_area.child(render_markdown(
                &turn.assistant_text,
                "stream-assistant",
                p,
                p.text_primary,
            ));
        } else if turn.thinking_text.trim().is_empty() {
            assistant_area = assistant_area.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .text_size(px(13.0))
                    .text_color(p.text_muted)
                    .child("Thinking..."),
            );
        }

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(user_bubble)
            .child(div().w_full().flex().child(assistant_area))
    }

    pub(crate) fn render_message_attachments(
        &self,
        attachments: &[PromptAttachment],
        workspace_path: Option<&str>,
        view_entity: &Entity<Self>,
    ) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        self.render_message_attachments_themed(attachments, workspace_path, p, view_entity)
    }

    pub(crate) fn render_message_attachments_themed(
        &self,
        attachments: &[PromptAttachment],
        workspace_path: Option<&str>,
        p: &'static ThemeTokens,
        view_entity: &Entity<Self>,
    ) -> Div {
        let mut wrap = div().flex().flex_wrap().gap(px(6.0));
        for (ix, att) in attachments.iter().enumerate() {
            wrap =
                wrap.child(self.render_message_attachment(ix, att, workspace_path, p, view_entity));
        }
        wrap
    }

    fn render_message_attachment(
        &self,
        ix: usize,
        att: &PromptAttachment,
        workspace_path: Option<&str>,
        p: &'static ThemeTokens,
        view_entity: &Entity<Self>,
    ) -> AnyElement {
        let name = attachment_display_name(att).to_string();
        if att.is_image
            && let Some(path) = self.local_image_path_for(att, workspace_path)
        {
            let lightbox_path = path.clone();
            let lightbox_name = name.clone();
            let entity = view_entity.clone();
            return div()
                .id(SharedString::from(format!("msg-att-thumb-{ix}")))
                .w(px(96.0))
                .h(px(96.0))
                .flex_shrink_0()
                .rounded(px(8.0))
                .overflow_hidden()
                .border_1()
                .border_color(p.border_hairline)
                .cursor_pointer()
                .child(
                    img(path)
                        .w(px(96.0))
                        .h(px(96.0))
                        .object_fit(ObjectFit::Contain),
                )
                .on_click(move |_event, window, cx| {
                    let path = lightbox_path.clone();
                    let name = lightbox_name.clone();
                    let entity = entity.clone();
                    entity.update(cx, |this, cx| {
                        this.open_image_lightbox(path, name, window, cx);
                    });
                })
                .into_any_element();
        }
        div()
            .px(px(8.0))
            .py(px(3.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_raised)
            .flex()
            .items_center()
            .gap(px(5.0))
            .text_size(px(11.5))
            .text_color(p.text_secondary)
            .child(icon(IconName::Paperclip, p.text_muted, px(12.0)))
            .child(name)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_tool_step_label_handles_common_tools_and_malformed_json() {
        assert_eq!(
            format_tool_step_label(
                "run_command",
                r#"{"command":"cargo   test","exitCode":0}"#,
                ""
            ),
            "run_command: cargo test"
        );
        assert_eq!(
            format_tool_step_label(
                "run_command",
                r#"{"command":"npm run build","exitCode":2}"#,
                ""
            ),
            "run_command: npm run build (exit 2)"
        );
        assert_eq!(
            format_tool_step_label(
                "file_change",
                r#"{"paths":["a.rs","b.rs","c.rs","d.rs"]}"#,
                ""
            ),
            "file_change: a.rs, b.rs, c.rs (+1)"
        );
        assert_eq!(
            format_tool_step_label(
                "file_change",
                r#"{"changes":[{"path":"src/main.rs"},{"path":"README.md"}]}"#,
                ""
            ),
            "file_change: src/main.rs, README.md"
        );
        assert_eq!(
            format_tool_step_label("web_search", r#"{"query":"gpui StyledText"}"#, ""),
            "web_search: gpui StyledText"
        );
        assert_eq!(
            format_tool_step_label("read_file", r#"{"Path":"/tmp/main.rs"}"#, ""),
            "read_file: /tmp/main.rs"
        );
        assert_eq!(
            format_tool_step_label("custom_tool", r#"{"status":"running"}"#, ""),
            "custom_tool (running)"
        );
        assert_eq!(format_tool_step_label("broken", "{not-json", ""), "broken");
        assert_eq!(
            format_tool_step_label("", "", "first line\nsecond"),
            "first line"
        );
        assert_eq!(format_tool_step_label("", "", "   "), "Tool step");
    }
}
