//! Native drag-to-select text support for GPUI 0.2.2 chat messages.
//!
//! `gpui::StyledText` exposes [`TextLayout::index_for_position`] but does not
//! implement built-in drag selection, double/triple-click, cross-block selection,
//! keyboard navigation, or floating action toolbars. This module keeps selection
//! state, word/line helpers, multi-block range calculation, and highlight merging
//! pure and unit-testable, wraps `StyledText` in [`SelectableText`] to capture
//! only already-prepainted layouts + bounds, and renders a compact floating
//! [`ChatSelectionPopover`] (`Copy`, `Quote`, `Send`, `Sub-session`).

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    App, Bounds, ClipboardItem, Context, Element, ElementId, FontWeight, GlobalElementId,
    HighlightStyle, Hsla, InspectorElementId, IntoElement, Keystroke, LayoutId, MouseButton,
    MouseDownEvent, Pixels, Point, Styled, StyledText, TextLayout, Window, div, prelude::*, px,
    size,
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

/// Returns `true` when the keystroke represents Copy (`Cmd+C` or `Ctrl+C`, no `Alt`/`Shift`).
pub fn is_copy_shortcut(key: &str, platform: bool, control: bool, alt: bool, shift: bool) -> bool {
    key.eq_ignore_ascii_case("c") && !alt && !shift && (platform ^ control)
}

/// Returns the previous valid UTF-8 character boundary strictly before `idx` (or `0`).
pub fn prev_char_boundary(text: &str, idx: usize) -> usize {
    let clamped = clamp_char_boundary(text, idx);
    text[..clamped]
        .char_indices()
        .next_back()
        .map_or(0, |(pos, _)| pos)
}

/// Returns the next valid UTF-8 character boundary strictly after `idx` (or `text.len()`).
pub fn next_char_boundary(text: &str, idx: usize) -> usize {
    let clamped = clamp_char_boundary(text, idx);
    if clamped >= text.len() {
        return text.len();
    }
    text[clamped..]
        .chars()
        .next()
        .map_or(text.len(), |ch| clamped.saturating_add(ch.len_utf8()))
}

fn char_class(ch: char) -> u8 {
    if ch.is_alphanumeric() || ch == '_' {
        0
    } else if ch.is_whitespace() {
        1
    } else {
        2
    }
}

/// Computes the UTF-8 byte range of the word/token around `offset` (for double-click selection).
pub fn word_range_at(text: &str, offset: usize) -> Range<usize> {
    if text.is_empty() {
        return 0..0;
    }
    let clamped = clamp_char_boundary(text, offset);
    let (pivot_idx, pivot_ch) = if clamped < text.len() {
        let Some(ch) = text[clamped..].chars().next() else {
            return clamped..clamped;
        };
        (clamped, ch)
    } else {
        let prev = prev_char_boundary(text, clamped);
        let Some(ch) = text[prev..clamped].chars().next() else {
            return clamped..clamped;
        };
        (prev, ch)
    };
    let target_kind = char_class(pivot_ch);
    let mut start = pivot_idx;
    while start > 0 {
        let prev = prev_char_boundary(text, start);
        let Some(ch) = text[prev..start].chars().next() else {
            break;
        };
        if char_class(ch) != target_kind {
            break;
        }
        start = prev;
    }
    let mut end = pivot_idx.saturating_add(pivot_ch.len_utf8());
    while end < text.len() {
        let Some(ch) = text[end..].chars().next() else {
            break;
        };
        if char_class(ch) != target_kind {
            break;
        }
        end = end.saturating_add(ch.len_utf8());
    }
    start..end
}

/// Computes the UTF-8 byte range of the logical (`\n`-delimited) line containing `offset`.
pub fn line_range_at(text: &str, offset: usize) -> Range<usize> {
    if text.is_empty() {
        return 0..0;
    }
    let clamped = clamp_char_boundary(text, offset);
    let start = text[..clamped]
        .rfind('\n')
        .map_or(0, |idx| idx.saturating_add(1));
    let end = text[clamped..]
        .find('\n')
        .map_or(text.len(), |rel| clamped.saturating_add(rel));
    start..end
}

/// Returns the start byte offset of the logical line containing `offset`.
pub fn line_start_at(text: &str, offset: usize) -> usize {
    line_range_at(text, offset).start
}

