use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    App, AvailableSpace, Bounds, ClipboardEntry, ClipboardItem, Context, Element, ElementId,
    ElementInputHandler, Entity, EntityInputHandler, FocusHandle, Font, GlobalElementId, Hsla,
    Image, InspectorElementId, IntoElement, KeyDownEvent, LayoutId, LineLayout, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Point, Render, Rgba,
    ScrollHandle, ShapedLine, SharedString, Size, Style, TextRun, UTF16Selection, UnderlineStyle,
    Window, div, fill, point, prelude::*, px, relative, rgb, rgba, size,
};

use crate::theme::ThemeTokens;

/// Color palette for [`ComposerView`]. Defaults to the dark reference look so
/// unmigrated modals/forms stay readable; themed surfaces call
/// [`ComposerView::set_theme`] with [`ComposerTheme::from_tokens`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ComposerTheme {
    pub bg: Rgba,
    pub bg_disabled: Rgba,
    pub border: Rgba,
    pub border_focused: Rgba,
    pub text: Rgba,
    pub text_focused: Rgba,
    pub text_disabled: Rgba,
    pub placeholder: Rgba,
    pub caret: Rgba,
    pub selection_bg: Rgba,
    pub mention_skill_fg: Rgba,
    pub mention_skill_bg: Rgba,
    pub mention_agent_fg: Rgba,
    pub mention_agent_bg: Rgba,
    pub mention_file_fg: Rgba,
    pub mention_file_bg: Rgba,
}

impl Default for ComposerTheme {
    fn default() -> Self {
        Self {
            bg: rgb(0x18181b),
            bg_disabled: rgb(0x141416),
            border: rgb(0x3f3f46),
            border_focused: rgb(0x3b82f6),
            text: rgb(0xe4e4e7),
            text_focused: rgb(0xf4f4f5),
            text_disabled: rgb(0x71717a),
            placeholder: rgb(0x71717a),
            caret: rgb(0x60a5fa),
            selection_bg: rgba(0x3b82f655),
            mention_skill_fg: rgb(0xfcd34d),
            mention_skill_bg: rgba(0xf59e0b2b),
            mention_agent_fg: rgb(0xc4b5fd),
            mention_agent_bg: rgba(0x8b5cf62b),
            mention_file_fg: rgb(0x93c5fd),
            mention_file_bg: rgba(0x3b82f626),
        }
    }
}

impl ComposerTheme {
    /// Derives input colors from the active [`ThemeTokens`] (Dark or Light).
    pub fn from_tokens(p: &ThemeTokens) -> Self {
        Self {
            bg: p.bg_card,
            bg_disabled: p.bg_raised,
            border: p.border_hairline,
            border_focused: p.focus_ring,
            text: p.text_primary,
            text_focused: p.text_primary,
            text_disabled: p.text_muted,
            placeholder: p.text_muted,
            caret: p.focus_ring,
            selection_bg: Rgba {
                a: 0.30,
                ..p.focus_ring
            },
            mention_skill_fg: crate::theme::status_ink_for_hex(0xfcd34d, p),
            mention_skill_bg: crate::theme::status_tint_for_hex(0xf59e0b, 0.16, p),
            mention_agent_fg: crate::theme::status_ink_for_hex(0xd8b4fe, p),
            mention_agent_bg: crate::theme::status_tint_for_hex(0xa855f7, 0.16, p),
            mention_file_fg: crate::theme::status_ink_for_hex(0x93c5fd, p),
            mention_file_bg: crate::theme::status_tint_for_hex(0x3b82f6, 0.15, p),
        }
    }
}

type SubmitCallback = Rc<dyn Fn(String, &mut Window, &mut App) + 'static>;
type EscapeCallback = Rc<dyn Fn(&mut Window, &mut App) + 'static>;
type NavigateCallback = Rc<dyn Fn(i32, &mut Window, &mut App) + 'static>;
type TabCallback = Rc<dyn Fn(bool, &mut Window, &mut App) + 'static>;
type PasteImageCallback = Rc<dyn Fn(Image, &mut Window, &mut App) + 'static>;

fn clamp_char_boundary(text: &str, offset: usize) -> usize {
    let mut idx = offset.min(text.len());
    while idx > 0 && !text.is_char_boundary(idx) {
        idx = idx.saturating_sub(1);
    }
    idx
}

fn str_offset_from_utf16(text: &str, utf16_offset: usize) -> usize {
    let mut utf16_count = 0usize;
    let mut utf8_offset = 0usize;
    for ch in text.chars() {
        let ch_utf16 = ch.len_utf16();
        if utf16_count.saturating_add(ch_utf16) > utf16_offset {
            break;
        }
        utf16_count = utf16_count.saturating_add(ch_utf16);
        utf8_offset = utf8_offset.saturating_add(ch.len_utf8());
    }
    utf8_offset
}

fn str_offset_to_utf16(text: &str, byte_offset: usize) -> usize {
    let clamped = byte_offset.min(text.len());
    let mut utf16_offset = 0usize;
    let mut utf8_count = 0usize;
    for ch in text.chars() {
        if utf8_count >= clamped || utf8_count.saturating_add(ch.len_utf8()) > clamped {
            break;
        }
        utf8_count = utf8_count.saturating_add(ch.len_utf8());
        utf16_offset = utf16_offset.saturating_add(ch.len_utf16());
    }
    utf16_offset
}

fn str_range_from_utf16(text: &str, range: &Range<usize>) -> Range<usize> {
    let start = str_offset_from_utf16(text, range.start);
    let end = str_offset_from_utf16(text, range.end);
    if start <= end { start..end } else { end..start }
}

fn str_range_to_utf16(text: &str, range: &Range<usize>) -> Range<usize> {
    let start = str_offset_to_utf16(text, range.start);
    let end = str_offset_to_utf16(text, range.end);
    if start <= end { start..end } else { end..start }
}

fn line_byte_ranges(text: &str) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut start = 0usize;
    for (idx, ch) in text.char_indices() {
        if ch == '\n' {
            ranges.push(start..idx);
            start = idx.saturating_add(1);
        }
    }
    ranges.push(start..text.len());
    ranges
}

/// Visual line range within the backing buffer after applying optional soft wrapping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisualLineSpan {
    pub range: Range<usize>,
    pub is_soft_wrapped_end: bool,
}

fn is_combining_or_joiner(ch: char) -> bool {
    matches!(
        ch,
        '\u{0300}'..='\u{036F}'
            | '\u{1AB0}'..='\u{1AFF}'
            | '\u{1DC0}'..='\u{1DFF}'
            | '\u{20D0}'..='\u{20FF}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{200D}'
    )
}

fn previous_char_start(text: &str, offset: usize) -> usize {
    let clamped = clamp_char_boundary(text, offset);
    text[..clamped]
        .char_indices()
        .next_back()
        .map_or(0, |(idx, _)| idx)
}

fn advance_over_combining(text: &str, end: usize) -> usize {
    let mut cursor = clamp_char_boundary(text, end);
    while cursor < text.len() {
        let Some(ch) = text[cursor..].chars().next() else {
            break;
        };
        if is_combining_or_joiner(ch) {
            cursor = cursor.saturating_add(ch.len_utf8());
        } else {
            break;
        }
    }
    cursor
}

/// Wraps a single logical line (without `\n`) into sub-ranges using a byte-to-x measurer.
#[allow(clippy::single_range_in_vec_init)]
pub fn wrap_logical_line_ranges(
    line: &str,
    max_width: f32,
    mut x_for_byte: impl FnMut(usize) -> f32,
) -> Vec<Range<usize>> {
    if line.is_empty() || !max_width.is_finite() || max_width <= 0.0 {
        return vec![0..line.len()];
    }
    let total_width = x_for_byte(line.len());
    if total_width <= max_width {
        return vec![0..line.len()];
    }

    let mut ranges = Vec::new();
    let mut seg_start = 0usize;
    while seg_start < line.len() {
        let seg_start_x = x_for_byte(seg_start);
        if total_width - seg_start_x <= max_width {
            ranges.push(seg_start..line.len());
            break;
        }

        let mut seen_non_ws = false;
        let mut prev_was_ws = false;
        let mut last_ws_break: Option<usize> = None;
        let mut split_at: Option<usize> = None;

        for (rel_idx, ch) in line[seg_start..].char_indices() {
            let byte_idx = seg_start.saturating_add(rel_idx);
            let char_end = byte_idx.saturating_add(ch.len_utf8());
            let is_ws = ch == ' ' || ch == '\t';

            if !is_ws {
                if prev_was_ws && seen_non_ws {
                    last_ws_break = Some(byte_idx);
                }
                seen_non_ws = true;
            }

            let width = x_for_byte(char_end) - seg_start_x;
            if width > max_width {
                if is_ws {
                    prev_was_ws = true;
                    continue;
                }
                if let Some(break_idx) = last_ws_break
                    && break_idx > seg_start
                {
                    split_at = Some(break_idx);
                } else if byte_idx > seg_start {
                    // Never split a combining mark / joiner away from its base character.
                    let mut candidate = byte_idx;
                    if is_combining_or_joiner(ch) {
                        while candidate > seg_start {
                            let prev = previous_char_start(line, candidate);
                            let Some(prev_ch) = line[prev..candidate].chars().next() else {
                                break;
                            };
                            candidate = prev;
                            if !is_combining_or_joiner(prev_ch) {
                                break;
                            }
                        }
                    }
                    if candidate > seg_start {
                        split_at = Some(candidate);
                    } else {
                        split_at = Some(advance_over_combining(line, char_end));
                    }
                } else {
                    split_at = Some(advance_over_combining(line, char_end));
                }
                break;
            }

            prev_was_ws = is_ws;
        }

        if let Some(next_start) = split_at
            && next_start > seg_start
            && next_start < line.len()
        {
            ranges.push(seg_start..next_start);
            seg_start = next_start;
        } else {
            ranges.push(seg_start..line.len());
            break;
        }
    }

    if ranges.is_empty() {
        ranges.push(0..line.len());
    }
    ranges
}

/// Splits `text` into visual line spans combining explicit `\n` breaks and optional soft wrapping.
#[cfg(test)]
pub fn wrap_text_visual_spans<F, M>(
    text: &str,
    max_width: Option<f32>,
    mut make_measurer: F,
) -> Vec<VisualLineSpan>
where
    F: FnMut(&str) -> M,
    M: FnMut(usize) -> f32,
{
    let mut spans = Vec::new();
    for logical_range in line_byte_ranges(text) {
        let line_slice = &text[logical_range.start..logical_range.end];
        let Some(max_w) = max_width else {
            spans.push(VisualLineSpan {
                range: logical_range,
                is_soft_wrapped_end: false,
            });
            continue;
        };
        if line_slice.is_empty() {
            spans.push(VisualLineSpan {
                range: logical_range,
                is_soft_wrapped_end: false,
            });
            continue;
        }
        let sub_ranges = wrap_logical_line_ranges(line_slice, max_w, make_measurer(line_slice));
        let sub_count = sub_ranges.len();
        for (sub_idx, sub) in sub_ranges.into_iter().enumerate() {
            spans.push(VisualLineSpan {
                range: logical_range.start.saturating_add(sub.start)
                    ..logical_range.start.saturating_add(sub.end),
                is_soft_wrapped_end: sub_idx.saturating_add(1) < sub_count,
            });
        }
    }
    spans
}

/// Maps a UTF-8 byte offset to its owning visual line span index.
/// Soft-wrap boundary bytes belong to the start of the following visual line.
pub fn visual_line_index_for_offset(spans: &[VisualLineSpan], offset: usize) -> Option<usize> {
    if spans.is_empty() {
        return None;
    }
    for (idx, span) in spans.iter().enumerate() {
        let in_span = if span.is_soft_wrapped_end {
            offset >= span.range.start && offset < span.range.end
        } else {
            offset >= span.range.start && offset <= span.range.end
        };
        if in_span {
            return Some(idx);
        }
    }
    let last = spans.last()?;
    if offset >= last.range.end {
        spans.len().checked_sub(1)
    } else {
        Some(0)
    }
}

/// Clamps a hit-test or vertical-navigation byte offset within `span`.
/// On soft-wrapped lines, offsets at or past `span.range.end` step back one UTF-8 character
/// so the caret stays visually on `span` instead of snapping to the next line.
pub fn clamp_offset_for_visual_line(
    content: &str,
    span: &VisualLineSpan,
    candidate_offset: usize,
) -> usize {
    let start = clamp_char_boundary(content, span.range.start);
    let end = clamp_char_boundary(content, span.range.end.max(start));
    let mut clamped = clamp_char_boundary(content, candidate_offset.clamp(start, end));
    if span.is_soft_wrapped_end
        && clamped >= end
        && start < end
        && let Some((prev_rel, _)) = content[start..end].char_indices().next_back()
    {
        clamped = start.saturating_add(prev_rel);
    }
    clamped
}

/// Computes the minimal clamped vertical scroll offset (negative scrolling down)
/// needed to keep `[cursor_top, cursor_bottom]` inside `[viewport_top, viewport_bottom]`.
pub fn compute_cursor_reveal_scroll_y(
    current_offset_y: f32,
    max_scroll_y: f32,
    viewport_top: f32,
    viewport_bottom: f32,
    cursor_top: f32,
    cursor_bottom: f32,
) -> f32 {
    if !max_scroll_y.is_finite()
        || max_scroll_y <= 0.0
        || !viewport_top.is_finite()
        || !viewport_bottom.is_finite()
        || viewport_bottom <= viewport_top
    {
        return 0.0;
    }
    let mut next_y = current_offset_y.clamp(-max_scroll_y, 0.0);
    if cursor_bottom > viewport_bottom {
        next_y -= cursor_bottom - viewport_bottom;
    } else if cursor_top < viewport_top {
        next_y += viewport_top - cursor_top;
    }
    next_y.clamp(-max_scroll_y, 0.0)
}

/// Pure, GPU-free prompt composer state with UTF-16 <-> UTF-8 IME safety.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ComposerState {
    content: String,
    selected_range: Range<usize>,
    marked_range: Option<Range<usize>>,
    selection_anchor: Option<usize>,
}

