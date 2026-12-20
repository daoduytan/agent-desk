use std::ops::Range;
use std::rc::Rc;

use gpui::{
    App, Bounds, ClipboardEntry, ClipboardItem, Context, Element, ElementId, ElementInputHandler,
    Entity, EntityInputHandler, FocusHandle, GlobalElementId, Image, InspectorElementId,
    IntoElement, KeyDownEvent, LayoutId, MouseButton, MouseDownEvent, PaintQuad, Pixels, Point,
    Render, Rgba, ShapedLine, SharedString, Style, TextRun, UTF16Selection, UnderlineStyle, Window,
    div, fill, point, prelude::*, px, relative, rgb, rgba, size,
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
        }
    }
}

type SubmitCallback = Rc<dyn Fn(String, &mut Window, &mut App) + 'static>;
type EscapeCallback = Rc<dyn Fn(&mut Window, &mut App) + 'static>;
type NavigateCallback = Rc<dyn Fn(i32, &mut Window, &mut App) + 'static>;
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

/// Pure, GPU-free prompt composer state with UTF-16 <-> UTF-8 IME safety.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ComposerState {
    content: String,
    selected_range: Range<usize>,
    marked_range: Option<Range<usize>>,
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
        if !self.selected_range.is_empty() {
            let start = clamp_char_boundary(&self.content, self.selected_range.start);
            self.selected_range = start..start;
        } else {
            let prev = self.previous_char_boundary(self.selected_range.start);
            self.selected_range = prev..prev;
        }
    }

    pub fn move_right(&mut self) {
        if !self.selected_range.is_empty() {
            let end = clamp_char_boundary(&self.content, self.selected_range.end);
            self.selected_range = end..end;
        } else {
            let next = self.next_char_boundary(self.selected_range.end);
            self.selected_range = next..next;
        }
    }

    pub fn move_home(&mut self) {
        self.selected_range = 0..0;
    }

    pub fn move_end(&mut self) {
        let end = self.content.len();
        self.selected_range = end..end;
    }

    pub fn select_all(&mut self) {
        self.selected_range = 0..self.content.len();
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
        self.marked_range = None;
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

/// Returns `true` for app-global shortcuts (`Cmd+Q`, `Cmd+W`, `Cmd+R`, `Cmd+B`, `Cmd+K`)
/// that `ComposerView::on_key_down` must let propagate to GPUI's global keybindings.
pub fn should_propagate_global_shortcut(
    key: &str,
    platform: bool,
    shift: bool,
    control: bool,
    alt: bool,
) -> bool {
    platform
        && !shift
        && !control
        && !alt
        && matches!(
            key.to_ascii_lowercase().as_str(),
            "q" | "w" | "r" | "b" | "k"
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
        "up" if !shift && has_on_navigate => ComposerKeyAction::Navigate(-1),
        "down" if !shift && has_on_navigate => ComposerKeyAction::Navigate(1),
        _ => ComposerKeyAction::Ignore,
    }
}

struct LayoutLine {
    range: Range<usize>,
    shaped: ShapedLine,
    top: Pixels,
    height: Pixels,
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
    on_submit: SubmitCallback,
    on_escape: Option<EscapeCallback>,
    on_navigate: Option<NavigateCallback>,
    on_popup_confirm: Option<EscapeCallback>,
    on_paste_image: Option<PasteImageCallback>,
    popup_capture: bool,
    last_lines: Vec<LayoutLine>,
    last_bounds: Option<Bounds<Pixels>>,
    last_line_height: Option<Pixels>,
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
            on_submit: Rc::new(on_submit),
            on_escape: None,
            on_navigate: None,
            on_popup_confirm: None,
            on_paste_image: None,
            popup_capture: false,
            last_lines: Vec::new(),
            last_bounds: None,
            last_line_height: None,
        }
    }

    pub fn set_single_line(&mut self, single_line: bool) {
        self.single_line = single_line;
        if single_line && self.state.content().contains(['\r', '\n']) {
            let normalized = normalize_single_line_paste(self.state.content());
            self.state.set_text(normalized);
        }
    }

    pub fn set_on_escape(&mut self, cb: impl Fn(&mut Window, &mut App) + 'static) {
        self.on_escape = Some(Rc::new(cb));
    }

    pub fn set_on_navigate(&mut self, cb: impl Fn(i32, &mut Window, &mut App) + 'static) {
        self.on_navigate = Some(Rc::new(cb));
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
        cx.notify();
    }

    pub fn insert_skill_command(&mut self, skill_name: &str, cx: &mut Context<Self>) {
        self.state.insert_skill_command(skill_name);
        cx.notify();
    }

    pub fn take_trimmed_prompt(&mut self, cx: &mut Context<Self>) -> Option<String> {
        let prompt = self.state.take_trimmed_prompt();
        if prompt.is_some() {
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
        Some(clamp_char_boundary(
            self.state.content(),
            line.range.start.saturating_add(local_utf8),
        ))
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle);
        if !self.disabled
            && let Some(idx) = self.byte_index_for_point(event.position)
        {
            self.state.set_cursor_offset(idx);
            cx.notify();
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;

        if should_propagate_global_shortcut(key, mods.platform, mods.shift, mods.control, mods.alt)
        {
            return;
        }

        if self.disabled {
            return;
        }

        let no_cmd_ctrl_alt = !mods.platform && !mods.control && !mods.alt;
        let cmd_only = mods.platform && !mods.shift && !mods.control && !mods.alt;
        let not_composing = !self.state.is_composing_ime();

        match resolve_composer_key_action(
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
        ) {
            ComposerKeyAction::ConsumeNoOp => {
                cx.stop_propagation();
                return;
            }
            ComposerKeyAction::InsertNewline => {
                self.state.insert_newline();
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
                cx.notify();
                cx.stop_propagation();
            }
            "delete" if no_cmd_ctrl_alt && !mods.shift && not_composing => {
                self.state.delete_forward();
                cx.notify();
                cx.stop_propagation();
            }
            "left" if !mods.shift && !mods.control && !mods.alt && not_composing => {
                if mods.platform {
                    self.state.move_home();
                } else {
                    self.state.move_left();
                }
                cx.notify();
                cx.stop_propagation();
            }
            "right" if !mods.shift && !mods.control && !mods.alt && not_composing => {
                if mods.platform {
                    self.state.move_end();
                } else {
                    self.state.move_right();
                }
                cx.notify();
                cx.stop_propagation();
            }
            "home" if no_cmd_ctrl_alt && !mods.shift && not_composing => {
                self.state.move_home();
                cx.notify();
                cx.stop_propagation();
            }
            "end" if no_cmd_ctrl_alt && !mods.shift && not_composing => {
                self.state.move_end();
                cx.notify();
                cx.stop_propagation();
            }
            "a" | "A" if cmd_only => {
                self.state.select_all();
                cx.notify();
                cx.stop_propagation();
            }
            "c" | "C" if cmd_only => {
                let selected = self.state.selected_text().to_owned();
                if !selected.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(selected));
                }
                cx.stop_propagation();
            }
            "x" | "X" if cmd_only => {
                let selected = self.state.selected_text().to_owned();
                if !selected.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(selected));
                    self.state.backspace();
                    cx.notify();
                }
                cx.stop_propagation();
            }
            "v" | "V" if cmd_only => {
                let clipboard = cx.read_from_clipboard();
                if let Some(text) = clipboard.as_ref().and_then(|item| item.text()) {
                    let normalized = self.normalize_inserted_text(&text);
                    self.state.insert_text(&normalized);
                    cx.notify();
                } else if let Some(image) = clipboard.and_then(|item| {
                    item.into_entries().find_map(|entry| match entry {
                        ClipboardEntry::Image(image) => Some(image),
                        ClipboardEntry::String(_) => None,
                    })
                }) {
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
        let line = self
            .last_lines
            .iter()
            .find(|line| range.start >= line.range.start && range.start <= line.range.end)
            .or_else(|| self.last_lines.last())?;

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

        let (min_height, max_height, padding_x, padding_t, padding_b) = if self.single_line {
            (px(30.0), px(34.0), px(12.0), px(5.0), px(5.0))
        } else if self.borderless {
            (px(46.0), px(190.0), px(14.0), px(12.0), px(4.0))
        } else {
            (px(40.0), px(160.0), px(12.0), px(8.0), px(8.0))
        };

        let container = div()
            .w_full()
            .min_h(min_height)
            .max_h(max_height)
            .px(padding_x)
            .pt(padding_t)
            .pb(padding_b)
            .text_size(if self.borderless { px(14.0) } else { px(13.5) })
            .text_color(text_color)
            .line_height(if self.borderless { px(21.0) } else { px(20.0) })
            .overflow_hidden()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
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

struct ComposerPrepaintState {
    lines: Vec<LayoutLine>,
    placeholder_line: Option<(ShapedLine, Pixels, Pixels)>,
    selections: Vec<PaintQuad>,
    cursor: Option<PaintQuad>,
    line_height: Pixels,
}

impl IntoElement for ComposerInputElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for ComposerInputElement {
    type RequestLayoutState = ();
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
        let line_count = {
            let view = self.input.read(cx);
            if view.single_line || view.state.is_empty() {
                1usize
            } else {
                line_byte_ranges(view.state.content()).len().max(1)
            }
        };

        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.size.height = (window.line_height() * (line_count as f32)).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let (content, selected_range, marked_range, placeholder, disabled, input_theme) = {
            let view = self.input.read(cx);
            (
                view.state.content().to_owned(),
                view.state.selected_range(),
                view.state.marked_range(),
                view.placeholder.clone(),
                view.disabled,
                view.theme,
            )
        };

        let text_style = window.text_style();
        let font_size = text_style.font_size.to_pixels(window.rem_size());
        let line_height = window.line_height();
        let font = text_style.font();
        let text_color = text_style.color;

        if content.is_empty() {
            let clean_placeholder = placeholder.replace(['\r', '\n'], " ");
            let placeholder_shared: SharedString = clean_placeholder.into();
            let runs = if placeholder_shared.is_empty() {
                Vec::new()
            } else {
                vec![TextRun {
                    len: placeholder_shared.len(),
                    font,
                    color: input_theme.placeholder.into(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                }]
            };
            let shaped =
                window
                    .text_system()
                    .shape_line(placeholder_shared, font_size, &runs, None);
            let cursor = if !disabled {
                Some(fill(
                    Bounds::new(bounds.origin, size(px(2.0), line_height)),
                    input_theme.caret,
                ))
            } else {
                None
            };
            return ComposerPrepaintState {
                lines: Vec::new(),
                placeholder_line: Some((shaped, bounds.top(), line_height)),
                selections: Vec::new(),
                cursor,
                line_height,
            };
        }

        let ranges = line_byte_ranges(&content);
        let mut lines = Vec::with_capacity(ranges.len());
        let mut selections = Vec::new();
        let mut cursor = None;
        let cursor_offset = selected_range.end;

        for (idx, line_range) in ranges.into_iter().enumerate() {
            let line_top = bounds.top() + line_height * (idx as f32);
            let line_bottom = line_top + line_height;
            let line_slice = &content[line_range.start..line_range.end];
            let line_shared: SharedString = line_slice.to_owned().into();

            let base_run = TextRun {
                len: line_shared.len(),
                font: font.clone(),
                color: text_color,
                background_color: None,
                underline: None,
                strikethrough: None,
            };

            let runs: Vec<TextRun> = if line_shared.is_empty() {
                Vec::new()
            } else if let Some(marked) = marked_range.as_ref() {
                let local_start = marked
                    .start
                    .max(line_range.start)
                    .min(line_range.end)
                    .saturating_sub(line_range.start);
                let local_end = marked
                    .end
                    .min(line_range.end)
                    .max(line_range.start)
                    .saturating_sub(line_range.start);
                if local_start < local_end {
                    vec![
                        TextRun {
                            len: local_start,
                            ..base_run.clone()
                        },
                        TextRun {
                            len: local_end.saturating_sub(local_start),
                            underline: Some(UnderlineStyle {
                                color: Some(text_color),
                                thickness: px(1.0),
                                wavy: false,
                            }),
                            ..base_run.clone()
                        },
                        TextRun {
                            len: line_shared.len().saturating_sub(local_end),
                            ..base_run
                        },
                    ]
                    .into_iter()
                    .filter(|run| run.len > 0)
                    .collect()
                } else {
                    vec![base_run]
                }
            } else {
                vec![base_run]
            };

            let shaped = window
                .text_system()
                .shape_line(line_shared, font_size, &runs, None);

            if !selected_range.is_empty() {
                let local_start = selected_range
                    .start
                    .max(line_range.start)
                    .min(line_range.end)
                    .saturating_sub(line_range.start);
                let local_end = selected_range
                    .end
                    .min(line_range.end)
                    .max(line_range.start)
                    .saturating_sub(line_range.start);

                if local_start < local_end {
                    let x_start = bounds.left() + shaped.x_for_index(local_start);
                    let x_end = bounds.left() + shaped.x_for_index(local_end);
                    selections.push(fill(
                        Bounds::from_corners(point(x_start, line_top), point(x_end, line_bottom)),
                        input_theme.selection_bg,
                    ));
                } else if selected_range.start <= line_range.end
                    && selected_range.end > line_range.end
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
            } else if !disabled
                && cursor.is_none()
                && cursor_offset >= line_range.start
                && cursor_offset <= line_range.end
            {
                let local_cursor = cursor_offset.saturating_sub(line_range.start);
                let cursor_x = bounds.left() + shaped.x_for_index(local_cursor);
                cursor = Some(fill(
                    Bounds::new(point(cursor_x, line_top), size(px(2.0), line_height)),
                    input_theme.caret,
                ));
            }

            lines.push(LayoutLine {
                range: line_range,
                shaped,
                top: line_top,
                height: line_height,
            });
        }

        ComposerPrepaintState {
            lines,
            placeholder_line: None,
            selections,
            cursor,
            line_height,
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

        if let Some((placeholder_line, top, height)) = prepaint.placeholder_line.take() {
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
        self.input.update(cx, |view, _cx| {
            view.last_lines = laid_out_lines;
            view.last_bounds = Some(bounds);
            view.last_line_height = Some(line_height);
        });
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
        for key in ["q", "Q", "w", "W", "r", "R", "b", "B", "k", "K"] {
            assert!(
                should_propagate_global_shortcut(key, true, false, false, false),
                "expected cmd-{key} to propagate"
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
}