/// Returns the end byte offset of the logical line containing `offset`.
pub fn line_end_at(text: &str, offset: usize) -> usize {
    line_range_at(text, offset).end
}

/// Moves `offset` to the start of the previous word boundary (for `Alt+Left` / `Shift+Alt+Left`).
pub fn prev_word_boundary(text: &str, offset: usize) -> usize {
    let mut pos = clamp_char_boundary(text, offset);
    while pos > 0 {
        let prev = prev_char_boundary(text, pos);
        let Some(ch) = text[prev..pos].chars().next() else {
            break;
        };
        if !ch.is_whitespace() {
            break;
        }
        pos = prev;
    }
    if pos == 0 {
        return 0;
    }
    let target_kind = text[prev_char_boundary(text, pos)..pos]
        .chars()
        .next()
        .map_or(0, char_class);
    while pos > 0 {
        let prev = prev_char_boundary(text, pos);
        let Some(ch) = text[prev..pos].chars().next() else {
            break;
        };
        if char_class(ch) != target_kind {
            break;
        }
        pos = prev;
    }
    pos
}

/// Moves `offset` to the end of the next word boundary (for `Alt+Right` / `Shift+Alt+Right`).
pub fn next_word_boundary(text: &str, offset: usize) -> usize {
    let mut pos = clamp_char_boundary(text, offset);
    while pos < text.len() {
        let Some(ch) = text[pos..].chars().next() else {
            break;
        };
        if !ch.is_whitespace() {
            break;
        }
        pos = pos.saturating_add(ch.len_utf8());
    }
    if pos >= text.len() {
        return text.len();
    }
    let target_kind = text[pos..].chars().next().map_or(0, char_class);
    while pos < text.len() {
        let Some(ch) = text[pos..].chars().next() else {
            break;
        };
        if char_class(ch) != target_kind {
            break;
        }
        pos = pos.saturating_add(ch.len_utf8());
    }
    pos
}

/// Moves `offset` one logical line up (`delta < 0`) or down (`delta > 0`), preserving column.
/// Returns `None` if movement would cross past the start/end of `text`.
pub fn move_vertical_in_text(text: &str, offset: usize, delta: i32) -> Option<usize> {
    let cursor = clamp_char_boundary(text, offset);
    if delta < 0 {
        let before = &text[..cursor];
        let prev_nl = before.rfind('\n')?;
        let line_start = prev_nl.saturating_add(1);
        let target_col = text[line_start..cursor].chars().count();
        let prev_line_start = text[..prev_nl]
            .rfind('\n')
            .map_or(0, |idx| idx.saturating_add(1));
        let prev_line = &text[prev_line_start..prev_nl];
        let col_byte = prev_line
            .char_indices()
            .nth(target_col)
            .map_or(prev_line.len(), |(b, _)| b);
        Some(clamp_char_boundary(
            text,
            prev_line_start.saturating_add(col_byte),
        ))
    } else if delta > 0 {
        let after = &text[cursor..];
        let rel_next_nl = after.find('\n')?;
        let cur_line_start = text[..cursor]
            .rfind('\n')
            .map_or(0, |idx| idx.saturating_add(1));
        let target_col = text[cur_line_start..cursor].chars().count();
        let next_line_start = cursor.saturating_add(rel_next_nl).saturating_add(1);
        let next_line_end = text[next_line_start..]
            .find('\n')
            .map_or(text.len(), |rel| next_line_start.saturating_add(rel));
        let next_line = &text[next_line_start..next_line_end];
        let col_byte = next_line
            .char_indices()
            .nth(target_col)
            .map_or(next_line.len(), |(b, _)| b);
        Some(clamp_char_boundary(
            text,
            next_line_start.saturating_add(col_byte),
        ))
    } else {
        Some(cursor)
    }
}

/// Logical navigation action derived from a `Shift+<nav>` keystroke on an active chat selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatSelectionNavAction {
    Left,
    Right,
    Up,
    Down,
    WordLeft,
    WordRight,
    LineStart,
    LineEnd,
    DocStart,
    DocEnd,
}