impl ComposerState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn content(&self) -> &str {
        &self.content
    }

    pub fn is_empty(&self) -> bool {
        self.content.is_empty()
    }

    pub fn is_composing_ime(&self) -> bool {
        self.marked_range.is_some()
    }

    pub fn selected_range(&self) -> Range<usize> {
        self.selected_range.clone()
    }

    /// UTF-8 byte offset of the cursor (end of the selection), clamped to a char boundary.
    pub fn cursor_offset(&self) -> usize {
        clamp_char_boundary(&self.content, self.selected_range.end)
    }

    pub fn marked_range(&self) -> Option<Range<usize>> {
        self.marked_range.clone()
    }

    pub fn set_text(&mut self, text: impl Into<String>) {
        self.content = text.into();
        let end = self.content.len();
        self.selected_range = end..end;
        self.marked_range = None;
        self.selection_anchor = None;
    }

    /// Replaces the entire buffer and selection atomically (used by markdown editing helpers).
    pub fn apply_buffer_edit(&mut self, next_text: String, next_range: Range<usize>) {
        let start = clamp_char_boundary(&next_text, next_range.start);
        let end = clamp_char_boundary(&next_text, next_range.end.max(start));
        self.content = next_text;
        self.selected_range = start..end;
        self.marked_range = None;
        self.selection_anchor = None;
    }

    pub fn take_trimmed_prompt(&mut self) -> Option<String> {
        let trimmed = self.content.trim();
        if trimmed.is_empty() {
            return None;
        }
        let prompt = trimmed.to_owned();
        self.content.clear();
        self.selected_range = 0..0;
        self.marked_range = None;
        Some(prompt)
    }

    /// Resolves the prompt text to submit on `Enter` given `allow_empty_submit` and `clear_on_submit`.
    pub fn resolve_submit_prompt(
        &mut self,
        allow_empty_submit: bool,
        clear_on_submit: bool,
    ) -> Option<String> {
        if clear_on_submit {
            if allow_empty_submit {
                let prompt = self.content.trim().to_owned();
                self.content.clear();
                self.selected_range = 0..0;
                self.marked_range = None;
                Some(prompt)
            } else {
                self.take_trimmed_prompt()
            }
        } else {
            let prompt = self.content.trim().to_owned();
            if allow_empty_submit || !prompt.is_empty() {
                Some(prompt)
            } else {
                None
            }
        }
    }

    pub fn offset_from_utf16(&self, utf16_offset: usize) -> usize {
        str_offset_from_utf16(&self.content, utf16_offset)
    }

    pub fn offset_to_utf16(&self, byte_offset: usize) -> usize {
        str_offset_to_utf16(&self.content, byte_offset)
    }

    pub fn range_from_utf16(&self, range: &Range<usize>) -> Range<usize> {
        let start = self.offset_from_utf16(range.start);
        let end = self.offset_from_utf16(range.end);
        if start <= end { start..end } else { end..start }
    }

    pub fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        str_range_to_utf16(&self.content, range)
    }

    pub fn replace_text_in_range_utf16(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());
        let start = clamp_char_boundary(&self.content, range.start);
        let end = clamp_char_boundary(&self.content, range.end.max(start));

        self.content.replace_range(start..end, new_text);
        let cursor = start.saturating_add(new_text.len());
        self.selected_range = cursor..cursor;
        self.marked_range = None;
    }

    /// Replaces the UTF-8 byte `range` with `replacement`, then places the cursor
    /// at `new_cursor` (or right after the inserted text) and clears any IME
    /// marked range. Used by `@` mention selection without resetting scroll/focus.
    pub fn replace_byte_range(
        &mut self,
        range: Range<usize>,
        replacement: &str,
        new_cursor: Option<usize>,
    ) {
        let start = clamp_char_boundary(&self.content, range.start);
        let end = clamp_char_boundary(&self.content, range.end.max(start));
        self.content.replace_range(start..end, replacement);
        let cursor = new_cursor.unwrap_or_else(|| start.saturating_add(replacement.len()));
        let clamped = clamp_char_boundary(&self.content, cursor);
        self.selected_range = clamped..clamped;
        self.marked_range = None;
    }

    pub fn replace_and_mark_text_in_range_utf16(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());
        let start = clamp_char_boundary(&self.content, range.start);
        let end = clamp_char_boundary(&self.content, range.end.max(start));

        self.content.replace_range(start..end, new_text);
        if new_text.is_empty() {
            self.marked_range = None;
        } else {
            self.marked_range = Some(start..start.saturating_add(new_text.len()));
        }

        // macOS NSTextInputClient supplies `new_selected_range_utf16` relative to `new_text`.
        self.selected_range = if let Some(rel_utf16) = new_selected_range_utf16.as_ref() {
            let rel_utf8 = str_range_from_utf16(new_text, rel_utf16);
            start.saturating_add(rel_utf8.start)..start.saturating_add(rel_utf8.end)
        } else {
            let cursor = start.saturating_add(new_text.len());
            cursor..cursor
        };
    }

    pub fn unmark_text(&mut self) {
        self.marked_range = None;
    }

    pub fn backspace(&mut self) {
        if !self.selected_range.is_empty() {
            let start = clamp_char_boundary(&self.content, self.selected_range.start);
            let end = clamp_char_boundary(&self.content, self.selected_range.end.max(start));
            self.content.replace_range(start..end, "");
            self.selected_range = start..start;
            self.marked_range = None;
            return;
        }

        let cursor = clamp_char_boundary(&self.content, self.selected_range.start);
        if cursor == 0 {
            self.marked_range = None;
            return;
        }
        let prev = self.previous_char_boundary(cursor);
        self.content.replace_range(prev..cursor, "");
        self.selected_range = prev..prev;
        self.marked_range = None;
    }

    pub fn delete_forward(&mut self) {
        if !self.selected_range.is_empty() {
            let start = clamp_char_boundary(&self.content, self.selected_range.start);
            let end = clamp_char_boundary(&self.content, self.selected_range.end.max(start));
            self.content.replace_range(start..end, "");
            self.selected_range = start..start;
            self.marked_range = None;
            return;
        }

        let cursor = clamp_char_boundary(&self.content, self.selected_range.end);
        if cursor >= self.content.len() {
            self.marked_range = None;
            return;
        }
        let next = self.next_char_boundary(cursor);
        self.content.replace_range(cursor..next, "");
        self.selected_range = cursor..cursor;
        self.marked_range = None;
    }

    pub fn move_left(&mut self) {
        self.selection_anchor = None;
        if !self.selected_range.is_empty() {
            let start = clamp_char_boundary(&self.content, self.selected_range.start);
            self.selected_range = start..start;
        } else {
            let prev = self.previous_char_boundary(self.selected_range.start);
            self.selected_range = prev..prev;
        }
    }

    pub fn move_right(&mut self) {
        self.selection_anchor = None;
        if !self.selected_range.is_empty() {
            let end = clamp_char_boundary(&self.content, self.selected_range.end);
            self.selected_range = end..end;
        } else {
            let next = self.next_char_boundary(self.selected_range.end);
            self.selected_range = next..next;
        }
    }

    pub fn move_home(&mut self) {
        self.selection_anchor = None;
        self.selected_range = 0..0;
    }

    pub fn move_end(&mut self) {
        self.selection_anchor = None;
        let end = self.content.len();
        self.selected_range = end..end;
    }

    fn current_selection_anchor_and_focus(&self) -> (usize, usize) {
        let start = clamp_char_boundary(&self.content, self.selected_range.start);
        let end = clamp_char_boundary(&self.content, self.selected_range.end.max(start));
        match self.selection_anchor {
            Some(anchor) => {
                let a = clamp_char_boundary(&self.content, anchor);
                if a == start {
                    (start, end)
                } else {
                    (end, start)
                }
            }
            None => (start, end),
        }
    }

    fn set_selection_from_anchor_focus(&mut self, anchor: usize, focus: usize) {
        let a = clamp_char_boundary(&self.content, anchor);
        let f = clamp_char_boundary(&self.content, focus);
        if a == f {
            self.selected_range = a..a;
            self.selection_anchor = None;
        } else if a < f {
            self.selected_range = a..f;
            self.selection_anchor = Some(a);
        } else {
            self.selected_range = f..a;
            self.selection_anchor = Some(a);
        }
    }

    pub fn extend_selection_left(&mut self) {
        let (anchor, focus) = self.current_selection_anchor_and_focus();
        let next_focus = self.previous_char_boundary(focus);
        self.set_selection_from_anchor_focus(anchor, next_focus);
    }

    pub fn extend_selection_right(&mut self) {
        let (anchor, focus) = self.current_selection_anchor_and_focus();
        let next_focus = self.next_char_boundary(focus);
        self.set_selection_from_anchor_focus(anchor, next_focus);
    }

    pub fn extend_selection_home(&mut self) {
        let (anchor, _focus) = self.current_selection_anchor_and_focus();
        self.set_selection_from_anchor_focus(anchor, 0);
    }

    pub fn extend_selection_end(&mut self) {
        let (anchor, _focus) = self.current_selection_anchor_and_focus();
        self.set_selection_from_anchor_focus(anchor, self.content.len());
    }

    pub fn move_word_left(&mut self) {
        let cursor = if !self.selected_range.is_empty() {
            clamp_char_boundary(&self.content, self.selected_range.start)
        } else {
            self.selected_range.start
        };
        let next = crate::text_select::prev_word_boundary(&self.content, cursor);
        self.selection_anchor = None;
        self.selected_range = next..next;
    }

    pub fn move_word_right(&mut self) {
        let cursor = if !self.selected_range.is_empty() {
            clamp_char_boundary(&self.content, self.selected_range.end)
        } else {
            self.selected_range.end
        };
        let next = crate::text_select::next_word_boundary(&self.content, cursor);
        self.selection_anchor = None;
        self.selected_range = next..next;
    }

    pub fn extend_selection_word_left(&mut self) {
        let (anchor, focus) = self.current_selection_anchor_and_focus();
        let next_focus = crate::text_select::prev_word_boundary(&self.content, focus);
        self.set_selection_from_anchor_focus(anchor, next_focus);
    }

    pub fn extend_selection_word_right(&mut self) {
        let (anchor, focus) = self.current_selection_anchor_and_focus();
        let next_focus = crate::text_select::next_word_boundary(&self.content, focus);
        self.set_selection_from_anchor_focus(anchor, next_focus);
    }

    pub fn extend_selection_up(&mut self) {
        let (anchor, focus) = self.current_selection_anchor_and_focus();
        let next_focus =
            crate::text_select::move_vertical_in_text(&self.content, focus, -1).unwrap_or(0);
        self.set_selection_from_anchor_focus(anchor, next_focus);
    }

    pub fn extend_selection_down(&mut self) {
        let (anchor, focus) = self.current_selection_anchor_and_focus();
        let next_focus = crate::text_select::move_vertical_in_text(&self.content, focus, 1)
            .unwrap_or(self.content.len());
        self.set_selection_from_anchor_focus(anchor, next_focus);
    }

    pub fn move_up(&mut self) {
        if !self.selected_range.is_empty() {
            let start = clamp_char_boundary(&self.content, self.selected_range.start);
            self.selected_range = start..start;
            return;
        }
        let cursor = clamp_char_boundary(&self.content, self.selected_range.start);
        let before = &self.content[..cursor];
        let Some(prev_nl) = before.rfind('\n') else {
            self.selected_range = 0..0;
            return;
        };
        let line_start = prev_nl.saturating_add(1);
        let target_col = self.content[line_start..cursor].chars().count();
        let prev_line_start = self.content[..prev_nl]
            .rfind('\n')
            .map_or(0, |idx| idx.saturating_add(1));
        let prev_line = &self.content[prev_line_start..prev_nl];
        let offset = prev_line
            .char_indices()
            .nth(target_col)
            .map_or(prev_line.len(), |(byte_idx, _)| byte_idx);
        let next = clamp_char_boundary(&self.content, prev_line_start.saturating_add(offset));
        self.selected_range = next..next;
    }

    pub fn move_down(&mut self) {
        if !self.selected_range.is_empty() {
            let end = clamp_char_boundary(&self.content, self.selected_range.end);
            self.selected_range = end..end;
            return;
        }
        let cursor = clamp_char_boundary(&self.content, self.selected_range.end);
        let after = &self.content[cursor..];
        let Some(rel_next_nl) = after.find('\n') else {
            let end = self.content.len();
            self.selected_range = end..end;
            return;
        };
        let cur_line_start = self.content[..cursor]
            .rfind('\n')
            .map_or(0, |idx| idx.saturating_add(1));
        let target_col = self.content[cur_line_start..cursor].chars().count();
        let next_line_start = cursor.saturating_add(rel_next_nl).saturating_add(1);
        let next_line_end = self.content[next_line_start..]
            .find('\n')
            .map_or(self.content.len(), |rel| {
                next_line_start.saturating_add(rel)
            });
        let next_line = &self.content[next_line_start..next_line_end];
        let offset = next_line
            .char_indices()
            .nth(target_col)
            .map_or(next_line.len(), |(byte_idx, _)| byte_idx);
        let next = clamp_char_boundary(&self.content, next_line_start.saturating_add(offset));
        self.selected_range = next..next;
    }

    pub fn select_all(&mut self) {
        self.selected_range = 0..self.content.len();
        self.selection_anchor = None;
    }

    pub fn selected_text(&self) -> &str {
        let start = clamp_char_boundary(&self.content, self.selected_range.start);
        let end = clamp_char_boundary(&self.content, self.selected_range.end.max(start));
        &self.content[start..end]
    }

    pub fn insert_newline(&mut self) {
        self.insert_text("\n");
    }

    pub fn insert_text(&mut self, text: &str) {
        self.replace_text_in_range_utf16(None, text);
    }

    pub fn insert_skill_command(&mut self, skill_name: &str) {
        let clean = skill_name.trim().trim_start_matches('/').trim();
        if clean.is_empty() {
            return;
        }
        let token = format!("/{clean}");
        let prefix = format!("{token} ");
        self.marked_range = None;

        if self.content.trim().is_empty() {
            self.content = prefix;
            let end = self.content.len();
            self.selected_range = end..end;
            return;
        }

        let leading_ws_len = self
            .content
            .len()
            .saturating_sub(self.content.trim_start().len());
        let rest = &self.content[leading_ws_len..];
        let first_token_len = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let first_token = &rest[..first_token_len];
        if first_token.eq_ignore_ascii_case(&token)
            || first_token.to_lowercase() == token.to_lowercase()
        {
            let after_token = leading_ws_len.saturating_add(first_token_len);
            let cursor = if self.content[after_token..].starts_with(' ') {
                after_token.saturating_add(1)
            } else {
                after_token
            };
            let clamped = clamp_char_boundary(&self.content, cursor);
            self.selected_range = clamped..clamped;
            return;
        }

        let prev_start = clamp_char_boundary(&self.content, self.selected_range.start);
        let prev_end = clamp_char_boundary(&self.content, self.selected_range.end.max(prev_start));
        self.content.insert_str(0, &prefix);
        let next_start =
            clamp_char_boundary(&self.content, prev_start.saturating_add(prefix.len()));
        let next_end = clamp_char_boundary(&self.content, prev_end.saturating_add(prefix.len()));
        self.selected_range = next_start..next_end;
    }

    fn set_cursor_offset(&mut self, offset: usize) {
        let clamped = clamp_char_boundary(&self.content, offset);
        self.selected_range = clamped..clamped;
        self.selection_anchor = None;
        self.marked_range = None;
    }

    /// Extends or collapses the active selection from its anchor to `offset`.
    pub fn set_cursor_offset_extending(&mut self, offset: usize) {
        let (anchor, _focus) = self.current_selection_anchor_and_focus();
        self.marked_range = None;
        self.set_selection_from_anchor_focus(anchor, offset);
    }

    /// Computes the UTF-8 byte range of the word/whitespace/punctuation token around `offset`.
    pub fn word_range_at(&self, offset: usize) -> Range<usize> {
        let text = &self.content;
        if text.is_empty() {
            return 0..0;
        }
        let clamped = clamp_char_boundary(text, offset);
        let pivot_idx = if clamped < text.len() {
            clamped
        } else {
            self.previous_char_boundary(clamped)
        };
        let Some(pivot_ch) = text[pivot_idx..].chars().next() else {
            return clamped..clamped;
        };
        let kind = |ch: char| -> u8 {
            if ch.is_alphanumeric() || ch == '_' {
                0
            } else if ch.is_whitespace() {
                1
            } else {
                2
            }
        };
        let target_kind = kind(pivot_ch);
        let mut start = pivot_idx;
        while start > 0 {
            let prev = self.previous_char_boundary(start);
            let Some(ch) = text[prev..start].chars().next() else {
                break;
            };
            if kind(ch) != target_kind {
                break;
            }
            start = prev;
        }
        let mut end = pivot_idx.saturating_add(pivot_ch.len_utf8());
        while end < text.len() {
            let Some(ch) = text[end..].chars().next() else {
                break;
            };
            if kind(ch) != target_kind {
                break;
            }
            end = end.saturating_add(ch.len_utf8());
        }
        start..end
    }

    /// Computes the UTF-8 byte range of the logical (`\n`-delimited) line containing `offset`.
    pub fn line_range_at(&self, offset: usize) -> Range<usize> {
        let text = &self.content;
        let clamped = clamp_char_boundary(text, offset);
        let start = text[..clamped]
            .rfind('\n')
            .map_or(0, |idx| idx.saturating_add(1));
        let end = text[clamped..]
            .find('\n')
            .map_or(text.len(), |rel| clamped.saturating_add(rel));
        start..end
    }

    /// Selects the word/token around `offset` (for double-click selection).
    pub fn select_word_at(&mut self, offset: usize) {
        let range = self.word_range_at(offset);
        self.marked_range = None;
        self.set_selection_from_anchor_focus(range.start, range.end);
    }

    /// Selects the logical line containing `offset` (for triple-click selection).
    pub fn select_line_at(&mut self, offset: usize) {
        let range = self.line_range_at(offset);
        self.marked_range = None;
        self.set_selection_from_anchor_focus(range.start, range.end);
    }

    fn previous_char_boundary(&self, offset: usize) -> usize {
        let clamped = clamp_char_boundary(&self.content, offset);
        self.content[..clamped]
            .char_indices()
            .next_back()
            .map(|(idx, _)| idx)
            .unwrap_or(0)
    }

    fn next_char_boundary(&self, offset: usize) -> usize {
        let clamped = clamp_char_boundary(&self.content, offset);
        if clamped >= self.content.len() {
            return self.content.len();
        }
        self.content[clamped..]
            .chars()
            .next()
            .map(|ch| clamped.saturating_add(ch.len_utf8()))
            .unwrap_or(self.content.len())
    }
}

/// Markdown formatting shortcuts supported in markdown-enabled composers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkdownShortcut {
    Bold,
    Italic,
    Code,
}

fn is_valid_http_url(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return false;
    }
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"));
    if let Some(after) = rest {
        let host = after.split(['/', '?', '#']).next().unwrap_or("");
        !host.is_empty()
    } else {
        false
    }
}

fn parse_fence_open(line: &str) -> Option<(char, usize)> {
    let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
    if leading_spaces > 3 {
        return None;
    }
    let rest = &line[leading_spaces..];
    let first = rest.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let fence_len = rest.bytes().take_while(|&b| b as char == first).count();
    if fence_len < 3 {
        return None;
    }
    let info = &rest[fence_len..];
    if first == '`' && info.contains('`') {
        return None;
    }
    Some((first, fence_len))
}

fn is_fence_close(line: &str, open_char: char, open_len: usize) -> bool {
    let leading_spaces = line.bytes().take_while(|&b| b == b' ').count();
    if leading_spaces > 3 {
        return false;
    }
    let rest = &line[leading_spaces..];
    let fence_len = rest.bytes().take_while(|&b| b as char == open_char).count();
    if fence_len < open_len {
        return false;
    }
    rest[fence_len..].chars().all(|c| c == ' ' || c == '\t')
}

/// Returns `true` when `cursor` lies inside an unclosed fenced code block.
pub fn is_inside_unclosed_code_fence(text: &str, cursor: usize) -> bool {
    let end = clamp_char_boundary(text, cursor);
    let before = &text[..end];
    let mut open: Option<(char, usize)> = None;
    for line in before.split('\n') {
        let clean = line.strip_suffix('\r').unwrap_or(line);
        if let Some((ch, len)) = open {
            if is_fence_close(clean, ch, len) {
                open = None;
            }
        } else if let Some(spec) = parse_fence_open(clean) {
            open = Some(spec);
        }
    }
    open.is_some()
}

fn split_leading_ws(line: &str) -> (&str, &str) {
    let idx = line
        .char_indices()
        .find(|(_, c)| *c != ' ' && *c != '\t')
        .map_or(line.len(), |(i, _)| i);
    (&line[..idx], &line[idx..])
}

fn parse_list_continuation(line_before_cursor: &str) -> Option<(&str, String, &str)> {
    let (indent, rest) = split_leading_ws(line_before_cursor);
    let bytes = rest.as_bytes();
    if bytes.len() >= 2 && matches!(bytes[0], b'-' | b'*' | b'+') && bytes[1] == b' ' {
        let marker_char = bytes[0] as char;
        let after = &rest[2..];
        if let Some(check_rest) = after
            .strip_prefix("[ ] ")
            .or_else(|| after.strip_prefix("[x] "))
            .or_else(|| after.strip_prefix("[X] "))
        {
            return Some((indent, format!("{marker_char} [ ] "), check_rest));
        }
        return Some((indent, format!("{marker_char} "), after));
    }
    let digits_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits_len > 0 && rest.len() >= digits_len.saturating_add(2) {
        let punct = rest.as_bytes()[digits_len];
        let space = rest.as_bytes()[digits_len.saturating_add(1)];
        if (punct == b'.' || punct == b')') && space == b' ' {
            let num: u64 = rest[..digits_len].parse().ok()?;
            let next_num = num.saturating_add(1);
            let after = &rest[digits_len.saturating_add(2)..];
            return Some((indent, format!("{next_num}{} ", punct as char), after));
        }
    }
    None
}

