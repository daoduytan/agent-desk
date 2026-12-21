//! Native drag-to-select text support for GPUI 0.2.2 chat messages.
//!
//! `gpui::StyledText` exposes [`TextLayout::index_for_position`] but does not
//! implement built-in drag selection or floating action toolbars. This module
//! keeps selection state and highlight merging pure and unit-testable, wraps
//! `StyledText` in [`SelectableText`] to capture only already-prepainted
//! layouts (never panicking on unmeasured text), and renders a compact floating
//! [`ChatSelectionPopover`] (`Copy`, `Quote`, `Sub-session`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    App, Bounds, ClipboardItem, Context, Element, ElementId, FontWeight, GlobalElementId,
    HighlightStyle, Hsla, InspectorElementId, IntoElement, LayoutId, MouseButton, MouseDownEvent,
    Pixels, Point, Styled, StyledText, TextLayout, Window, div, prelude::*, px, size,
};

use crate::icons::{IconName, icon};
use crate::quote_reply::QuotedSelection;
use crate::theme::ThemeTokens;
use crate::ui_kit::clamp_menu_position;
use crate::view::AgentDeskView;

/// Snaps `idx` down to the nearest valid UTF-8 character boundary within `text`.
pub fn clamp_char_boundary(text: &str, idx: usize) -> usize {
    let mut pos = idx.min(text.len());
    while pos > 0 && !text.is_char_boundary(pos) {
        pos = pos.saturating_sub(1);
    }
    pos
}

/// Active or completed text selection inside one rendered markdown/code block.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatTextSelection {
    pub block_id: String,
    pub session_id: String,
    pub message_id: String,
    pub author: String,
    pub full_text: String,
    pub anchor_byte: usize,
    pub head_byte: usize,
    pub anchor_point: Point<Pixels>,
    pub head_point: Point<Pixels>,
    pub dragging: bool,
}

impl ChatTextSelection {
    /// Returns the ordered `(start..end)` byte range clamped to UTF-8 char boundaries.
    pub fn ordered_range(&self) -> Range<usize> {
        let a = clamp_char_boundary(&self.full_text, self.anchor_byte);
        let b = clamp_char_boundary(&self.full_text, self.head_byte);
        if a <= b { a..b } else { b..a }
    }

    /// Returns `true` when the selection covers zero bytes.
    pub fn is_empty(&self) -> bool {
        let r = self.ordered_range();
        r.start >= r.end
    }

    /// Returns the currently selected substring safely sliced on UTF-8 boundaries.
    pub fn selected_text(&self) -> &str {
        let r = self.ordered_range();
        &self.full_text[r]
    }

    /// Returns the window-space point used to anchor the floating popover.
    pub fn popover_anchor(&self) -> Point<Pixels> {
        let top_y = f32::from(self.anchor_point.y).min(f32::from(self.head_point.y));
        let mid_x = (f32::from(self.anchor_point.x) + f32::from(self.head_point.x)) * 0.5;
        Point::new(px(mid_x), px(top_y))
    }

    /// Builds a [`QuotedSelection`] payload from this text selection.
    pub fn to_quote(&self) -> Option<QuotedSelection> {
        let trimmed = self.selected_text().trim();
        if trimmed.is_empty() {
            return None;
        }
        Some(QuotedSelection {
            text: trimmed.to_string(),
            author: (!self.author.trim().is_empty()).then(|| self.author.clone()),
            source_session_id: (!self.session_id.trim().is_empty())
                .then(|| self.session_id.clone()),
            source_message_id: (!self.message_id.trim().is_empty())
                .then(|| self.message_id.clone()),
        })
    }
}

