//! Themed Chat Header, Markdown Message Stream, StreamingTurn, Thinking/Tool
//! cards, and Subagent panels for Column 3 (Part 3).
//!
//! Uses `ThemeTokens`, Lucide SVG icons, English copy aligned to Go
//! `agent-manager`, and [`crate::markdown::render_markdown`]. Unmigrated
//! sub-surfaces (Composer, Popovers, Permissions, Workflow strips) retain an
//! explicit light-on-dark wrapper in Light mode until Parts 4–5.

use std::collections::HashSet;
use std::path::Path;

use agent_desk_core::acp::AcpToolStatus;
use agent_desk_core::model_catalog::{AgentModelCatalog, format_model_short_label};
use agent_desk_core::models::{
    AgentType, ChatMessage, PromptAttachment, Session, SessionStatus, SubagentInfo,
};
use agent_desk_core::questions::{
    AskQuestionItem, extract_questions_from_message, split_recommended_option,
};
use agent_desk_core::reply_suggestions::ReplySuggestionResult;
use agent_desk_core::streaming::{StreamingBlock, StreamingToolCall, streaming_tool_group_badges};
use agent_desk_core::workflow::WorkflowRunStatus;
use gpui::{
    AnyElement, ClipboardItem, Context, Div, Entity, ExternalPaths, FontWeight, ListOffset,
    MouseButton, MouseDownEvent, ObjectFit, Rgba, SharedString, Stateful, Styled, Window, div, img,
    list, prelude::*, px, relative,
};
use serde_json::Value;

use crate::icons::{IconName, agent_logo, icon};
use crate::markdown::{
    MarkdownCopyFeedbackCtx, MarkdownFileLinkCtx, MarkdownRenderCtx, MarkdownRenderOptions,
    MarkdownSelectionCtx, render_markdown_with_ctx,
};
use crate::quote_reply::{quote_from_chat_message, quote_from_tool_output};
use crate::shell_layout::{DIFF_SPLIT_DEFAULT_PCT, DiffSplitDrag, ShellLayout};
use crate::state::{
    ActiveHeaderPopover, ChatRow, ChatViewMode, ComposerEligibility, InlineSubagentEntry,
    NewSessionDraft, StreamingTurn, format_relative_time, normalize_subagent_id,
    should_hide_redundant_subagent_tool_block, tool_group_summary_badges,
};
use crate::theme::{ThemeMode, ThemeTokens};
use crate::view::{
    AgentDeskView, attachment_display_name, branch_origin_banner_text, branch_preview_snippet,
    chat_empty_state_text, find_session_workspace_path, is_subagent_active, lifecycle_label,
    role_display_name, subagent_display_name, truncate_chars,
};

const THINKING_PREVIEW_MAX_CHARS: usize = 80;
const TOOL_LABEL_MAX_CHARS: usize = 104;
/// Maximum reading width for centered rows in the chat stream (matches composer bar).
const CHAT_COLUMN_MAX_WIDTH: f32 = 860.0;
const CHAT_TOC_MIN_PANEL_WIDTH_PX: f32 = 760.0;

fn should_show_chat_toc(available_width: f32, entry_count: usize) -> bool {
    entry_count >= 2 && available_width >= CHAT_TOC_MIN_PANEL_WIDTH_PX
}
/// Distance in pixels from the bottom of the stream before showing the ScrollToBottom FAB.
pub const SCROLL_TO_BOTTOM_THRESHOLD_PX: f32 = 120.0;
/// Distance in pixels from the top of the stream that triggers smooth auto-loading of older messages.
pub const LOAD_MORE_SCROLL_THRESHOLD_PX: f32 = 180.0;

/// Visibility flags for Column 3 sub-surfaces in `render_chat`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ChatPaneVisibility {
    pub is_markdown_panel_fullscreen: bool,
    pub is_chat_visible: bool,
    pub show_stream_overlays: bool,
    pub show_composer: bool,
}

/// Computes which chat overlays and composer elements should render given the
/// current view mode and split-pane state.
///
/// When the file/markdown panel occupies the full Column 3 width (narrow window,
/// `is_diff_split == false`), chat-only overlays (TOC rail, scroll-to-bottom,
/// workflow strip, branch banner, checkpoint card) and the composer input must
/// be hidden so they do not bleed over the file viewer.
pub(crate) fn compute_chat_pane_visibility(
    chat_view_mode: &ChatViewMode,
    is_markdown_panel_open: bool,
    is_diff_mode: bool,
    is_diff_split: bool,
    has_draft: bool,
    has_active_session: bool,
) -> ChatPaneVisibility {
    let is_markdown_panel_fullscreen = is_markdown_panel_open && !is_diff_split;
    let is_diff_fullscreen = is_diff_mode && !is_diff_split;
    let is_chat_visible =
        (*chat_view_mode == ChatViewMode::Chat && !is_markdown_panel_fullscreen) || is_diff_split;
    let show_stream_overlays =
        !has_draft && has_active_session && !is_markdown_panel_fullscreen && !is_diff_fullscreen;
    let show_composer =
        !matches!(chat_view_mode, ChatViewMode::Subagent { .. }) && !is_markdown_panel_fullscreen;
    ChatPaneVisibility {
        is_markdown_panel_fullscreen,
        is_chat_visible,
        show_stream_overlays,
        show_composer,
    }
}

/// Wraps a chat stream row in a block container with an `mx_auto` centered
/// `860px` column.
///
/// Using block layout instead of a `.flex().justify_center()` row wrapper
/// prevents Taffy's flex-base-size `MinContent` pass from combining with inner
/// `min_w(0)` markdown containers to measure GPUI `StyledText` with
/// `wrap_width = Some(0.0)` and caching a collapsed 1-character-wide layout
/// whenever a sibling (such as a long streaming activity chip) pushes the row's
/// min-content width up to the column width during resize/streaming.
fn centered_chat_row(pb_px: f32, content: impl IntoElement) -> Div {
    div().w_full().px(px(20.0)).pb(px(pb_px)).child(
        div()
            .w_full()
            .max_w(px(CHAT_COLUMN_MAX_WIDTH))
            .mx_auto()
            .child(content),
    )
}

/// Formats the summary header label for a live streaming tool group.
pub fn streaming_tool_group_header_label(calls: &[StreamingToolCall]) -> String {
    let total = calls.len();
    let running = calls
        .iter()
        .filter(|c| c.status == AcpToolStatus::Running)
        .count();
    if running > 0 {
        if total == 1 {
            "Running 1 tool...".to_string()
        } else {
            let done = total.saturating_sub(running);
            format!("Running tools ({done}/{total})")
        }
    } else if total == 1 {
        "Ran 1 tool step".to_string()
    } else {
        format!("Ran {total} tool steps")
    }
}

/// Formats the header label for a live streaming thinking block.
pub fn streaming_thinking_header_label(is_last: bool, expanded: bool, text: &str) -> String {
    if expanded {
        if is_last {
            "Thinking...".to_string()
        } else {
            "Thinking".to_string()
        }
    } else {
        let one_line = collapse_one_line(text);
        let preview = truncate_chars(&one_line, THINKING_PREVIEW_MAX_CHARS);
        if preview.is_empty() {
            "Thinking".to_string()
        } else {
            format!("Thinking — {preview}")
        }
    }
}

/// Returns `true` when the streaming turn header should show the secondary
/// activity chip (non-empty activity and no tool call currently running in `blocks`).
pub fn should_show_streaming_header_activity(activity: &str, blocks: &[StreamingBlock]) -> bool {
    if activity.trim().is_empty() {
        return false;
    }
    let has_running_tool = blocks.iter().any(|block| {
        matches!(
            block,
            StreamingBlock::ToolGroup { calls, .. }
                if calls.iter().any(|c| c.status == AcpToolStatus::Running)
        )
    });
    !has_running_tool
}

/// Formats the streaming activity chip text as a single line before truncating.
fn streaming_activity_chip_label(activity: &str) -> String {
    let single_line = crate::inbox_state::format_single_line_activity(activity);
    truncate_with_ellipsis(&single_line, TOOL_LABEL_MAX_CHARS)
}

/// Renders the streaming turn's active tool/status chip with `min_w(0)` +
/// `truncate()` so long commands never force the streaming turn wider than the
/// chat column on window resize.
fn streaming_activity_chip(activity: &str, p: &ThemeTokens) -> Div {
    div()
        .min_w(px(0.0))
        .max_w_full()
        .truncate()
        .px(px(7.0))
        .py(px(2.0))
        .rounded(px(5.0))
        .border_1()
        .border_color(p.border_hairline)
        .bg(p.bg_raised)
        .font_family("Menlo")
        .text_size(px(11.0))
        .text_color(p.link_ink)
        .child(streaming_activity_chip_label(activity))
}

/// Returns `true` when the chat stream is tall enough and scrolled up at least `threshold_px`.
pub fn should_show_scroll_to_bottom(max_scroll_y: f32, scroll_y: f32, threshold_px: f32) -> bool {
    if !max_scroll_y.is_finite() || !scroll_y.is_finite() || !threshold_px.is_finite() {
        return false;
    }
    if max_scroll_y <= 24.0 {
        return false;
    }
    let dist = (max_scroll_y - scroll_y.max(0.0)).max(0.0);
    dist >= threshold_px
}

/// Returns `true` when the chat stream should automatically load older messages
/// because the user scrolled within `threshold_px` of the top.
pub fn should_auto_load_older_messages(
    has_more: bool,
    in_flight: bool,
    max_scroll_y: f32,
    scroll_y: f32,
    threshold_px: f32,
) -> bool {
    if !has_more || in_flight {
        return false;
    }
    if !max_scroll_y.is_finite() || !scroll_y.is_finite() || !threshold_px.is_finite() {
        return false;
    }
    if max_scroll_y <= 0.0 {
        return false;
    }
    scroll_y.max(0.0) <= threshold_px
}

/// Returns `true` when the chat header should render the session status indicator.
/// Error badges always show; running/waiting spinners are hidden in the header only
/// while the composer stop button already displays the active local turn state.
pub(crate) fn should_show_chat_header_status_indicator(
    indicator: crate::ui_kit::SessionStatusIndicator,
    composer_shows_stop: bool,
) -> bool {
    match indicator {
        crate::ui_kit::SessionStatusIndicator::Hidden => false,
        crate::ui_kit::SessionStatusIndicator::ErrorBadge => true,
        crate::ui_kit::SessionStatusIndicator::Spinner(_) => !composer_shows_stop,
    }
}

/// Returns expandable tool output or arguments for a step inside a collapsible `ToolGroup`.
pub fn expandable_tool_output(msg: &ChatMessage, formatted_label: &str) -> Option<String> {
    if msg.role.trim().eq_ignore_ascii_case("tool") {
        let raw = msg.content.trim();
        if !raw.is_empty() {
            let norm_raw = collapse_one_line(raw);
            let norm_label = collapse_one_line(formatted_label);
            let tool_name = msg.tool_name.trim();
            let redundant = norm_raw == norm_label
                || (!tool_name.is_empty()
                    && (norm_raw == format!("Tool: {tool_name}") || norm_raw == tool_name));
            if !redundant {
                return Some(raw.to_string());
            }
        }
    }
    let args = msg.tool_args.trim();
    if !args.is_empty() {
        return Some(args.to_string());
    }
    None
}

fn resolve_inline_subagent_info(
    entry: &InlineSubagentEntry,
    parent_id: &str,
    live_subagents: &[SubagentInfo],
) -> SubagentInfo {
    let norm = normalize_subagent_id(&entry.id);
    if !norm.is_empty()
        && let Some(live) = live_subagents
            .iter()
            .find(|sub| normalize_subagent_id(&sub.id) == norm)
    {
        return live.clone();
    }
    SubagentInfo {
        id: entry.id.clone(),
        parent_id: parent_id.to_string(),
        name: entry.fallback_name.clone(),
        role: entry.fallback_role.clone(),
        status: SessionStatus::Idle,
        ..SubagentInfo::default()
    }
}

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

/// One bookmark tick on the right-edge user-message Table of Contents rail
/// (matching Go `ChatTableOfContents.tsx`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TocEntry {
    pub row_ix: usize,
    pub preview: String,
}

fn format_toc_preview(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len());
    let mut in_fence = false;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            if in_fence {
                cleaned.push_str(" [code] ");
            }
            continue;
        }
        if in_fence {
            continue;
        }
        let stripped = trimmed
            .trim_start_matches('#')
            .trim_start_matches('>')
            .trim_start_matches(['-', '*', '+'])
            .trim();
        if !stripped.is_empty() {
            if !cleaned.is_empty() {
                cleaned.push(' ');
            }
            cleaned.push_str(stripped);
        }
    }
    let normalized = collapse_one_line(&cleaned.replace('`', ""));
    if normalized.is_empty() {
        "Message".to_string()
    } else {
        truncate_with_ellipsis(&normalized, 84)
    }
}

/// Builds ordered bookmark entries for user messages currently present in `chat_rows`.
pub fn build_chat_toc_entries(chat_rows: &[ChatRow], messages: &[ChatMessage]) -> Vec<TocEntry> {
    let mut out = Vec::new();
    for (row_ix, row) in chat_rows.iter().enumerate() {
        let ChatRow::Message { message_index } = row else {
            continue;
        };
        let Some(msg) = messages.get(*message_index) else {
            continue;
        };
        if !msg.role.trim().eq_ignore_ascii_case("user") {
            continue;
        }
        let trimmed = msg.content.trim();
        let entry_text = if !trimmed.is_empty() {
            format_toc_preview(trimmed)
        } else if !msg.attachments.is_empty() {
            if msg.attachments.len() == 1 {
                format!("Attachment: {}", msg.attachments[0].name)
            } else {
                format!("{} attachments", msg.attachments.len())
            }
        } else {
            continue;
        };
        out.push(TocEntry {
            row_ix,
            preview: entry_text,
        });
    }
    out
}

/// Pure header metadata resolved for an assistant message (or live streaming turn),
/// matching Go's `MessageBubble` coding-agent icon + short model label layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AssistantHeaderDisplay {
    pub agent: Option<AgentType>,
    pub show_agent_badge: bool,
    pub model_short_label: String,
    pub fallback_role_label: String,
}

pub(crate) fn resolve_assistant_header_display(
    msg_agent: Option<&AgentType>,
    msg_model: &str,
    session: Option<&Session>,
    catalog: &AgentModelCatalog,
    fallback_role: &str,
) -> AssistantHeaderDisplay {
    let resolved_agent = msg_agent
        .cloned()
        .or_else(|| session.map(|s| s.agent_type.clone()));
    let show_agent_badge = msg_agent.is_some_and(|ma| {
        session.is_some_and(|sess| sess.is_multi_agent || *ma != sess.agent_type)
    });
    let model_short_label = match &resolved_agent {
        Some(agent) => catalog.format_short_label(agent, msg_model),
        None => format_model_short_label(msg_model, &[]),
    };
    let fallback_role_label = resolved_agent
        .as_ref()
        .map(|a| a.display_name().to_string())
        .unwrap_or_else(|| fallback_role.to_string());
    AssistantHeaderDisplay {
        agent: resolved_agent,
        show_agent_badge,
        model_short_label,
        fallback_role_label,
    }
}