/// Continues code-fence indentation, bullet/checklist/ordered lists, or exits empty list markers.
pub fn apply_markdown_newline(text: &str, range: Range<usize>) -> Option<(String, Range<usize>)> {
    let start = clamp_char_boundary(text, range.start);
    let end = clamp_char_boundary(text, range.end.max(start));
    let line_start = text[..start].rfind('\n').map_or(0, |i| i.saturating_add(1));
    let line_before = &text[line_start..start];
    let line_end = text[end..]
        .find('\n')
        .map_or(text.len(), |rel| end.saturating_add(rel));
    let rest_of_line = &text[end..line_end];

    if is_inside_unclosed_code_fence(text, start) {
        let (indent, _) = split_leading_ws(line_before);
        let insert = format!("\n{indent}");
        let mut next = String::with_capacity(text.len().saturating_add(insert.len()));
        next.push_str(&text[..start]);
        next.push_str(&insert);
        next.push_str(&text[end..]);
        let cursor = start.saturating_add(insert.len());
        return Some((next, cursor..cursor));
    }

    let (indent, next_marker, after_marker) = parse_list_continuation(line_before)?;
    if start == end && after_marker.trim().is_empty() && rest_of_line.trim().is_empty() {
        let mut next = String::with_capacity(text.len());
        next.push_str(&text[..line_start]);
        next.push_str(&text[line_end..]);
        return Some((next, line_start..line_start));
    }

    let insert = format!("\n{indent}{next_marker}");
    let mut next = String::with_capacity(text.len().saturating_add(insert.len()));
    next.push_str(&text[..start]);
    next.push_str(&insert);
    next.push_str(&text[end..]);
    let cursor = start.saturating_add(insert.len());
    Some((next, cursor..cursor))
}

fn is_contextual_indent_line(line: &str) -> bool {
    let (_, rest) = split_leading_ws(line);
    if rest.starts_with('>') {
        return true;
    }
    let bytes = rest.as_bytes();
    if bytes.len() >= 2 && matches!(bytes[0], b'-' | b'*' | b'+') && bytes[1] == b' ' {
        return true;
    }
    let digits_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    digits_len > 0
        && rest.len() >= digits_len.saturating_add(2)
        && matches!(rest.as_bytes()[digits_len], b'.' | b')')
        && rest.as_bytes()[digits_len.saturating_add(1)] == b' '
}

/// Indents or outdents selected lines (or contextual list/quote/fence lines).
pub fn apply_markdown_indent(
    text: &str,
    range: Range<usize>,
    outdent: bool,
) -> Option<(String, Range<usize>)> {
    let start = clamp_char_boundary(text, range.start);
    let end = clamp_char_boundary(text, range.end.max(start));
    let has_selection = start != end;
    let block_start = text[..start].rfind('\n').map_or(0, |i| i.saturating_add(1));
    let effective_end = if has_selection && end > block_start && text.as_bytes()[end - 1] == b'\n' {
        end.saturating_sub(1)
    } else {
        end
    };
    let block_end = text[effective_end..]
        .find('\n')
        .map_or(text.len(), |rel| effective_end.saturating_add(rel));
    let block_text = &text[block_start..block_end];

    if !has_selection
        && !is_inside_unclosed_code_fence(text, start)
        && !is_contextual_indent_line(block_text)
    {
        return None;
    }

    let mut first_delta: isize = 0;
    let mut total_delta: isize = 0;
    let mut updated_lines = Vec::new();
    for (idx, line) in block_text.split('\n').enumerate() {
        if !outdent {
            if idx == 0 {
                first_delta = 2;
            }
            total_delta = total_delta.saturating_add(2);
            updated_lines.push(format!("  {line}"));
        } else if let Some(stripped) = line.strip_prefix("  ") {
            if idx == 0 {
                first_delta = -2;
            }
            total_delta = total_delta.saturating_sub(2);
            updated_lines.push(stripped.to_string());
        } else if let Some(stripped) = line.strip_prefix('\t').or_else(|| line.strip_prefix(' ')) {
            if idx == 0 {
                first_delta = -1;
            }
            total_delta = total_delta.saturating_sub(1);
            updated_lines.push(stripped.to_string());
        } else {
            updated_lines.push(line.to_string());
        }
    }

    if total_delta == 0 {
        return Some((text.to_string(), start..end));
    }

    let joined = updated_lines.join("\n");
    let mut next = String::with_capacity(
        text.len()
            .saturating_sub(block_text.len())
            .saturating_add(joined.len()),
    );
    next.push_str(&text[..block_start]);
    next.push_str(&joined);
    next.push_str(&text[block_end..]);

    let next_start_raw = (start as isize).saturating_add(first_delta);
    let next_start = (next_start_raw.max(block_start as isize) as usize).min(next.len());
    let next_end_raw = (end as isize).saturating_add(total_delta);
    let next_end = (next_end_raw.max(next_start as isize) as usize).min(next.len());
    let next_start = clamp_char_boundary(&next, next_start);
    let next_end = clamp_char_boundary(&next, next_end);
    Some((next, next_start..next_end))
}

fn count_trailing_byte(text: &str, byte: u8) -> usize {
    text.bytes().rev().take_while(|&b| b == byte).count()
}

fn count_leading_byte(text: &str, byte: u8) -> usize {
    text.bytes().take_while(|&b| b == byte).count()
}

fn toggle_wrap(
    text: &str,
    range: Range<usize>,
    prefix: &str,
    suffix: &str,
) -> (String, Range<usize>) {
    let start = clamp_char_boundary(text, range.start);
    let end = clamp_char_boundary(text, range.end.max(start));
    let before = &text[..start];
    let selected = &text[start..end];
    let after = &text[end..];

    let outer_wrapped = if prefix == "*" && suffix == "*" {
        count_trailing_byte(before, b'*') % 2 == 1 && count_leading_byte(after, b'*') % 2 == 1
    } else {
        before.ends_with(prefix) && after.starts_with(suffix)
    };
    if outer_wrapped {
        let mut next = String::with_capacity(text.len());
        next.push_str(&before[..before.len().saturating_sub(prefix.len())]);
        next.push_str(selected);
        next.push_str(&after[suffix.len()..]);
        let next_start = start.saturating_sub(prefix.len());
        return (next, next_start..next_start.saturating_add(selected.len()));
    }

    if selected.len() >= prefix.len().saturating_add(suffix.len())
        && selected.starts_with(prefix)
        && selected.ends_with(suffix)
    {
        let inner = &selected[prefix.len()..selected.len().saturating_sub(suffix.len())];
        let mut next = String::with_capacity(text.len());
        next.push_str(before);
        next.push_str(inner);
        next.push_str(after);
        return (next, start..start.saturating_add(inner.len()));
    }

    let mut next = String::with_capacity(
        text.len()
            .saturating_add(prefix.len())
            .saturating_add(suffix.len()),
    );
    next.push_str(before);
    next.push_str(prefix);
    next.push_str(selected);
    next.push_str(suffix);
    next.push_str(after);
    let next_start = start.saturating_add(prefix.len());
    (next, next_start..next_start.saturating_add(selected.len()))
}

/// Toggles Markdown wrapping for Bold, Italic, or inline/fenced Code.
pub fn apply_markdown_shortcut(
    text: &str,
    range: Range<usize>,
    shortcut: MarkdownShortcut,
) -> (String, Range<usize>) {
    match shortcut {
        MarkdownShortcut::Bold => toggle_wrap(text, range, "**", "**"),
        MarkdownShortcut::Italic => toggle_wrap(text, range, "*", "*"),
        MarkdownShortcut::Code => {
            let start = clamp_char_boundary(text, range.start);
            let end = clamp_char_boundary(text, range.end.max(start));
            if text[start..end].contains('\n') {
                toggle_wrap(text, range, "```\n", "\n```")
            } else {
                toggle_wrap(text, range, "`", "`")
            }
        }
    }
}

/// Wraps non-URL selected text in a Markdown link `[selected](url)` when pasting an HTTP(S) URL.
pub fn apply_markdown_paste_url(
    text: &str,
    range: Range<usize>,
    pasted: &str,
) -> Option<(String, Range<usize>)> {
    let start = clamp_char_boundary(text, range.start);
    let end = clamp_char_boundary(text, range.end.max(start));
    if start == end {
        return None;
    }
    let selected = &text[start..end];
    if selected.trim().is_empty() || is_valid_http_url(selected) {
        return None;
    }
    let trimmed_paste = pasted.trim();
    if !is_valid_http_url(trimmed_paste) {
        return None;
    }
    let replacement = format!("[{selected}]({trimmed_paste})");
    let mut next = String::with_capacity(text.len().saturating_add(replacement.len()));
    next.push_str(&text[..start]);
    next.push_str(&replacement);
    next.push_str(&text[end..]);
    let cursor = start.saturating_add(replacement.len());
    Some((next, cursor..cursor))
}

/// Returns `true` for app-global shortcuts (`Cmd+Q`, `Cmd+W`, `Cmd+R`, `Cmd+B`, `Cmd+Alt+B`,
/// `Cmd+K`, `Cmd+1`, `Cmd+2`, `Cmd+3`, `Cmd+,`) that `ComposerView::on_key_down` must let propagate
/// to GPUI's global keybindings and root shortcut dispatcher.
pub fn should_propagate_global_shortcut(
    key: &str,
    platform: bool,
    shift: bool,
    control: bool,
    alt: bool,
) -> bool {
    if !platform || shift || control {
        return false;
    }
    if alt {
        return key.eq_ignore_ascii_case("b");
    }
    matches!(
        key.to_ascii_lowercase().as_str(),
        "q" | "w" | "r" | "b" | "k" | "1" | "2" | "3" | ","
    )
}

/// Normalizes pasted or inserted text for single-line inputs by replacing line breaks with spaces.
pub fn normalize_single_line_paste(text: &str) -> String {
    text.replace("\r\n", " ").replace(['\r', '\n'], " ")
}

/// Pure decision produced for special navigation/action keys inside `ComposerView`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposerKeyAction {
    /// Let macOS IME or subsequent key handlers process the event without stopping propagation.
    Ignore,
    /// Consume the key event as a no-op (e.g., `Shift+Enter` when `single_line` is enabled).
    ConsumeNoOp,
    InsertNewline,
    Submit,
    Escape,
    Navigate(i32),
    /// Confirm the highlighted `@` mention popup item (Enter/Tab while captured).
    PopupConfirm,
}

/// Pure, GPU-free key routing helper that enforces IME composition guards,
/// single-line newline rules, and optional `@` mention popup capture.
///
/// When `popup_capture` is set (and not composing IME), Up/Down route to
/// `on_navigate`, Escape to `on_escape`, and Enter/Tab confirm the popup item
/// via `PopupConfirm` instead of submitting the prompt.
#[allow(clippy::too_many_arguments)]
pub fn resolve_composer_key_action(
    key: &str,
    platform: bool,
    shift: bool,
    control: bool,
    alt: bool,
    single_line: bool,
    is_composing_ime: bool,
    has_on_escape: bool,
    has_on_navigate: bool,
    popup_capture: bool,
    has_on_popup_confirm: bool,
) -> ComposerKeyAction {
    if is_composing_ime || platform || control || alt {
        return ComposerKeyAction::Ignore;
    }

    if popup_capture {
        match key {
            "up" if !shift && has_on_navigate => return ComposerKeyAction::Navigate(-1),
            "down" if !shift && has_on_navigate => return ComposerKeyAction::Navigate(1),
            "escape" if !shift && has_on_escape => return ComposerKeyAction::Escape,
            "enter" | "tab" if !shift && has_on_popup_confirm => {
                return ComposerKeyAction::PopupConfirm;
            }
            _ => {}
        }
    }

    match key {
        "enter" if shift => {
            if single_line {
                ComposerKeyAction::ConsumeNoOp
            } else {
                ComposerKeyAction::InsertNewline
            }
        }
        "enter" => ComposerKeyAction::Submit,
        "escape" if !shift && has_on_escape => ComposerKeyAction::Escape,
        "up" if single_line && !shift && has_on_navigate => ComposerKeyAction::Navigate(-1),
        "down" if single_line && !shift && has_on_navigate => ComposerKeyAction::Navigate(1),
        _ => ComposerKeyAction::Ignore,
    }
}

/// Returns `true` for key actions that must not re-fire on OS key auto-repeat
/// (`KeyDownEvent::is_held`), preventing duplicate submits or popup confirms.
pub fn should_ignore_held_key_action(action: ComposerKeyAction, is_held: bool) -> bool {
    is_held
        && matches!(
            action,
            ComposerKeyAction::Submit | ComposerKeyAction::PopupConfirm
        )
}

struct LineXLookup {
    positions: Vec<(usize, f32)>,
    line_width: f32,
}

impl LineXLookup {
    fn from_layout(layout: &LineLayout) -> Self {
        let mut positions = Vec::new();
        let mut needs_sort = false;
        let mut prev_idx: Option<usize> = None;
        for run in &layout.runs {
            for glyph in &run.glyphs {
                let x = f32::from(glyph.position.x);
                if let Some(prev) = prev_idx
                    && glyph.index < prev
                {
                    needs_sort = true;
                }
                prev_idx = Some(glyph.index);
                positions.push((glyph.index, x));
            }
        }
        if needs_sort {
            positions.sort_by_key(|&(idx, _)| idx);
            positions.dedup_by_key(|entry| entry.0);
        }
        Self {
            positions,
            line_width: f32::from(layout.width),
        }
    }

    fn x_for_byte(&self, byte_index: usize) -> f32 {
        let idx = self
            .positions
            .partition_point(|&(glyph_idx, _)| glyph_idx < byte_index);
        self.positions.get(idx).map_or(self.line_width, |&(_, x)| x)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InlineMentionKind {
    Skill,
    Agent,
    File,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineMentionSpan {
    pub range: Range<usize>,
    pub kind: InlineMentionKind,
}

fn is_inline_skill_name_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | ':' | '-')
}

fn is_inline_at_token_char(ch: char) -> bool {
    ch.is_alphanumeric() || matches!(ch, '_' | ':' | '-' | '.' | '/')
}

/// Scans `content` for inline mention tokens (`/skill` at line start, `$skill`, `@agent`,
/// `@subagent`, `@path/file`) outside inline code spans, fenced code blocks, and emails.
pub fn find_inline_mention_spans(content: &str) -> Vec<InlineMentionSpan> {
    if content.is_empty()
        || (!content.contains('@') && !content.contains('/') && !content.contains('$'))
    {
        return Vec::new();
    }
    let excluded = crate::attachment_state::find_excluded_code_ranges(content);
    let in_excluded = |idx: usize| excluded.iter().any(|r| r.contains(&idx));
    let mut spans: Vec<InlineMentionSpan> = Vec::new();

    // 1. Line-start `/skill-name` (must be followed by whitespace or end-of-line).
    for line_range in line_byte_ranges(content) {
        let line = &content[line_range.start..line_range.end];
        let ws = line
            .char_indices()
            .find(|(_, c)| *c != ' ' && *c != '\t')
            .map_or(line.len(), |(i, _)| i);
        let tok_start = line_range.start.saturating_add(ws);
        if tok_start >= line_range.end || in_excluded(tok_start) {
            continue;
        }
        let rest = &content[tok_start..line_range.end];
        if let Some(after_slash) = rest.strip_prefix('/')
            && after_slash
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic())
        {
            let name_len = after_slash
                .char_indices()
                .find(|(_, c)| !is_inline_skill_name_char(*c))
                .map_or(after_slash.len(), |(i, _)| i);
            let tok_end = tok_start.saturating_add(1).saturating_add(name_len);
            let valid_end = tok_end == line_range.end
                || content[tok_end..]
                    .chars()
                    .next()
                    .is_some_and(char::is_whitespace);
            if valid_end {
                spans.push(InlineMentionSpan {
                    range: tok_start..tok_end,
                    kind: InlineMentionKind::Skill,
                });
            }
        }
    }

    // 2. Inline `$skill-name` and `@agent` / `@subagent` / `@file` tokens.
    let mut i = 0usize;
    while i < content.len() {
        let Some(ch) = content[i..].chars().next() else {
            break;
        };
        if (ch == '$' || ch == '@')
            && !in_excluded(i)
            && crate::attachment_state::is_valid_preceding_boundary(content, i)
        {
            let after = i.saturating_add(ch.len_utf8());
            if ch == '$' {
                let tail = &content[after..];
                if tail.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
                    let len = tail
                        .char_indices()
                        .find(|(_, c)| !is_inline_skill_name_char(*c))
                        .map_or(tail.len(), |(idx, _)| idx);
                    let end = after.saturating_add(len);
                    let valid_end = content[end..]
                        .chars()
                        .next()
                        .is_none_or(|c| !c.is_alphanumeric() && c != '_' && c != '/');
                    if valid_end {
                        spans.push(InlineMentionSpan {
                            range: i..end,
                            kind: InlineMentionKind::Skill,
                        });
                        i = end;
                        continue;
                    }
                }
            } else {
                let tail = &content[after..];
                let mut len = tail
                    .char_indices()
                    .find(|(_, c)| !is_inline_at_token_char(*c))
                    .map_or(tail.len(), |(idx, _)| idx);
                // Strip trailing sentence punctuation (`.`) from `@token.`
                while len > 0 && tail[..len].ends_with('.') {
                    len = len.saturating_sub(1);
                }
                if len > 0 {
                    let token_body = &tail[..len];
                    let has_alnum = token_body.chars().any(char::is_alphanumeric);
                    if has_alnum {
                        let end = after.saturating_add(len);
                        let kind = if token_body.contains('/') || token_body.contains('.') {
                            InlineMentionKind::File
                        } else {
                            InlineMentionKind::Agent
                        };
                        spans.push(InlineMentionSpan {
                            range: i..end,
                            kind,
                        });
                        i = end;
                        continue;
                    }
                }
            }
        }
        i = i.saturating_add(ch.len_utf8());
    }

    if spans.len() > 1 {
        spans.sort_by_key(|s| (s.range.start, std::cmp::Reverse(s.range.end)));
        let mut deduped: Vec<InlineMentionSpan> = Vec::with_capacity(spans.len());
        for span in spans {
            if deduped
                .last()
                .is_none_or(|prev| span.range.start >= prev.range.end)
            {
                deduped.push(span);
            }
        }
        spans = deduped;
    }
    spans
}