/// Merges a translucent selection background highlight into existing markdown
/// highlights, preserving inline styling (`color`, `font_weight`, `font_style`,
/// `underline`, `strikethrough`) while guaranteeing strictly ascending,
/// non-overlapping, non-empty UTF-8 char-boundary ranges.
pub fn merge_selection_highlight(
    text: &str,
    base: Vec<(Range<usize>, HighlightStyle)>,
    selection: Range<usize>,
    selection_bg: Hsla,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let sel_start = clamp_char_boundary(text, selection.start.min(selection.end));
    let sel_end = clamp_char_boundary(text, selection.start.max(selection.end));
    if sel_start >= sel_end {
        return base;
    }

    // Collect normalized, non-empty base spans sorted ascending.
    let mut normalized_base: Vec<(Range<usize>, HighlightStyle)> = base
        .into_iter()
        .filter_map(|(r, style)| {
            let s = clamp_char_boundary(text, r.start);
            let e = clamp_char_boundary(text, r.end);
            (s < e).then_some((s..e, style))
        })
        .collect();
    normalized_base.sort_by_key(|(r, _)| (r.start, r.end));

    // Sweep line across all boundary events of base spans and the selection span.
    let mut cuts: Vec<usize> =
        Vec::with_capacity(normalized_base.len().saturating_mul(2).saturating_add(2));
    cuts.push(sel_start);
    cuts.push(sel_end);
    for (r, _) in &normalized_base {
        cuts.push(r.start);
        cuts.push(r.end);
    }
    cuts.sort_unstable();
    cuts.dedup();

    let mut merged: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    for pair in cuts.windows(2) {
        let s = pair[0];
        let e = pair[1];
        if s >= e {
            continue;
        }
        let in_sel = s >= sel_start && e <= sel_end;
        let base_style = normalized_base
            .iter()
            .find(|(r, _)| r.start <= s && r.end >= e)
            .map(|(_, st)| *st);

        let out_style = match (base_style, in_sel) {
            (Some(mut st), true) => {
                st.background_color = Some(selection_bg);
                st
            }
            (Some(st), false) => st,
            (None, true) => HighlightStyle {
                background_color: Some(selection_bg),
                ..HighlightStyle::default()
            },
            (None, false) => continue,
        };
        merged.push((s..e, out_style));
    }
    merged
}

/// Shared registry storing only already-prepainted [`TextLayout`] instances keyed
/// by unique markdown/code block id.
#[derive(Default, Clone)]
pub struct TextLayoutRegistry(pub Rc<RefCell<HashMap<String, TextLayout>>>);

impl TextLayoutRegistry {
    pub fn insert(&self, block_id: String, layout: TextLayout) {
        self.0.borrow_mut().insert(block_id, layout);
    }

    pub fn clear(&self) {
        self.0.borrow_mut().clear();
    }

    /// Maps a window-space pointer position to a clamped UTF-8 byte index in
    /// `block_id`'s text, returning `None` if the block has not been prepainted.
    pub fn byte_index_for_position(
        &self,
        block_id: &str,
        text: &str,
        position: Point<Pixels>,
    ) -> Option<usize> {
        let layout = self.0.borrow().get(block_id).cloned()?;
        let raw_idx = match layout.index_for_position(position) {
            Ok(ix) | Err(ix) => ix,
        };
        Some(clamp_char_boundary(text, raw_idx))
    }
}

/// Thin wrapper around [`StyledText`] that records its [`TextLayout`] into a
/// [`TextLayoutRegistry`] strictly after `prepaint` completes.
pub struct SelectableText {
    inner: StyledText,
    block_id: String,
    registry: TextLayoutRegistry,
}

impl SelectableText {
    pub fn new(inner: StyledText, block_id: String, registry: TextLayoutRegistry) -> Self {
        Self {
            inner,
            block_id,
            registry,
        }
    }
}

impl IntoElement for SelectableText {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for SelectableText {
    type RequestLayoutState = <StyledText as Element>::RequestLayoutState;
    type PrepaintState = <StyledText as Element>::PrepaintState;