/// Maps a keystroke to a [`ChatSelectionNavAction`] when extending chat text selection.
pub fn resolve_chat_selection_nav_key(keystroke: &Keystroke) -> Option<ChatSelectionNavAction> {
    let mods = keystroke.modifiers;
    if !mods.shift {
        return None;
    }
    let key = keystroke.key.as_str();
    match key {
        "left" => {
            if mods.platform && !mods.control && !mods.alt {
                Some(ChatSelectionNavAction::LineStart)
            } else if mods.alt && !mods.platform && !mods.control {
                Some(ChatSelectionNavAction::WordLeft)
            } else if !mods.platform && !mods.control && !mods.alt {
                Some(ChatSelectionNavAction::Left)
            } else {
                None
            }
        }
        "right" => {
            if mods.platform && !mods.control && !mods.alt {
                Some(ChatSelectionNavAction::LineEnd)
            } else if mods.alt && !mods.platform && !mods.control {
                Some(ChatSelectionNavAction::WordRight)
            } else if !mods.platform && !mods.control && !mods.alt {
                Some(ChatSelectionNavAction::Right)
            } else {
                None
            }
        }
        "up" if !mods.platform && !mods.control && !mods.alt => Some(ChatSelectionNavAction::Up),
        "down" if !mods.platform && !mods.control && !mods.alt => {
            Some(ChatSelectionNavAction::Down)
        }
        "home" if !mods.alt && !mods.control => {
            if mods.platform {
                Some(ChatSelectionNavAction::DocStart)
            } else {
                Some(ChatSelectionNavAction::LineStart)
            }
        }
        "end" if !mods.alt && !mods.control => {
            if mods.platform {
                Some(ChatSelectionNavAction::DocEnd)
            } else {
                Some(ChatSelectionNavAction::LineEnd)
            }
        }
        _ => None,
    }
}

/// Lightweight text snapshot for pure multi-block selection computation & tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockTextSnapshot {
    pub block_id: String,
    pub full_text: String,
}

/// Computes per-block highlight ranges and joined selected text across an ordered slice of blocks.
pub fn compute_multi_block_selection(
    ordered_blocks: &[BlockTextSnapshot],
    anchor_block_id: &str,
    anchor_byte: usize,
    head_block_id: &str,
    head_byte: usize,
) -> (Vec<(String, Range<usize>)>, String) {
    let Some(anchor_idx) = ordered_blocks
        .iter()
        .position(|b| b.block_id == anchor_block_id)
    else {
        return (Vec::new(), String::new());
    };
    let Some(head_idx) = ordered_blocks
        .iter()
        .position(|b| b.block_id == head_block_id)
    else {
        return (Vec::new(), String::new());
    };

    if anchor_idx == head_idx {
        let block = &ordered_blocks[anchor_idx];
        let a = clamp_char_boundary(&block.full_text, anchor_byte);
        let b = clamp_char_boundary(&block.full_text, head_byte);
        let (s, e) = if a <= b { (a, b) } else { (b, a) };
        if s >= e {
            return (Vec::new(), String::new());
        }
        return (
            vec![(block.block_id.clone(), s..e)],
            block.full_text[s..e].to_string(),
        );
    }

    let (start_idx, start_byte, end_idx, end_byte) = if anchor_idx < head_idx {
        (anchor_idx, anchor_byte, head_idx, head_byte)
    } else {
        (head_idx, head_byte, anchor_idx, anchor_byte)
    };

    let mut ranges = Vec::with_capacity(end_idx.saturating_sub(start_idx).saturating_add(1));
    let mut parts = Vec::with_capacity(end_idx.saturating_sub(start_idx).saturating_add(1));

    for (idx, block) in ordered_blocks
        .iter()
        .enumerate()
        .take(end_idx.saturating_add(1))
        .skip(start_idx)
    {
        let (s, e) = if idx == start_idx {
            let s = clamp_char_boundary(&block.full_text, start_byte);
            (s, block.full_text.len())
        } else if idx == end_idx {
            let e = clamp_char_boundary(&block.full_text, end_byte);
            (0, e)
        } else {
            (0, block.full_text.len())
        };
        if s < e {
            ranges.push((block.block_id.clone(), s..e));
            parts.push(&block.full_text[s..e]);
        }
    }

    (ranges, parts.join("\n"))
}

/// Active or completed text selection spanning one or more rendered markdown/code blocks.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatTextSelection {
    pub block_id: String,
    pub head_block_id: String,
    pub session_id: String,
    pub message_id: String,
    pub author: String,
    pub full_text: String,
    pub anchor_byte: usize,
    pub head_byte: usize,
    pub anchor_point: Point<Pixels>,
    pub head_point: Point<Pixels>,
    pub dragging: bool,
    pub block_ranges: Vec<(String, Range<usize>)>,
    pub selected_text_cache: String,
}