fn build_styled_line_runs(
    line_range: &Range<usize>,
    line_len: usize,
    marked_range: Option<&Range<usize>>,
    highlights: &[InlineMentionSpan],
    theme: &ComposerTheme,
    font: &Font,
    text_color: Hsla,
) -> Vec<TextRun> {
    if line_len == 0 {
        return Vec::new();
    }
    let base_run = TextRun {
        len: line_len,
        font: font.clone(),
        color: text_color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };

    let marked_local = marked_range.and_then(|m| {
        let s = m
            .start
            .max(line_range.start)
            .min(line_range.end)
            .saturating_sub(line_range.start);
        let e = m
            .end
            .min(line_range.end)
            .max(line_range.start)
            .saturating_sub(line_range.start);
        (s < e).then_some(s..e)
    });

    let mut local_highlights: Vec<(Range<usize>, InlineMentionKind)> = Vec::new();
    for h in highlights {
        if h.range.end <= line_range.start || h.range.start >= line_range.end {
            continue;
        }
        let s = h
            .range
            .start
            .max(line_range.start)
            .saturating_sub(line_range.start);
        let e = h
            .range
            .end
            .min(line_range.end)
            .saturating_sub(line_range.start);
        if s < e {
            local_highlights.push((s..e, h.kind));
        }
    }

    if marked_local.is_none() && local_highlights.is_empty() {
        return vec![base_run];
    }

    let mut cuts = vec![0usize, line_len];
    if let Some(ref m) = marked_local {
        cuts.push(m.start);
        cuts.push(m.end);
    }
    for (r, _) in &local_highlights {
        cuts.push(r.start);
        cuts.push(r.end);
    }
    cuts.sort_unstable();
    cuts.dedup();

    let mut runs = Vec::with_capacity(cuts.len());
    for pair in cuts.windows(2) {
        let seg_start = pair[0];
        let seg_end = pair[1];
        if seg_start >= seg_end {
            continue;
        }
        let hl_kind = local_highlights
            .iter()
            .find(|(r, _)| seg_start >= r.start && seg_end <= r.end)
            .map(|(_, k)| *k);
        let is_marked = marked_local
            .as_ref()
            .is_some_and(|m| seg_start >= m.start && seg_end <= m.end);

        let (color, background_color) = match hl_kind {
            Some(InlineMentionKind::Skill) => (
                Hsla::from(theme.mention_skill_fg),
                Some(Hsla::from(theme.mention_skill_bg)),
            ),
            Some(InlineMentionKind::Agent) => (
                Hsla::from(theme.mention_agent_fg),
                Some(Hsla::from(theme.mention_agent_bg)),
            ),
            Some(InlineMentionKind::File) => (
                Hsla::from(theme.mention_file_fg),
                Some(Hsla::from(theme.mention_file_bg)),
            ),
            None => (text_color, None),
        };
        let underline = is_marked.then(|| UnderlineStyle {
            color: Some(color),
            thickness: px(1.0),
            wavy: false,
        });
        runs.push(TextRun {
            len: seg_end.saturating_sub(seg_start),
            font: font.clone(),
            color,
            background_color,
            underline,
            strikethrough: None,
        });
    }
    runs
}

fn build_marked_line_runs(
    line_range: &Range<usize>,
    line_len: usize,
    marked_range: Option<&Range<usize>>,
    font: &Font,
    text_color: Hsla,
) -> Vec<TextRun> {
    build_styled_line_runs(
        line_range,
        line_len,
        marked_range,
        &[],
        &ComposerTheme::default(),
        font,
        text_color,
    )
}

fn effective_wrap_max_width(wrap_width: Option<Pixels>) -> Option<f32> {
    wrap_width.map(|w| (f32::from(w) - 2.0).max(1.0))
}

fn compute_wrapped_spans_with_window(
    content: &str,
    marked_range: Option<&Range<usize>>,
    font: &Font,
    font_size: Pixels,
    text_color: Hsla,
    wrap_width: Option<Pixels>,
    window: &Window,
) -> Vec<VisualLineSpan> {
    let max_width = effective_wrap_max_width(wrap_width);
    let text_system = window.text_system();
    let mut spans = Vec::new();
    for logical_range in line_byte_ranges(content) {
        let line_slice = &content[logical_range.start..logical_range.end];
        let Some(max_w) = max_width else {
            spans.push(VisualLineSpan {
                range: logical_range,
                is_soft_wrapped_end: false,
            });
            continue;
        };
        if line_slice.is_empty() {
            spans.push(VisualLineSpan {
                range: logical_range,
                is_soft_wrapped_end: false,
            });
            continue;
        }
        let runs = build_marked_line_runs(
            &logical_range,
            line_slice.len(),
            marked_range,
            font,
            text_color,
        );
        let layout = text_system.layout_line(line_slice, font_size, &runs, None);
        if f32::from(layout.width) <= max_w {
            spans.push(VisualLineSpan {
                range: logical_range,
                is_soft_wrapped_end: false,
            });
            continue;
        }
        let lookup = LineXLookup::from_layout(&layout);
        let sub_ranges = wrap_logical_line_ranges(line_slice, max_w, |b| lookup.x_for_byte(b));
        let sub_count = sub_ranges.len();
        for (sub_idx, sub) in sub_ranges.into_iter().enumerate() {
            spans.push(VisualLineSpan {
                range: logical_range.start.saturating_add(sub.start)
                    ..logical_range.start.saturating_add(sub.end),
                is_soft_wrapped_end: sub_idx.saturating_add(1) < sub_count,
            });
        }
    }
    spans
}

fn compute_wrapped_placeholder_lines(
    placeholder: &str,
    font: &Font,
    font_size: Pixels,
    placeholder_color: Hsla,
    wrap_width: Option<Pixels>,
    window: &Window,
) -> Vec<SharedString> {
    let clean = placeholder.replace(['\r', '\n'], " ");
    if clean.is_empty() {
        return vec![SharedString::from("")];
    }
    let Some(max_w) = effective_wrap_max_width(wrap_width) else {
        return vec![SharedString::from(clean)];
    };
    let runs = vec![TextRun {
        len: clean.len(),
        font: font.clone(),
        color: placeholder_color,
        background_color: None,
        underline: None,
        strikethrough: None,
    }];
    let layout = window
        .text_system()
        .layout_line(&clean, font_size, &runs, None);
    if f32::from(layout.width) <= max_w {
        return vec![SharedString::from(clean)];
    }
    let lookup = LineXLookup::from_layout(&layout);
    let sub_ranges = wrap_logical_line_ranges(&clean, max_w, |b| lookup.x_for_byte(b));
    sub_ranges
        .into_iter()
        .map(|r| SharedString::from(clean[r].to_owned()))
        .collect()
}

struct LayoutLine {
    range: Range<usize>,
    is_soft_wrapped_end: bool,
    shaped: ShapedLine,
    top: Pixels,
    height: Pixels,
}

impl LayoutLine {
    fn span(&self) -> VisualLineSpan {
        VisualLineSpan {
            range: self.range.clone(),
            is_soft_wrapped_end: self.is_soft_wrapped_end,
        }
    }
}

/// GPUI text input view backed by `ComposerState` and macOS IME (`EntityInputHandler`).
pub struct ComposerView {
    state: ComposerState,
    placeholder: SharedString,
    disabled: bool,
    single_line: bool,
    borderless: bool,
    allow_empty_submit: bool,
    clear_on_submit: bool,
    theme: ComposerTheme,
    focus_handle: FocusHandle,
    scroll_handle: ScrollHandle,
    reveal_cursor_on_paint: bool,
    vertical_cursor_x: Option<Pixels>,
    content_revision: u64,
    last_layout_revision: u64,
    on_submit: SubmitCallback,
    on_escape: Option<EscapeCallback>,
    on_navigate: Option<NavigateCallback>,
    on_tab: Option<TabCallback>,
    on_right_at_end: Option<EscapeCallback>,
    on_left_capture: Option<EscapeCallback>,
    capture_left_arrow: bool,
    on_popup_confirm: Option<EscapeCallback>,
    on_paste_image: Option<PasteImageCallback>,
    popup_capture: bool,
    markdown_editing: bool,
    highlight_mentions: bool,
    last_lines: Vec<LayoutLine>,
    last_bounds: Option<Bounds<Pixels>>,
    last_line_height: Option<Pixels>,
    is_selecting: bool,
}