    fn id(&self) -> Option<ElementId> {
        self.inner.id()
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        self.inner.source_location()
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        self.inner.request_layout(id, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        self.inner
            .prepaint(id, inspector_id, bounds, request_layout, window, cx);
        self.registry
            .insert(self.block_id.clone(), self.inner.layout().clone());
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.inner.paint(
            id,
            inspector_id,
            bounds,
            request_layout,
            prepaint,
            window,
            cx,
        );
    }
}

/// Metadata describing the markdown/code block where a text drag began.
#[derive(Debug, Clone)]
pub struct SelectionTarget {
    pub block_id: String,
    pub session_id: String,
    pub message_id: String,
    pub author: String,
    pub full_text: String,
}

impl AgentDeskView {
    /// Starts dragging a text selection inside a rendered markdown/code block.
    pub(crate) fn begin_chat_text_selection(
        &mut self,
        target: SelectionTarget,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(byte_idx) = self.text_layouts.byte_index_for_position(
            &target.block_id,
            &target.full_text,
            position,
        ) else {
            return;
        };
        self.chat_selection = Some(ChatTextSelection {
            block_id: target.block_id,
            session_id: target.session_id,
            message_id: target.message_id,
            author: target.author,
            full_text: target.full_text,
            anchor_byte: byte_idx,
            head_byte: byte_idx,
            anchor_point: position,
            head_point: position,
            dragging: true,
        });
        cx.notify();
    }

    /// Extends the active drag selection toward `position`.
    pub(crate) fn update_chat_text_selection_drag(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(sel) = self.chat_selection.as_mut() else {
            return;
        };
        if !sel.dragging {
            return;
        }
        let Some(byte_idx) =
            self.text_layouts
                .byte_index_for_position(&sel.block_id, &sel.full_text, position)
        else {
            return;
        };
        if sel.head_byte != byte_idx {
            sel.head_byte = byte_idx;
            sel.head_point = position;
            cx.notify();
        }
    }

    /// Finalizes the active drag selection, discarding empty clicks.
    pub(crate) fn finish_chat_text_selection_drag(&mut self, cx: &mut Context<Self>) {
        let Some(sel) = self.chat_selection.as_mut() else {
            return;
        };
        if !sel.dragging {
            return;
        }
        sel.dragging = false;
        if sel.is_empty() {
            self.chat_selection = None;
        }
        cx.notify();
    }

    /// Clears the current chat text selection and hides the floating popover.
    pub(crate) fn clear_chat_text_selection(&mut self, cx: &mut Context<Self>) {
        if self.chat_selection.take().is_some() {
            cx.notify();
        }
    }