/// Renders structured `ask_question` / `user_question` items inside an assistant
/// message bubble, matching Go's `MessageQuestionsList`.
fn render_message_questions_list(
    questions: &[AskQuestionItem],
    row_ix: usize,
    msg_id: &str,
    p: &'static ThemeTokens,
) -> Stateful<Div> {
    let show_numbers = questions.len() > 1;
    let mut list_col = div()
        .id(SharedString::from(format!(
            "msg-questions-{row_ix}-{msg_id}"
        )))
        .w_full()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .gap(px(10.0));

    for (q_idx, q) in questions.iter().enumerate() {
        let mut title_row = div()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.0));
        if show_numbers {
            title_row = title_row.child(
                div()
                    .flex_shrink_0()
                    .px(px(6.0))
                    .py(px(1.5))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .text_size(px(10.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_secondary)
                    .child(format!("Question {}", q_idx.saturating_add(1))),
            );
        }
        title_row = title_row.child(
            div()
                .min_w(px(0.0))
                .text_size(px(13.0))
                .line_height(px(19.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.text_primary)
                .child(q.question.clone()),
        );
        if q.is_multi_select {
            title_row = title_row.child(
                div()
                    .flex_shrink_0()
                    .px(px(6.0))
                    .py(px(1.5))
                    .rounded(px(999.0))
                    .border_1()
                    .border_color(p.accent_amber_border)
                    .bg(p.accent_amber_surface)
                    .text_size(px(10.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.accent_amber_ink)
                    .child("Multi-select"),
            );
        }

        let mut item_card = div()
            .w_full()
            .min_w(px(0.0))
            .px(px(11.0))
            .py(px(9.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(title_row);

        if !q.options.is_empty() {
            let mut opts_col = div()
                .w_full()
                .min_w(px(0.0))
                .pl(px(4.0))
                .flex()
                .flex_col()
                .gap(px(4.0));
            for opt in &q.options {
                let (recommended, label) = split_recommended_option(opt);
                let mut opt_row = div()
                    .w_full()
                    .min_w(px(0.0))
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .w(px(4.5))
                            .h(px(4.5))
                            .rounded_full()
                            .flex_shrink_0()
                            .bg(if recommended {
                                p.status_positive
                            } else {
                                p.text_muted
                            }),
                    )
                    .child(
                        div()
                            .min_w(px(0.0))
                            .text_size(px(12.5))
                            .line_height(px(18.0))
                            .text_color(p.text_secondary)
                            .child(label),
                    );
                if recommended {
                    opt_row = opt_row.child(
                        div()
                            .flex_shrink_0()
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded(px(999.0))
                            .border_1()
                            .border_color(p.status_positive_border)
                            .bg(p.status_positive_surface)
                            .text_size(px(10.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.status_positive_ink)
                            .child("Recommended"),
                    );
                }
                opts_col = opts_col.child(opt_row);
            }
            item_card = item_card.child(opts_col);
        }

        list_col = list_col.child(item_card);
    }

    list_col
}

/// Returns `true` when `msg.content` should be rendered as a markdown body
/// inside a message row. Hides synthesized tool placeholder text when the
/// message also renders its own tool card so commands aren't duplicated.
pub(crate) fn should_render_message_content(
    msg: &ChatMessage,
    is_user: bool,
    show_tool_card: bool,
) -> bool {
    if msg.content.trim().is_empty() {
        return false;
    }
    if !is_user
        && show_tool_card
        && crate::state::is_synthesized_tool_content(&msg.tool_name, &msg.content)
    {
        return false;
    }
    true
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
    fn render_reply_suggestion_bar(
        &self,
        session_id: &str,
        message_key: String,
        result: &ReplySuggestionResult,
        p: &ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut row = div()
            .w_full()
            .flex_shrink_0()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .px(px(16.0))
            .pt(px(6.0))
            .pb(px(2.0));

        let mut chips = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .min_w(px(0.0))
            .flex_1();

        for (idx, item) in result.suggestions.iter().enumerate() {
            let text = item.text.clone();
            let tooltip_text = item.text.clone();
            let label = item.label.clone();
            let id_str = format!("reply-suggestion-chip-{idx}");
            let chip = div()
                .id(SharedString::from(id_str))
                .cursor_pointer()
                .max_w_full()
                .px(px(10.0))
                .py(px(4.0))
                .rounded(px(999.0))
                .border_1()
                .border_color(p.border_hairline)
                .bg(p.bg_raised)
                .hover(|s| s.border_color(p.link_ink).bg(p.bg_hover))
                .text_size(px(12.0))
                .text_color(p.text_primary)
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.submit_prompt(text.clone(), window, cx);
                }))
                .child(label);
            chips = chips.child(crate::ui_kit::with_tooltip(chip, tooltip_text, p));
        }

        let sid = session_id.to_string();
        let dismiss_btn = crate::ui_kit::with_tooltip(
            div()
                .id("reply-suggestion-dismiss")
                .cursor_pointer()
                .flex_shrink_0()
                .px(px(6.0))
                .py(px(2.0))
                .rounded(px(6.0))
                .text_size(px(12.0))
                .text_color(p.text_muted)
                .hover(|s| s.bg(p.bg_hover).text_color(p.text_primary))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _window, cx| {
                    this.state
                        .dismiss_reply_suggestions(&sid, message_key.clone());
                    cx.notify();
                }))
                .child("×"),
            "Dismiss suggestions",
            p,
        );

        row = row.child(chips).child(dismiss_btn);
        row
    }

    pub(crate) fn render_chat(
        &self,
        now_ms: i64,
        available_width: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let mode = self.state.theme.mode;
        let p = crate::theme::palette(self.state.theme.scheme, mode);
        let draft = self.state.new_session_draft.as_ref();
        let active_session = if draft.is_some() {
            None
        } else {
            self.state.active_session()
        };
        let is_markdown_panel_open = draft.is_none()
            && self.right_pane_files_visible
            && self.right_pane_tab == crate::shell_layout::RightPaneTab::Files
            && active_session.is_some_and(|s| self.markdown_panel.is_open_for_session(&s.id));
        let is_diff_mode = draft.is_none()
            && active_session.is_some()
            && !is_markdown_panel_open
            && self.state.chat_view_mode == ChatViewMode::Diff;
        let has_right_split_target = is_diff_mode || is_markdown_panel_open;
        let diff_split_widths = if has_right_split_target {
            ShellLayout::diff_split_widths(available_width, self.state.shell_layout.diff_split_pct)
        } else {
            None
        };
        let is_diff_split = diff_split_widths.is_some();
        let vis = compute_chat_pane_visibility(
            &self.state.chat_view_mode,
            is_markdown_panel_open,
            is_diff_mode,
            is_diff_split,
            draft.is_some(),
            active_session.is_some(),
        );
        let is_chat_visible = vis.is_chat_visible;

        let body: AnyElement = if let Some(draft) = draft {
            if draft.optimistic_streaming_turn().is_some() {
                let view_entity = cx.entity().clone();
                list(
                    self.draft_optimistic_list.clone(),
                    move |_ix, _window, cx| {
                        let view = view_entity.read(cx);
                        let Some(draft) = view.state.new_session_draft.as_ref() else {
                            return div().into_any_element();
                        };
                        let Some(optimistic_turn) = draft.optimistic_streaming_turn() else {
                            return div().into_any_element();
                        };
                        centered_chat_row(
                            18.0,
                            view.render_streaming_turn(
                                &optimistic_turn,
                                &[],
                                Some(draft.workspace_path.as_str()),
                                now_ms,
                                p,
                                &view_entity,
                            ),
                        )
                        .into_any_element()
                    },
                )
                .flex_1()
                .min_h(px(0.0))
                .size_full()
                .bg(p.bg_session_detail)
                .py(px(16.0))
                .into_any_element()
            } else {
                self.render_draft_empty_state(draft)
                    .flex_1()
                    .min_h(px(0.0))
                    .bg(p.bg_session_detail)
                    .into_any_element()
            }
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
        } else if vis.is_markdown_panel_fullscreen {
            let sid = active_session.map(|s| s.id.as_str()).unwrap_or_default();
            div()
                .flex_1()
                .min_h(px(0.0))
                .flex()
                .flex_col()
                .child(self.render_right_pane_tab_bar(sid, p, cx))
                .child(self.render_markdown_panel(p, cx))
                .into_any_element()
        } else if is_diff_mode && !is_diff_split {
            let sid = active_session.map(|s| s.id.as_str()).unwrap_or_default();
            div()
                .flex_1()
                .min_h(px(0.0))
                .flex()
                .flex_col()
                .child(self.render_right_pane_tab_bar(sid, p, cx))
                .child(self.render_diff_split_header(sid, p, cx))
                .child(self.render_diff_body(p, cx))
                .into_any_element()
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
                | ChatViewMode::Extensions
                | ChatViewMode::Features => chat_empty_state_text(self.state.load_error.as_deref()),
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
                        let is_loading = view.chat_load_more_in_flight;
                        let pill = if is_loading {
                            div()
                                .id("load-more-messages-loading")
                                .px(px(12.0))
                                .py(px(6.0))
                                .rounded(px(8.0))
                                .border_1()
                                .border_color(p.border_hairline)
                                .bg(p.bg_card)
                                .flex()
                                .items_center()
                                .gap(px(8.0))
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text_secondary)
                                .child(crate::ui_kit::status_spinner(
                                    "chat-load-more-spinner",
                                    crate::ui_kit::StatusSpinnerTone::Subagent,
                                    px(13.0),
                                    p,
                                ))
                                .child("Loading older messages…")
                                .into_any_element()
                        } else {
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
                                .child(format!("Load older messages ({hidden_older})"))
                                .into_any_element()
                        };
                        div()
                            .w_full()
                            .px(px(20.0))
                            .pb(px(12.0))
                            .flex()
                            .justify_center()
                            .child(pill)
                            .into_any_element()
                    }
                    ChatRow::BranchDivider => centered_chat_row(
                        16.0,
                        view.render_branch_divider_row(p, view_entity.clone()),
                    )
                    .into_any_element(),
                    ChatRow::ToolGroup { message_indices } => {
                        let group_messages = match &view.state.chat_view_mode {
                            ChatViewMode::Subagent { subagent_id, .. } => view
                                .state
                                .subagent_messages
                                .get(subagent_id)
                                .map(Vec::as_slice)
                                .unwrap_or(&[]),
                            ChatViewMode::Chat
                            | ChatViewMode::Diff
                            | ChatViewMode::Workflows
                            | ChatViewMode::PullRequests
                            | ChatViewMode::Extensions
                            | ChatViewMode::Features => view
                                .state
                                .selected_session_id
                                .as_deref()
                                .and_then(|sid| view.state.messages_by_session.get(sid))
                                .map(Vec::as_slice)
                                .unwrap_or(&[]),
                        };
                        let md_chips = crate::markdown_panel_state::extract_markdown_tool_files(
                            group_messages,
                            message_indices,
                        );
                        let chip_target = view
                            .state
                            .active_session()
                            .filter(|s| !s.workspace_path.trim().is_empty())
                            .map(|s| (s.id.clone(), s.workspace_path.clone()));
                        let mut wrap = div().w_full().flex().flex_col().gap(px(6.0)).child(
                            view.render_tool_group_row(ix, message_indices, p, view_entity.clone()),
                        );
                        if !md_chips.is_empty()
                            && let Some((sid, ws)) = chip_target
                        {
                            let hover_bg = p.bg_hover;
                            let mut chip_row = div().w_full().flex().flex_wrap().gap(px(6.0));
                            for (chip_ix, chip) in md_chips.into_iter().enumerate() {
                                let open_entity = view_entity.clone();
                                let s = sid.clone();
                                let w = ws.clone();
                                let rel = chip.path;
                                let label = format!("{} · {}", chip.name, chip.action.label());
                                chip_row = chip_row.child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "md-tool-chip-{ix}-{chip_ix}"
                                        )))
                                        .px(px(8.0))
                                        .py(px(3.5))
                                        .rounded(px(6.0))
                                        .border_1()
                                        .border_color(p.border_hairline)
                                        .bg(p.bg_raised)
                                        .hover(move |st| st.bg(hover_bg))
                                        .cursor_pointer()
                                        .flex()
                                        .items_center()
                                        .gap(px(5.0))
                                        .text_size(px(11.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.text_secondary)
                                        .on_click(move |_event, _window, cx| {
                                            let s_c = s.clone();
                                            let w_c = w.clone();
                                            let r_c = rel.clone();
                                            open_entity.update(cx, |this, cx| {
                                                this.handle_open_markdown_panel(s_c, w_c, r_c, cx);
                                            });
                                        })
                                        .child(icon(IconName::Book, p.accent_primary, px(12.0)))
                                        .child(label),
                                );
                            }
                            wrap = wrap.child(chip_row);
                        }
                        centered_chat_row(12.0, wrap).into_any_element()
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
                            | ChatViewMode::Extensions
                            | ChatViewMode::Features => view
                                .state
                                .selected_session_id
                                .as_deref()
                                .and_then(|session_id| {
                                    view.state
                                        .messages_by_session
                                        .get(session_id)
                                        .and_then(|msgs| msgs.get(*message_index))
                                }),
                        };
                        let Some(msg) = msg else {
                            return div().into_any_element();
                        };
                        centered_chat_row(
                            18.0,
                            view.render_message_item(ix, msg, now_ms, p, view_entity.clone()),
                        )
                        .into_any_element()
                    }
                    ChatRow::SubagentGroup { entries } => centered_chat_row(
                        12.0,
                        view.render_inline_subagent_group(ix, entries, p, view_entity.clone()),
                    )
                    .into_any_element(),
                    ChatRow::SubagentsFallback { subagent_ids } => {
                        let Some(sess) = view.state.active_session() else {
                            return div().into_any_element();
                        };
                        let Some(card) = view.render_subagents_fallback_row(
                            sess,
                            subagent_ids,
                            p,
                            view_entity.clone(),
                        ) else {
                            return div().into_any_element();
                        };
                        centered_chat_row(12.0, card).into_any_element()
                    }
                    ChatRow::StreamingTurn => {
                        let Some(turn) = view.state.active_streaming_turn() else {
                            return div().into_any_element();
                        };
                        let persisted_msgs: &[ChatMessage] = view
                            .state
                            .selected_session_id
                            .as_deref()
                            .and_then(|sid| view.state.messages_by_session.get(sid))
                            .map(Vec::as_slice)
                            .unwrap_or(&[]);
                        centered_chat_row(
                            18.0,
                            view.render_streaming_turn(
                                turn,
                                persisted_msgs,
                                None,
                                now_ms,
                                p,
                                &view_entity,
                            ),
                        )
                        .into_any_element()
                    }
                }
            })
            .flex_1()
            .min_h(px(0.0))
            .size_full()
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

        if draft.is_none()
            && let Some(sess) = active_session
            && let Some(bf) = crate::feature_state::active_brainstorm_feature_for_session(
                &self.state.features.features,
                &sess.id,
            )
        {
            let fid = bf.feature.id.clone();
            let draft_fid = fid.clone();
            let ftitle = bf.feature.title.clone();
            let status_text = crate::feature_state::feature_status_label(bf.progress.status);
            let is_busy = self.state.features.action_pending
                || bf.progress.status == agent_desk_core::feature::FeatureStatus::Planning;
            col = col.child(
                div()
                    .px(px(14.0))
                    .py(px(7.0))
                    .border_b_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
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
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_primary)
                                    .truncate()
                                    .child(format!("Feature: {ftitle}")),
                            )
                            .child(
                                div()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(999.0))
                                    .bg(p.bg_card)
                                    .border_1()
                                    .border_color(p.border_hairline)
                                    .text_size(px(10.5))
                                    .text_color(p.text_secondary)
                                    .child(status_text),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .id("chat-brainstorm-back-btn")
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(6.0))
                                    .border_1()
                                    .border_color(p.border_hairline)
                                    .bg(p.bg_card)
                                    .text_size(px(11.5))
                                    .text_color(p.text_primary)
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.state.features.selected_feature_id = Some(fid.clone());
                                        this.state.chat_view_mode = ChatViewMode::Features;
                                        cx.notify();
                                    }))
                                    .child("Back to Feature"),
                            )
                            .child(
                                div()
                                    .id("chat-brainstorm-draft-spec-btn")
                                    .px(px(8.0))
                                    .py(px(3.0))
                                    .rounded(px(6.0))
                                    .bg(if is_busy { p.bg_card } else { p.btn_primary_bg })
                                    .text_size(px(11.5))
                                    .text_color(if is_busy {
                                        p.text_muted
                                    } else {
                                        p.btn_primary_ink
                                    })
                                    .when(!is_busy, |el| {
                                        el.cursor_pointer().on_click(cx.listener(
                                            move |this, _, _, cx| {
                                                let id = draft_fid.clone();
                                                this.run_feature_manager_action(
                                                    move |fm, now_ms| {
                                                        fm.draft_spec(&id, None, now_ms)
                                                            .map(|v| Some(v.feature.id))
                                                    },
                                                    |_, _, _| {},
                                                    cx,
                                                );
                                            },
                                        ))
                                    })
                                    .child("Draft Spec"),
                            ),
                    ),
            );
        }

        if let Some(banner) = self.render_status_banners(cx) {
            col = col.child(banner);
        }
        if !crate::voice_state::col3_renders_voice_strip(&self.state)
            && let Some(voice_strip) = self.render_voice_status_strip(false, cx)
        {
            col = col.child(voice_strip);
        }

        if draft.is_none()
            && is_chat_visible
            && self.chat_rows.is_empty()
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
            && is_chat_visible
            && let Some(sess) = active_session
            && let Some(wf_strip) = self.render_chat_workflow_strip(&sess.id, cx)
        {
            col = col.child(wf_strip);
        }

        let mut body_container = div()
            .id("chat-body-container")
            .relative()
            .flex_1()
            .min_h(px(0.0))
            .flex()
            .flex_col()
            .on_scroll_wheel(
                cx.listener(|this, event: &gpui::ScrollWheelEvent, _window, cx| {
                    if this.chat_selection.is_some() {
                        this.clear_chat_text_selection(cx);
                    }
                    let scrolling_up = match event.delta {
                        gpui::ScrollDelta::Pixels(p) => f32::from(p.y) > 0.0,
                        gpui::ScrollDelta::Lines(l) => l.y > 0.0,
                    };
                    if scrolling_up {
                        this.maybe_auto_load_more_messages(cx);
                    }
                }),
            )
            .child(body);

        let show_stream_overlays = vis.show_stream_overlays;
        if show_stream_overlays && !self.chat_rows.is_empty() {
            let max_scroll_y = f32::from(self.chat_list.max_offset_for_scrollbar().height);
            let scroll_y = -f32::from(self.chat_list.scroll_px_offset_for_scrollbar().y);
            if should_show_scroll_to_bottom(max_scroll_y, scroll_y, SCROLL_TO_BOTTOM_THRESHOLD_PX) {
                let hover_bg = p.bg_hover;
                body_container = body_container.child(crate::ui_kit::with_tooltip(
                    div()
                        .id("chat-scroll-to-bottom-btn")
                        .absolute()
                        .bottom(px(14.0))
                        .left(relative(0.5))
                        .ml(px(-17.0))
                        .w(px(34.0))
                        .h(px(34.0))
                        .rounded_full()
                        .border_1()
                        .border_color(p.border_strong)
                        .bg(p.bg_card)
                        .shadow_md()
                        .hover(move |style| style.bg(hover_bg))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.chat_list.scroll_to(ListOffset {
                                item_ix: this.chat_rows.len(),
                                offset_in_item: px(0.0),
                            });
                            cx.notify();
                        }))
                        .child(icon(IconName::ChevronDown, p.text_primary, px(16.0))),
                    "Scroll to bottom",
                    p,
                ));
            }
        }

        if draft.is_none()
            && is_chat_visible
            && let Some(sess) = active_session
            && let Some(messages) = self.state.messages_by_session.get(&sess.id)
        {
            let toc_entries = build_chat_toc_entries(&self.chat_rows, messages);
            if should_show_chat_toc(available_width, toc_entries.len()) {
                body_container =
                    body_container.child(self.render_chat_toc_rail(toc_entries, p, cx));
            }
        }

        col = col.child(body_container);

        if let Some(perms_panel) = self.render_pending_permissions(now_ms, cx) {
            col = col.child(perms_panel);
        }

        if draft.is_none()
            && is_chat_visible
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

        let chat_col = if matches!(self.state.chat_view_mode, ChatViewMode::Subagent { .. }) {
            col.child(self.render_subagent_readonly_footer(p, cx))
        } else if !vis.show_composer {
            col
        } else {
            if let Some(queue_strip) = self.render_composer_queue_strip(cx) {
                col = col.child(queue_strip);
            }
            if let Some(popup) = self.render_prompt_mention_popup(cx) {
                col = col.child(popup);
            }
            if draft.is_none()
                && self.state.composer_eligibility() == ComposerEligibility::DisabledWorkflowLocked
                && let Some(sess) = active_session
                && let Some(lock_notice) = self.render_workflow_locked_notice(&sess.id, cx)
            {
                col = col.child(lock_notice);
            }

            let composer_pane_width = diff_split_widths
                .map(|(left_w, _)| left_w)
                .unwrap_or(available_width);
            if let Some(sess) = active_session {
                let composer_draft_empty = self.composer.read(cx).content().trim().is_empty()
                    && self.state.workflows.attach.is_none()
                    && self.state.active_pending_quote().is_none()
                    && crate::view::composer_attachment_items_for_state(&self.state).is_empty();
                let session_msgs = self
                    .state
                    .messages_by_session
                    .get(&sess.id)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                if let Some((msg_key, suggestion_result)) =
                    self.state
                        .active_reply_suggestions(sess, session_msgs, composer_draft_empty)
                {
                    col = col.child(self.render_reply_suggestion_bar(
                        &sess.id,
                        msg_key,
                        &suggestion_result,
                        p,
                        cx,
                    ));
                }
            }
            if let Some(d) = self.state.new_session_draft.as_ref()
                && d.branch_source.is_none()
                && d.parent_session_id.is_none()
                && !d.submitting
            {
                let isolate = d.isolate_worktree;
                let nudge_msg = if isolate {
                    None
                } else {
                    self.state.worktree_nudge_for_draft().message()
                };
                let (bg, border, fg) = if isolate {
                    (
                        p.status_positive_surface,
                        p.status_positive,
                        p.status_positive_ink,
                    )
                } else {
                    (p.bg_raised, p.border_hairline, p.text_secondary)
                };
                let mut bar = div()
                    .w_full()
                    .px(px(16.0))
                    .pb(px(6.0))
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .id("draft-isolate-worktree-toggle")
                            .flex_shrink_0()
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(6.0))
                            .border_1()
                            .border_color(border)
                            .bg(bg)
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                if let Some(draft) = this.state.new_session_draft.as_mut() {
                                    draft.isolate_worktree = !draft.isolate_worktree;
                                }
                                cx.notify();
                            }))
                            .child(icon(IconName::GitBranch, fg, px(12.0)))
                            .child(
                                div()
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(fg)
                                    .child(if isolate {
                                        "Tách worktree: Bật"
                                    } else {
                                        "Tách worktree"
                                    }),
                            ),
                    );
                if isolate {
                    bar = bar.child(
                        div()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(11.0))
                            .text_color(p.text_muted)
                            .child("Tạo branch mới ad/session-… trong .worktrees/"),
                    );
                } else if let Some(msg) = nudge_msg {
                    bar = bar
                        .child(
                            div()
                                .min_w(px(0.0))
                                .truncate()
                                .text_size(px(11.0))
                                .text_color(p.accent_amber_ink)
                                .child(msg),
                        )
                        .child(
                            div()
                                .id("draft-isolate-worktree-nudge-enable")
                                .flex_shrink_0()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(4.0))
                                .border_1()
                                .border_color(p.accent_amber)
                                .bg(p.accent_amber_surface)
                                .cursor_pointer()
                                .text_size(px(11.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.accent_amber_ink)
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    if let Some(draft) = this.state.new_session_draft.as_mut() {
                                        draft.isolate_worktree = true;
                                    }
                                    cx.notify();
                                }))
                                .child("Bật"),
                        );
                }
                col = col.child(bar);
            }
            col = col.child(self.render_composer_bar(composer_pane_width, window, cx));
            col.on_drop(cx.listener(|this, paths: &ExternalPaths, _window, cx| {
                this.handle_external_file_drop(paths.paths(), cx);
            }))
        };

        if let Some((_left_w, right_w)) = diff_split_widths
            && let Some(sess) = active_session
        {
            let sid = sess.id.as_str();
            let resizer = crate::ui_kit::column_resize_handle(
                "chat-diff-split-resizer",
                self.diff_split_drag.is_some(),
                p,
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                    if event.click_count >= 2 {
                        this.state.shell_layout.diff_split_pct = DIFF_SPLIT_DEFAULT_PCT;
                        this.diff_split_drag = None;
                        this.persist_shell_layout();
                        cx.notify();
                    } else {
                        this.diff_split_drag = Some(DiffSplitDrag {
                            start_x: f32::from(event.position.x),
                            start_pct: this.state.shell_layout.diff_split_pct,
                            container_width: available_width,
                        });
                        cx.notify();
                    }
                }),
            );
            let mut right_pane = div()
                .w(px(right_w))
                .flex_shrink_0()
                .h_full()
                .min_h(px(0.0))
                .border_l_1()
                .border_color(p.border_hairline)
                .bg(p.bg_session_detail)
                .text_color(p.text_primary)
                .flex()
                .flex_col()
                .child(self.render_right_pane_tab_bar(sid, p, cx));
            if is_markdown_panel_open {
                right_pane = right_pane.child(self.render_markdown_panel(p, cx));
            } else {
                right_pane = right_pane
                    .child(self.render_diff_split_header(sid, p, cx))
                    .child(self.render_diff_body(p, cx));
            }

            let right_pane_el = if self.diff_split_drag.is_none() {
                crate::motion::with_panel_enter(right_pane, "anim-diff-split-pane")
                    .into_any_element()
            } else {
                right_pane.into_any_element()
            };

            div()
                .flex_1()
                .min_w(px(0.0))
                .h_full()
                .flex()
                .flex_row()
                .bg(p.bg_session_detail)
                .text_color(p.text_primary)
                .child(chat_col)
                .child(resizer)
                .child(right_pane_el)
        } else {
            chat_col
        }
    }

    /// Single-row `Diff | Files` tab header rendered at the top of the right split pane.
    fn render_right_pane_tab_bar(
        &self,
        session_id: &str,
        p: &'static ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let active_tab = self.right_pane_tab;
        let diff_active = active_tab == crate::shell_layout::RightPaneTab::Diff;
        let files_active = active_tab == crate::shell_layout::RightPaneTab::Files;
        let file_count = self
            .state
            .diff_by_session
            .get(session_id)
            .and_then(|d| d.summary.as_ref())
            .map(|s| s.files.len())
            .unwrap_or(0);
        let has_files_dirty_or_comments = self
            .markdown_panel
            .has_dirty_or_comments_for_session(session_id);
        let hover_bg = p.bg_raised;

        let tab_btn = |id: &'static str, active: bool| {
            div()
                .id(id)
                .h_full()
                .px(px(10.0))
                .flex()
                .items_center()
                .gap(px(5.0))
                .cursor_pointer()
                .border_b_2()
                .border_color(if active {
                    p.accent_primary
                } else {
                    gpui::transparent_black().into()
                })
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
                .hover(move |s| s.bg(hover_bg).text_color(p.text_primary))
        };

        let diff_tab = tab_btn("right-pane-tab-diff", diff_active)
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.select_right_pane_tab(crate::shell_layout::RightPaneTab::Diff, cx);
            }))
            .child(icon(
                IconName::FileDiff,
                if diff_active {
                    p.accent_primary
                } else {
                    p.text_muted
                },
                px(12.5),
            ))
            .child("Diff")
            .when(file_count > 0, |el| {
                el.child(
                    div()
                        .px(px(5.0))
                        .py(px(0.5))
                        .rounded_full()
                        .bg(p.bg_raised)
                        .font_family("Menlo")
                        .text_size(px(10.0))
                        .text_color(p.text_secondary)
                        .child(file_count.to_string()),
                )
            });

        let files_tab = tab_btn("right-pane-tab-files", files_active)
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.select_right_pane_tab(crate::shell_layout::RightPaneTab::Files, cx);
            }))
            .child(icon(
                IconName::Book,
                if files_active {
                    p.accent_primary
                } else {
                    p.text_muted
                },
                px(12.5),
            ))
            .child("Files")
            .when(has_files_dirty_or_comments, |el| {
                el.child(
                    div()
                        .w(px(6.0))
                        .h(px(6.0))
                        .rounded_full()
                        .bg(p.accent_amber_ink),
                )
            });

        div()
            .id("right-pane-tab-bar")
            .h(px(crate::bottom_bar::RIGHT_PANE_TAB_BAR_HEIGHT))
            .w_full()
            .flex_shrink_0()
            .bg(p.bg_card)
            .border_b_1()
            .border_color(p.border_hairline)
            .flex()
            .items_center()
            .justify_between()
            .pr(px(4.0))
            .child(
                div()
                    .h_full()
                    .flex()
                    .items_center()
                    .child(diff_tab)
                    .child(files_tab),
            )
            .child(
                crate::ui_kit::with_tooltip(
                    crate::ui_kit::icon_button(
                        "right-pane-close-btn",
                        IconName::X,
                        px(24.0),
                        px(13.0),
                        false,
                        p,
                    ),
                    "Close pane",
                    p,
                )
                .on_click(cx.listener(|this, _event, _window, cx| {
                    this.toggle_right_pane(cx);
                })),
            )
    }

    fn render_diff_split_header(
        &self,
        session_id: &str,
        p: &'static ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let file_count = self
            .state
            .diff_by_session
            .get(session_id)
            .and_then(|d| d.summary.as_ref())
            .map(|s| s.files.len())
            .unwrap_or(0);
        let refresh_sid = session_id.to_string();
        div()
            .h(px(44.0))
            .flex_shrink_0()
            .px(px(12.0))
            .border_b_1()
            .border_color(p.border_hairline)
            .bg(p.bg_session_detail)
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(7.0))
                    .min_w(px(0.0))
                    .child(icon(IconName::FileDiff, p.accent_primary, px(14.0)))
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child("Git Diff"),
                    )
                    .when(file_count > 0, |el| {
                        el.child(
                            div()
                                .px(px(6.0))
                                .py(px(1.0))
                                .rounded_full()
                                .bg(p.bg_raised)
                                .border_1()
                                .border_color(p.border_hairline)
                                .font_family("Menlo")
                                .text_size(px(10.5))
                                .text_color(p.text_secondary)
                                .child(file_count.to_string()),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .flex_shrink_0()
                    .child(
                        crate::ui_kit::with_tooltip(
                            crate::ui_kit::icon_button(
                                "diff-split-refresh-btn",
                                IconName::RefreshCw,
                                px(26.0),
                                px(13.5),
                                false,
                                p,
                            ),
                            "Refresh diff",
                            p,
                        )
                        .on_click(cx.listener(
                            move |this, _event, _window, cx| {
                                this.request_diff_summary_load(refresh_sid.clone(), true, cx);
                            },
                        )),
                    ),
            )
    }

    fn render_branch_divider_row(&self, p: &'static ThemeTokens, view_entity: Entity<Self>) -> Div {
        let origin = self
            .state
            .active_session()
            .and_then(|s| s.branch_origin.as_ref());
        let resolved_title = origin
            .map(|o| {
                let t = o.source_session_title.trim();
                if t.is_empty() {
                    "Original session".to_string()
                } else {
                    t.to_string()
                }
            })
            .unwrap_or_else(|| "Original session".to_string());
        let source_sid = origin
            .map(|o| o.source_session_id.trim().to_string())
            .unwrap_or_default();
        let source_exists = !source_sid.is_empty()
            && self
                .state
                .snapshot
                .sessions
                .iter()
                .any(|sess| sess.id == source_sid);

        let mut pill = div()
            .max_w(px(460.0))
            .px(px(10.0))
            .py(px(3.0))
            .rounded_full()
            .border_1()
            .border_color(tinted(p.diff_renamed_ink, 0.35))
            .bg(tinted(p.diff_renamed_ink, 0.10))
            .flex()
            .items_center()
            .gap(px(5.0))
            .text_size(px(11.0))
            .text_color(p.diff_renamed_ink)
            .child(icon(IconName::GitBranch, p.diff_renamed_ink, px(12.0)).flex_shrink_0())
            .child("Branched from");

        if source_exists {
            let hover_bg = tinted(p.diff_renamed_ink, 0.20);
            pill = pill.child(
                div()
                    .id("chat-branch-divider-source-btn")
                    .min_w(px(0.0))
                    .truncate()
                    .px(px(4.0))
                    .rounded(px(4.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .hover(move |s| s.bg(hover_bg))
                    .cursor_pointer()
                    .on_click(move |_event, _window, cx| {
                        let target_sid = source_sid.clone();
                        view_entity.update(cx, |this, cx| {
                            this.update_selection_and_notify(cx, move |state| {
                                state.select_session_from_spotlight(&target_sid);
                            });
                        });
                    })
                    .child(resolved_title),
            );
        } else {
            pill = pill.child(
                div()
                    .min_w(px(0.0))
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .child(resolved_title),
            );
        }

        div()
            .w_full()
            .flex()
            .items_center()
            .gap(px(10.0))
            .child(div().flex_1().h(px(1.0)).bg(p.border_hairline))
            .child(pill)
            .child(div().flex_1().h(px(1.0)).bg(p.border_hairline))
    }

    fn render_tool_group_row(
        &self,
        row_ix: usize,
        message_indices: &[usize],
        p: &'static ThemeTokens,
        view_entity: Entity<Self>,
    ) -> Stateful<Div> {
        let messages = match &self.state.chat_view_mode {
            ChatViewMode::Subagent { subagent_id, .. } => self
                .state
                .subagent_messages
                .get(subagent_id)
                .map(Vec::as_slice)
                .unwrap_or(&[]),
            ChatViewMode::Chat
            | ChatViewMode::Diff
            | ChatViewMode::Workflows
            | ChatViewMode::PullRequests
            | ChatViewMode::Extensions
            | ChatViewMode::Features => self
                .state
                .selected_session_id
                .as_deref()
                .and_then(|sid| self.state.messages_by_session.get(sid))
                .map(Vec::as_slice)
                .unwrap_or(&[]),
        };
        let first_msg = message_indices.first().and_then(|&i| messages.get(i));
        let group_key = first_msg
            .map(|m| {
                if !m.id.trim().is_empty() {
                    m.id.clone()
                } else {
                    format!("step-{}", m.step_index)
                }
            })
            .unwrap_or_else(|| format!("row-{row_ix}"));
        let expanded = self.state.is_tool_group_expanded(&group_key);
        let step_count = message_indices.len();
        let badges = tool_group_summary_badges(messages, message_indices);
        let hover_bg = p.bg_hover;

        let mut badges_row = div().flex().items_center().gap(px(4.0)).flex_shrink_0();
        for (name, count) in badges {
            let label = if count > 1 {
                format!("{name} ×{count}")
            } else {
                name
            };
            badges_row = badges_row.child(
                div()
                    .px(px(6.0))
                    .py(px(1.5))
                    .rounded(px(4.0))
                    .bg(p.bg_raised)
                    .border_1()
                    .border_color(p.border_hairline)
                    .font_family("Menlo")
                    .text_size(px(10.5))
                    .text_color(p.text_muted)
                    .child(label),
            );
        }

        let toggle_key = group_key.clone();
        let toggle_entity = view_entity.clone();
        let header = div()
            .id(SharedString::from(format!(
                "tool-group-toggle-{row_ix}-{group_key}"
            )))
            .w_full()
            .px(px(10.0))
            .py(px(7.0))
            .rounded(px(7.0))
            .hover(move |s| s.bg(hover_bg))
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .on_click(move |_event, _window, cx| {
                let key = toggle_key.clone();
                toggle_entity.update(cx, |this, cx| {
                    this.handle_toggle_tool_group(row_ix, &key, cx);
                });
            })
            .child(
                div()
                    .flex_1()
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
                    .child(icon(IconName::Terminal, p.link_ink, px(13.0)))
                    .child(
                        div()
                            .truncate()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_secondary)
                            .child(format!(
                                "Ran {step_count} tool {}",
                                if step_count == 1 { "step" } else { "steps" }
                            )),
                    ),
            )
            .child(badges_row);

        let mut card = div()
            .id(SharedString::from(format!(
                "tool-group-{row_ix}-{group_key}"
            )))
            .w_full()
            .rounded(px(8.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .child(header);

        if expanded {
            let mut list_box = div()
                .w_full()
                .border_t_1()
                .border_color(p.border_hairline)
                .px(px(10.0))
                .py(px(6.0))
                .flex()
                .flex_col()
                .gap(px(4.0));
            for (step_pos, &msg_idx) in message_indices.iter().enumerate() {
                let Some(msg) = messages.get(msg_idx) else {
                    continue;
                };
                let full_label =
                    format_tool_step_label(&msg.tool_name, &msg.tool_args, &msg.content);
                let short_label = truncate_with_ellipsis(&full_label, 96);
                let output = expandable_tool_output(msg, &full_label);
                let step_key = if !msg.id.trim().is_empty() {
                    msg.id.clone()
                } else {
                    format!("{group_key}-step-{step_pos}")
                };
                let step_expanded = output.is_some() && self.state.is_tool_expanded(&step_key);
                let step_quote = quote_from_tool_output(msg, &msg.session_id);

                let mut step_right = div().flex().items_center().gap(px(5.0)).flex_shrink_0();
                if let Some(quote) = step_quote {
                    let quote_entity = view_entity.clone();
                    step_right = step_right.child(
                        themed_action_chip(
                            SharedString::from(format!("tg-quote-{row_ix}-{step_pos}")),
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
                if output.is_some() {
                    step_right = step_right.child(icon(
                        if step_expanded {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        },
                        p.text_muted,
                        px(12.0),
                    ));
                }

                let mut step_row = div()
                    .id(SharedString::from(format!(
                        "tg-step-{row_ix}-{step_pos}-{step_key}"
                    )))
                    .w_full()
                    .px(px(7.0))
                    .py(px(4.5))
                    .rounded(px(5.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .truncate()
                            .font_family("Menlo")
                            .text_size(px(11.0))
                            .text_color(p.text_secondary)
                            .child(short_label),
                    )
                    .child(step_right);

                if output.is_some() {
                    let step_entity = view_entity.clone();
                    let key_cb = step_key.clone();
                    step_row = step_row
                        .hover(move |s| s.bg(hover_bg))
                        .cursor_pointer()
                        .on_click(move |_event, _window, cx| {
                            let k = key_cb.clone();
                            step_entity.update(cx, |this, cx| {
                                this.handle_toggle_tool(row_ix, &k, cx);
                            });
                        });
                }

                let mut step_wrap = div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(step_row);
                if step_expanded && let Some(out_text) = output {
                    step_wrap = step_wrap.child(
                        div()
                            .id(SharedString::from(format!(
                                "tg-out-{row_ix}-{step_pos}-{step_key}"
                            )))
                            .w_full()
                            .max_h(px(260.0))
                            .overflow_x_scroll()
                            .overflow_y_scroll()
                            .p(px(8.0))
                            .rounded(px(5.0))
                            .border_1()
                            .border_color(p.border_hairline)
                            .bg(p.bg_deep)
                            .font_family("Menlo")
                            .text_size(px(11.0))
                            .line_height(px(16.0))
                            .text_color(p.text_primary)
                            .child(out_text),
                    );
                }
                list_box = list_box.child(step_wrap);
            }
            card = card.child(list_box);
        }

        card
    }

    fn render_chat_toc_rail(
        &self,
        entries: Vec<TocEntry>,
        p: &'static ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let hovered = self.toc_hovered_index;
        let last_idx = entries.len().saturating_sub(1);
        let mut ticks = div()
            .flex()
            .flex_col()
            .items_end()
            .gap(px(5.0))
            .py(px(8.0))
            .px(px(6.0));

        let mut hovered_preview: Option<String> = None;
        for (idx, entry) in entries.iter().enumerate() {
            let is_hovered = hovered == Some(idx);
            let is_latest = idx == last_idx && hovered.is_none();
            if is_hovered {
                hovered_preview = Some(entry.preview.clone());
            }
            let tick_w = if is_hovered {
                px(18.0)
            } else if is_latest {
                px(14.0)
            } else {
                px(10.0)
            };
            let tick_color = if is_hovered {
                p.accent_primary
            } else if is_latest {
                p.text_secondary
            } else {
                tinted(p.text_muted, 0.55)
            };
            let row_ix = entry.row_ix;
            ticks = ticks.child(
                div()
                    .id(SharedString::from(format!("chat-toc-tick-{idx}")))
                    .w(px(22.0))
                    .h(px(10.0))
                    .flex()
                    .items_center()
                    .justify_end()
                    .cursor_pointer()
                    .on_hover(cx.listener(move |this, is_over: &bool, _window, cx| {
                        if *is_over {
                            if this.toc_hovered_index != Some(idx) {
                                this.toc_hovered_index = Some(idx);
                                cx.notify();
                            }
                        } else if this.toc_hovered_index == Some(idx) {
                            this.toc_hovered_index = None;
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.chat_list.scroll_to_reveal_item(row_ix);
                        cx.notify();
                    }))
                    .child(div().w(tick_w).h(px(2.5)).rounded_full().bg(tick_color)),
            );
        }

        let mut rail = div()
            .absolute()
            .right(px(4.0))
            .top(px(0.0))
            .bottom(px(0.0))
            .flex()
            .items_center()
            .justify_end()
            .gap(px(6.0));

        if let Some(preview) = hovered_preview {
            rail = rail.child(
                div()
                    .max_w(px(260.0))
                    .px(px(9.0))
                    .py(px(5.0))
                    .rounded(px(7.0))
                    .border_1()
                    .border_color(p.menu_border)
                    .bg(p.menu_bg)
                    .text_size(px(11.5))
                    .text_color(p.text_primary)
                    .truncate()
                    .child(preview),
            );
        }

        rail.child(ticks)
    }

    fn render_subagent_readonly_footer(
        &self,
        p: &'static ThemeTokens,
        cx: &mut Context<Self>,
    ) -> Div {
        let hover_bg = p.bg_hover;
        let show_mic = crate::voice_state::should_show_subagent_mic(
            self.state.voice.settings.enabled,
            self.state.voice.stt_supported,
            self.state.pending_permissions_for_active().len(),
            self.state.voice.speaking,
            self.state.voice.listening,
        );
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
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .flex_shrink_0()
                    .when(show_mic, |el| {
                        el.child(self.render_voice_mic_button(
                            "subagent-voice-mic-btn",
                            crate::voice_state::VoiceSttOrigin::Subagent,
                            None,
                            28.0,
                            p,
                            cx,
                        ))
                    })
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
                    ),
            )
    }

    fn render_inline_subagent_group(
        &self,
        row_ix: usize,
        entries: &[InlineSubagentEntry],
        p: &'static ThemeTokens,
        view_entity: Entity<Self>,
    ) -> Div {
        let sess = self.state.active_session();
        let parent_id = sess.map(|s| s.id.as_str()).unwrap_or_default();
        let live_subagents = sess.map(|s| s.subagents.as_slice()).unwrap_or(&[]);
        let open_split_ids = self.active_split_subagent_ids();
        self.render_inline_subagent_group_for_session(
            &format!("inline-{row_ix}"),
            parent_id,
            live_subagents,
            entries,
            &open_split_ids,
            p,
            view_entity,
        )
    }

    fn render_subagents_fallback_row(
        &self,
        sess: &Session,
        subagent_ids: &[String],
        p: &'static ThemeTokens,
        view_entity: Entity<Self>,
    ) -> Option<Div> {
        let open_split_ids = self.active_split_subagent_ids();
        self.render_subagents_fallback_for_session(
            "fallback",
            sess,
            subagent_ids,
            &open_split_ids,
            p,
            view_entity,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_inline_subagent_group_for_session(
        &self,
        id_prefix: &str,
        parent_id: &str,
        live_subagents: &[SubagentInfo],
        entries: &[InlineSubagentEntry],
        open_split_ids: &HashSet<String>,
        p: &'static ThemeTokens,
        view_entity: Entity<Self>,
    ) -> Div {
        if entries.is_empty() {
            return div();
        }
        let resolved: Vec<SubagentInfo> = entries
            .iter()
            .map(|entry| resolve_inline_subagent_info(entry, parent_id, live_subagents))
            .collect();

        if resolved.len() == 1 {
            let sub = &resolved[0];
            let is_open_in_split = open_split_ids.contains(&normalize_subagent_id(&sub.id));
            return div()
                .w_full()
                .p(px(4.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(p.border_hairline)
                .bg(p.bg_card)
                .child(self.render_subagent_row(
                    id_prefix,
                    parent_id,
                    sub,
                    is_open_in_split,
                    p,
                    view_entity,
                ));
        }

        let active_count = resolved
            .iter()
            .filter(|sub| is_subagent_active(sub))
            .count();
        let has_waiting_perm = resolved.iter().any(|sub| {
            is_subagent_active(sub)
                && (sub.has_pending_permission || sub.status == SessionStatus::WaitingPermission)
        });
        let mut header = div()
            .w_full()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .px(px(4.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(icon(IconName::GitBranch, p.text_muted, px(13.0)))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_secondary)
                            .child(format!("{} subagents", resolved.len())),
                    ),
            );
        if active_count > 0 {
            let (dot_ink, dot_bg, dot_border) =
                status_pill_colors(if has_waiting_perm { 0xf59e0b } else { 0x22c55e }, p);
            header = header.child(
                div()
                    .px(px(7.0))
                    .py(px(1.0))
                    .rounded(px(999.0))
                    .border_1()
                    .border_color(dot_border)
                    .bg(dot_bg)
                    .text_size(px(10.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(dot_ink)
                    .child(format!("{active_count} running")),
            );
        }

        let mut rows = div().w_full().flex().flex_col().gap(px(4.0));
        for sub in &resolved {
            let is_open_in_split = open_split_ids.contains(&normalize_subagent_id(&sub.id));
            rows = rows.child(self.render_subagent_row(
                id_prefix,
                parent_id,
                sub,
                is_open_in_split,
                p,
                view_entity.clone(),
            ));
        }

        div()
            .w_full()
            .p(px(8.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(header)
            .child(rows)
    }

    pub(crate) fn render_subagents_fallback_for_session(
        &self,
        id_prefix: &str,
        sess: &Session,
        subagent_ids: &[String],
        open_split_ids: &HashSet<String>,
        p: &'static ThemeTokens,
        view_entity: Entity<Self>,
    ) -> Option<Div> {
        let mut seen = HashSet::new();
        let mut items: Vec<&SubagentInfo> = Vec::new();
        for id in subagent_ids {
            let norm = normalize_subagent_id(id);
            if norm.is_empty() || !seen.insert(norm.clone()) {
                continue;
            }
            if let Some(sub) = sess
                .subagents
                .iter()
                .find(|sub| normalize_subagent_id(&sub.id) == norm)
            {
                items.push(sub);
            }
        }
        if items.is_empty() {
            return None;
        }

        let active: Vec<&SubagentInfo> = items
            .iter()
            .copied()
            .filter(|sub| is_subagent_active(sub))
            .collect();
        let finished: Vec<&SubagentInfo> = items
            .iter()
            .copied()
            .filter(|sub| !is_subagent_active(sub))
            .collect();

        if active.is_empty() {
            let expanded = self.expanded_idle_subagents_sessions.contains(&sess.id);
            let toggle_sid = sess.id.clone();
            let toggle_entity = view_entity.clone();
            let hover_bg = p.bg_hover;
            let mut card = div()
                .w_full()
                .px(px(10.0))
                .py(px(8.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(p.border_hairline)
                .bg(p.bg_card)
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .id(SharedString::from(format!(
                            "{id_prefix}-subagents-idle-toggle-{}",
                            sess.id
                        )))
                        .w_full()
                        .px(px(8.0))
                        .py(px(5.0))
                        .rounded(px(7.0))
                        .border_1()
                        .border_color(p.border_hairline)
                        .bg(p.bg_raised)
                        .hover(move |style| style.bg(hover_bg))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                            cx.stop_propagation();
                        })
                        .on_click(move |_event, _window, cx| {
                            let sid = toggle_sid.clone();
                            toggle_entity.update(cx, |this, cx| {
                                this.toggle_idle_subagents_card(&sid, cx);
                            });
                        })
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
                    .id(SharedString::from(format!(
                        "{id_prefix}-subagents-idle-rows-scroll"
                    )))
                    .w_full()
                    .max_h(px(200.0))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .flex()
                    .flex_col()
                    .gap(px(4.0));
                for sub in finished {
                    let is_open_in_split = open_split_ids.contains(&normalize_subagent_id(&sub.id));
                    rows = rows.child(self.render_subagent_row(
                        id_prefix,
                        &sess.id,
                        sub,
                        is_open_in_split,
                        p,
                        view_entity.clone(),
                    ));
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
            .id(SharedString::from(format!(
                "{id_prefix}-subagents-active-rows-scroll"
            )))
            .w_full()
            .max_h(px(200.0))
            .overflow_y_scroll()
            .overflow_x_hidden()
            .flex()
            .flex_col()
            .gap(px(4.0));
        for sub in &active {
            let is_open_in_split = open_split_ids.contains(&normalize_subagent_id(&sub.id));
            active_rows = active_rows.child(self.render_subagent_row(
                id_prefix,
                &sess.id,
                sub,
                is_open_in_split,
                p,
                view_entity.clone(),
            ));
        }

        let mut card = div()
            .w_full()
            .px(px(10.0))
            .py(px(8.0))
            .rounded(px(8.0))
            .border_1()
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
            let toggle_entity = view_entity.clone();
            let hover_bg = p.bg_hover;
            card = card.child(
                div()
                    .id(SharedString::from(format!(
                        "{id_prefix}-subagents-finished-toggle-{}",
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
                    .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(move |_event, _window, cx| {
                        let sid = toggle_sid.clone();
                        toggle_entity.update(cx, |this, cx| {
                            this.toggle_finished_subagents_fold(&sid, cx);
                        });
                    })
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
                    .id(SharedString::from(format!(
                        "{id_prefix}-subagents-finished-rows-scroll"
                    )))
                    .w_full()
                    .max_h(px(160.0))
                    .overflow_y_scroll()
                    .overflow_x_hidden()
                    .flex()
                    .flex_col()
                    .gap(px(4.0));
                for sub in finished {
                    let is_open_in_split = open_split_ids.contains(&normalize_subagent_id(&sub.id));
                    fin_rows = fin_rows.child(self.render_subagent_row(
                        id_prefix,
                        &sess.id,
                        sub,
                        is_open_in_split,
                        p,
                        view_entity.clone(),
                    ));
                }
                card = card.child(fin_rows);
            }
        }

        Some(card)
    }

    pub(crate) fn render_subagent_row(
        &self,
        id_prefix: &str,
        parent_id: &str,
        sub: &SubagentInfo,
        is_open_in_split: bool,
        p: &'static ThemeTokens,
        view_entity: Entity<Self>,
    ) -> Stateful<Div> {
        let active = is_subagent_active(sub);
        let is_stopping = self.state.subagent_stopping_ids.contains(&sub.id);
        let indicator = crate::ui_kit::resolve_subagent_status_indicator(sub, false);
        let (status_ink, status_border) = match indicator {
            crate::ui_kit::SessionStatusIndicator::Spinner(
                crate::ui_kit::StatusSpinnerTone::Warn,
            ) => (p.accent_amber_ink, p.accent_amber_border),
            crate::ui_kit::SessionStatusIndicator::Spinner(
                crate::ui_kit::StatusSpinnerTone::Subagent,
            ) => (p.accent_primary, tinted(p.accent_primary, 0.42)),
            crate::ui_kit::SessionStatusIndicator::Spinner(
                crate::ui_kit::StatusSpinnerTone::Running,
            ) => (p.status_positive_ink, p.status_positive_border),
            crate::ui_kit::SessionStatusIndicator::ErrorBadge => {
                (p.status_negative_ink, p.status_negative_border)
            }
            crate::ui_kit::SessionStatusIndicator::Hidden => (p.text_muted, p.border_hairline),
        };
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
        if sub.nesting_depth > 1 {
            title_line = title_line.child(
                div()
                    .flex_shrink_0()
                    .px(px(4.5))
                    .py(px(1.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_card)
                    .text_size(px(9.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_muted)
                    .child(format!("L{}", sub.nesting_depth)),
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
        let view_click_entity = view_entity.clone();
        let mut right = div().flex().items_center().gap(px(6.0)).flex_shrink_0();
        if let Some(el) = crate::ui_kit::session_status_indicator(
            gpui::ElementId::Name(format!("{id_prefix}-sub-row-spin-{}", sub.id).into()),
            indicator,
            px(13.0),
            true,
            p,
        ) {
            right = right.child(el);
        }
        right = right.child(
            div()
                .id(SharedString::from(format!(
                    "{id_prefix}-subagent-view-{}",
                    sub.id
                )))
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
                .on_click(move |_event, window, cx| {
                    cx.stop_propagation();
                    let pid = view_pid.clone();
                    let sid = view_sid.clone();
                    view_click_entity.update(cx, |this, cx| {
                        this.handle_open_subagent_in_split(pid, sid, window, cx);
                    });
                })
                .child(icon(IconName::Eye, p.text_muted, px(11.0)))
                .child("View"),
        );

        if active {
            let stop_pid = parent_id.to_string();
            let stop_sid = sub.id.clone();
            let stop_entity = view_entity.clone();
            let mut stop_btn = div()
                .id(SharedString::from(format!(
                    "{id_prefix}-subagent-stop-{}",
                    sub.id
                )))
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
                    .on_click(move |_event, _window, cx| {
                        cx.stop_propagation();
                        let pid = stop_pid.clone();
                        let sid = stop_sid.clone();
                        stop_entity.update(cx, |this, cx| {
                            this.handle_stop_subagent(pid, sid, cx);
                        });
                    })
                    .child(icon(IconName::Square, p.status_negative_ink, px(9.0)))
                    .child("Stop");
            }
            right = right.child(stop_btn);
        }

        let row_entity = view_entity;
        div()
            .id(SharedString::from(format!(
                "{id_prefix}-subagent-row-{}",
                sub.id
            )))
            .w_full()
            .px(px(10.0))
            .py(px(6.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(if is_open_in_split {
                p.accent_primary
            } else if active {
                status_border
            } else {
                p.border_hairline
            })
            .bg(if is_open_in_split {
                tinted(p.accent_primary, 0.10)
            } else {
                p.bg_raised
            })
            .hover(move |style| style.bg(hover_bg))
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.0))
            .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                cx.stop_propagation();
            })
            .on_click(move |_event, window, cx| {
                let pid = open_pid.clone();
                let sid = open_sid.clone();
                row_entity.update(cx, |this, cx| {
                    this.handle_open_subagent_in_split(pid, sid, window, cx);
                });
            })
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
            if draft.branch_source.is_some() {
                header_left = header_left.child(
                    div()
                        .truncate()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_primary)
                        .child("Branch new conversation"),
                );
            } else if draft.parent_session_id.is_some() {
                let parent_title = draft
                    .parent_session_title
                    .as_deref()
                    .filter(|t| !t.trim().is_empty())
                    .unwrap_or("Parent session")
                    .to_string();
                let hover_bg = p.bg_hover;
                let can_back = !draft.submitting;
                let parent_link = div()
                    .id("draft-sub-parent-breadcrumb")
                    .max_w(px(320.0))
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .text_size(px(13.0))
                    .text_color(p.text_secondary)
                    .when(can_back, |el| {
                        el.hover(move |s| s.bg(hover_bg))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.handle_cancel_new_session_draft(cx);
                            }))
                    })
                    .child(icon(IconName::GitBranch, p.accent_primary, px(13.0)).flex_shrink_0())
                    .child(div().min_w(px(0.0)).truncate().child(parent_title));
                header_left = header_left.child(
                    div()
                        .min_w(px(0.0))
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(parent_link)
                        .child(
                            div()
                                .text_size(px(13.0))
                                .text_color(p.text_muted)
                                .flex_shrink_0()
                                .child("/"),
                        )
                        .child(
                            div()
                                .text_size(px(14.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text_primary)
                                .flex_shrink_0()
                                .child("New sub"),
                        ),
                );
            } else {
                header_left = header_left.child(
                    div()
                        .truncate()
                        .text_size(px(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_primary)
                        .child("New session"),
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
                .map(|s| crate::inbox_state::format_single_line_activity(&s.activity))
                .filter(|a| !a.is_empty());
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
                    .gap(px(4.0))
                    .when(sess.pinned_at_ms.is_some(), |el| {
                        el.child(icon(IconName::Pin, p.accent_amber_ink, px(13.0)).flex_shrink_0())
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(140.0))
                            .max_w(px(420.0))
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(6.0))
                            .bg(p.bg_raised)
                            .border_1()
                            .border_color(p.accent_primary)
                            .child(self.rename_input.clone()),
                    );
                let hover_bg = p.bg_hover;
                let mut save_btn = div()
                    .id("chat-rename-save-btn")
                    .flex_shrink_0()
                    .w(px(24.0))
                    .h(px(24.0))
                    .rounded(px(5.0))
                    .flex()
                    .items_center()
                    .justify_center();
                if submitting {
                    save_btn = save_btn.child(icon(IconName::Check, p.text_muted, px(13.0)));
                } else {
                    save_btn = crate::ui_kit::with_tooltip(
                        save_btn
                            .hover(move |style| style.bg(hover_bg))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _event, window, cx| {
                                let next_title = this.rename_input.read(cx).content().to_string();
                                this.submit_inline_rename(next_title, window, cx);
                            }))
                            .child(icon(IconName::Check, p.accent_primary, px(13.0))),
                        "Save title",
                        p,
                    );
                }
                let cancel_btn = crate::ui_kit::with_tooltip(
                    div()
                        .id("chat-rename-cancel-btn")
                        .flex_shrink_0()
                        .w(px(24.0))
                        .h(px(24.0))
                        .rounded(px(5.0))
                        .hover(move |style| style.bg(hover_bg))
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_click(cx.listener(|this, _event, window, cx| {
                            this.cancel_inline_rename(window, cx);
                        }))
                        .child(icon(IconName::X, p.text_muted, px(13.0))),
                    "Cancel rename",
                    p,
                );
                row = row.child(save_btn).child(cancel_btn);
                row
            } else {
                let hover_bg = p.bg_hover;
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .when(sess.pinned_at_ms.is_some(), |el| {
                        el.child(icon(IconName::Pin, p.accent_amber_ink, px(13.0)).flex_shrink_0())
                    })
                    .child(
                        div()
                            .id("chat-rename-title-trigger")
                            .min_w(px(0.0))
                            .max_w(px(480.0))
                            .px(px(4.0))
                            .py(px(1.5))
                            .rounded(px(5.0))
                            .hover(move |style| style.bg(hover_bg))
                            .cursor_text()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .on_click(cx.listener(|this, _event, window, cx| {
                                this.start_inline_rename(window, cx);
                            }))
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
                                icon(IconName::Pencil, p.text_muted, px(12.0))
                                    .flex_shrink_0()
                                    .opacity(0.65),
                            ),
                    )
                    .when_some(sess.worktree.as_ref(), |el, wt| {
                        let tooltip = if wt.base_branch.trim().is_empty() {
                            format!("Worktree: {}", wt.worktree_path)
                        } else {
                            format!(
                                "Base branch: {} · Worktree: {}",
                                wt.base_branch, wt.worktree_path
                            )
                        };
                        let badge = div()
                            .id("chat-header-worktree-badge")
                            .flex_shrink_0()
                            .max_w(px(220.0))
                            .px(px(6.0))
                            .py(px(1.5))
                            .rounded(px(4.0))
                            .border_1()
                            .border_color(p.border_hairline)
                            .bg(p.bg_raised)
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                icon(IconName::GitBranch, p.text_muted, px(11.0)).flex_shrink_0(),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(11.0))
                                    .text_color(p.text_secondary)
                                    .child(wt.worktree_branch.clone()),
                            );
                        el.child(crate::ui_kit::with_tooltip(badge, tooltip, p))
                    })
            };

            let parent_sid = sess.parent_session_id.trim();
            if !parent_sid.is_empty() {
                let parent_title = self
                    .state
                    .snapshot
                    .sessions
                    .iter()
                    .find(|s| s.id == parent_sid)
                    .map(|s| {
                        let t = s.title.trim();
                        if t.is_empty() {
                            s.id.clone()
                        } else {
                            t.to_string()
                        }
                    })
                    .unwrap_or_else(|| parent_sid.to_string());
                let target_parent = parent_sid.to_string();
                let hover_bg = p.bg_hover;
                header_left = header_left.child(
                    div().w_full().flex().items_center().child(
                        div()
                            .id("chat-header-parent-breadcrumb")
                            .max_w(px(360.0))
                            .px(px(6.0))
                            .py(px(1.5))
                            .rounded(px(5.0))
                            .hover(move |s| s.bg(hover_bg))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .gap(px(5.0))
                            .text_size(px(11.5))
                            .text_color(p.text_muted)
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                let pid = target_parent.clone();
                                this.update_selection_and_notify(cx, move |state| {
                                    state.select_session(pid);
                                });
                            }))
                            .child(
                                icon(IconName::GitBranch, p.accent_primary, px(12.0))
                                    .flex_shrink_0(),
                            )
                            .child(div().min_w(px(0.0)).truncate().child(parent_title)),
                    ),
                );
            }

            header_left = header_left.child(title_row);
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
            let indicator = if let Some(sub) = sub_info {
                crate::ui_kit::resolve_subagent_status_indicator(sub, has_live_perm)
            } else if has_live_perm {
                crate::ui_kit::SessionStatusIndicator::Spinner(
                    crate::ui_kit::StatusSpinnerTone::Warn,
                )
            } else {
                crate::ui_kit::SessionStatusIndicator::Hidden
            };
            let can_stop = has_live_perm || sub_info.is_some_and(is_subagent_active);
            let is_stopping = self.state.subagent_stopping_ids.contains(subagent_id);
            let refresh_pid = parent_session_id.clone();
            let refresh_sid = subagent_id.clone();
            let stop_pid = parent_session_id.clone();
            let stop_sid = subagent_id.clone();

            if let Some(el) = crate::ui_kit::session_status_indicator(
                gpui::ElementId::Name(format!("sub-hdr-spin-{subagent_id}").into()),
                indicator,
                px(14.0),
                false,
                p,
            ) {
                header_right = header_right.child(el);
            }
            header_right = header_right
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
            let waiting_subagents = self.state.effective_waiting_subagents(sess);
            let indicator = crate::ui_kit::resolve_session_status_indicator(
                effective_status,
                waiting_subagents,
            );
            let composer_shows_stop = self.state.composer_eligibility()
                == ComposerEligibility::QueueWhileBusy
                || self.state.is_local_turn_active(&sess.id);
            if should_show_chat_header_status_indicator(indicator, composer_shows_stop)
                && let Some(el) = crate::ui_kit::session_status_indicator(
                    gpui::ElementId::Name(format!("chat-hdr-spin-{}", sess.id).into()),
                    indicator,
                    px(14.0),
                    false,
                    p,
                )
            {
                header_right = header_right.child(el);
            }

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
            .on_click(cx.listener(|this, event: &gpui::ClickEvent, window, cx| {
                this.header_popover_anchor = Some(event.position());
                this.menu_nav_index = None;
                this.state
                    .toggle_header_popover(ActiveHeaderPopover::Lifecycle);
                if this.state.active_header_popover != ActiveHeaderPopover::None {
                    window.focus(&this.focus_handle);
                }
                cx.notify();
            }));

            let labels_open = self.state.active_header_popover == ActiveHeaderPopover::Labels;
            let mut seen_labels = HashSet::new();
            let assigned_labels: Vec<_> = sess
                .label_ids
                .iter()
                .filter(|id| seen_labels.insert(id.as_str()))
                .filter_map(|id| self.labels_by_id.get(id.as_str()))
                .collect();
            let assigned_label_count = assigned_labels.len();
            let mut inline_labels_wrap = div().flex().items_center().gap(px(4.0)).flex_shrink_0();
            for (l_idx, label) in assigned_labels.iter().take(3).enumerate() {
                let tok = crate::theme::label_color_tokens(&label.color, mode);
                inline_labels_wrap = inline_labels_wrap.child(
                    div()
                        .id(SharedString::from(format!(
                            "chat-header-label-chip-{l_idx}"
                        )))
                        .max_w(px(96.0))
                        .px(px(6.0))
                        .py(px(1.5))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(tok.border)
                        .bg(tok.bg)
                        .cursor_pointer()
                        .flex()
                        .items_center()
                        .gap(px(4.0))
                        .text_size(px(10.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(tok.ink)
                        .on_click(cx.listener(|this, event: &gpui::ClickEvent, window, cx| {
                            this.header_popover_anchor = Some(event.position());
                            this.menu_nav_index = None;
                            this.state
                                .toggle_header_popover(ActiveHeaderPopover::Labels);
                            if this.state.active_header_popover != ActiveHeaderPopover::None {
                                window.focus(&this.focus_handle);
                            }
                            cx.notify();
                        }))
                        .child(crate::ui_kit::status_dot(tok.dot, px(5.0)))
                        .child(div().min_w(px(0.0)).truncate().child(label.name.clone())),
                );
            }
            if assigned_label_count > 3 {
                inline_labels_wrap = inline_labels_wrap.child(
                    div()
                        .px(px(5.0))
                        .py(px(1.5))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(p.border_hairline)
                        .bg(p.bg_raised)
                        .text_size(px(10.5))
                        .text_color(p.text_muted)
                        .child(format!("+{}", assigned_label_count.saturating_sub(3))),
                );
            }
            let labels_btn_text = if assigned_label_count == 0 {
                "Labels".to_string()
            } else {
                "+".to_string()
            };
            let labels_btn = themed_meta_pill(
                "chat-header-labels-btn",
                labels_btn_text,
                (assigned_label_count == 0).then_some(IconName::Tag),
                labels_open,
                None,
                p,
            )
            .when(assigned_label_count == 0, |el| {
                el.child(icon(IconName::ChevronDown, p.text_muted, px(11.0)))
            })
            .on_click(cx.listener(|this, event: &gpui::ClickEvent, window, cx| {
                this.header_popover_anchor = Some(event.position());
                this.menu_nav_index = None;
                this.state
                    .toggle_header_popover(ActiveHeaderPopover::Labels);
                if this.state.active_header_popover != ActiveHeaderPopover::None {
                    window.focus(&this.focus_handle);
                }
                cx.notify();
            }));
            if assigned_label_count > 0 {
                header_right = header_right.child(inline_labels_wrap);
            }

            let menu_open = self.state.active_header_popover == ActiveHeaderPopover::SessionMenu;
            let actions_menu_btn = crate::ui_kit::with_tooltip(
                crate::ui_kit::icon_button(
                    "chat-header-actions-menu-btn",
                    IconName::MoreHorizontal,
                    px(28.0),
                    px(16.0),
                    menu_open,
                    p,
                ),
                "Session actions",
                p,
            )
            .on_click(cx.listener(|this, event: &gpui::ClickEvent, window, cx| {
                this.header_popover_anchor = Some(event.position());
                this.menu_nav_index = None;
                this.state
                    .toggle_header_popover(ActiveHeaderPopover::SessionMenu);
                if this.state.active_header_popover != ActiveHeaderPopover::None {
                    window.focus(&this.focus_handle);
                }
                cx.notify();
            }));

            header_right = header_right
                .child(lifecycle_btn)
                .child(labels_btn)
                .child(actions_menu_btn)
                .child(self.render_split_header_controls(&sess.id, cx));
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
            .child(header_right);

        div()
            .flex_shrink_0()
            .border_b_1()
            .border_color(p.border_hairline)
            .bg(p.bg_session_detail)
            .flex()
            .flex_col()
            .child(top_bar)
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
        let mut meta_left = div().flex().items_center().gap(px(7.0));
        if is_system || is_subagent_task_card {
            meta_left = meta_left.child(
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
        } else if !is_user {
            let header = resolve_assistant_header_display(
                msg.agent_type.as_ref(),
                &msg.model,
                self.state.active_session(),
                &self.state.models_catalog,
                &role_label,
            );
            if let Some(agent) = &header.agent {
                meta_left = meta_left.child(agent_logo(agent, p.text_secondary, px(13.5)));
                if header.show_agent_badge {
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
                            .child(agent.display_name().to_string()),
                    );
                }
                if !header.model_short_label.is_empty() {
                    meta_left = meta_left.child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_secondary)
                            .child(header.model_short_label),
                    );
                } else if !header.show_agent_badge {
                    meta_left = meta_left.child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(role_color)
                            .child(header.fallback_role_label),
                    );
                }
            } else {
                meta_left = meta_left.child(
                    div()
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(role_color)
                        .child(header.fallback_role_label),
                );
                if !header.model_short_label.is_empty() {
                    meta_left = meta_left.child(
                        div()
                            .text_size(px(11.5))
                            .text_color(p.text_muted)
                            .child(header.model_short_label),
                    );
                }
            }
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

        let msg_group = SharedString::from(format!("chat-msg-{row_ix}"));
        let copy_key = format!("msg-{row_ix}-{}", msg.id);
        let is_copied = self.copied_feedback_key.as_deref() == Some(copy_key.as_str());
        let mut actions_row = div()
            .flex()
            .items_center()
            .gap(px(4.0))
            .flex_shrink_0()
            .opacity(if is_copied { 1.0 } else { 0.45 })
            .group_hover(msg_group.clone(), |s| s.opacity(1.0));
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
            let copy_key_cb = copy_key.clone();
            let copy_entity = view_entity.clone();
            let copy_btn = if is_copied {
                div()
                    .id(SharedString::from(format!(
                        "msg-copy-btn-{row_ix}-{}",
                        msg.id
                    )))
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(p.status_positive_border)
                    .bg(p.status_positive_surface)
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(11.0))
                    .text_color(p.status_positive_ink)
                    .child(icon(IconName::Check, p.status_positive_ink, px(11.5)))
                    .child("Copied")
            } else {
                themed_action_chip(
                    SharedString::from(format!("msg-copy-btn-{row_ix}-{}", msg.id)),
                    "Copy",
                    Some(IconName::Copy),
                    p,
                )
            };
            let copy_el = if is_copied {
                let copy_id = SharedString::from(format!("anim-msg-copied-{row_ix}-{}", msg.id));
                crate::motion::with_micro_enter(
                    copy_btn.on_click(move |_event, _window, cx| {
                        cx.stop_propagation();
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
                        let key = copy_key_cb.clone();
                        copy_entity.update(cx, |this, cx| {
                            this.trigger_copied_feedback(key, cx);
                        });
                    }),
                    gpui::ElementId::Name(copy_id),
                )
                .into_any_element()
            } else {
                copy_btn
                    .on_click(move |_event, _window, cx| {
                        cx.stop_propagation();
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
                        let key = copy_key_cb.clone();
                        copy_entity.update(cx, |this, cx| {
                            this.trigger_copied_feedback(key, cx);
                        });
                    })
                    .into_any_element()
            };
            actions_row = actions_row.child(copy_el);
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
        if !is_user && !is_system && can_branch_workspace && snapshot_count > 0 {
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
                Some(&source_session_id),
                ws_path.as_deref(),
                p,
                &view_entity,
            ));
        }

        if !msg.thinking.trim().is_empty() {
            container =
                container.child(self.render_message_thinking(row_ix, msg, p, view_entity.clone()));
        }

        let questions = extract_questions_from_message(msg);
        let show_tool_card =
            !msg.tool_name.trim().is_empty() && !should_hide_redundant_subagent_tool_block(msg);
        if !questions.is_empty() {
            container = container.child(render_message_questions_list(
                &questions, row_ix, &msg.id, p,
            ));
        } else if should_render_message_content(msg, is_user, show_tool_card) {
            let body_color = if is_user {
                p.msg_user_ink
            } else if is_system && !is_subagent_task_card {
                p.text_secondary
            } else {
                p.text_primary
            };
            let sel_author = if is_user {
                "You".to_string()
            } else {
                role_display_name(&msg.role).to_string()
            };
            let sel_bg = tinted(p.accent_primary, 0.28);
            let sel_ctx = MarkdownSelectionCtx {
                selection: self.chat_selection.as_ref(),
                selection_bg: sel_bg,
                registry: &self.text_layouts,
                view_entity: &view_entity,
                session_id: &source_session_id,
                message_id: &msg.id,
                author: &sel_author,
            };
            let md_ctx = MarkdownRenderCtx {
                selection: Some(&sel_ctx),
                file_link: Some(MarkdownFileLinkCtx {
                    view_entity: &view_entity,
                    session_id: &source_session_id,
                }),
                copy_feedback: Some(MarkdownCopyFeedbackCtx {
                    view_entity: &view_entity,
                    copied_feedback_key: self.copied_feedback_key.as_deref(),
                }),
                options: MarkdownRenderOptions {
                    highlight_skills: is_user,
                    highlight_agent_mentions: is_user,
                },
            };
            container = container.child(render_markdown_with_ctx(
                &msg.content,
                &format!("msg-{row_ix}-{}", msg.id),
                p,
                body_color,
                md_ctx,
            ));
        }

        if show_tool_card {
            container = container.child(self.render_message_tool(row_ix, msg, p, view_entity));
        }

        if is_user {
            div()
                .group(msg_group)
                .w_full()
                .flex()
                .flex_col()
                .items_end()
                .gap(px(4.0))
                .child(container)
                .child(actions_row)
        } else {
            div()
                .group(msg_group)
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
            .bg(p.bg_deep)
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .id(SharedString::from(format!(
                        "think-toggle-{row_ix}-{}",
                        msg.id
                    )))
                    .w_full()
                    .min_w(px(0.0))
                    .rounded(px(5.0))
                    .hover(move |style| style.bg(hover_bg))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .on_click(move |_event, _window, cx| {
                        let id = msg_id.clone();
                        view_entity.update(cx, |this, cx| {
                            this.handle_toggle_thinking(row_ix, &id, cx);
                        });
                    })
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
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .id(SharedString::from(format!(
                        "tool-toggle-{row_ix}-{}",
                        msg.id
                    )))
                    .rounded(px(5.0))
                    .hover(move |style| style.bg(hover_bg))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .on_click(move |_event, _window, cx| {
                        let id = msg_id.clone();
                        view_entity.update(cx, |this, cx| {
                            this.handle_toggle_tool(row_ix, &id, cx);
                        });
                    })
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
        persisted_msgs: &[ChatMessage],
        workspace_path_override: Option<&str>,
        now_ms: i64,
        p: &'static ThemeTokens,
        view_entity: &Entity<Self>,
    ) -> Div {
        let show_user_bubble =
            crate::state::should_render_streaming_user_bubble(persisted_msgs, turn);

        let user_bubble = show_user_bubble.then(|| {
            let rel_time = format_relative_time(turn.started_at_ms, now_ms);
            let mut user_prompt_area = div().w_full().min_w(px(0.0)).flex().flex_col().gap(px(6.0));
            if !turn.attachments.is_empty() {
                let active_sid = self.state.selected_session_id.as_deref();
                let ws_path = workspace_path_override
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| {
                        active_sid.and_then(|sid| find_session_workspace_path(&self.state, sid))
                    });
                user_prompt_area = user_prompt_area.child(self.render_message_attachments_themed(
                    &turn.attachments,
                    active_sid,
                    ws_path.as_deref(),
                    p,
                    view_entity,
                ));
            }
            if !turn.user_prompt.trim().is_empty() {
                let link_ctx =
                    self.state
                        .selected_session_id
                        .as_deref()
                        .map(|sid| MarkdownFileLinkCtx {
                            view_entity,
                            session_id: sid,
                        });
                user_prompt_area = user_prompt_area.child(render_markdown_with_ctx(
                    &turn.user_prompt,
                    "stream-user",
                    p,
                    p.msg_user_ink,
                    MarkdownRenderCtx {
                        selection: None,
                        file_link: link_ctx,
                        copy_feedback: Some(MarkdownCopyFeedbackCtx {
                            view_entity,
                            copied_feedback_key: self.copied_feedback_key.as_deref(),
                        }),
                        options: MarkdownRenderOptions {
                            highlight_skills: true,
                            highlight_agent_mentions: true,
                        },
                    },
                ));
            }

            div()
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
                })
        });

        let sid_owned = self.state.selected_session_id.clone().unwrap_or_default();
        let active_session = self.state.active_session();
        let streaming_model = active_session.map(|s| s.model.as_str()).unwrap_or("");
        let streaming_header = resolve_assistant_header_display(
            None,
            streaming_model,
            active_session,
            &self.state.models_catalog,
            "Assistant",
        );

        let mut assistant_meta = div()
            .flex()
            .items_center()
            .gap(px(7.0))
            .w_full()
            .min_w(px(0.0))
            .child(
                div()
                    .w(px(6.0))
                    .h(px(6.0))
                    .rounded_full()
                    .flex_shrink_0()
                    .bg(p.accent_primary),
            );
        if let Some(agent) = &streaming_header.agent {
            assistant_meta = assistant_meta.child(agent_logo(agent, p.text_secondary, px(13.5)));
            let label = if !streaming_header.model_short_label.is_empty() {
                streaming_header.model_short_label
            } else {
                streaming_header.fallback_role_label
            };
            assistant_meta = assistant_meta.child(
                div()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_secondary)
                    .child(label),
            );
        } else {
            assistant_meta = assistant_meta.child(
                div()
                    .text_size(px(12.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_secondary)
                    .child(streaming_header.fallback_role_label),
            );
        }
        let assistant_meta = assistant_meta.child(
            div()
                .px(px(7.0))
                .py(px(1.5))
                .rounded(px(999.0))
                .border_1()
                .border_color(p.status_positive_border)
                .bg(p.status_positive_surface)
                .flex()
                .items_center()
                .gap(px(5.0))
                .child(crate::ui_kit::status_spinner(
                    "stream-header-spinner",
                    crate::ui_kit::StatusSpinnerTone::Running,
                    px(11.0),
                    p,
                ))
                .child(
                    div()
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.status_positive_ink)
                        .child("Running"),
                ),
        );

        let mut assistant_area = div()
            .w_full()
            .min_w(px(0.0))
            .px(px(4.0))
            .py(px(4.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(assistant_meta);

        if should_show_streaming_header_activity(&turn.activity, &turn.blocks) {
            assistant_area = assistant_area.child(
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .flex()
                    .items_center()
                    .child(streaming_activity_chip(&turn.activity, p)),
            );
        }

        let link_ctx = self
            .state
            .selected_session_id
            .as_deref()
            .map(|sid| MarkdownFileLinkCtx {
                view_entity,
                session_id: sid,
            });
        let stream_md_ctx = MarkdownRenderCtx {
            selection: None,
            file_link: link_ctx,
            copy_feedback: Some(MarkdownCopyFeedbackCtx {
                view_entity,
                copied_feedback_key: self.copied_feedback_key.as_deref(),
            }),
            options: MarkdownRenderOptions::default(),
        };
        if !turn.blocks.is_empty() {
            let block_count = turn.blocks.len();
            for (idx, block) in turn.blocks.iter().enumerate() {
                let is_last = idx.saturating_add(1) == block_count;
                match block {
                    StreamingBlock::Thinking { id, text } => {
                        assistant_area =
                            assistant_area.child(self.render_streaming_thinking_block(
                                &sid_owned,
                                id,
                                text,
                                is_last,
                                p,
                                view_entity.clone(),
                            ));
                    }
                    StreamingBlock::ToolGroup { id, calls } => {
                        assistant_area =
                            assistant_area.child(self.render_streaming_tool_group_block(
                                &sid_owned,
                                id,
                                calls,
                                p,
                                view_entity.clone(),
                            ));
                    }
                    StreamingBlock::AssistantText { id, text } => {
                        assistant_area = assistant_area.child(render_markdown_with_ctx(
                            text,
                            &format!("stream-md-{id}"),
                            p,
                            p.text_primary,
                            stream_md_ctx,
                        ));
                    }
                }
            }
        } else {
            if !turn.thinking_text.trim().is_empty() {
                assistant_area = assistant_area.child(self.render_streaming_thinking_block(
                    &sid_owned,
                    "legacy-think",
                    &turn.thinking_text,
                    turn.assistant_text.trim().is_empty(),
                    p,
                    view_entity.clone(),
                ));
            }
            if !turn.assistant_text.is_empty() {
                assistant_area = assistant_area.child(render_markdown_with_ctx(
                    &turn.assistant_text,
                    "stream-assistant",
                    p,
                    p.text_primary,
                    stream_md_ctx,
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
        }

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .when_some(user_bubble, |el, bubble| el.child(bubble))
            .child(assistant_area)
    }

    fn render_streaming_thinking_block(
        &self,
        session_id: &str,
        block_id: &str,
        text: &str,
        is_last: bool,
        p: &'static ThemeTokens,
        view_entity: Entity<Self>,
    ) -> Stateful<Div> {
        let expanded = self
            .state
            .is_streaming_thinking_expanded(session_id, block_id, is_last);
        let label = streaming_thinking_header_label(is_last, expanded, text);
        let hover_bg = p.bg_hover;
        let toggle_sid = session_id.to_string();
        let toggle_bid = block_id.to_string();

        let mut header = div()
            .id(SharedString::from(format!(
                "stream-think-toggle-{block_id}"
            )))
            .w_full()
            .min_w(px(0.0))
            .rounded(px(5.0))
            .hover(move |style| style.bg(hover_bg))
            .cursor_pointer()
            .flex()
            .items_center()
            .gap(px(6.0))
            .on_click(move |_event, _window, cx| {
                let sid = toggle_sid.clone();
                let bid = toggle_bid.clone();
                view_entity.update(cx, |this, cx| {
                    this.handle_toggle_streaming_thinking(sid, bid, is_last, cx);
                });
            })
            .child(icon(
                if expanded {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                },
                p.text_muted,
                px(13.0),
            ));

        if is_last && expanded {
            header = header.child(crate::ui_kit::status_spinner(
                SharedString::from(format!("stream-think-spin-{block_id}")),
                crate::ui_kit::StatusSpinnerTone::Running,
                px(11.0),
                p,
            ));
        }

        header = header.child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_size(px(12.0))
                .text_color(p.text_muted)
                .child(label),
        );

        let mut card = div()
            .id(SharedString::from(format!("stream-think-{block_id}")))
            .w_full()
            .min_w(px(0.0))
            .px(px(10.0))
            .py(px(7.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_deep)
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(header);

        if expanded {
            card = card.child(
                div()
                    .id(SharedString::from(format!(
                        "stream-think-scroll-{block_id}"
                    )))
                    .w_full()
                    .min_w(px(0.0))
                    .max_h(px(180.0))
                    .overflow_y_scroll()
                    .pl(px(19.0))
                    .text_size(px(12.0))
                    .line_height(px(18.0))
                    .text_color(p.text_secondary)
                    .child(text.to_string()),
            );
        }

        card
    }

    fn render_streaming_tool_group_block(
        &self,
        session_id: &str,
        block_id: &str,
        calls: &[StreamingToolCall],
        p: &'static ThemeTokens,
        view_entity: Entity<Self>,
    ) -> Stateful<Div> {
        let expanded = self
            .state
            .is_streaming_tool_group_expanded(session_id, block_id);
        let running_count = calls
            .iter()
            .filter(|c| c.status == AcpToolStatus::Running)
            .count();
        let failed_count = calls
            .iter()
            .filter(|c| c.status == AcpToolStatus::Failed)
            .count();
        let header_label = streaming_tool_group_header_label(calls);
        let badges = streaming_tool_group_badges(calls);
        let hover_bg = p.bg_hover;

        let mut badges_row = div().flex().items_center().gap(px(4.0)).flex_shrink_0();
        for (name, count) in badges {
            let text = if count > 1 {
                format!("{name} ×{count}")
            } else {
                name
            };
            badges_row = badges_row.child(
                div()
                    .px(px(6.0))
                    .py(px(1.5))
                    .rounded(px(4.0))
                    .bg(p.bg_raised)
                    .border_1()
                    .border_color(p.border_hairline)
                    .font_family("Menlo")
                    .text_size(px(10.5))
                    .text_color(p.text_muted)
                    .child(text),
            );
        }

        let group_icon: AnyElement = if running_count > 0 {
            crate::ui_kit::status_spinner(
                SharedString::from(format!("stream-tg-spin-{block_id}")),
                crate::ui_kit::StatusSpinnerTone::Running,
                px(12.0),
                p,
            )
        } else if failed_count > 0 {
            icon(IconName::AlertTriangle, p.status_negative_ink, px(13.0)).into_any_element()
        } else {
            icon(IconName::Terminal, p.link_ink, px(13.0)).into_any_element()
        };

        let toggle_sid = session_id.to_string();
        let toggle_bid = block_id.to_string();
        let toggle_entity = view_entity.clone();
        let header = div()
            .id(SharedString::from(format!("stream-tg-toggle-{block_id}")))
            .w_full()
            .min_w(px(0.0))
            .px(px(10.0))
            .py(px(7.0))
            .rounded(px(7.0))
            .hover(move |s| s.bg(hover_bg))
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .on_click(move |_event, _window, cx| {
                let sid = toggle_sid.clone();
                let bid = toggle_bid.clone();
                toggle_entity.update(cx, |this, cx| {
                    this.handle_toggle_streaming_tool_group(sid, bid, cx);
                });
            })
            .child(
                div()
                    .flex_1()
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
                    .child(group_icon)
                    .child(
                        div()
                            .min_w(px(0.0))
                            .truncate()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(p.text_secondary)
                            .child(header_label),
                    ),
            )
            .child(badges_row);

        let mut card = div()
            .id(SharedString::from(format!("stream-tg-{block_id}")))
            .w_full()
            .min_w(px(0.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .child(header);

        if expanded {
            let mut list_box = div()
                .w_full()
                .min_w(px(0.0))
                .border_t_1()
                .border_color(p.border_hairline)
                .px(px(10.0))
                .py(px(6.0))
                .flex()
                .flex_col()
                .gap(px(4.0));

            for (step_idx, call) in calls.iter().enumerate() {
                let has_detail = !call.args.is_empty() || !call.output.is_empty();
                let step_expanded = has_detail
                    && self
                        .state
                        .is_streaming_tool_step_expanded(session_id, &call.id);
                let step_icon: AnyElement = match call.status {
                    AcpToolStatus::Running => crate::ui_kit::status_spinner(
                        SharedString::from(format!(
                            "stream-step-spin-{block_id}-{step_idx}-{}",
                            call.id
                        )),
                        crate::ui_kit::StatusSpinnerTone::Running,
                        px(12.0),
                        p,
                    ),
                    AcpToolStatus::Completed => {
                        icon(IconName::CheckCircle, p.status_positive_ink, px(12.0))
                            .into_any_element()
                    }
                    AcpToolStatus::Failed => {
                        icon(IconName::XCircle, p.status_negative_ink, px(12.0)).into_any_element()
                    }
                };
                let short_title = truncate_with_ellipsis(&call.title, TOOL_LABEL_MAX_CHARS);
                let step_text_color = match call.status {
                    AcpToolStatus::Failed => p.status_negative_ink,
                    AcpToolStatus::Running => p.text_primary,
                    AcpToolStatus::Completed => p.text_secondary,
                };

                let mut step_row = div()
                    .id(SharedString::from(format!(
                        "stream-step-{block_id}-{step_idx}-{}",
                        call.id
                    )))
                    .w_full()
                    .min_w(px(0.0))
                    .px(px(6.0))
                    .py(px(4.0))
                    .rounded(px(5.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(step_icon)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .font_family("Menlo")
                                    .text_size(px(11.5))
                                    .text_color(step_text_color)
                                    .child(short_title),
                            ),
                    );

                if has_detail {
                    let step_sid = session_id.to_string();
                    let step_cid = call.id.clone();
                    let step_entity = view_entity.clone();
                    step_row = step_row
                        .cursor_pointer()
                        .hover(move |s| s.bg(hover_bg))
                        .child(icon(
                            if step_expanded {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            },
                            p.text_muted,
                            px(12.0),
                        ))
                        .on_click(move |_event, _window, cx| {
                            let sid = step_sid.clone();
                            let cid = step_cid.clone();
                            step_entity.update(cx, |this, cx| {
                                this.handle_toggle_streaming_tool_step(sid, cid, cx);
                            });
                        });
                }

                let mut step_wrap = div()
                    .w_full()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(step_row);

                if step_expanded {
                    let mut detail_box = div()
                        .w_full()
                        .min_w(px(0.0))
                        .p(px(8.0))
                        .rounded(px(5.0))
                        .bg(p.bg_raised)
                        .border_1()
                        .border_color(p.border_hairline)
                        .flex()
                        .flex_col()
                        .gap(px(6.0));

                    if !call.args.is_empty() {
                        detail_box = detail_box.child(
                            div()
                                .w_full()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .child(
                                    div()
                                        .text_size(px(10.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.text_muted)
                                        .child("Arguments"),
                                )
                                .child(
                                    div()
                                        .id(SharedString::from(format!(
                                            "stream-step-args-{block_id}-{step_idx}-{}",
                                            call.id
                                        )))
                                        .w_full()
                                        .min_w(px(0.0))
                                        .max_h(px(140.0))
                                        .overflow_y_scroll()
                                        .font_family("Menlo")
                                        .text_size(px(11.0))
                                        .line_height(px(16.0))
                                        .text_color(p.text_primary)
                                        .child(call.args.clone()),
                                ),
                        );
                    }

                    if !call.output.is_empty() {
                        let mut out_col = div()
                            .w_full()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(p.text_muted)
                                    .child("Output"),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(format!(
                                        "stream-step-out-{block_id}-{step_idx}-{}",
                                        call.id
                                    )))
                                    .w_full()
                                    .min_w(px(0.0))
                                    .max_h(px(220.0))
                                    .overflow_y_scroll()
                                    .font_family("Menlo")
                                    .text_size(px(11.0))
                                    .line_height(px(16.0))
                                    .text_color(p.text_primary)
                                    .child(call.output.clone()),
                            );
                        if call.output_truncated {
                            out_col = out_col.child(
                                div()
                                    .text_size(px(10.5))
                                    .text_color(p.text_muted)
                                    .child("Showing latest output (truncated)"),
                            );
                        }
                        detail_box = detail_box.child(out_col);
                    }

                    step_wrap = step_wrap.child(detail_box);
                }

                list_box = list_box.child(step_wrap);
            }

            card = card.child(list_box);
        }

        card
    }

    pub(crate) fn render_message_attachments(
        &self,
        attachments: &[PromptAttachment],
        workspace_path: Option<&str>,
        view_entity: &Entity<Self>,
    ) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        self.render_message_attachments_themed(
            attachments,
            self.state.selected_session_id.as_deref(),
            workspace_path,
            p,
            view_entity,
        )
    }

    pub(crate) fn render_message_attachments_themed(
        &self,
        attachments: &[PromptAttachment],
        session_id: Option<&str>,
        workspace_path: Option<&str>,
        p: &'static ThemeTokens,
        view_entity: &Entity<Self>,
    ) -> Div {
        let mut wrap = div().flex().flex_wrap().gap(px(6.0));
        for (ix, att) in attachments.iter().enumerate() {
            wrap = wrap.child(self.render_message_attachment(
                ix,
                att,
                session_id,
                workspace_path,
                p,
                view_entity,
            ));
        }
        wrap
    }

    fn render_message_attachment(
        &self,
        ix: usize,
        att: &PromptAttachment,
        session_id: Option<&str>,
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
        if att.kind == "workspace"
            && !att.rel_path.trim().is_empty()
            && let Some(sid) = session_id.filter(|s| !s.trim().is_empty())
        {
            let open_sid = sid.to_string();
            let open_rel = att.rel_path.clone();
            let entity = view_entity.clone();
            let hover_bg = p.bg_hover;
            let is_md = crate::markdown_panel_state::is_markdown_path(&att.rel_path);
            return div()
                .id(SharedString::from(format!("msg-att-ws-{ix}-{}", att.id)))
                .px(px(8.0))
                .py(px(3.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(p.border_hairline)
                .bg(p.bg_raised)
                .hover(move |s| s.bg(hover_bg))
                .cursor_pointer()
                .flex()
                .items_center()
                .gap(px(5.0))
                .text_size(px(11.5))
                .text_color(p.link_ink)
                .on_click(move |_event, _window, cx| {
                    cx.stop_propagation();
                    let s = open_sid.clone();
                    let r = open_rel.clone();
                    entity.update(cx, |this, cx| {
                        this.handle_open_session_file(s, r, None, None, cx);
                    });
                })
                .child(icon(
                    if is_md {
                        IconName::Book
                    } else {
                        IconName::Code
                    },
                    p.accent_primary,
                    px(12.0),
                ))
                .child(name)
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

    #[test]
    fn should_show_chat_toc_hides_when_panel_is_narrow() {
        assert!(!should_show_chat_toc(640.0, 5));
        assert!(!should_show_chat_toc(759.0, 5));
        assert!(!should_show_chat_toc(900.0, 1));
        assert!(should_show_chat_toc(760.0, 2));
        assert!(should_show_chat_toc(1024.0, 5));
    }

    #[test]
    fn build_chat_toc_entries_filters_user_messages_and_cleans_markdown() {
        let msgs = vec![
            ChatMessage {
                id: "m1".into(),
                role: "user".into(),
                content: "# First question\n```rust\nfn main() {}\n```".into(),
                ..Default::default()
            },
            ChatMessage {
                id: "m2".into(),
                role: "assistant".into(),
                content: "Some answer".into(),
                ..Default::default()
            },
            ChatMessage {
                id: "m3".into(),
                role: "user".into(),
                content: "Follow up `inline` question".into(),
                ..Default::default()
            },
        ];
        let rows = vec![
            ChatRow::LoadMore { hidden_older: 2 },
            ChatRow::Message { message_index: 0 },
            ChatRow::Message { message_index: 1 },
            ChatRow::Message { message_index: 2 },
        ];
        let entries = build_chat_toc_entries(&rows, &msgs);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].row_ix, 1);
        assert!(entries[0].preview.contains("First question"));
        assert!(entries[0].preview.contains("[code]"));
        assert_eq!(entries[1].row_ix, 3);
        assert_eq!(entries[1].preview, "Follow up inline question");
    }

    #[test]
    fn should_auto_load_older_messages_respects_bounds_and_guard() {
        assert!(!should_auto_load_older_messages(
            false, false, 500.0, 0.0, 180.0
        ));
        assert!(!should_auto_load_older_messages(
            true, true, 500.0, 0.0, 180.0
        ));
        assert!(!should_auto_load_older_messages(
            true, false, 0.0, 0.0, 180.0
        ));
        assert!(!should_auto_load_older_messages(
            true, false, 500.0, 220.0, 180.0
        ));
        assert!(should_auto_load_older_messages(
            true, false, 500.0, 180.0, 180.0
        ));
        assert!(should_auto_load_older_messages(
            true, false, 500.0, 0.0, 180.0
        ));
    }

    #[test]
    fn should_show_scroll_to_bottom_respects_threshold_and_short_streams() {
        assert!(!should_show_scroll_to_bottom(0.0, 0.0, 120.0));
        assert!(!should_show_scroll_to_bottom(24.0, 0.0, 120.0));
        assert!(!should_show_scroll_to_bottom(500.0, 500.0, 120.0));
        assert!(!should_show_scroll_to_bottom(500.0, 400.0, 120.0));
        assert!(should_show_scroll_to_bottom(500.0, 380.0, 120.0));
        assert!(should_show_scroll_to_bottom(500.0, 0.0, 120.0));

        let redundant = ChatMessage {
            role: "tool".into(),
            tool_name: "read_file".into(),
            content: "Tool: read_file".into(),
            tool_args: r#"{"Path":"a.rs"}"#.into(),
            ..Default::default()
        };
        assert_eq!(
            expandable_tool_output(&redundant, "read_file: a.rs").as_deref(),
            Some(r#"{"Path":"a.rs"}"#)
        );
        let with_out = ChatMessage {
            role: "tool".into(),
            tool_name: "run_command".into(),
            content: "ok\nline2".into(),
            ..Default::default()
        };
        assert_eq!(
            expandable_tool_output(&with_out, "run_command: echo ok").as_deref(),
            Some("ok\nline2")
        );
    }

    #[test]
    fn centered_chat_row_avoids_flex_row_min_content_collapse() {
        let mut row = centered_chat_row(18.0, div());
        // Must stay Block (None -> Display::Block), never Display::Flex, so Taffy
        // does not run a row-flex MinContent pass that poisons inner StyledText.
        assert_ne!(row.style().display, Some(gpui::Display::Flex));
        assert_eq!(row.style().size.width, Some(gpui::relative(1.0).into()));
    }

    #[test]
    fn streaming_activity_chip_truncates_and_allows_shrinking() {
        let p = crate::theme::palette(
            crate::theme::ColorSchemeId::Default,
            crate::theme::ThemeMode::Light,
        );
        let mut chip = streaming_activity_chip(
            "run_command: cargo test --workspace --all-targets --nocapture",
            p,
        );
        assert_eq!(chip.style().min_size.width, Some(px(0.0).into()));
        assert!(
            chip.style()
                .text
                .as_ref()
                .and_then(|t| t.text_overflow.as_ref())
                .is_some()
        );
        assert_eq!(chip.style().overflow.x, Some(gpui::Overflow::Hidden));
        let single_line =
            streaming_activity_chip_label("```rust\nfn main() {\r\n    println!(\"hi\");\n}\n```");
        assert_eq!(single_line, "```rust fn main() { println!(\"hi\"); } ```");
        assert!(!single_line.contains('\n'));
        assert!(!single_line.contains('\r'));
    }

    #[test]
    fn chat_header_status_indicator_suppresses_duplicate_spinner_only_when_composer_shows_stop() {
        use crate::ui_kit::{SessionStatusIndicator, StatusSpinnerTone};

        let running_spin = SessionStatusIndicator::Spinner(StatusSpinnerTone::Running);
        let warn_spin = SessionStatusIndicator::Spinner(StatusSpinnerTone::Warn);

        assert!(!should_show_chat_header_status_indicator(
            SessionStatusIndicator::Hidden,
            false
        ));
        assert!(should_show_chat_header_status_indicator(
            SessionStatusIndicator::ErrorBadge,
            true
        ));
        assert!(should_show_chat_header_status_indicator(
            SessionStatusIndicator::ErrorBadge,
            false
        ));
        // Local turn active: composer stop button owns the running/warn indicator.
        assert!(!should_show_chat_header_status_indicator(
            running_spin,
            true
        ));
        assert!(!should_show_chat_header_status_indicator(warn_spin, true));
        // External Running / WaitingPermission without a local turn: keep header spinner.
        assert!(should_show_chat_header_status_indicator(
            running_spin,
            false
        ));
        assert!(should_show_chat_header_status_indicator(warn_spin, false));
    }

    #[test]
    fn streaming_tool_group_header_label_formats_running_and_completed_counts() {
        use agent_desk_core::acp::AcpToolStatus;
        use agent_desk_core::streaming::StreamingToolCall;

        let make_call = |id: &str, status: AcpToolStatus| StreamingToolCall {
            id: id.into(),
            has_upstream_id: true,
            tool_name: "run_command".into(),
            title: format!("cmd {id}"),
            status,
            args: String::new(),
            output: String::new(),
            output_truncated: false,
        };

        assert_eq!(
            streaming_tool_group_header_label(&[make_call("1", AcpToolStatus::Running)]),
            "Running 1 tool..."
        );
        assert_eq!(
            streaming_tool_group_header_label(&[
                make_call("1", AcpToolStatus::Completed),
                make_call("2", AcpToolStatus::Completed),
                make_call("3", AcpToolStatus::Running),
            ]),
            "Running tools (2/3)"
        );
        assert_eq!(
            streaming_tool_group_header_label(&[make_call("1", AcpToolStatus::Completed)]),
            "Ran 1 tool step"
        );
        assert_eq!(
            streaming_tool_group_header_label(&[
                make_call("1", AcpToolStatus::Completed),
                make_call("2", AcpToolStatus::Failed),
                make_call("3", AcpToolStatus::Completed),
            ]),
            "Ran 3 tool steps"
        );
    }

    #[test]
    fn streaming_thinking_header_label_formats_active_expanded_and_collapsed_preview() {
        assert_eq!(
            streaming_thinking_header_label(true, true, "Inspecting Cargo.toml"),
            "Thinking..."
        );
        assert_eq!(
            streaming_thinking_header_label(false, true, "Inspecting Cargo.toml"),
            "Thinking"
        );
        assert_eq!(
            streaming_thinking_header_label(false, false, "Inspecting Cargo.toml"),
            "Thinking — Inspecting Cargo.toml"
        );
    }

    #[test]
    fn should_show_streaming_header_activity_hides_when_tool_running() {
        use agent_desk_core::acp::AcpToolStatus;
        use agent_desk_core::streaming::{StreamingBlock, StreamingToolCall};

        assert!(!should_show_streaming_header_activity("   ", &[]));
        assert!(should_show_streaming_header_activity("Planning", &[]));

        let running_blocks = vec![StreamingBlock::ToolGroup {
            id: "tools-1".into(),
            calls: vec![StreamingToolCall {
                id: "t1".into(),
                has_upstream_id: true,
                tool_name: "run_command".into(),
                title: "run_command: ls".into(),
                status: AcpToolStatus::Running,
                args: String::new(),
                output: String::new(),
                output_truncated: false,
            }],
        }];
        assert!(!should_show_streaming_header_activity(
            "Running ls",
            &running_blocks
        ));

        let done_blocks = vec![StreamingBlock::ToolGroup {
            id: "tools-1".into(),
            calls: vec![StreamingToolCall {
                id: "t1".into(),
                has_upstream_id: true,
                tool_name: "run_command".into(),
                title: "run_command: ls".into(),
                status: AcpToolStatus::Completed,
                args: String::new(),
                output: String::new(),
                output_truncated: false,
            }],
        }];
        assert!(should_show_streaming_header_activity(
            "Summarizing",
            &done_blocks
        ));
    }

    #[test]
    fn should_render_message_content_hides_synthesized_tool_duplicate_when_tool_card_shown() {
        let cmd_msg = ChatMessage {
            id: "m1".into(),
            session_id: "s1".into(),
            step_index: 1,
            role: "assistant".into(),
            content: r#"Running command: "git diff -- web/src/components/SessionDetail.tsx""#
                .into(),
            thinking: "Initial assumption was to begin patching".into(),
            tool_name: "run_command".into(),
            tool_args: r#"{"CommandLine":"git diff -- web/src/components/SessionDetail.tsx"}"#
                .into(),
            ..Default::default()
        };
        assert!(!should_render_message_content(&cmd_msg, false, true));
        // Still render if the tool card itself is hidden (e.g. redundant subagent launch).
        assert!(should_render_message_content(&cmd_msg, false, false));
        // Never hide user message content.
        assert!(should_render_message_content(&cmd_msg, true, true));

        let named_prefix_msg = ChatMessage {
            content: "read_file: SessionDetail.tsx".into(),
            tool_name: "read_file".into(),
            ..cmd_msg.clone()
        };
        assert!(!should_render_message_content(
            &named_prefix_msg,
            false,
            true
        ));

        let prose_msg = ChatMessage {
            content: "Checking git diff now:".into(),
            ..cmd_msg.clone()
        };
        assert!(should_render_message_content(&prose_msg, false, true));
    }

    #[test]
    fn resolve_assistant_header_display_uses_agent_fallback_and_short_model_label() {
        let mut catalog = AgentModelCatalog::default();
        catalog.set_models_for(
            &AgentType::OpenCode,
            vec![agent_desk_core::acp::wire::AgentModelInfo {
                id: "anthropic/claude-sonnet-4".to_string(),
                name: "anthropic/Claude Sonnet 4".to_string(),
                provider: "anthropic".to_string(),
                is_default: true,
            }],
            None,
            None,
        );
        let session = Session {
            id: "s1".into(),
            agent_type: AgentType::OpenCode,
            is_multi_agent: false,
            ..Default::default()
        };

        // Inherits session agent and strips redundant provider prefix from catalog display name.
        let hdr = resolve_assistant_header_display(
            None,
            "anthropic/claude-sonnet-4",
            Some(&session),
            &catalog,
            "Assistant",
        );
        assert_eq!(hdr.agent, Some(AgentType::OpenCode));
        assert!(!hdr.show_agent_badge);
        assert_eq!(hdr.model_short_label, "Claude Sonnet 4");
        assert_eq!(hdr.fallback_role_label, "OpenCode");

        // Cross-agent message triggers agent badge and strips unknown provider prefix.
        let cross = resolve_assistant_header_display(
            Some(&AgentType::Codex),
            "openai/gpt-5.2-codex",
            Some(&session),
            &catalog,
            "Assistant",
        );
        assert_eq!(cross.agent, Some(AgentType::Codex));
        assert!(cross.show_agent_badge);
        assert_eq!(cross.model_short_label, "gpt-5.2-codex");
    }

    #[test]
    fn compute_chat_pane_visibility_hides_composer_and_overlays_in_fullscreen_file_view() {
        // Normal chat mode: chat, overlays, and composer are visible.
        let normal =
            compute_chat_pane_visibility(&ChatViewMode::Chat, false, false, false, false, true);
        assert!(!normal.is_markdown_panel_fullscreen);
        assert!(normal.is_chat_visible);
        assert!(normal.show_stream_overlays);
        assert!(normal.show_composer);

        // Fullscreen file view (narrow window, no split): hide chat overlays and composer.
        let file_full =
            compute_chat_pane_visibility(&ChatViewMode::Chat, true, false, false, false, true);
        assert!(file_full.is_markdown_panel_fullscreen);
        assert!(!file_full.is_chat_visible);
        assert!(!file_full.show_stream_overlays);
        assert!(!file_full.show_composer);

        // Split file view (wide window): keep chat, overlays, and composer visible beside the panel.
        let file_split =
            compute_chat_pane_visibility(&ChatViewMode::Chat, true, false, true, false, true);
        assert!(!file_split.is_markdown_panel_fullscreen);
        assert!(file_split.is_chat_visible);
        assert!(file_split.show_stream_overlays);
        assert!(file_split.show_composer);

        // Fullscreen diff mode: keep existing behavior (chat/overlays hidden, composer visible).
        let diff_full =
            compute_chat_pane_visibility(&ChatViewMode::Diff, false, true, false, false, true);
        assert!(!diff_full.is_markdown_panel_fullscreen);
        assert!(!diff_full.is_chat_visible);
        assert!(!diff_full.show_stream_overlays);
        assert!(diff_full.show_composer);

        // Subagent mode: composer is always hidden.
        let subagent = compute_chat_pane_visibility(
            &ChatViewMode::Subagent {
                parent_session_id: "s1".into(),
                subagent_id: "sub1".into(),
            },
            false,
            false,
            false,
            false,
            true,
        );
        assert!(!subagent.show_composer);
    }
}