impl ComposerView {
    pub fn new(
        placeholder: impl Into<SharedString>,
        on_submit: impl Fn(String, &mut Window, &mut App) + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            state: ComposerState::new(),
            placeholder: placeholder.into(),
            disabled: false,
            single_line: false,
            borderless: false,
            allow_empty_submit: false,
            clear_on_submit: true,
            theme: ComposerTheme::default(),
            focus_handle: cx.focus_handle(),
            scroll_handle: ScrollHandle::new(),
            reveal_cursor_on_paint: false,
            vertical_cursor_x: None,
            content_revision: 0,
            last_layout_revision: 0,
            on_submit: Rc::new(on_submit),
            on_escape: None,
            on_navigate: None,
            on_tab: None,
            on_right_at_end: None,
            on_left_capture: None,
            capture_left_arrow: false,
            on_popup_confirm: None,
            on_paste_image: None,
            popup_capture: false,
            markdown_editing: false,
            highlight_mentions: false,
            last_lines: Vec::new(),
            last_bounds: None,
            last_line_height: None,
            is_selecting: false,
        }
    }

    fn mark_content_changed(&mut self) {
        self.content_revision = self.content_revision.wrapping_add(1);
        self.reveal_cursor_on_paint = true;
        self.vertical_cursor_x = None;
    }

    fn mark_cursor_moved(&mut self, preserve_vertical_x: bool) {
        self.reveal_cursor_on_paint = true;
        if !preserve_vertical_x {
            self.vertical_cursor_x = None;
        }
    }

    fn vertical_padding(&self) -> (Pixels, Pixels) {
        if self.single_line && self.borderless {
            (px(2.0), px(2.0))
        } else if self.single_line {
            (px(5.0), px(5.0))
        } else if self.borderless {
            (px(12.0), px(4.0))
        } else {
            (px(8.0), px(8.0))
        }
    }

    fn move_cursor_vertical(&mut self, delta: i32) {
        let sel = self.state.selected_range();
        if !sel.is_empty() {
            if delta < 0 {
                self.state.move_up();
            } else {
                self.state.move_down();
            }
            self.mark_cursor_moved(false);
            return;
        }
        if self.content_revision != self.last_layout_revision || self.last_lines.is_empty() {
            if delta < 0 {
                self.state.move_up();
            } else {
                self.state.move_down();
            }
            self.mark_cursor_moved(false);
            return;
        }

        let spans: Vec<VisualLineSpan> = self.last_lines.iter().map(LayoutLine::span).collect();
        let cursor = self.state.cursor_offset();
        let Some(cur_idx) = visual_line_index_for_offset(&spans, cursor) else {
            self.mark_cursor_moved(false);
            return;
        };

        let cur_line = &self.last_lines[cur_idx];
        let local_cursor = cursor.saturating_sub(cur_line.range.start);
        let target_x = self
            .vertical_cursor_x
            .unwrap_or_else(|| cur_line.shaped.x_for_index(local_cursor));

        let next_idx = if delta < 0 {
            if cur_idx == 0 {
                self.state.set_cursor_offset(0);
                self.mark_cursor_moved(false);
                return;
            }
            cur_idx.saturating_sub(1)
        } else {
            let last_idx = self.last_lines.len().saturating_sub(1);
            if cur_idx >= last_idx {
                self.state.set_cursor_offset(self.state.content().len());
                self.mark_cursor_moved(false);
                return;
            }
            cur_idx.saturating_add(1)
        };

        let target_line = &self.last_lines[next_idx];
        let target_span = target_line.span();
        let target_len = target_line
            .range
            .end
            .saturating_sub(target_line.range.start);
        let local_utf8 = target_line
            .shaped
            .closest_index_for_x(target_x)
            .min(target_len);
        let candidate = target_line.range.start.saturating_add(local_utf8);
        let next_offset =
            clamp_offset_for_visual_line(self.state.content(), &target_span, candidate);
        self.state.set_cursor_offset(next_offset);
        self.vertical_cursor_x = Some(target_x);
        self.mark_cursor_moved(true);
    }

    pub fn set_single_line(&mut self, single_line: bool) {
        self.single_line = single_line;
        if single_line && self.state.content().contains(['\r', '\n']) {
            let normalized = normalize_single_line_paste(self.state.content());
            self.state.set_text(normalized);
            self.mark_content_changed();
        }
    }

    pub fn set_on_escape(&mut self, cb: impl Fn(&mut Window, &mut App) + 'static) {
        self.on_escape = Some(Rc::new(cb));
    }

    pub fn set_on_navigate(&mut self, cb: impl Fn(i32, &mut Window, &mut App) + 'static) {
        self.on_navigate = Some(Rc::new(cb));
    }

    /// Registers a `Tab`/`Shift+Tab` callback fired when popup capture is inactive.
    pub fn set_on_tab(&mut self, cb: impl Fn(bool, &mut Window, &mut App) + 'static) {
        self.on_tab = Some(Rc::new(cb));
    }

    /// Registers an `ArrowRight` callback fired when the caret is at the end of the text.
    pub fn set_on_right_at_end(&mut self, cb: impl Fn(&mut Window, &mut App) + 'static) {
        self.on_right_at_end = Some(Rc::new(cb));
    }

    /// Registers an `ArrowLeft` callback fired when `set_capture_left_arrow(true)` is active.
    pub fn set_on_left_capture(&mut self, cb: impl Fn(&mut Window, &mut App) + 'static) {
        self.on_left_capture = Some(Rc::new(cb));
    }

    /// Enables/disables capturing unmodified `ArrowLeft` for external pane navigation.
    pub fn set_capture_left_arrow(&mut self, capture: bool) {
        self.capture_left_arrow = capture;
    }

    /// Enables or disables smart Markdown editing shortcuts and URL link pasting.
    pub fn set_markdown_editing(&mut self, enabled: bool) {
        self.markdown_editing = enabled;
    }

    /// Enables or disables inline color highlighting for `/skill`, `$skill`, `@agent`, and `@file`.
    pub fn set_highlight_mentions(&mut self, enabled: bool) {
        self.highlight_mentions = enabled;
    }

    /// Registers the `@` mention popup confirm callback (Enter/Tab while captured).
    pub fn set_on_popup_confirm(&mut self, cb: impl Fn(&mut Window, &mut App) + 'static) {
        self.on_popup_confirm = Some(Rc::new(cb));
    }

    /// Enables/disables `@` mention popup key capture (Up/Down/Esc/Enter/Tab).
    pub fn set_popup_capture(&mut self, active: bool) {
        self.popup_capture = active;
    }

    /// Registers the clipboard-image paste callback fired on `Cmd+V` when the
    /// clipboard carries no text but does carry an image.
    pub fn set_on_paste_image(&mut self, cb: impl Fn(Image, &mut Window, &mut App) + 'static) {
        self.on_paste_image = Some(Rc::new(cb));
    }

    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        self.state.select_all();
        cx.notify();
    }

    pub fn set_allow_empty_submit(&mut self, allow: bool) {
        self.allow_empty_submit = allow;
    }

    pub fn set_clear_on_submit(&mut self, clear: bool) {
        self.clear_on_submit = clear;
    }

    pub fn set_theme(&mut self, theme: ComposerTheme) {
        if self.theme != theme {
            self.theme = theme;
        }
    }

    pub fn set_borderless(&mut self, borderless: bool) {
        self.borderless = borderless;
    }

    pub fn set_disabled(
        &mut self,
        disabled: bool,
        placeholder: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.disabled = disabled;
        self.placeholder = placeholder.into();
        if disabled {
            self.state.unmark_text();
        }
        cx.notify();
    }

    pub fn restore_text(&mut self, text: String, cx: &mut Context<Self>) {
        let normalized = if self.single_line {
            normalize_single_line_paste(&text)
        } else {
            text
        };
        self.state.set_text(normalized);
        self.mark_content_changed();
        cx.notify();
    }

    fn normalize_inserted_text(&self, text: &str) -> String {
        if self.single_line {
            normalize_single_line_paste(text)
        } else {
            text.replace("\r\n", "\n").replace('\r', "\n")
        }
    }

    pub fn content(&self) -> &str {
        self.state.content()
    }

    /// UTF-8 byte offset of the composer cursor.
    pub fn cursor_offset(&self) -> usize {
        self.state.cursor_offset()
    }

    /// Replaces a UTF-8 byte range (e.g. an `@query` mention) and repositions the
    /// cursor without clearing scroll position or focus.
    pub fn replace_byte_range(
        &mut self,
        range: Range<usize>,
        replacement: &str,
        new_cursor: Option<usize>,
        cx: &mut Context<Self>,
    ) {
        self.state
            .replace_byte_range(range, replacement, new_cursor);
        self.mark_content_changed();
        cx.notify();
    }

    pub fn insert_skill_command(&mut self, skill_name: &str, cx: &mut Context<Self>) {
        self.state.insert_skill_command(skill_name);
        self.mark_content_changed();
        cx.notify();
    }

    pub fn take_trimmed_prompt(&mut self, cx: &mut Context<Self>) -> Option<String> {
        let prompt = self.state.take_trimmed_prompt();
        if prompt.is_some() {
            self.mark_content_changed();
            cx.notify();
        }
        prompt
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus_handle
    }

    pub fn is_composing_ime(&self) -> bool {
        self.state.is_composing_ime()
    }

    pub fn selected_text(&self) -> &str {
        self.state.selected_text()
    }

    fn byte_index_for_point(&self, target: Point<Pixels>) -> Option<usize> {
        let bounds = self.last_bounds?;
        if !bounds.contains(&target) {
            return None;
        }
        if self.state.is_empty() || self.last_lines.is_empty() {
            return Some(0);
        }

        let line = self
            .last_lines
            .iter()
            .find(|line| target.y >= line.top && target.y < line.top + line.height)
            .or_else(|| {
                if target.y < bounds.top() {
                    self.last_lines.first()
                } else {
                    self.last_lines.last()
                }
            })?;

        let local_x = (target.x - bounds.left()).max(px(0.0));
        let line_len = line.range.end.saturating_sub(line.range.start);
        let local_utf8 = line.shaped.closest_index_for_x(local_x).min(line_len);
        let candidate = line.range.start.saturating_add(local_utf8);
        Some(clamp_offset_for_visual_line(
            self.state.content(),
            &line.span(),
            candidate,
        ))
    }

    fn byte_index_for_drag_point(&self, target: Point<Pixels>) -> Option<usize> {
        let bounds = self.last_bounds?;
        if self.state.is_empty() || self.last_lines.is_empty() {
            return Some(0);
        }

        let line = if target.y < bounds.top() {
            self.last_lines.first()?
        } else if target.y >= bounds.bottom() {
            self.last_lines.last()?
        } else {
            self.last_lines
                .iter()
                .find(|line| target.y >= line.top && target.y < line.top + line.height)
                .or_else(|| {
                    if target.y < self.last_lines[0].top {
                        self.last_lines.first()
                    } else {
                        self.last_lines.last()
                    }
                })?
        };

        let local_x = (target.x - bounds.left()).max(px(0.0));
        let line_len = line.range.end.saturating_sub(line.range.start);
        let local_utf8 = line.shaped.closest_index_for_x(local_x).min(line_len);
        let candidate = line.range.start.saturating_add(local_utf8);
        Some(clamp_offset_for_visual_line(
            self.state.content(),
            &line.span(),
            candidate,
        ))
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle);
        if self.disabled {
            return;
        }
        let Some(idx) = self
            .byte_index_for_point(event.position)
            .or_else(|| self.byte_index_for_drag_point(event.position))
        else {
            return;
        };

        match event.click_count {
            2 => {
                self.state.select_word_at(idx);
                self.is_selecting = false;
            }
            c if c >= 3 => {
                self.state.select_line_at(idx);
                self.is_selecting = false;
            }
            _ if event.modifiers.shift => {
                self.state.set_cursor_offset_extending(idx);
                self.is_selecting = true;
            }
            _ => {
                self.state.set_cursor_offset(idx);
                self.is_selecting = true;
            }
        }
        self.mark_cursor_moved(false);
        cx.notify();
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_selecting || self.disabled {
            return;
        }
        if event.pressed_button != Some(MouseButton::Left) {
            self.is_selecting = false;
            return;
        }
        let Some(idx) = self.byte_index_for_drag_point(event.position) else {
            return;
        };
        let prev = self.state.selected_range();
        self.state.set_cursor_offset_extending(idx);
        if self.state.selected_range() != prev {
            self.mark_cursor_moved(false);
            cx.notify();
        }
    }

    fn on_mouse_up(
        &mut self,
        _event: &MouseUpEvent,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.is_selecting = false;
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let not_composing = !self.state.is_composing_ime();
        let cmd_only = mods.platform && !mods.shift && !mods.control && !mods.alt;

        // In markdown editors, Cmd+B formats Bold ONLY when text is selected;
        // otherwise it propagates to ToggleSidebar as usual.
        if self.markdown_editing
            && !self.single_line
            && not_composing
            && cmd_only
            && key.eq_ignore_ascii_case("b")
            && !self.state.selected_text().is_empty()
        {
            let (next, rng) = apply_markdown_shortcut(
                self.state.content(),
                self.state.selected_range(),
                MarkdownShortcut::Bold,
            );
            self.state.apply_buffer_edit(next, rng);
            self.mark_content_changed();
            cx.notify();
            cx.stop_propagation();
            return;
        }

        if should_propagate_global_shortcut(key, mods.platform, mods.shift, mods.control, mods.alt)
        {
            return;
        }

        if self.disabled {
            return;
        }

        let no_cmd_ctrl_alt = !mods.platform && !mods.control && !mods.alt;

        if self.markdown_editing && !self.single_line && not_composing {
            let cmd_shift = mods.platform && mods.shift && !mods.control && !mods.alt;
            if cmd_shift && key.eq_ignore_ascii_case("b") {
                let (next, rng) = apply_markdown_shortcut(
                    self.state.content(),
                    self.state.selected_range(),
                    MarkdownShortcut::Bold,
                );
                self.state.apply_buffer_edit(next, rng);
                self.mark_content_changed();
                cx.notify();
                cx.stop_propagation();
                return;
            }
            if cmd_only && (key.eq_ignore_ascii_case("i") || key.eq_ignore_ascii_case("e")) {
                let shortcut = if key.eq_ignore_ascii_case("i") {
                    MarkdownShortcut::Italic
                } else {
                    MarkdownShortcut::Code
                };
                let (next, rng) = apply_markdown_shortcut(
                    self.state.content(),
                    self.state.selected_range(),
                    shortcut,
                );
                self.state.apply_buffer_edit(next, rng);
                self.mark_content_changed();
                cx.notify();
                cx.stop_propagation();
                return;
            }
            if key == "tab"
                && no_cmd_ctrl_alt
                && !self.popup_capture
                && let Some((next, rng)) = apply_markdown_indent(
                    self.state.content(),
                    self.state.selected_range(),
                    mods.shift,
                )
            {
                self.state.apply_buffer_edit(next, rng);
                self.mark_content_changed();
                cx.notify();
                cx.stop_propagation();
                return;
            }
            if key == "enter"
                && no_cmd_ctrl_alt
                && !mods.shift
                && !self.popup_capture
                && is_inside_unclosed_code_fence(self.state.content(), self.state.cursor_offset())
                && let Some((next, rng)) =
                    apply_markdown_newline(self.state.content(), self.state.selected_range())
            {
                self.state.apply_buffer_edit(next, rng);
                self.mark_content_changed();
                cx.notify();
                cx.stop_propagation();
                return;
            }
        }

        if key == "tab"
            && no_cmd_ctrl_alt
            && !self.popup_capture
            && not_composing
            && let Some(on_tab) = self.on_tab.clone()
        {
            let shift = mods.shift;
            window.defer(cx, move |window, cx| {
                on_tab(shift, window, cx);
            });
            cx.stop_propagation();
            return;
        }

        let key_action = resolve_composer_key_action(
            key,
            mods.platform,
            mods.shift,
            mods.control,
            mods.alt,
            self.single_line,
            !not_composing,
            self.on_escape.is_some(),
            self.on_navigate.is_some(),
            self.popup_capture,
            self.on_popup_confirm.is_some(),
        );
        if should_ignore_held_key_action(key_action, event.is_held) {
            cx.stop_propagation();
            return;
        }
        match key_action {
            ComposerKeyAction::ConsumeNoOp => {
                cx.stop_propagation();
                return;
            }
            ComposerKeyAction::InsertNewline => {
                if self.markdown_editing
                    && !self.single_line
                    && let Some((next, rng)) =
                        apply_markdown_newline(self.state.content(), self.state.selected_range())
                {
                    self.state.apply_buffer_edit(next, rng);
                } else {
                    self.state.insert_newline();
                }
                self.mark_content_changed();
                cx.notify();
                cx.stop_propagation();
                return;
            }
            ComposerKeyAction::Submit => {
                let maybe_prompt = if self.clear_on_submit && !self.allow_empty_submit {
                    self.take_trimmed_prompt(cx)
                } else {
                    let had_content = !self.state.is_empty();
                    let prompt = self
                        .state
                        .resolve_submit_prompt(self.allow_empty_submit, self.clear_on_submit);
                    if self.clear_on_submit && had_content {
                        self.mark_content_changed();
                        cx.notify();
                    }
                    prompt
                };
                if let Some(prompt) = maybe_prompt {
                    let on_submit = self.on_submit.clone();
                    window.defer(cx, move |window, cx| {
                        on_submit(prompt, window, cx);
                    });
                }
                cx.stop_propagation();
                return;
            }
            ComposerKeyAction::Escape => {
                if let Some(on_escape) = self.on_escape.clone() {
                    window.defer(cx, move |window, cx| {
                        on_escape(window, cx);
                    });
                }
                cx.stop_propagation();
                return;
            }
            ComposerKeyAction::Navigate(delta) => {
                if let Some(on_navigate) = self.on_navigate.clone() {
                    window.defer(cx, move |window, cx| {
                        on_navigate(delta, window, cx);
                    });
                }
                cx.stop_propagation();
                return;
            }
            ComposerKeyAction::PopupConfirm => {
                if let Some(on_popup_confirm) = self.on_popup_confirm.clone() {
                    window.defer(cx, move |window, cx| {
                        on_popup_confirm(window, cx);
                    });
                }
                cx.stop_propagation();
                return;
            }
            ComposerKeyAction::Ignore => {}
        }

        match key {
            "backspace" if no_cmd_ctrl_alt && !mods.shift && not_composing => {
                self.state.backspace();
                self.mark_content_changed();
                cx.notify();
                cx.stop_propagation();
            }
            "delete" if no_cmd_ctrl_alt && !mods.shift && not_composing => {
                self.state.delete_forward();
                self.mark_content_changed();
                cx.notify();
                cx.stop_propagation();
            }
            "left" if !mods.control && not_composing => {
                if !mods.shift
                    && !mods.platform
                    && !mods.alt
                    && self.capture_left_arrow
                    && let Some(on_left_capture) = self.on_left_capture.clone()
                {
                    window.defer(cx, move |window, cx| {
                        on_left_capture(window, cx);
                    });
                    cx.stop_propagation();
                    return;
                }
                if mods.shift {
                    if mods.platform {
                        self.state.extend_selection_home();
                    } else if mods.alt {
                        self.state.extend_selection_word_left();
                    } else {
                        self.state.extend_selection_left();
                    }
                } else if mods.platform {
                    self.state.move_home();
                } else if mods.alt {
                    self.state.move_word_left();
                } else {
                    self.state.move_left();
                }
                self.mark_cursor_moved(false);
                cx.notify();
                cx.stop_propagation();
            }
            "right" if !mods.control && not_composing => {
                if !mods.shift
                    && !mods.platform
                    && !mods.alt
                    && self.state.selected_range().is_empty()
                    && self.state.cursor_offset() == self.state.content().len()
                    && let Some(on_right_at_end) = self.on_right_at_end.clone()
                {
                    window.defer(cx, move |window, cx| {
                        on_right_at_end(window, cx);
                    });
                    cx.stop_propagation();
                    return;
                }
                if mods.shift {
                    if mods.platform {
                        self.state.extend_selection_end();
                    } else if mods.alt {
                        self.state.extend_selection_word_right();
                    } else {
                        self.state.extend_selection_right();
                    }
                } else if mods.platform {
                    self.state.move_end();
                } else if mods.alt {
                    self.state.move_word_right();
                } else {
                    self.state.move_right();
                }
                self.mark_cursor_moved(false);
                cx.notify();
                cx.stop_propagation();
            }
            "home" if no_cmd_ctrl_alt && not_composing => {
                if mods.shift {
                    self.state.extend_selection_home();
                } else {
                    self.state.move_home();
                }
                self.mark_cursor_moved(false);
                cx.notify();
                cx.stop_propagation();
            }
            "end" if no_cmd_ctrl_alt && not_composing => {
                if mods.shift {
                    self.state.extend_selection_end();
                } else {
                    self.state.move_end();
                }
                self.mark_cursor_moved(false);
                cx.notify();
                cx.stop_propagation();
            }
            "up" if !self.single_line && no_cmd_ctrl_alt && not_composing => {
                if mods.shift {
                    self.state.extend_selection_up();
                } else {
                    self.move_cursor_vertical(-1);
                }
                cx.notify();
                cx.stop_propagation();
            }
            "down" if !self.single_line && no_cmd_ctrl_alt && not_composing => {
                if mods.shift {
                    self.state.extend_selection_down();
                } else {
                    self.move_cursor_vertical(1);
                }
                cx.notify();
                cx.stop_propagation();
            }
            "a" | "A" if cmd_only => {
                self.state.select_all();
                cx.notify();
                cx.stop_propagation();
            }
            "c" | "C"
                if crate::text_select::is_copy_shortcut(
                    key,
                    mods.platform,
                    mods.control,
                    mods.alt,
                    mods.shift,
                ) =>
            {
                let selected = self.state.selected_text().to_owned();
                if !selected.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(selected));
                    cx.stop_propagation();
                }
            }
            "x" | "X" if cmd_only => {
                let selected = self.state.selected_text().to_owned();
                if !selected.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(selected));
                    self.state.backspace();
                    self.mark_content_changed();
                    cx.notify();
                }
                cx.stop_propagation();
            }
            "v" | "V" if cmd_only => {
                let clipboard = cx.read_from_clipboard();
                if let Some(text) = clipboard.as_ref().and_then(|item| item.text()) {
                    if self.markdown_editing
                        && !self.single_line
                        && let Some((next, rng)) = apply_markdown_paste_url(
                            self.state.content(),
                            self.state.selected_range(),
                            &text,
                        )
                    {
                        self.state.apply_buffer_edit(next, rng);
                    } else {
                        let normalized = self.normalize_inserted_text(&text);
                        self.state.insert_text(&normalized);
                    }
                    self.mark_content_changed();
                    cx.notify();
                } else if !event.is_held
                    && let Some(image) = clipboard.and_then(|item| {
                        item.into_entries().find_map(|entry| match entry {
                            ClipboardEntry::Image(image) => Some(image),
                            ClipboardEntry::String(_) => None,
                        })
                    })
                {
                    // Clipboard carries an image (e.g. screenshot) but no text:
                    // hand it to the attachment pipeline instead of inserting nothing.
                    if let Some(on_paste_image) = self.on_paste_image.clone() {
                        window.defer(cx, move |window, cx| {
                            on_paste_image(image, window, cx);
                        });
                    }
                }
                cx.stop_propagation();
            }
            _ => {
                // Leave printable keys unhandled so macOS NSTextInputClient routes them
                // through EntityInputHandler (enabling full Vietnamese Telex/VNI IME).
            }
        }
    }
}