    /// Copies the active selection to the system clipboard, returning `true` if handled.
    pub(crate) fn copy_active_chat_selection(&self, cx: &mut Context<Self>) -> bool {
        let Some(sel) = self.chat_selection.as_ref() else {
            return false;
        };
        let text = sel.selected_text();
        if text.is_empty() {
            return false;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
        true
    }

    /// Renders the Go-style floating selection toolbar (`Copy`, `Quote`, `Sub-session`)
    /// at root window coordinates when a completed, non-empty selection is active.
    pub(crate) fn render_chat_selection_popover(
        &self,
        sel: &ChatTextSelection,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        if sel.dragging || sel.is_empty() {
            return None;
        }
        let active_sid = self.state.selected_session_id.as_deref()?;
        if self.state.new_session_draft.is_some() || sel.session_id != active_sid {
            return None;
        }

        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let quote_opt = sel.to_quote();
        let copy_text = sel.selected_text().to_string();
        let can_branch_sub = self.state.active_session().is_some_and(|sess| {
            sess.agent_type == agent_desk_core::models::AgentType::Antigravity
                && !sess.workspace_path.trim().is_empty()
        });

        let vp = window.viewport_size();
        let popover_w = if can_branch_sub { 304.0 } else { 214.0 };
        let popover_h = 34.0;
        let raw_anchor = sel.popover_anchor();
        let ideal = Point::new(
            px((f32::from(raw_anchor.x) - popover_w * 0.5).max(12.0)),
            px((f32::from(raw_anchor.y) - popover_h - 10.0).max(12.0)),
        );
        let (pos_left, pos_top) =
            clamp_menu_position(ideal, vp, size(px(popover_w), px(popover_h)));

        let hover_bg = p.menu_hover_bg;
        let make_btn =
            |id: &'static str, icon_name: IconName, label: &'static str, p: &ThemeTokens| {
                div()
                    .id(id)
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .hover(move |s| s.bg(hover_bg))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(5.0))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(p.text_primary)
                    .flex_shrink_0()
                    .child(icon(icon_name, p.text_secondary, px(13.0)))
                    .child(label)
            };

        let mut bar = div()
            .id("chat-selection-popover")
            .absolute()
            .left(pos_left)
            .top(pos_top)
            .p(px(3.0))
            .rounded(px(9.0))
            .border_1()
            .border_color(p.menu_border)
            .bg(p.menu_bg)
            .flex()
            .items_center()
            .gap(px(2.0))
            .on_mouse_down(MouseButton::Left, |_event: &MouseDownEvent, _window, cx| {
                cx.stop_propagation();
            })
            .on_click(|_event, _window, cx| {
                cx.stop_propagation();
            })
            .child(
                make_btn("sel-popover-copy", IconName::Copy, "Copy", p).on_click(cx.listener(
                    move |this, _event, _window, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
                        this.clear_chat_text_selection(cx);
                    },
                )),
            );

        if let Some(quote) = quote_opt {
            let quote_for_reply = quote.clone();
            let quote_for_send = quote.clone();
            let can_send = self.state.composer_eligibility().is_editable();
            bar =
                bar.child(div().w(px(1.0)).h(px(16.0)).bg(p.border_hairline))
                    .child(
                        make_btn("sel-popover-quote", IconName::MessageSquare, "Quote", p)
                            .on_click(cx.listener(move |this, _event, window, cx| {
                                this.clear_chat_text_selection(cx);
                                this.handle_set_quote_reply(quote_for_reply.clone(), window, cx);
                            })),
                    );
            if can_send {
                bar = bar
                    .child(div().w(px(1.0)).h(px(16.0)).bg(p.border_hairline))
                    .child(
                        make_btn("sel-popover-send", IconName::ArrowUp, "Send", p).on_click(
                            cx.listener(move |this, _event, window, cx| {
                                this.clear_chat_text_selection(cx);
                                let prompt =
                                    crate::quote_reply::format_quote_markdown(&quote_for_send);
                                if !prompt.is_empty() {
                                    this.submit_prompt(prompt, window, cx);
                                }
                            }),
                        ),
                    );
            }
            if can_branch_sub {
                let quote_for_sub = quote;
                let parent_sid = sel.session_id.clone();
                bar = bar
                    .child(div().w(px(1.0)).h(px(16.0)).bg(p.border_hairline))
                    .child(
                        make_btn(
                            "sel-popover-subsession",
                            IconName::GitBranchPlus,
                            "Sub-session",
                            p,
                        )
                        .on_click(cx.listener(
                            move |this, _event, window, cx| {
                                this.clear_chat_text_selection(cx);
                                this.handle_begin_sub_session_draft(parent_sid.clone(), window, cx);
                                if this.state.new_session_draft.is_some() {
                                    this.state.quote_reply.set("draft", quote_for_sub.clone());
                                    this.sync_composer_state(cx);
                                    cx.notify();
                                }
                            },
                        )),
                    );
            }
        }