impl ChatTextSelection {
    /// Returns the ordered `(start..end)` byte range for single-block selections.
    pub fn ordered_range(&self) -> Range<usize> {
        let a = clamp_char_boundary(&self.full_text, self.anchor_byte);
        let b = clamp_char_boundary(&self.full_text, self.head_byte);
        if a <= b { a..b } else { b..a }
    }

    /// Returns the selected byte range inside `block_id`, if any.
    pub fn range_for_block(&self, block_id: &str) -> Option<Range<usize>> {
        if !self.block_ranges.is_empty() {
            return self
                .block_ranges
                .iter()
                .find(|(id, _)| id == block_id)
                .map(|(_, r)| r.clone())
                .filter(|r| r.start < r.end);
        }
        if self.block_id == block_id {
            let r = self.ordered_range();
            return (r.start < r.end).then_some(r);
        }
        None
    }

    /// Returns `true` when the selection covers zero bytes.
    pub fn is_empty(&self) -> bool {
        if !self.block_ranges.is_empty() {
            return self.selected_text_cache.is_empty();
        }
        let r = self.ordered_range();
        r.start >= r.end
    }

    /// Returns the currently selected substring safely sliced on UTF-8 boundaries.
    pub fn selected_text(&self) -> &str {
        if !self.block_ranges.is_empty() {
            return &self.selected_text_cache;
        }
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

    /// Updates `block_ranges` and `selected_text_cache` for single-block selection.
    pub fn sync_single_block_cache(&mut self) {
        let r = self.ordered_range();
        self.head_block_id = self.block_id.clone();
        if r.start < r.end {
            self.selected_text_cache = self.full_text[r.clone()].to_string();
            self.block_ranges = vec![(self.block_id.clone(), r)];
        } else {
            self.selected_text_cache.clear();
            self.block_ranges.clear();
        }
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

/// Stored layout and metadata for a prepainted markdown/code block.
#[derive(Clone)]
pub struct RegisteredBlock {
    pub block_id: String,
    pub session_id: String,
    pub full_text: String,
    pub bounds: Bounds<Pixels>,
    pub layout: TextLayout,
}

/// Shared registry storing only already-prepainted [`RegisteredBlock`] instances keyed
/// by unique markdown/code block id.
#[derive(Default, Clone)]
pub struct TextLayoutRegistry(pub Rc<RefCell<HashMap<String, RegisteredBlock>>>);

impl TextLayoutRegistry {
    pub fn insert_block(&self, block: RegisteredBlock) {
        self.0.borrow_mut().insert(block.block_id.clone(), block);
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
        let layout = self.0.borrow().get(block_id).map(|b| b.layout.clone())?;
        let raw_idx = match layout.index_for_position(position) {
            Ok(ix) | Err(ix) => ix,
        };
        Some(clamp_char_boundary(text, raw_idx))
    }

    /// Returns all prepainted blocks for `session_id` sorted in top-to-bottom, left-to-right order.
    pub fn ordered_blocks_for_session(&self, session_id: &str) -> Vec<RegisteredBlock> {
        let mut blocks: Vec<RegisteredBlock> = self
            .0
            .borrow()
            .values()
            .filter(|b| b.session_id == session_id && !b.full_text.is_empty())
            .cloned()
            .collect();
        blocks.sort_by(|a, b| {
            let ay = f32::from(a.bounds.origin.y);
            let by = f32::from(b.bounds.origin.y);
            let ax = f32::from(a.bounds.origin.x);
            let bx = f32::from(b.bounds.origin.x);
            ay.total_cmp(&by)
                .then_with(|| ax.total_cmp(&bx))
                .then_with(|| a.block_id.cmp(&b.block_id))
        });
        blocks
    }

    /// Finds the best matching block and clamped UTF-8 byte index for a drag position.
    pub fn hit_test_for_drag(
        &self,
        session_id: &str,
        position: Point<Pixels>,
    ) -> Option<(RegisteredBlock, usize)> {
        let blocks = self.ordered_blocks_for_session(session_id);
        if blocks.is_empty() {
            return None;
        }
        let px_x = f32::from(position.x);
        let px_y = f32::from(position.y);

        // Prefer a block whose bounds directly contain the pointer.
        let best = blocks
            .iter()
            .find(|b| b.bounds.contains(&position))
            .or_else(|| {
                blocks.iter().min_by(|a, b| {
                    let dist = |blk: &RegisteredBlock| -> (f32, f32) {
                        let top = f32::from(blk.bounds.origin.y);
                        let bottom = top + f32::from(blk.bounds.size.height);
                        let left = f32::from(blk.bounds.origin.x);
                        let right = left + f32::from(blk.bounds.size.width);
                        let dy = if px_y < top {
                            top - px_y
                        } else if px_y > bottom {
                            px_y - bottom
                        } else {
                            0.0
                        };
                        let dx = if px_x < left {
                            left - px_x
                        } else if px_x > right {
                            px_x - right
                        } else {
                            0.0
                        };
                        (dy, dx)
                    };
                    let (ady, adx) = dist(a);
                    let (bdy, bdx) = dist(b);
                    ady.total_cmp(&bdy).then_with(|| adx.total_cmp(&bdx))
                })
            })?;

        let raw_idx = match best.layout.index_for_position(position) {
            Ok(ix) | Err(ix) => ix,
        };
        let clamped = clamp_char_boundary(&best.full_text, raw_idx);
        Some((best.clone(), clamped))
    }
}

/// Thin wrapper around [`StyledText`] that records its [`TextLayout`] and bounds
/// into a [`TextLayoutRegistry`] strictly after `prepaint` completes.
pub struct SelectableText {
    inner: StyledText,
    block_id: String,
    session_id: String,
    full_text: String,
    registry: TextLayoutRegistry,
}

impl SelectableText {
    pub fn new(
        inner: StyledText,
        block_id: String,
        session_id: String,
        full_text: String,
        registry: TextLayoutRegistry,
    ) -> Self {
        Self {
            inner,
            block_id,
            session_id,
            full_text,
            registry,
        }
    }

    pub fn layout_clone(&self) -> Option<TextLayout> {
        Some(self.inner.layout().clone())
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
        self.registry.insert_block(RegisteredBlock {
            block_id: self.block_id.clone(),
            session_id: self.session_id.clone(),
            full_text: self.full_text.clone(),
            bounds,
            layout: self.inner.layout().clone(),
        });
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
    /// Recomputes `block_ranges` and `selected_text_cache` from the current layout registry.
    fn recompute_chat_selection_cache(&mut self) {
        let Some(sel) = self.chat_selection.as_mut() else {
            return;
        };
        if sel.block_id == sel.head_block_id {
            sel.sync_single_block_cache();
            return;
        }
        let ordered: Vec<BlockTextSnapshot> = self
            .text_layouts
            .ordered_blocks_for_session(&sel.session_id)
            .into_iter()
            .map(|b| BlockTextSnapshot {
                block_id: b.block_id,
                full_text: b.full_text,
            })
            .collect();
        let (ranges, joined) = compute_multi_block_selection(
            &ordered,
            &sel.block_id,
            sel.anchor_byte,
            &sel.head_block_id,
            sel.head_byte,
        );
        if ranges.is_empty() {
            sel.sync_single_block_cache();
        } else {
            sel.block_ranges = ranges;
            sel.selected_text_cache = joined;
        }
    }

    /// Starts, extends (`Shift+Click`), double-clicks (word), or triple-clicks (line)
    /// text selection inside rendered markdown/code blocks.
    pub(crate) fn begin_chat_text_selection_with_click(
        &mut self,
        target: SelectionTarget,
        position: Point<Pixels>,
        click_count: usize,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(self.focus_handle());

        let Some(byte_idx) = self.text_layouts.byte_index_for_position(
            &target.block_id,
            &target.full_text,
            position,
        ) else {
            return;
        };

        if click_count == 2 {
            let range = word_range_at(&target.full_text, byte_idx);
            let mut sel = ChatTextSelection {
                block_id: target.block_id.clone(),
                head_block_id: target.block_id,
                session_id: target.session_id,
                message_id: target.message_id,
                author: target.author,
                full_text: target.full_text,
                anchor_byte: range.start,
                head_byte: range.end,
                anchor_point: position,
                head_point: position,
                dragging: false,
                block_ranges: Vec::new(),
                selected_text_cache: String::new(),
            };
            sel.sync_single_block_cache();
            self.chat_selection = (!sel.is_empty()).then_some(sel);
            cx.notify();
            return;
        }

        if click_count >= 3 {
            let range = line_range_at(&target.full_text, byte_idx);
            let mut sel = ChatTextSelection {
                block_id: target.block_id.clone(),
                head_block_id: target.block_id,
                session_id: target.session_id,
                message_id: target.message_id,
                author: target.author,
                full_text: target.full_text,
                anchor_byte: range.start,
                head_byte: range.end,
                anchor_point: position,
                head_point: position,
                dragging: false,
                block_ranges: Vec::new(),
                selected_text_cache: String::new(),
            };
            sel.sync_single_block_cache();
            self.chat_selection = (!sel.is_empty()).then_some(sel);
            cx.notify();
            return;
        }

        if shift
            && let Some(existing) = self.chat_selection.as_mut()
            && existing.session_id == target.session_id
        {
            existing.head_block_id = target.block_id;
            existing.head_byte = byte_idx;
            existing.head_point = position;
            existing.dragging = false;
            self.recompute_chat_selection_cache();
            cx.notify();
            return;
        }

        self.chat_selection = Some(ChatTextSelection {
            block_id: target.block_id.clone(),
            head_block_id: target.block_id,
            session_id: target.session_id,
            message_id: target.message_id,
            author: target.author,
            full_text: target.full_text,
            anchor_byte: byte_idx,
            head_byte: byte_idx,
            anchor_point: position,
            head_point: position,
            dragging: true,
            block_ranges: Vec::new(),
            selected_text_cache: String::new(),
        });
        cx.notify();
    }

    /// Extends the active drag selection toward `position`, supporting cross-block dragging.
    pub(crate) fn update_chat_text_selection_drag(
        &mut self,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some((session_id, prev_head_block, prev_head_byte)) = self
            .chat_selection
            .as_ref()
            .filter(|s| s.dragging)
            .map(|s| (s.session_id.clone(), s.head_block_id.clone(), s.head_byte))
        else {
            return;
        };

        let Some((hit_block, byte_idx)) =
            self.text_layouts.hit_test_for_drag(&session_id, position)
        else {
            return;
        };

        if prev_head_block == hit_block.block_id && prev_head_byte == byte_idx {
            return;
        }

        if let Some(sel) = self.chat_selection.as_mut() {
            sel.head_block_id = hit_block.block_id;
            sel.head_byte = byte_idx;
            sel.head_point = position;
            self.recompute_chat_selection_cache();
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
        self.recompute_chat_selection_cache();
        if self.chat_selection.as_ref().is_some_and(|s| s.is_empty()) {
            self.chat_selection = None;
        }
        cx.notify();
    }

    /// Handles `Shift+Arrow`, `Shift+Home/End`, `Shift+Alt+Arrow`, and `Shift+Cmd+Arrow`
    /// to extend the active chat text selection (including across adjacent blocks).
    pub(crate) fn handle_chat_selection_nav_key(
        &mut self,
        keystroke: &Keystroke,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(action) = resolve_chat_selection_nav_key(keystroke) else {
            return false;
        };
        let Some((session_id, cur_head_block, cur_head_byte)) = self
            .chat_selection
            .as_ref()
            .filter(|s| !s.is_empty())
            .map(|s| (s.session_id.clone(), s.head_block_id.clone(), s.head_byte))
        else {
            return false;
        };

        let ordered = self.text_layouts.ordered_blocks_for_session(&session_id);
        let Some(cur_idx) = ordered.iter().position(|b| b.block_id == cur_head_block) else {
            return false;
        };
        let cur_block = &ordered[cur_idx];
        let cur_text = &cur_block.full_text;

        let (next_block_id, next_byte) = match action {
            ChatSelectionNavAction::Left => {
                if cur_head_byte > 0 {
                    (cur_head_block, prev_char_boundary(cur_text, cur_head_byte))
                } else if cur_idx > 0 {
                    let prev = &ordered[cur_idx.saturating_sub(1)];
                    (prev.block_id.clone(), prev.full_text.len())
                } else {
                    (cur_head_block, 0)
                }
            }
            ChatSelectionNavAction::Right => {
                if cur_head_byte < cur_text.len() {
                    (cur_head_block, next_char_boundary(cur_text, cur_head_byte))
                } else if cur_idx.saturating_add(1) < ordered.len() {
                    let next = &ordered[cur_idx.saturating_add(1)];
                    (next.block_id.clone(), 0)
                } else {
                    (cur_head_block, cur_text.len())
                }
            }
            ChatSelectionNavAction::WordLeft => {
                if cur_head_byte > 0 {
                    (cur_head_block, prev_word_boundary(cur_text, cur_head_byte))
                } else if cur_idx > 0 {
                    let prev = &ordered[cur_idx.saturating_sub(1)];
                    (
                        prev.block_id.clone(),
                        prev_word_boundary(&prev.full_text, prev.full_text.len()),
                    )
                } else {
                    (cur_head_block, 0)
                }
            }
            ChatSelectionNavAction::WordRight => {
                if cur_head_byte < cur_text.len() {
                    (cur_head_block, next_word_boundary(cur_text, cur_head_byte))
                } else if cur_idx.saturating_add(1) < ordered.len() {
                    let next = &ordered[cur_idx.saturating_add(1)];
                    (
                        next.block_id.clone(),
                        next_word_boundary(&next.full_text, 0),
                    )
                } else {
                    (cur_head_block, cur_text.len())
                }
            }
            ChatSelectionNavAction::Up => {
                if let Some(pos) = move_vertical_in_text(cur_text, cur_head_byte, -1) {
                    (cur_head_block, pos)
                } else if cur_idx > 0 {
                    let prev = &ordered[cur_idx.saturating_sub(1)];
                    (
                        prev.block_id.clone(),
                        line_start_at(&prev.full_text, prev.full_text.len()),
                    )
                } else {
                    (cur_head_block, 0)
                }
            }
            ChatSelectionNavAction::Down => {
                if let Some(pos) = move_vertical_in_text(cur_text, cur_head_byte, 1) {
                    (cur_head_block, pos)
                } else if cur_idx.saturating_add(1) < ordered.len() {
                    let next = &ordered[cur_idx.saturating_add(1)];
                    (next.block_id.clone(), line_end_at(&next.full_text, 0))
                } else {
                    (cur_head_block, cur_text.len())
                }
            }
            ChatSelectionNavAction::LineStart => {
                (cur_head_block, line_start_at(cur_text, cur_head_byte))
            }
            ChatSelectionNavAction::LineEnd => {
                (cur_head_block, line_end_at(cur_text, cur_head_byte))
            }
            ChatSelectionNavAction::DocStart => {
                let first = &ordered[0];
                (first.block_id.clone(), 0)
            }
            ChatSelectionNavAction::DocEnd => {
                let last = &ordered[ordered.len().saturating_sub(1)];
                (last.block_id.clone(), last.full_text.len())
            }
        };

        if let Some(sel) = self.chat_selection.as_mut() {
            sel.head_block_id = next_block_id;
            sel.head_byte = next_byte;
            sel.dragging = false;
            self.recompute_chat_selection_cache();
            cx.notify();
        }
        true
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

    /// Renders the Go-style floating selection toolbar (`Copy`, `Quote`, `Send`, `Sub-session`)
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
    use gpui::Modifiers;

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
            head_block_id: "b0".into(),
            session_id: "s1".into(),
            message_id: "m1".into(),
            author: "Assistant".into(),
            full_text: text.to_string(),
            anchor_byte: 12, // inside 4-byte emoji
            head_byte: 1,    // inside 'i'
            anchor_point: Point::new(px(10.0), px(20.0)),
            head_point: Point::new(px(80.0), px(20.0)),
            dragging: false,
            block_ranges: Vec::new(),
            selected_text_cache: String::new(),
        };
        assert!(!sel.is_empty());
        let slice = sel.selected_text();
        assert!(text.contains(slice));
        assert_eq!(
            sel.to_quote().map(|q| q.text),
            Some(slice.trim().to_string())
        );
    }

    #[test]
    fn copy_shortcut_accepts_cmd_c_and_ctrl_c_only() {
        assert!(is_copy_shortcut("c", true, false, false, false));
        assert!(is_copy_shortcut("C", true, false, false, false));
        assert!(is_copy_shortcut("c", false, true, false, false));
        assert!(is_copy_shortcut("C", false, true, false, false));
        assert!(!is_copy_shortcut("c", true, true, false, false));
        assert!(!is_copy_shortcut("c", false, false, false, false));
        assert!(!is_copy_shortcut("c", false, true, false, true));
        assert!(!is_copy_shortcut("c", true, false, true, false));
        assert!(!is_copy_shortcut("v", false, true, false, false));
    }

    #[test]
    fn word_and_line_range_at_handles_vietnamese_and_identifiers() {
        let text = "Xin chào foo_bar!\nDòng thứ hai";
        let w1 = word_range_at(text, 5); // inside "chào"
        assert_eq!(&text[w1], "chào");
        let w2 = word_range_at(text, text.find("bar").unwrap());
        assert_eq!(&text[w2], "foo_bar");
        let l1 = line_range_at(text, 2);
        assert_eq!(&text[l1], "Xin chào foo_bar!");
        let l2 = line_range_at(text, text.len());
        assert_eq!(&text[l2], "Dòng thứ hai");
    }

    #[test]
    fn multi_block_selection_supports_forward_and_backward_drag() {
        let blocks = vec![
            BlockTextSnapshot {
                block_id: "b1".into(),
                full_text: "First paragraph".into(),
            },
            BlockTextSnapshot {
                block_id: "b2".into(),
                full_text: "Middle line".into(),
            },
            BlockTextSnapshot {
                block_id: "b3".into(),
                full_text: "Last paragraph".into(),
            },
        ];

        let (ranges, joined) = compute_multi_block_selection(&blocks, "b1", 6, "b3", 4);
        assert_eq!(ranges.len(), 3);
        assert_eq!(ranges[0], ("b1".into(), 6..15));
        assert_eq!(ranges[1], ("b2".into(), 0..11));
        assert_eq!(ranges[2], ("b3".into(), 0..4));
        assert_eq!(joined, "paragraph\nMiddle line\nLast");

        let (rev_ranges, rev_joined) = compute_multi_block_selection(&blocks, "b3", 4, "b1", 6);
        assert_eq!(rev_ranges, ranges);
        assert_eq!(rev_joined, joined);
    }

    #[test]
    fn resolve_chat_selection_nav_key_maps_shift_shortcuts() {
        let ks = |key: &str, mods: Modifiers| Keystroke {
            modifiers: mods,
            key: key.to_string(),
            key_char: None,
        };
        let shift = Modifiers {
            shift: true,
            ..Modifiers::default()
        };
        let shift_alt = Modifiers {
            shift: true,
            alt: true,
            ..Modifiers::default()
        };
        let shift_cmd = Modifiers {
            shift: true,
            platform: true,
            ..Modifiers::default()
        };

        assert_eq!(
            resolve_chat_selection_nav_key(&ks("left", shift)),
            Some(ChatSelectionNavAction::Left)
        );
        assert_eq!(
            resolve_chat_selection_nav_key(&ks("right", shift)),
            Some(ChatSelectionNavAction::Right)
        );
        assert_eq!(
            resolve_chat_selection_nav_key(&ks("up", shift)),
            Some(ChatSelectionNavAction::Up)
        );
        assert_eq!(
            resolve_chat_selection_nav_key(&ks("down", shift)),
            Some(ChatSelectionNavAction::Down)
        );
        assert_eq!(
            resolve_chat_selection_nav_key(&ks("left", shift_alt)),
            Some(ChatSelectionNavAction::WordLeft)
        );
        assert_eq!(
            resolve_chat_selection_nav_key(&ks("right", shift_cmd)),
            Some(ChatSelectionNavAction::LineEnd)
        );
        assert_eq!(
            resolve_chat_selection_nav_key(&ks("left", Modifiers::default())),
            None
        );
    }

    #[test]
    fn word_and_vertical_navigation_in_text_works() {
        let text = "one two\nthree four\nfive";
        assert_eq!(prev_word_boundary(text, 7), 4); // "two" -> start of "two"
        assert_eq!(next_word_boundary(text, 0), 3); // "one" -> end of "one"
        assert_eq!(move_vertical_in_text(text, 4, 1), Some(12)); // row 0 col 4 -> row 1 col 4 ("three four")
        assert_eq!(move_vertical_in_text(text, 12, -1), Some(4));
        assert_eq!(move_vertical_in_text(text, 1, -1), None);
        assert_eq!(move_vertical_in_text(text, text.len(), 1), None);
    }
}