impl EntityInputHandler for ComposerView {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.state.range_from_utf16(&range_utf16);
        adjusted_range.replace(self.state.range_to_utf16(&range));
        let start = clamp_char_boundary(self.state.content(), range.start);
        let end = clamp_char_boundary(self.state.content(), range.end.max(start));
        Some(self.state.content()[start..end].to_owned())
    }

    fn selected_text_range(
        &mut self,
        ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        if self.disabled && !ignore_disabled_input {
            return None;
        }
        Some(UTF16Selection {
            range: self.state.range_to_utf16(&self.state.selected_range()),
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        if self.disabled {
            return None;
        }
        self.state
            .marked_range()
            .as_ref()
            .map(|range| self.state.range_to_utf16(range))
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        self.state.unmark_text();
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.disabled {
            return;
        }
        let normalized = self.normalize_inserted_text(text);
        self.state
            .replace_text_in_range_utf16(range_utf16, &normalized);
        self.mark_content_changed();
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.disabled {
            return;
        }
        let normalized = self.normalize_inserted_text(new_text);
        self.state.replace_and_mark_text_in_range_utf16(
            range_utf16,
            &normalized,
            new_selected_range_utf16,
        );
        self.mark_content_changed();
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let line_height = self.last_line_height.unwrap_or(px(20.0));
        if self.state.is_empty() || self.last_lines.is_empty() {
            return Some(Bounds::new(
                element_bounds.origin,
                size(px(2.0), line_height),
            ));
        }

        let range = self.state.range_from_utf16(&range_utf16);
        let spans: Vec<VisualLineSpan> = self.last_lines.iter().map(LayoutLine::span).collect();
        let line_idx = visual_line_index_for_offset(&spans, range.start)?;
        let line = &self.last_lines[line_idx];

        let local_start = clamp_char_boundary(
            &line.shaped.text,
            range.start.saturating_sub(line.range.start),
        );
        let local_end = clamp_char_boundary(
            &line.shaped.text,
            range
                .end
                .min(line.range.end)
                .saturating_sub(line.range.start),
        );

        let x_start = element_bounds.left() + line.shaped.x_for_index(local_start);
        let x_end = element_bounds.left() + line.shaped.x_for_index(local_end);
        let right = x_end.max(x_start + px(2.0));

        Some(Bounds::from_corners(
            point(x_start, line.top),
            point(right, line.top + line.height),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let utf8_idx = self.byte_index_for_point(point)?;
        Some(self.state.offset_to_utf16(utf8_idx))
    }
}

impl Render for ComposerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_focused = self.focus_handle.is_focused(window);
        let t = self.theme;
        let (bg, border, text_color) = if self.disabled {
            (t.bg_disabled, t.border, t.text_disabled)
        } else if is_focused {
            (t.bg, t.border_focused, t.text_focused)
        } else {
            (t.bg, t.border, t.text)
        };

        let (min_height, max_height, padding_x, padding_t, padding_b, text_sz, line_h) =
            if self.single_line && self.borderless {
                (
                    px(26.0),
                    px(30.0),
                    px(0.0),
                    px(2.0),
                    px(2.0),
                    px(15.0),
                    px(21.0),
                )
            } else if self.single_line {
                (
                    px(30.0),
                    px(34.0),
                    px(12.0),
                    px(5.0),
                    px(5.0),
                    px(13.5),
                    px(20.0),
                )
            } else if self.borderless {
                (
                    px(46.0),
                    px(190.0),
                    px(14.0),
                    px(12.0),
                    px(4.0),
                    px(14.0),
                    px(21.0),
                )
            } else {
                (
                    px(40.0),
                    px(160.0),
                    px(12.0),
                    px(8.0),
                    px(8.0),
                    px(13.5),
                    px(20.0),
                )
            };

        let container = div()
            .id("composer-input-scroll")
            .w_full()
            .min_w(px(0.0))
            .min_h(min_height)
            .max_h(max_height)
            .px(padding_x)
            .pt(padding_t)
            .pb(padding_b)
            .text_size(text_sz)
            .text_color(text_color)
            .line_height(line_h)
            .overflow_hidden()
            .when(!self.single_line, |el| {
                el.overflow_y_scroll().track_scroll(&self.scroll_handle)
            })
            .when(!self.disabled, |el| el.cursor_text())
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .child(ComposerInputElement {
                input: cx.entity().clone(),
            });

        if self.borderless {
            container
        } else {
            container
                .rounded(px(8.0))
                .border_1()
                .border_color(border)
                .bg(bg)
        }
    }
}

struct ComposerInputElement {
    input: Entity<ComposerView>,
}

struct MeasuredLayoutCache {
    wrap_width: Option<Pixels>,
    definite_width: Option<Pixels>,
    spans: Vec<VisualLineSpan>,
    placeholder_lines: Vec<SharedString>,
    size: Size<Pixels>,
}

struct ComposerPrepaintState {
    lines: Vec<LayoutLine>,
    placeholder_lines: Vec<(ShapedLine, Pixels, Pixels)>,
    selections: Vec<PaintQuad>,
    cursor: Option<PaintQuad>,
    cursor_vertical_span: Option<(Pixels, Pixels)>,
    line_height: Pixels,
    content_revision: u64,
}

impl IntoElement for ComposerInputElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for ComposerInputElement {
    type RequestLayoutState = Rc<RefCell<Option<MeasuredLayoutCache>>>;
    type PrepaintState = ComposerPrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let (content, marked_range, placeholder, single_line, placeholder_color) = {
            let view = self.input.read(cx);
            (
                view.state.content().to_owned(),
                view.state.marked_range(),
                view.placeholder.clone(),
                view.single_line,
                view.theme.placeholder,
            )
        };

        // Snapshot text style before entering `request_measured_layout`, because
        // `Div::with_text_style` has exited when Taffy invokes the measure callback.
        let text_style = window.text_style();
        let font_size = text_style.font_size.to_pixels(window.rem_size());
        let line_height = window.line_height();
        let font = text_style.font();
        let text_color = text_style.color;

        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.min_size.width = px(0.0).into();

        let measure_cache: Self::RequestLayoutState = Rc::new(RefCell::new(None));
        let cache_ref = Rc::clone(&measure_cache);
        let placeholder_hsla: Hsla = placeholder_color.into();

        let layout_id = window.request_measured_layout(
            style,
            move |known_dimensions, available_space, window, _cx| {
                let definite_width = known_dimensions.width.or(match available_space.width {
                    AvailableSpace::Definite(w) => Some(w),
                    _ => None,
                });
                let wrap_width = if single_line { None } else { definite_width };

                if let Some(cached) = cache_ref.borrow().as_ref()
                    && cached.wrap_width == wrap_width
                    && cached.definite_width == definite_width
                {
                    return cached.size;
                }

                let width = definite_width.unwrap_or(px(0.0));
                let (spans, placeholder_lines, line_count) = if single_line {
                    (Vec::new(), Vec::new(), 1usize)
                } else if content.is_empty() {
                    let wrapped = compute_wrapped_placeholder_lines(
                        &placeholder,
                        &font,
                        font_size,
                        placeholder_hsla,
                        wrap_width,
                        window,
                    );
                    let count = wrapped.len().max(1);
                    (Vec::new(), wrapped, count)
                } else {
                    let spans = compute_wrapped_spans_with_window(
                        &content,
                        marked_range.as_ref(),
                        &font,
                        font_size,
                        text_color,
                        wrap_width,
                        window,
                    );
                    let count = spans.len().max(1);
                    (spans, Vec::new(), count)
                };

                let measured = size(width, line_height * (line_count as f32));
                *cache_ref.borrow_mut() = Some(MeasuredLayoutCache {
                    wrap_width,
                    definite_width,
                    spans,
                    placeholder_lines,
                    size: measured,
                });
                measured
            },
        );

        (layout_id, measure_cache)
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let (
            content,
            selected_range,
            marked_range,
            placeholder,
            disabled,
            single_line,
            highlight_mentions,
            input_theme,
            content_revision,
        ) = {
            let view = self.input.read(cx);
            (
                view.state.content().to_owned(),
                view.state.selected_range(),
                view.state.marked_range(),
                view.placeholder.clone(),
                view.disabled,
                view.single_line,
                view.highlight_mentions,
                view.theme,
                view.content_revision,
            )
        };

        let text_style = window.text_style();
        let font_size = text_style.font_size.to_pixels(window.rem_size());
        let line_height = window.line_height();
        let font = text_style.font();
        let text_color = text_style.color;
        let effective_wrap_width = if single_line {
            None
        } else {
            Some(bounds.size.width)
        };
        let placeholder_hsla: Hsla = input_theme.placeholder.into();

        if content.is_empty() {
            let cached_lines = request_layout.borrow().as_ref().and_then(|cached| {
                if cached.wrap_width == effective_wrap_width && !cached.placeholder_lines.is_empty()
                {
                    Some(cached.placeholder_lines.clone())
                } else {
                    None
                }
            });
            let wrapped_placeholder = cached_lines.unwrap_or_else(|| {
                compute_wrapped_placeholder_lines(
                    &placeholder,
                    &font,
                    font_size,
                    placeholder_hsla,
                    effective_wrap_width,
                    window,
                )
            });

            let mut placeholder_lines = Vec::with_capacity(wrapped_placeholder.len());
            for (idx, line_text) in wrapped_placeholder.into_iter().enumerate() {
                let runs = if line_text.is_empty() {
                    Vec::new()
                } else {
                    vec![TextRun {
                        len: line_text.len(),
                        font: font.clone(),
                        color: placeholder_hsla,
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    }]
                };
                let shaped = window
                    .text_system()
                    .shape_line(line_text, font_size, &runs, None);
                let line_top = bounds.top() + line_height * (idx as f32);
                placeholder_lines.push((shaped, line_top, line_height));
            }
            let cursor = if !disabled {
                Some(fill(
                    Bounds::new(bounds.origin, size(px(2.0), line_height)),
                    input_theme.caret,
                ))
            } else {
                None
            };
            let cursor_vertical_span =
                (!disabled).then_some((bounds.top(), bounds.top() + line_height));
            return ComposerPrepaintState {
                lines: Vec::new(),
                placeholder_lines,
                selections: Vec::new(),
                cursor,
                cursor_vertical_span,
                line_height,
                content_revision,
            };
        }

        let cached_spans = request_layout.borrow().as_ref().and_then(|cached| {
            if cached.wrap_width == effective_wrap_width && !cached.spans.is_empty() {
                Some(cached.spans.clone())
            } else {
                None
            }
        });
        let spans = cached_spans.unwrap_or_else(|| {
            compute_wrapped_spans_with_window(
                &content,
                marked_range.as_ref(),
                &font,
                font_size,
                text_color,
                effective_wrap_width,
                window,
            )
        });

        let mut lines = Vec::with_capacity(spans.len());
        let mut selections = Vec::new();
        let mut cursor = None;
        let mut cursor_vertical_span = None;
        let cursor_offset = selected_range.end;
        let cursor_line_idx = visual_line_index_for_offset(&spans, cursor_offset);

        let inline_highlights = if highlight_mentions && !disabled {
            find_inline_mention_spans(&content)
        } else {
            Vec::new()
        };

        for (idx, span) in spans.iter().enumerate() {
            let line_top = bounds.top() + line_height * (idx as f32);
            let line_bottom = line_top + line_height;
            let line_slice = &content[span.range.start..span.range.end];
            let line_shared: SharedString = line_slice.to_owned().into();
            let runs = build_styled_line_runs(
                &span.range,
                line_shared.len(),
                marked_range.as_ref(),
                &inline_highlights,
                &input_theme,
                &font,
                text_color,
            );
            let shaped = window
                .text_system()
                .shape_line(line_shared, font_size, &runs, None);

            if !selected_range.is_empty() {
                let local_start = selected_range
                    .start
                    .max(span.range.start)
                    .min(span.range.end)
                    .saturating_sub(span.range.start);
                let local_end = selected_range
                    .end
                    .min(span.range.end)
                    .max(span.range.start)
                    .saturating_sub(span.range.start);

                if local_start < local_end {
                    let x_start = bounds.left() + shaped.x_for_index(local_start);
                    let x_end = bounds.left() + shaped.x_for_index(local_end);
                    selections.push(fill(
                        Bounds::from_corners(point(x_start, line_top), point(x_end, line_bottom)),
                        input_theme.selection_bg,
                    ));
                } else if !span.is_soft_wrapped_end
                    && selected_range.start <= span.range.end
                    && selected_range.end > span.range.end
                {
                    let x_start = bounds.left() + shaped.x_for_index(local_start);
                    selections.push(fill(
                        Bounds::from_corners(
                            point(x_start, line_top),
                            point(x_start + px(6.0), line_bottom),
                        ),
                        input_theme.selection_bg,
                    ));
                }
            } else if !disabled && cursor_line_idx == Some(idx) {
                let local_cursor = cursor_offset
                    .clamp(span.range.start, span.range.end)
                    .saturating_sub(span.range.start);
                let raw_cursor_x = bounds.left() + shaped.x_for_index(local_cursor);
                let cursor_x = if single_line {
                    raw_cursor_x
                } else {
                    raw_cursor_x.min((bounds.right() - px(2.0)).max(bounds.left()))
                };
                cursor = Some(fill(
                    Bounds::new(point(cursor_x, line_top), size(px(2.0), line_height)),
                    input_theme.caret,
                ));
                cursor_vertical_span = Some((line_top, line_bottom));
            }

            lines.push(LayoutLine {
                range: span.range.clone(),
                is_soft_wrapped_end: span.is_soft_wrapped_end,
                shaped,
                top: line_top,
                height: line_height,
            });
        }

        ComposerPrepaintState {
            lines,
            placeholder_lines: Vec::new(),
            selections,
            cursor,
            cursor_vertical_span,
            line_height,
            content_revision,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let (focus_handle, disabled) = {
            let view = self.input.read(cx);
            (view.focus_handle.clone(), view.disabled)
        };

        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );

        for selection in prepaint.selections.drain(..) {
            window.paint_quad(selection);
        }

        for (placeholder_line, top, height) in prepaint.placeholder_lines.drain(..) {
            let _ = placeholder_line.paint(point(bounds.left(), top), height, window, cx);
        }

        for line in &prepaint.lines {
            let _ = line
                .shaped
                .paint(point(bounds.left(), line.top), line.height, window, cx);
        }

        if focus_handle.is_focused(window)
            && !disabled
            && let Some(cursor) = prepaint.cursor.take()
        {
            window.paint_quad(cursor);
        }

        let laid_out_lines = std::mem::take(&mut prepaint.lines);
        let line_height = prepaint.line_height;
        let cursor_vertical_span = prepaint.cursor_vertical_span;
        let content_revision = prepaint.content_revision;
        let mut should_notify = false;
        self.input.update(cx, |view, _cx| {
            view.last_lines = laid_out_lines;
            view.last_bounds = Some(bounds);
            view.last_line_height = Some(line_height);
            view.last_layout_revision = content_revision;

            if !view.single_line
                && std::mem::take(&mut view.reveal_cursor_on_paint)
                && let Some((cursor_top, cursor_bottom)) = cursor_vertical_span
            {
                let (pad_t, pad_b) = view.vertical_padding();
                let viewport_bounds = view.scroll_handle.bounds();
                let viewport_top = viewport_bounds.top() + pad_t;
                let viewport_bottom = viewport_bounds.bottom() - pad_b;
                let max_scroll_y = f32::from(view.scroll_handle.max_offset().height);
                let current_offset = view.scroll_handle.offset();
                let current_y = f32::from(current_offset.y);
                let next_y = compute_cursor_reveal_scroll_y(
                    current_y,
                    max_scroll_y,
                    f32::from(viewport_top),
                    f32::from(viewport_bottom),
                    f32::from(cursor_top),
                    f32::from(cursor_bottom),
                );
                if (next_y - current_y).abs() > 0.5 {
                    view.scroll_handle
                        .set_offset(point(current_offset.x, px(next_y)));
                    should_notify = true;
                }
            }
        });
        if should_notify {
            self.input.update(cx, |_view, cx| {
                cx.notify();
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_utf8_roundtrip_handles_vietnamese_and_emoji_safely() {
        let mut state = ComposerState::new();
        let sample = "Xin chào 👋 thế giới";
        state.set_text(sample);

        assert_eq!(state.content(), sample);
        assert!(!state.is_empty());
        assert_eq!(state.selected_range(), sample.len()..sample.len());
        assert_eq!(state.marked_range(), None);

        // Round-trip at every valid UTF-8 char boundary (including end of string).
        let mut boundaries: Vec<usize> = sample.char_indices().map(|(idx, _)| idx).collect();
        boundaries.push(sample.len());

        let mut expected_utf16 = 0usize;
        for (i, &byte_idx) in boundaries.iter().enumerate() {
            let utf16 = state.offset_to_utf16(byte_idx);
            assert_eq!(
                utf16, expected_utf16,
                "utf16 offset mismatch at byte {byte_idx}"
            );
            let roundtrip = state.offset_from_utf16(utf16);
            assert_eq!(
                roundtrip, byte_idx,
                "utf8 roundtrip mismatch for utf16 {utf16}"
            );
            assert!(sample.is_char_boundary(roundtrip));

            if i + 1 < boundaries.len() {
                let ch = sample[byte_idx..].chars().next().expect("char at boundary");
                expected_utf16 += ch.len_utf16();
            }
        }

        // Mid-surrogate UTF-16 offset (inside '👋') must snap to a valid UTF-8 boundary without panicking.
        let emoji_byte_start = sample.find('👋').expect("emoji present");
        let emoji_utf16_start = state.offset_to_utf16(emoji_byte_start);
        let mid_surrogate_byte = state.offset_from_utf16(emoji_utf16_start + 1);
        assert!(sample.is_char_boundary(mid_surrogate_byte));
        assert_eq!(mid_surrogate_byte, emoji_byte_start);

        // Out-of-bounds UTF-16 & UTF-8 offsets clamp safely to string end.
        assert_eq!(state.offset_from_utf16(9_999), sample.len());
        assert_eq!(state.offset_to_utf16(9_999), expected_utf16);

        // Range conversions including inverted and out-of-bounds ranges stay valid.
        let emoji_range_utf16 = emoji_utf16_start..(emoji_utf16_start + 2);
        let emoji_range_utf8 = state.range_from_utf16(&emoji_range_utf16);
        assert_eq!(&sample[emoji_range_utf8.clone()], "👋");
        assert_eq!(state.range_to_utf16(&emoji_range_utf8), emoji_range_utf16);

        let clamped = state.range_from_utf16(&(emoji_utf16_start..9_999));
        assert_eq!(clamped, emoji_byte_start..sample.len());
        let inverted = state.range_from_utf16(&((emoji_utf16_start + 2)..emoji_utf16_start));
        assert_eq!(inverted, emoji_range_utf8);
    }

    #[test]
    fn ime_composition_replaces_marked_range_for_vietnamese_telex() {
        let mut state = ComposerState::new();
        state.set_text("Xin ch");

        // Start IME composition with "a" -> marked_range covers "a", selection relative to new_text (1..1).
        state.replace_and_mark_text_in_range_utf16(None, "a", Some(1..1));
        assert_eq!(state.content(), "Xin cha");
        assert!(state.is_composing_ime());
        assert_eq!(state.marked_range(), Some(6..7));
        assert_eq!(state.selected_range(), 7..7);

        // Telex second 'a' transforms marked "a" into multi-byte "â" (2 UTF-8 bytes, 1 UTF-16 unit).
        state.replace_and_mark_text_in_range_utf16(None, "â", Some(1..1));
        assert_eq!(state.content(), "Xin châ");
        assert!(state.is_composing_ime());
        assert_eq!(state.marked_range(), Some(6..8));
        // new_selected_range_utf16 (1..1) is relative to "â" -> byte offset 6 + 2 = 8.
        assert_eq!(state.selected_range(), 8..8);

        // Commit composition via replace_text_in_range_utf16(None, "â") and unmark_text.
        state.replace_text_in_range_utf16(None, "â");
        assert_eq!(state.content(), "Xin châ");
        assert!(!state.is_composing_ime());
        assert_eq!(state.marked_range(), None);
        assert_eq!(state.selected_range(), 8..8);

        // Verify unmark_text explicitly clears an active marked_range without changing text.
        state.replace_and_mark_text_in_range_utf16(None, "u", Some(1..1));
        assert!(state.is_composing_ime());
        state.unmark_text();
        assert!(!state.is_composing_ime());
        assert_eq!(state.marked_range(), None);
        assert_eq!(state.content(), "Xin châu");

        // Relative selection inside a surrogate-pair emoji marked_text converts against new_text.
        let prefix_len = state.content().len();
        state.replace_and_mark_text_in_range_utf16(None, "👋!", Some(2..3));
        assert_eq!(state.content(), "Xin châu👋!");
        assert_eq!(state.marked_range(), Some(prefix_len..(prefix_len + 5)));
        assert_eq!(state.selected_range(), (prefix_len + 4)..(prefix_len + 5));
        assert_eq!(state.selected_text(), "!");

        // Replacing marked range with empty text cancels IME composition cleanly.
        state.replace_and_mark_text_in_range_utf16(None, "", None);
        assert_eq!(state.content(), "Xin châu");
        assert!(!state.is_composing_ime());
        assert_eq!(state.marked_range(), None);
        assert_eq!(state.selected_range(), prefix_len..prefix_len);
    }

    #[test]
    fn line_byte_ranges_splits_multiline_utf8_and_trailing_newline() {
        assert_eq!(line_byte_ranges(""), vec![0..0]);
        assert_eq!(line_byte_ranges("abc"), vec![0..3]);
        assert_eq!(line_byte_ranges("abc\n"), vec![0..3, 4..4]);

        let text = "Xin chào\n👋\nRust";
        let ranges = line_byte_ranges(text);
        let slices: Vec<&str> = ranges.into_iter().map(|r| &text[r]).collect();
        assert_eq!(slices, vec!["Xin chào", "👋", "Rust"]);
    }

    #[test]
    fn editing_navigation_selection_newline_and_take_prompt() {
        let mut state = ComposerState::new();
        assert!(state.is_empty());

        // Whitespace-only prompt is rejected without clearing content.
        state.set_text("   \n  ");
        assert_eq!(state.take_trimmed_prompt(), None);
        assert_eq!(state.content(), "   \n  ");

        // Editing with Vietnamese & emoji characters.
        state.set_text("Chào👋");
        // Backspace removes full 4-byte emoji '👋'.
        state.backspace();
        assert_eq!(state.content(), "Chào");

        // Move left across multi-byte 'à' and test delete_forward.
        state.move_left(); // before 'o'
        state.move_left(); // before 'à'
        state.delete_forward(); // deletes 'à'
        assert_eq!(state.content(), "Cho");

        // Move home / right / end and insert_newline.
        state.move_home();
        assert_eq!(state.selected_range(), 0..0);
        state.move_right();
        assert_eq!(state.selected_range(), 1..1);
        state.move_end();
        assert_eq!(state.selected_range(), 3..3);

        state.insert_newline();
        state.insert_text("dòng 2");
        assert_eq!(state.content(), "Cho\ndòng 2");

        // Select all & replace selection.
        state.select_all();
        assert_eq!(state.selected_text(), "Cho\ndòng 2");
        state.insert_text("  Xin chào Rust  ");
        assert_eq!(state.content(), "  Xin chào Rust  ");
        assert_eq!(state.selected_text(), "");

        // take_trimmed_prompt trims and clears state.
        let prompt = state.take_trimmed_prompt();
        assert_eq!(prompt.as_deref(), Some("Xin chào Rust"));
        assert!(state.is_empty());
        assert_eq!(state.selected_range(), 0..0);
        assert_eq!(state.marked_range(), None);
    }

    #[test]
    fn global_shortcut_propagation_allows_cmd_q_w_r_b_k_and_keeps_edit_keys_local() {
        for key in [
            "q", "Q", "w", "W", "r", "R", "b", "B", "k", "K", "1", "2", "3", ",",
        ] {
            assert!(
                should_propagate_global_shortcut(key, true, false, false, false),
                "expected cmd-{key} to propagate"
            );
        }

        for key in ["b", "B"] {
            assert!(
                should_propagate_global_shortcut(key, true, false, false, true),
                "expected cmd-alt-{key} to propagate"
            );
        }

        // Extra modifiers must not match global cmd-q/w/r/b/k shortcuts.
        assert!(!should_propagate_global_shortcut(
            "q", true, true, false, false
        ));
        assert!(!should_propagate_global_shortcut(
            "w", true, false, true, false
        ));
        assert!(!should_propagate_global_shortcut(
            "r", true, false, false, true
        ));
        assert!(!should_propagate_global_shortcut(
            "b", false, false, false, false
        ));
        assert!(!should_propagate_global_shortcut(
            "k", true, true, false, false
        ));
        assert!(!should_propagate_global_shortcut(
            "k", false, false, false, false
        ));

        // Local editing & clipboard shortcuts stay local to ComposerView.
        for key in ["a", "c", "x", "v", "z"] {
            assert!(
                !should_propagate_global_shortcut(key, true, false, false, false),
                "expected cmd-{key} to stay local"
            );
        }
        for key in [
            "enter",
            "backspace",
            "delete",
            "left",
            "right",
            "home",
            "end",
        ] {
            assert!(
                !should_propagate_global_shortcut(key, false, false, false, false),
                "expected {key} to stay local"
            );
        }
    }

    #[test]
    fn insert_skill_command_formats_avoids_duplicate_and_clears_ime_mark() {
        let mut state = ComposerState::new();

        // Empty or slash-only skill names are a no-op.
        state.insert_skill_command("   ");
        state.insert_skill_command("///");
        assert!(state.is_empty());
        assert_eq!(state.selected_range(), 0..0);

        // Empty composer inserts "/<skill> " and moves cursor to end.
        state.insert_skill_command("brainstorming");
        assert_eq!(state.content(), "/brainstorming ");
        assert_eq!(
            state.selected_range(),
            "/brainstorming ".len().."/brainstorming ".len()
        );
        assert_eq!(state.marked_range(), None);

        // Re-inserting the same skill (even with leading slash & different casing) avoids duplication
        // and places cursor right after the leading token + space while clearing IME mark.
        state.set_text("/Brainstorming sửa lỗi");
        state.replace_and_mark_text_in_range_utf16(None, "a", Some(1..1));
        assert!(state.is_composing_ime());
        state.insert_skill_command(" /brainstorming ");
        assert_eq!(state.content(), "/Brainstorming sửa lỗia");
        assert_eq!(state.marked_range(), None);
        let expected_after = "/Brainstorming ".len();
        assert_eq!(state.selected_range(), expected_after..expected_after);

        // Leading token without trailing space moves cursor to end of token without duplicating.
        state.set_text("  /plan");
        state.insert_skill_command("plan");
        assert_eq!(state.content(), "  /plan");
        assert_eq!(state.selected_range(), "  /plan".len().."  /plan".len());

        // Non-empty composer prepends "/<skill> ", clears IME mark, and shifts cursor to keep position.
        state.set_text("kiểm tra lỗi");
        state.move_left();
        state.move_left();
        state.move_left();
        let before_cursor = state.selected_range().start;
        state.replace_and_mark_text_in_range_utf16(None, "â", Some(1..1));
        let marked_cursor = state.selected_range().start;
        assert!(state.is_composing_ime());
        assert!(marked_cursor > before_cursor);

        state.insert_skill_command("/systematic-debugging");
        let prefix = "/systematic-debugging ";
        assert!(state.content().starts_with(prefix));
        assert_eq!(state.marked_range(), None);
        let shifted = marked_cursor + prefix.len();
        assert_eq!(state.selected_range(), shifted..shifted);
    }

    #[test]
    fn resolve_submit_prompt_respects_allow_empty_and_clear_on_submit() {
        // Default composer behavior: (allow_empty_submit=false, clear_on_submit=true)
        let mut state = ComposerState::new();
        state.set_text("   \n\t ");
        assert_eq!(state.resolve_submit_prompt(false, true), None);
        assert_eq!(state.content(), "   \n\t ");

        state.set_text("  Xin chào  ");
        assert_eq!(
            state.resolve_submit_prompt(false, true),
            Some("Xin chào".to_string())
        );
        assert!(state.is_empty());

        // Wizard behavior: (allow_empty_submit=true, clear_on_submit=false)
        state.set_text("");
        assert_eq!(
            state.resolve_submit_prompt(true, false),
            Some(String::new())
        );
        assert!(state.is_empty());

        state.set_text("  ");
        assert_eq!(
            state.resolve_submit_prompt(true, false),
            Some(String::new())
        );
        assert_eq!(state.content(), "  ");

        state.set_text("  Trả lời tiếng Việt  ");
        assert_eq!(
            state.resolve_submit_prompt(true, false),
            Some("Trả lời tiếng Việt".to_string())
        );
        // Content must NOT be wiped so cx.observe never races ahead of on_submit.
        assert_eq!(state.content(), "  Trả lời tiếng Việt  ");

        // (allow_empty_submit=true, clear_on_submit=true) accepts empty and clears text.
        assert_eq!(
            state.resolve_submit_prompt(true, true),
            Some("Trả lời tiếng Việt".to_string())
        );
        assert!(state.is_empty());

        // (allow_empty_submit=false, clear_on_submit=false) rejects empty, keeps text when non-empty.
        state.set_text("   ");
        assert_eq!(state.resolve_submit_prompt(false, false), None);
        state.set_text("  giữ lại  ");
        assert_eq!(
            state.resolve_submit_prompt(false, false),
            Some("giữ lại".to_string())
        );
        assert_eq!(state.content(), "  giữ lại  ");
    }

    #[test]
    fn single_line_mode_blocks_newline_normalizes_paste_and_guards_ime_navigation() {
        assert_eq!(
            normalize_single_line_paste("dòng 1\r\ndòng 2"),
            "dòng 1 dòng 2"
        );
        assert_eq!(normalize_single_line_paste("a\rb\nc\r\nd"), "a b c d");

        // While composing IME, Esc / Up / Down / Enter / Shift+Enter must all yield Ignore (no-op).
        for (key, shift) in [
            ("escape", false),
            ("up", false),
            ("down", false),
            ("enter", false),
            ("enter", true),
        ] {
            assert_eq!(
                resolve_composer_key_action(
                    key, false, shift, false, false, true, true, true, true, false, false
                ),
                ComposerKeyAction::Ignore,
                "expected {key} (shift={shift}) to be no-op during IME composition"
            );
        }

        // Outside IME composition: single_line blocks Shift+Enter newline; multi-line inserts newline.
        assert_eq!(
            resolve_composer_key_action(
                "enter", false, true, false, false, true, false, true, true, false, false
            ),
            ComposerKeyAction::ConsumeNoOp
        );
        assert_eq!(
            resolve_composer_key_action(
                "enter", false, true, false, false, false, false, true, true, false, false
            ),
            ComposerKeyAction::InsertNewline
        );
        assert_eq!(
            resolve_composer_key_action(
                "enter", false, false, false, false, true, false, true, true, false, false
            ),
            ComposerKeyAction::Submit
        );

        // Esc / Up / Down only trigger when callbacks exist and not composing IME.
        assert_eq!(
            resolve_composer_key_action(
                "escape", false, false, false, false, true, false, true, false, false, false
            ),
            ComposerKeyAction::Escape
        );
        assert_eq!(
            resolve_composer_key_action(
                "escape", false, false, false, false, true, false, false, false, false, false
            ),
            ComposerKeyAction::Ignore
        );
        assert_eq!(
            resolve_composer_key_action(
                "up", false, false, false, false, true, false, false, true, false, false
            ),
            ComposerKeyAction::Navigate(-1)
        );
        assert_eq!(
            resolve_composer_key_action(
                "down", false, false, false, false, true, false, false, true, false, false
            ),
            ComposerKeyAction::Navigate(1)
        );
        assert_eq!(
            resolve_composer_key_action(
                "up", false, false, false, false, true, false, false, false, false, false
            ),
            ComposerKeyAction::Ignore
        );

        // select_all selects the full multi-byte Vietnamese string cleanly.
        let mut state = ComposerState::new();
        state.set_text("Phiên làm việc 1");
        state.select_all();
        assert_eq!(state.selected_text(), "Phiên làm việc 1");
        assert_eq!(state.selected_range(), 0.."Phiên làm việc 1".len());
    }

    #[test]
    fn composer_popup_capture_routes_nav_confirm_and_escape_without_submitting() {
        // popup_capture = true, all callbacks present, not composing IME.
        for (key, shift, expected) in [
            ("up", false, ComposerKeyAction::Navigate(-1)),
            ("down", false, ComposerKeyAction::Navigate(1)),
            ("escape", false, ComposerKeyAction::Escape),
            ("enter", false, ComposerKeyAction::PopupConfirm),
            ("tab", false, ComposerKeyAction::PopupConfirm),
        ] {
            assert_eq!(
                resolve_composer_key_action(
                    key, false, shift, false, false, false, false, true, true, true, true
                ),
                expected,
                "popup capture mismatch for {key}"
            );
        }

        // Enter must NOT submit while the popup captures keys.
        assert_ne!(
            resolve_composer_key_action(
                "enter", false, false, false, false, false, false, true, true, true, true
            ),
            ComposerKeyAction::Submit
        );

        // popup_capture = false -> classic behavior preserved.
        assert_eq!(
            resolve_composer_key_action(
                "enter", false, false, false, false, false, false, true, true, false, true
            ),
            ComposerKeyAction::Submit
        );
        assert_eq!(
            resolve_composer_key_action(
                "tab", false, false, false, false, false, false, true, true, false, true
            ),
            ComposerKeyAction::Ignore
        );

        // IME composition always wins: popup keys are ignored while composing.
        for key in ["up", "down", "enter", "tab", "escape"] {
            assert_eq!(
                resolve_composer_key_action(
                    key, false, false, false, false, false, true, true, true, true, true
                ),
                ComposerKeyAction::Ignore,
                "expected {key} ignored during IME composition"
            );
        }

        // Popup capture without a confirm callback falls back to normal routing.
        assert_eq!(
            resolve_composer_key_action(
                "enter", false, false, false, false, false, false, true, true, true, false
            ),
            ComposerKeyAction::Submit
        );
        // Shift+Enter still inserts a newline even while the popup is open.
        assert_eq!(
            resolve_composer_key_action(
                "enter", false, true, false, false, false, false, true, true, true, true
            ),
            ComposerKeyAction::InsertNewline
        );
    }

    #[test]
    fn multiline_composer_ignores_navigate_when_popup_closed_and_moves_vertical_cursor() {
        // Multiline input with popup closed must NOT hijack Up/Down to popup navigation.
        assert_eq!(
            resolve_composer_key_action(
                "up", false, false, false, false, false, false, true, true, false, true
            ),
            ComposerKeyAction::Ignore
        );
        assert_eq!(
            resolve_composer_key_action(
                "down", false, false, false, false, false, false, true, true, false, true
            ),
            ComposerKeyAction::Ignore
        );
        // Single-line input (e.g. Spotlight) keeps Up/Down navigation even when popup_capture=false.
        assert_eq!(
            resolve_composer_key_action(
                "up", false, false, false, false, true, false, true, true, false, false
            ),
            ComposerKeyAction::Navigate(-1)
        );
        assert_eq!(
            resolve_composer_key_action(
                "down", false, false, false, false, true, false, true, true, false, false
            ),
            ComposerKeyAction::Navigate(1)
        );
        // Multiline input WITH popup_capture=true still routes Up/Down to the popup.
        assert_eq!(
            resolve_composer_key_action(
                "up", false, false, false, false, false, false, true, true, true, true
            ),
            ComposerKeyAction::Navigate(-1)
        );

        let mut state = ComposerState::new();
        let text = "Xin chào\nab\nThế giới 🚀";
        state.set_text(text);
        // Start on line 3 after "Thế giới " (char col 9).
        let line3_start = text.rfind('\n').expect("last nl") + 1;
        let col9_byte = line3_start + "Thế giới ".len();
        state.selected_range = col9_byte..col9_byte;

        // Moving up to shorter line 2 ("ab") clamps to end of line 2.
        state.move_up();
        let line1_end = text.find('\n').expect("first nl");
        let line2_start = line1_end + 1;
        let line2_end = text.rfind('\n').expect("last nl");
        assert_eq!(state.selected_range, line2_end..line2_end);

        // Moving up from line 2 col 2 lands on line 1 char col 2 ("Xi|n chào").
        state.move_up();
        let expected_col2 = "Xi".len();
        assert_eq!(state.selected_range, expected_col2..expected_col2);

        // Moving up from first line clamps to start of text (0).
        state.move_up();
        assert_eq!(state.selected_range, 0..0);

        // Moving down from start of line 1 lands on start of line 2.
        state.move_down();
        assert_eq!(state.selected_range, line2_start..line2_start);

        // Moving down from line 2 col 0 lands on start of line 3.
        state.move_down();
        assert_eq!(state.selected_range, line3_start..line3_start);

        // Moving down from last line clamps to text.len().
        state.move_down();
        assert_eq!(state.selected_range, text.len()..text.len());

        // Active selection collapses to start on move_up and end on move_down.
        state.selected_range = line2_start..line3_start;
        state.move_up();
        assert_eq!(state.selected_range, line2_start..line2_start);
        state.selected_range = line2_start..line3_start;
        state.move_down();
        assert_eq!(state.selected_range, line3_start..line3_start);
    }

    #[test]
    fn replace_byte_range_replaces_utf8_range_and_clears_marked_range() {
        let mut state = ComposerState::new();
        state.set_text("Xin chào @ma");
        // Simulate an active IME marked range.
        state.replace_and_mark_text_in_range_utf16(None, "x", Some(1..1));
        assert!(state.is_composing_ime());

        // The IME mark appended "x" at the end, so "@ma" became "@max".
        assert_eq!(state.content(), "Xin chào @max");
        let start = state.content().find('@').expect("@ present");
        let end = state.content().len();
        state.replace_byte_range(start..end, "@src/main.rs ", None);
        assert_eq!(state.content(), "Xin chào @src/main.rs ");
        assert!(!state.is_composing_ime());
        assert_eq!(state.marked_range(), None);
        // Cursor defaults to just after the inserted replacement.
        assert_eq!(state.cursor_offset(), "Xin chào @src/main.rs ".len());

        // Explicit new_cursor is honored and clamped to a char boundary.
        state.set_text("Đọc @tài");
        let start = state.content().find('@').expect("@ present");
        let cursor_target = start + "@docs/cấu-hình.md ".len();
        state.replace_byte_range(
            start..state.content().len(),
            "@docs/cấu-hình.md ",
            Some(cursor_target),
        );
        assert_eq!(state.content(), "Đọc @docs/cấu-hình.md ");
        assert_eq!(state.cursor_offset(), cursor_target);
        assert!(state.content().is_char_boundary(state.cursor_offset()));

        // Out-of-range / mid-char offsets clamp safely without panic.
        state.set_text("abc");
        state.replace_byte_range(1..2, "X", Some(99));
        assert_eq!(state.content(), "aXc");
        assert_eq!(state.cursor_offset(), 3);
    }

    #[test]
    fn composer_theme_from_tokens_follows_dark_and_light_palettes() {
        use crate::theme::{ColorSchemeId, ThemeMode, palette};

        let dark_p = palette(ColorSchemeId::Default, ThemeMode::Dark);
        let light_p = palette(ColorSchemeId::Default, ThemeMode::Light);
        let dark_t = ComposerTheme::from_tokens(dark_p);
        let light_t = ComposerTheme::from_tokens(light_p);

        assert_eq!(dark_t.bg, dark_p.bg_card);
        assert_eq!(dark_t.text, dark_p.text_primary);
        assert_eq!(light_t.bg, light_p.bg_card);
        assert_eq!(light_t.text, light_p.text_primary);
        assert_ne!(dark_t.bg, light_t.bg);
        assert_eq!(light_t.border_focused, light_p.focus_ring);
        assert!((light_t.selection_bg.a - 0.30).abs() < 1e-4);
    }

    #[test]
    fn markdown_editing_helpers_handle_fences_lists_indent_shortcuts_and_url_paste() {
        assert!(is_inside_unclosed_code_fence("```rust\nlet x = 1;", 14));
        assert!(!is_inside_unclosed_code_fence(
            "```rust\nlet x = 1;\n```",
            22
        ));

        let (nl_fence, _) =
            apply_markdown_newline("```rust\n  let x = 1;", 20..20).expect("fence indent");
        assert_eq!(nl_fence, "```rust\n  let x = 1;\n  ");

        let (nl_bullet, _) = apply_markdown_newline("- item", 6..6).expect("bullet");
        assert_eq!(nl_bullet, "- item\n- ");

        let (nl_check, _) = apply_markdown_newline("- [ ] todo", 10..10).expect("checklist");
        assert_eq!(nl_check, "- [ ] todo\n- [ ] ");

        let (nl_ord, _) = apply_markdown_newline("1. first", 8..8).expect("ordered");
        assert_eq!(nl_ord, "1. first\n2. ");

        let (nl_exit, rng_exit) = apply_markdown_newline("- ", 2..2).expect("exit empty");
        assert_eq!(nl_exit, "");
        assert_eq!(rng_exit, 0..0);

        assert_eq!(apply_markdown_indent("plain line", 3..3, false), None);
        let (indented, _) = apply_markdown_indent("- item", 2..2, false).expect("indent");
        assert_eq!(indented, "  - item");
        let (outdented, _) = apply_markdown_indent("  - item", 4..4, true).expect("outdent");
        assert_eq!(outdented, "- item");

        let (bold, b_rng) = apply_markdown_shortcut("hello", 0..5, MarkdownShortcut::Bold);
        assert_eq!(bold, "**hello**");
        let (unbold, _) = apply_markdown_shortcut(&bold, b_rng, MarkdownShortcut::Bold);
        assert_eq!(unbold, "hello");

        let (italic, _) = apply_markdown_shortcut("hello", 0..5, MarkdownShortcut::Italic);
        assert_eq!(italic, "*hello*");

        let (code_inline, _) = apply_markdown_shortcut("x", 0..1, MarkdownShortcut::Code);
        assert_eq!(code_inline, "`x`");
        let (code_block, _) = apply_markdown_shortcut("a\nb", 0..3, MarkdownShortcut::Code);
        assert_eq!(code_block, "```\na\nb\n```");

        let (linked, _) =
            apply_markdown_paste_url("docs", 0..4, "https://example.com").expect("link");
        assert_eq!(linked, "[docs](https://example.com)");
        assert_eq!(
            apply_markdown_paste_url("https://a.com", 0..13, "https://b.com"),
            None
        );

        let mut st = ComposerState::new();
        st.set_text("Xin chào");
        st.extend_selection_left();
        assert_eq!(st.selected_text(), "o");
        st.extend_selection_left();
        assert_eq!(st.selected_text(), "ào");
        st.extend_selection_right();
        assert_eq!(st.selected_text(), "o");
    }

    #[test]
    fn held_enter_and_popup_confirm_are_ignored_to_prevent_duplicate_submits() {
        assert!(should_ignore_held_key_action(
            ComposerKeyAction::Submit,
            true
        ));
        assert!(!should_ignore_held_key_action(
            ComposerKeyAction::Submit,
            false
        ));
        assert!(should_ignore_held_key_action(
            ComposerKeyAction::PopupConfirm,
            true
        ));
        assert!(!should_ignore_held_key_action(
            ComposerKeyAction::InsertNewline,
            true
        ));
        assert!(!should_ignore_held_key_action(
            ComposerKeyAction::Navigate(1),
            true
        ));
    }

    #[test]
    fn wrap_logical_line_ranges_wraps_vietnamese_words_without_splitting_mid_word() {
        let line = "Lỗi input prompt không tự động xuống hàng khi gõ quá dài";
        // Deterministic 10.0px per character measurer (ignoring byte offset mid-char).
        let x_for_byte = |text: &str, byte_offset: usize| -> f32 {
            let clamped = clamp_char_boundary(text, byte_offset);
            (text[..clamped].chars().count() as f32) * 10.0
        };

        let ranges = wrap_logical_line_ranges(line, 160.0, |b| x_for_byte(line, b));
        let wrapped: Vec<&str> = ranges.iter().map(|r| &line[r.clone()]).collect();

        // Every boundary is on a valid UTF-8 char boundary and concatenates back verbatim.
        assert_eq!(wrapped.concat(), line);
        for range in &ranges {
            assert!(line.is_char_boundary(range.start));
            assert!(line.is_char_boundary(range.end));
        }

        // Words with Latin Extended Additional Vietnamese characters must stay intact.
        assert_eq!(
            wrapped,
            vec![
                "Lỗi input prompt ",
                "không tự động ",
                "xuống hàng khi ",
                "gõ quá dài",
            ]
        );
    }

    #[test]
    fn wrap_logical_line_ranges_handles_unbroken_tokens_trailing_spaces_leading_indent_and_edge_widths()
     {
        let char_x = |text: &str, byte_offset: usize| -> f32 {
            let clamped = clamp_char_boundary(text, byte_offset);
            (text[..clamped].chars().count() as f32) * 10.0
        };

        // Long unbroken token wraps cleanly at char boundaries without losing bytes.
        let url = "https://example.com/path";
        let url_ranges = wrap_logical_line_ranges(url, 80.0, |b| char_x(url, b));
        let url_parts: Vec<&str> = url_ranges.iter().map(|r| &url[r.clone()]).collect();
        assert_eq!(url_parts, vec!["https://", "example.", "com/path"]);
        assert_eq!(url_parts.concat(), url);

        // Single character wider than max_width still consumes one full char and terminates.
        let wide_word = "abc";
        let wide_ranges = wrap_logical_line_ranges(wide_word, 5.0, |b| char_x(wide_word, b));
        let wide_parts: Vec<&str> = wide_ranges.iter().map(|r| &wide_word[r.clone()]).collect();
        assert_eq!(wide_parts, vec!["a", "b", "c"]);

        // Trailing space at exact right edge hangs on line 1 instead of pulling "worl" down.
        let edge_spaces = "hello worl foo";
        let edge_ranges = wrap_logical_line_ranges(edge_spaces, 100.0, |b| char_x(edge_spaces, b));
        let edge_parts: Vec<&str> = edge_ranges
            .iter()
            .map(|r| &edge_spaces[r.clone()])
            .collect();
        assert_eq!(edge_parts, vec!["hello worl ", "foo"]);

        // Trailing spaces with no following word stay on line 1 without looping.
        let trailing = "hello        ";
        let trailing_ranges = wrap_logical_line_ranges(trailing, 60.0, |b| char_x(trailing, b));
        assert_eq!(trailing_ranges, vec![0..trailing.len()]);

        // Leading spaces do not produce a spurious blank whitespace-only first line.
        let leading_words = "   hello world";
        let leading_ranges =
            wrap_logical_line_ranges(leading_words, 80.0, |b| char_x(leading_words, b));
        let leading_parts: Vec<&str> = leading_ranges
            .iter()
            .map(|r| &leading_words[r.clone()])
            .collect();
        assert_eq!(leading_parts, vec!["   hello ", "world"]);

        let leading_unbroken = "   abcdefghijk";
        let leading_unbroken_ranges =
            wrap_logical_line_ranges(leading_unbroken, 80.0, |b| char_x(leading_unbroken, b));
        let leading_unbroken_parts: Vec<&str> = leading_unbroken_ranges
            .iter()
            .map(|r| &leading_unbroken[r.clone()])
            .collect();
        assert_eq!(leading_unbroken_parts, vec!["   abcde", "fghijk"]);

        // Empty line, non-positive width, and NaN safely return the full line.
        assert_eq!(wrap_logical_line_ranges("", 100.0, |_| 0.0), vec![0..0]);
        assert_eq!(
            wrap_logical_line_ranges("hello world", 0.0, |b| char_x("hello world", b)),
            vec![0.."hello world".len()]
        );
        assert_eq!(
            wrap_logical_line_ranges("hello world", -20.0, |b| char_x("hello world", b)),
            vec![0.."hello world".len()]
        );
        assert_eq!(
            wrap_logical_line_ranges("hello world", f32::NAN, |b| char_x("hello world", b)),
            vec![0.."hello world".len()]
        );

        // Zero-width NFD combining marks never split from their base letter.
        let nfd = "abce\u{0302}\u{0323}fg";
        let nfd_x = |byte_offset: usize| -> f32 {
            let clamped = clamp_char_boundary(nfd, byte_offset);
            let base_count = nfd[..clamped]
                .chars()
                .filter(|c| !is_combining_or_joiner(*c))
                .count();
            (base_count as f32) * 10.0
        };
        let nfd_ranges = wrap_logical_line_ranges(nfd, 40.0, nfd_x);
        let nfd_parts: Vec<&str> = nfd_ranges.iter().map(|r| &nfd[r.clone()]).collect();
        assert_eq!(nfd_parts, vec!["abce\u{0302}\u{0323}", "fg"]);

        // Base + combining marks wider than max_width keeps the whole cluster together.
        let single_nfd = "e\u{0302}\u{0323}f";
        let single_nfd_x = |byte_offset: usize| -> f32 {
            let clamped = clamp_char_boundary(single_nfd, byte_offset);
            let base_count = single_nfd[..clamped]
                .chars()
                .filter(|c| !is_combining_or_joiner(*c))
                .count();
            (base_count as f32) * 10.0
        };
        let single_nfd_ranges = wrap_logical_line_ranges(single_nfd, 5.0, single_nfd_x);
        let single_nfd_parts: Vec<&str> = single_nfd_ranges
            .iter()
            .map(|r| &single_nfd[r.clone()])
            .collect();
        assert_eq!(single_nfd_parts, vec!["e\u{0302}\u{0323}", "f"]);
    }

    #[test]
    fn wrap_text_visual_spans_combines_hard_newlines_soft_wraps_and_cursor_mapping() {
        let text = "abcde fghij\n\nTiếng 👋\n";
        let make_measurer = |line: &str| {
            let line = line.to_owned();
            move |byte_offset: usize| -> f32 {
                let clamped = clamp_char_boundary(&line, byte_offset);
                (line[..clamped].chars().count() as f32) * 10.0
            }
        };

        let spans = wrap_text_visual_spans(text, Some(60.0), make_measurer);
        let slices: Vec<(&str, bool)> = spans
            .iter()
            .map(|s| (&text[s.range.clone()], s.is_soft_wrapped_end))
            .collect();
        assert_eq!(
            slices,
            vec![
                ("abcde ", true),
                ("fghij", false),
                ("", false),
                ("Tiếng ", true),
                ("👋", false),
                ("", false),
            ]
        );

        // Soft-wrap boundary byte maps to the START of the next visual line.
        let soft_boundary = spans[0].range.end;
        assert_eq!(soft_boundary, spans[1].range.start);
        assert_eq!(visual_line_index_for_offset(&spans, soft_boundary), Some(1));

        // Every byte offset 0..=text.len() maps to a valid visual line index.
        for offset in 0..=text.len() {
            let idx = visual_line_index_for_offset(&spans, offset).expect("line index");
            let span = &spans[idx];
            assert!(offset >= span.range.start);
            if span.is_soft_wrapped_end {
                assert!(offset < span.range.end || idx + 1 == spans.len());
            } else {
                assert!(offset <= span.range.end || idx + 1 == spans.len());
            }
        }

        // Clamping on a soft-wrapped line steps back one UTF-8 char from range.end.
        assert_eq!(
            clamp_offset_for_visual_line(text, &spans[0], spans[0].range.end),
            spans[0].range.end - 1
        );
        // Multi-byte trailing char on soft-wrapped line steps back to valid char boundary.
        let vn_soft = &spans[3];
        let clamped_vn = clamp_offset_for_visual_line(text, vn_soft, vn_soft.range.end);
        assert!(text.is_char_boundary(clamped_vn));
        assert!(clamped_vn < vn_soft.range.end);
        // Hard-ended line preserves span.range.end.
        assert_eq!(
            clamp_offset_for_visual_line(text, &spans[1], spans[1].range.end),
            spans[1].range.end
        );
        // Empty span clamps to start.
        assert_eq!(
            clamp_offset_for_visual_line(text, &spans[2], 999),
            spans[2].range.start
        );

        // Unconstrained wrapping returns only hard-line spans with is_soft_wrapped_end == false.
        let hard_spans = wrap_text_visual_spans(text, None, make_measurer);
        assert_eq!(hard_spans.len(), 4);
        assert!(hard_spans.iter().all(|s| !s.is_soft_wrapped_end));
    }

    #[test]
    fn compute_cursor_reveal_scroll_y_scrolls_minimally_and_clamps() {
        // Caret already inside viewport: keep current offset unchanged.
        assert_eq!(
            compute_cursor_reveal_scroll_y(-40.0, 200.0, 100.0, 260.0, 140.0, 160.0),
            -40.0
        );
        // Caret below viewport: scroll down by exact delta (290 - 260 = 30 -> -70).
        assert_eq!(
            compute_cursor_reveal_scroll_y(-40.0, 200.0, 100.0, 260.0, 270.0, 290.0),
            -70.0
        );
        // Caret far below viewport: clamp at -max_scroll_y.
        assert_eq!(
            compute_cursor_reveal_scroll_y(-40.0, 200.0, 100.0, 260.0, 500.0, 520.0),
            -200.0
        );
        // Caret above viewport: scroll up by exact delta (100 - 80 = 20 -> -20).
        assert_eq!(
            compute_cursor_reveal_scroll_y(-40.0, 200.0, 100.0, 260.0, 80.0, 100.0),
            -20.0
        );
        // Caret far above viewport: clamp at 0.0.
        assert_eq!(
            compute_cursor_reveal_scroll_y(-40.0, 200.0, 100.0, 260.0, 10.0, 30.0),
            0.0
        );
        // Non-scrollable or degenerate viewport always returns 0.0.
        assert_eq!(
            compute_cursor_reveal_scroll_y(-20.0, 0.0, 100.0, 260.0, 280.0, 300.0),
            0.0
        );
        assert_eq!(
            compute_cursor_reveal_scroll_y(-20.0, 200.0, 200.0, 200.0, 210.0, 230.0),
            0.0
        );
    }

    #[test]
    fn mouse_selection_helpers_handle_drag_word_line_and_utf8() {
        let mut state = ComposerState::new();
        state.set_text("Xin chào rust_gpui!\nDòng thứ hai");

        // Drag right-to-left then back left-to-right around anchor.
        let anchor = "Xin chào ".len();
        state.set_cursor_offset(anchor);
        state.set_cursor_offset_extending("Xin ".len());
        assert_eq!(state.selected_text(), "chào ");
        state.set_cursor_offset_extending("Xin chào rust".len());
        assert_eq!(state.selected_text(), "rust");

        // Clicking again without shift clears selection anchor.
        state.set_cursor_offset(0);
        assert_eq!(state.selected_text(), "");

        // Double-click word selection respects underscores and Vietnamese UTF-8 chars.
        let rust_offset = state.content().find("gpui").unwrap();
        state.select_word_at(rust_offset);
        assert_eq!(state.selected_text(), "rust_gpui");

        let chao_offset = state.content().find("chào").unwrap() + 1; // mid-char byte
        state.select_word_at(chao_offset);
        assert_eq!(state.selected_text(), "chào");

        // Triple-click line selection stops at newline boundaries.
        state.select_line_at(0);
        assert_eq!(state.selected_text(), "Xin chào rust_gpui!");

        let line2_offset = state.content().find("thứ").unwrap();
        state.select_line_at(line2_offset);
        assert_eq!(state.selected_text(), "Dòng thứ hai");

        // Empty buffer word/line selection stays empty and safe.
        state.set_text("");
        state.select_word_at(0);
        assert_eq!(state.selected_range(), 0..0);
        state.select_line_at(0);
        assert_eq!(state.selected_range(), 0..0);
    }

    #[test]
    fn inline_mention_spans_highlight_skills_agents_and_files_safely() {
        let prompt = "/brainstorming nhờ @codex và @reviewer xem @src/main.rs cùng $tdd.";
        let spans = find_inline_mention_spans(prompt);
        let pairs: Vec<(&str, InlineMentionKind)> = spans
            .iter()
            .map(|s| (&prompt[s.range.start..s.range.end], s.kind))
            .collect();
        assert_eq!(
            pairs,
            vec![
                ("/brainstorming", InlineMentionKind::Skill),
                ("@codex", InlineMentionKind::Agent),
                ("@reviewer", InlineMentionKind::Agent),
                ("@src/main.rs", InlineMentionKind::File),
                ("$tdd", InlineMentionKind::Skill),
            ]
        );

        // Emails, file paths with leading `/`, `$100`, and code spans must NOT highlight.
        let safe = "gửi dev@opencode.ai, mở /Users/dev/a.rs, giá $100, `@codex` và ```\n@agy\n```";
        assert!(find_inline_mention_spans(safe).is_empty());

        // `build_styled_line_runs` preserves total byte length across overlapping IME + highlights.
        let theme = ComposerTheme::default();
        let font = Font {
            family: "Menlo".into(),
            features: Default::default(),
            fallbacks: None,
            weight: Default::default(),
            style: Default::default(),
        };
        let line_range = 0..prompt.len();
        let marked = 0..6;
        let runs = build_styled_line_runs(
            &line_range,
            prompt.len(),
            Some(&marked),
            &spans,
            &theme,
            &font,
            Hsla::from(theme.text),
        );
        let total_len: usize = runs.iter().map(|r| r.len).sum();
        assert_eq!(total_len, prompt.len());
        assert!(runs[0].underline.is_some());
        assert_eq!(runs[0].color, Hsla::from(theme.mention_skill_fg));
    }
}