        Some(
            crate::motion::with_overlay_enter(bar, "anim-chat-selection-popover")
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hl_bg(hex: u32) -> Hsla {
        Hsla::from(gpui::rgb(hex))
    }

    fn assert_spans_invariant(text: &str, spans: &[(Range<usize>, HighlightStyle)]) {
        let mut prev_end = 0usize;
        for (r, _) in spans {
            assert!(r.start < r.end, "empty or inverted range: {r:?}");
            assert!(
                r.start >= prev_end,
                "overlapping ranges: {r:?} after {prev_end}"
            );
            assert!(
                text.is_char_boundary(r.start),
                "start not char boundary: {}",
                r.start
            );
            assert!(
                text.is_char_boundary(r.end),
                "end not char boundary: {}",
                r.end
            );
            prev_end = r.end;
        }
    }

    #[test]
    fn empty_selection_preserves_base_highlights() {
        let text = "hello world";
        let base = vec![(
            0..5,
            HighlightStyle {
                font_weight: Some(FontWeight::SEMIBOLD),
                ..HighlightStyle::default()
            },
        )];
        let out = merge_selection_highlight(text, base.clone(), 3..3, hl_bg(0x3b82f6));
        assert_eq!(out, base);
    }

    #[test]
    fn plain_text_selection_handles_reversed_range() {
        let text = "alpha beta gamma";
        let sel_bg = hl_bg(0x3b82f6);
        let reversed = Range { start: 10, end: 6 };
        let out = merge_selection_highlight(text, Vec::new(), reversed, sel_bg);
        assert_spans_invariant(text, &out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, 6..10);
        assert_eq!(out[0].1.background_color, Some(sel_bg));
    }

    #[test]
    fn overlapping_bold_and_selection_splits_without_overlap() {
        let text = "Hello bold world";
        let sel_bg = hl_bg(0x2563eb);
        let base = vec![(
            6..10,
            HighlightStyle {
                font_weight: Some(FontWeight::SEMIBOLD),
                color: Some(hl_bg(0xf87171)),
                ..HighlightStyle::default()
            },
        )];
        let out = merge_selection_highlight(text, base, 3..8, sel_bg);
        assert_spans_invariant(text, &out);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].0, 3..6);
        assert_eq!(out[0].1.background_color, Some(sel_bg));
        assert_eq!(out[0].1.font_weight, None);

        assert_eq!(out[1].0, 6..8);
        assert_eq!(out[1].1.background_color, Some(sel_bg));
        assert_eq!(out[1].1.font_weight, Some(FontWeight::SEMIBOLD));
        assert_eq!(out[1].1.color, Some(hl_bg(0xf87171)));

        assert_eq!(out[2].0, 8..10);
        assert_eq!(out[2].1.background_color, None);
        assert_eq!(out[2].1.font_weight, Some(FontWeight::SEMIBOLD));
    }

    #[test]
    fn vietnamese_and_emoji_selection_snaps_to_utf8_boundaries() {
        let text = "Tiếng Việt 🚀 rất đẹp!";
        let sel_bg = hl_bg(0x3b82f6);
        // Pass mid-codepoint indices intentionally.
        let out =
            merge_selection_highlight(text, Vec::new(), 3..text.len().saturating_add(50), sel_bg);
        assert_spans_invariant(text, &out);
        assert_eq!(out.len(), 1);
        assert!(out[0].0.start <= 3);
        assert_eq!(out[0].0.end, text.len());

        let sel = ChatTextSelection {
            block_id: "b0".into(),
            session_id: "s1".into(),
            message_id: "m1".into(),
            author: "Assistant".into(),
            full_text: text.to_string(),
            anchor_byte: 12, // inside 4-byte emoji
            head_byte: 1,    // inside 'i'
            anchor_point: Point::new(px(10.0), px(20.0)),
            head_point: Point::new(px(80.0), px(20.0)),
            dragging: false,
        };
        assert!(!sel.is_empty());
        let slice = sel.selected_text();
        assert!(text.contains(slice));
        assert_eq!(
            sel.to_quote().map(|q| q.text),
            Some(slice.trim().to_string())
        );
    }
}
