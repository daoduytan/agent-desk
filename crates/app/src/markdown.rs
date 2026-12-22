//! Pure Rust Markdown parser and GPUI renderer for Chat & StreamingTurn (Part 3).
//!
//! Zero external Markdown crates: parses common GFM blocks and inline styles into
//! a small AST, then flattens inline trees into strictly ascending,
//! non-overlapping UTF-8 char-boundary highlight ranges suitable for
//! [`gpui::StyledText::with_highlights`]. Unclosed fences and delimiters during
//! live streaming degrade gracefully without panicking.

use std::collections::HashSet;
use std::ops::Range;
use std::process::{Command, Stdio};

use gpui::{
    AnyElement, ClipboardItem, CursorStyle, Div, Entity, FontStyle, FontWeight, HighlightStyle,
    Hsla, MouseButton, MouseDownEvent, Rgba, SharedString, StrikethroughStyle, Styled, StyledText,
    UnderlineStyle, div, prelude::*, px,
};

use crate::icons::{IconName, icon};
use crate::text_select::{
    ChatTextSelection, SelectableText, SelectionTarget, TextLayoutRegistry,
    merge_selection_highlight,
};
use crate::theme::ThemeTokens;
use crate::view::AgentDeskView;
use agent_desk_core::session_files::{
    ParsedSessionFileHref, SessionFileKind, parse_session_file_href,
};

/// Context enabling clickable local/artifact file links inside rendered Markdown.
#[derive(Clone, Copy)]
pub struct MarkdownFileLinkCtx<'a> {
    pub view_entity: &'a Entity<AgentDeskView>,
    pub session_id: &'a str,
}

/// Selection context passed to [`render_markdown_selectable`] so every paragraph,
/// heading, list item, blockquote, table cell, and code block supports native
/// drag-to-select text with a floating action popover.
pub struct MarkdownSelectionCtx<'a> {
    pub selection: Option<&'a ChatTextSelection>,
    pub selection_bg: Rgba,
    pub registry: &'a TextLayoutRegistry,
    pub view_entity: &'a Entity<AgentDeskView>,
    pub session_id: &'a str,
    pub message_id: &'a str,
    pub author: &'a str,
}

/// Block-level Markdown AST node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MarkdownBlock {
    Heading {
        level: u8,
        inlines: Vec<InlineNode>,
    },
    Paragraph(Vec<InlineNode>),
    BulletList(Vec<ListItem>),
    OrderedList {
        start: usize,
        items: Vec<ListItem>,
    },
    Blockquote(Vec<MarkdownBlock>),
    CodeBlock {
        lang: String,
        code: String,
    },
    Table {
        headers: Vec<Vec<InlineNode>>,
        rows: Vec<Vec<Vec<InlineNode>>>,
    },
    HorizontalRule,
}

/// One item in a bullet, task, or ordered list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListItem {
    /// `Some(true)` for `[x]`/`[X]`, `Some(false)` for `[ ]`, `None` for plain items.
    pub task: Option<bool>,
    pub inlines: Vec<InlineNode>,
}

/// Inline Markdown AST node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineNode {
    Text(String),
    Bold(Vec<InlineNode>),
    Italic(Vec<InlineNode>),
    Strike(Vec<InlineNode>),
    Code(String),
    Link { label: Vec<InlineNode>, url: String },
}

/// Parses a Markdown document into block-level AST nodes.
pub fn parse_markdown(input: &str) -> Vec<MarkdownBlock> {
    let normalized = input.replace("\r\n", "\n").replace('\r', "\n");
    let raw_lines: Vec<&str> = normalized.split('\n').collect();
    parse_blocks(&raw_lines, 0)
}

fn parse_blocks(lines: &[&str], depth: usize) -> Vec<MarkdownBlock> {
    if depth > 6 {
        let joined = lines.join("\n");
        let trimmed = joined.trim();
        return if trimmed.is_empty() {
            Vec::new()
        } else {
            vec![MarkdownBlock::Paragraph(parse_inline(trimmed))]
        };
    }

    let mut blocks = Vec::new();
    let mut i = 0usize;

    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();

        if trimmed.is_empty() {
            i = i.saturating_add(1);
            continue;
        }

        // 1. Fenced code block (``` or ~~~, supports unclosed streaming fences).
        if let Some((fence_char, fence_len, lang)) = parse_fence_open(trimmed) {
            let mut code_lines = Vec::new();
            i = i.saturating_add(1);
            while i < lines.len() {
                if is_fence_close(lines[i].trim(), fence_char, fence_len) {
                    i = i.saturating_add(1);
                    break;
                }
                code_lines.push(lines[i]);
                i = i.saturating_add(1);
            }
            blocks.push(MarkdownBlock::CodeBlock {
                lang,
                code: code_lines.join("\n"),
            });
            continue;
        }

        // 2. Horizontal rule (---, ***, ___).
        if is_horizontal_rule(trimmed) {
            blocks.push(MarkdownBlock::HorizontalRule);
            i = i.saturating_add(1);
            continue;
        }

        // 3. ATX Heading (# .. ######).
        if let Some((level, text)) = parse_heading(trimmed) {
            blocks.push(MarkdownBlock::Heading {
                level,
                inlines: parse_inline(text),
            });
            i = i.saturating_add(1);
            continue;
        }

        // 4. Blockquote (> ...).
        if let Some(rest) = strip_blockquote_prefix(line) {
            let mut quote_lines = vec![rest];
            i = i.saturating_add(1);
            while i < lines.len() {
                if let Some(next_rest) = strip_blockquote_prefix(lines[i]) {
                    quote_lines.push(next_rest);
                    i = i.saturating_add(1);
                } else {
                    break;
                }
            }
            let inner = parse_blocks(&quote_lines, depth.saturating_add(1));
            blocks.push(MarkdownBlock::Blockquote(inner));
            continue;
        }

        // 5. GFM Table (header row + separator row).
        if i.saturating_add(1) < lines.len()
            && line.contains('|')
            && is_table_separator(lines[i.saturating_add(1)])
        {
            let header_cells = split_table_row(line);
            let col_count = header_cells.len();
            let headers = header_cells.into_iter().map(|c| parse_inline(&c)).collect();
            i = i.saturating_add(2);
            let mut rows = Vec::new();
            while i < lines.len() {
                let row_line = lines[i];
                if row_line.trim().is_empty() || !row_line.contains('|') {
                    break;
                }
                let mut cells = split_table_row(row_line);
                if cells.len() < col_count {
                    cells.resize(col_count, String::new());
                } else if cells.len() > col_count {
                    cells.truncate(col_count);
                }
                rows.push(cells.into_iter().map(|c| parse_inline(&c)).collect());
                i = i.saturating_add(1);
            }
            blocks.push(MarkdownBlock::Table { headers, rows });
            continue;
        }

        // 6. Bullet / task list (-, *, +).
        if let Some((task, content)) = parse_bullet_item(line) {
            let mut items = vec![ListItem {
                task,
                inlines: parse_inline(content),
            }];
            i = i.saturating_add(1);
            while i < lines.len() {
                if let Some((next_task, next_content)) = parse_bullet_item(lines[i]) {
                    items.push(ListItem {
                        task: next_task,
                        inlines: parse_inline(next_content),
                    });
                    i = i.saturating_add(1);
                } else {
                    break;
                }
            }
            blocks.push(MarkdownBlock::BulletList(items));
            continue;
        }

        // 7. Ordered list (1. ...).
        if let Some((start, content)) = parse_ordered_item(line) {
            let mut items = vec![ListItem {
                task: None,
                inlines: parse_inline(content),
            }];
            i = i.saturating_add(1);
            while i < lines.len() {
                if let Some((_num, next_content)) = parse_ordered_item(lines[i]) {
                    items.push(ListItem {
                        task: None,
                        inlines: parse_inline(next_content),
                    });
                    i = i.saturating_add(1);
                } else {
                    break;
                }
            }
            blocks.push(MarkdownBlock::OrderedList { start, items });
            continue;
        }

        // 8. Paragraph: gather consecutive non-blank lines until another block starts.
        let mut para_lines = vec![line.trim()];
        i = i.saturating_add(1);
        while i < lines.len() {
            let next = lines[i];
            let next_trim = next.trim();
            if next_trim.is_empty()
                || parse_fence_open(next_trim).is_some()
                || is_horizontal_rule(next_trim)
                || parse_heading(next_trim).is_some()
                || strip_blockquote_prefix(next).is_some()
                || parse_bullet_item(next).is_some()
                || parse_ordered_item(next).is_some()
                || (i.saturating_add(1) < lines.len()
                    && next.contains('|')
                    && is_table_separator(lines[i.saturating_add(1)]))
            {
                break;
            }
            para_lines.push(next_trim);
            i = i.saturating_add(1);
        }
        let joined = para_lines.join("\n");
        blocks.push(MarkdownBlock::Paragraph(parse_inline(&joined)));
    }

    blocks
}

fn parse_fence_open(trimmed: &str) -> Option<(char, usize, String)> {
    let mut chars = trimmed.chars();
    let fence_char = chars.next()?;
    if fence_char != '`' && fence_char != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == fence_char).count();
    if count < 3 {
        return None;
    }
    let info = trimmed[count.saturating_mul(fence_char.len_utf8())..].trim();
    // Per CommonMark, backtick fence info strings cannot contain backticks.
    if fence_char == '`' && info.contains('`') {
        return None;
    }
    let lang = info.split_whitespace().next().unwrap_or("").to_string();
    Some((fence_char, count, lang))
}

fn is_fence_close(trimmed: &str, fence_char: char, min_len: usize) -> bool {
    let count = trimmed.chars().take_while(|&c| c == fence_char).count();
    if count < min_len {
        return false;
    }
    trimmed[count.saturating_mul(fence_char.len_utf8())..]
        .trim()
        .is_empty()
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    if compact.len() < 3 {
        return false;
    }
    let mut chars = compact.chars();
    let first = match chars.next() {
        Some(c @ ('-' | '*' | '_')) => c,
        _ => return false,
    };
    chars.all(|c| c == first)
}

fn parse_heading(trimmed: &str) -> Option<(u8, &str)> {
    let count = trimmed.chars().take_while(|&c| c == '#').count();
    if !(1..=6).contains(&count) {
        return None;
    }
    let rest = &trimmed[count..];
    if rest.is_empty() {
        return Some((count as u8, ""));
    }
    let after_space = rest.strip_prefix(' ').or_else(|| rest.strip_prefix('\t'))?;
    // Strip optional closing ATX hashes (`## Title ##`).
    let cleaned = after_space.trim().trim_end_matches('#').trim_end();
    let text = if after_space.trim().ends_with('#')
        && !cleaned.is_empty()
        && after_space.trim()[cleaned.len()..]
            .chars()
            .next()
            .is_some_and(char::is_whitespace)
    {
        cleaned
    } else {
        after_space.trim()
    };
    Some((count as u8, text))
}

fn strip_blockquote_prefix(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    let rest = trimmed.strip_prefix('>')?;
    Some(rest.strip_prefix(' ').unwrap_or(rest))
}

fn parse_bullet_item(line: &str) -> Option<(Option<bool>, &str)> {
    let trimmed = line.trim_start();
    let after_marker = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("+ "))?;
    if let Some(rest) = after_marker
        .strip_prefix("[x] ")
        .or_else(|| after_marker.strip_prefix("[X] "))
    {
        Some((Some(true), rest.trim()))
    } else if let Some(rest) = after_marker.strip_prefix("[ ] ") {
        Some((Some(false), rest.trim()))
    } else {
        Some((None, after_marker.trim()))
    }
}

fn parse_ordered_item(line: &str) -> Option<(usize, &str)> {
    let trimmed = line.trim_start();
    let digit_end = trimmed.find(|c: char| !c.is_ascii_digit())?;
    if digit_end == 0 {
        return None;
    }
    let num = trimmed[..digit_end].parse::<usize>().ok()?;
    let after = &trimmed[digit_end..];
    let rest = after
        .strip_prefix(". ")
        .or_else(|| after.strip_prefix(") "))?;
    Some((num, rest.trim()))
}

fn is_table_separator(line: &str) -> bool {
    let trimmed = line.trim();
    if !trimmed.contains('-') || !trimmed.contains('|') {
        return false;
    }
    let cells = split_table_row(trimmed);
    if cells.is_empty() {
        return false;
    }
    cells.iter().all(|cell| {
        let c = cell.trim();
        let inner = c.strip_prefix(':').unwrap_or(c);
        let inner = inner.strip_suffix(':').unwrap_or(inner);
        !inner.is_empty() && inner.chars().all(|ch| ch == '-')
    })
}

fn split_table_row(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    let stripped = trimmed.strip_prefix('|').unwrap_or(trimmed);
    let stripped = if stripped.ends_with('|') && !stripped.ends_with("\\|") {
        &stripped[..stripped.len().saturating_sub(1)]
    } else {
        stripped
    };

    let mut cells = Vec::new();
    let mut current = String::new();
    let mut chars = stripped.chars().peekable();
    let mut in_code = false;

    while let Some(ch) = chars.next() {
        match ch {
            '\\' if !in_code => {
                if let Some(&next) = chars.peek() {
                    if next == '|' {
                        current.push('|');
                        chars.next();
                    } else {
                        current.push(ch);
                    }
                } else {
                    current.push(ch);
                }
            }
            '`' => {
                in_code = !in_code;
                current.push(ch);
            }
            '|' if !in_code => {
                cells.push(current.trim().to_string());
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    cells.push(current.trim().to_string());
    cells
}

/// Parses inline Markdown formatting (`**bold**`, `*italic*`, `~~strike~~`,
/// `` `code` ``, `[label](url)`). Unclosed markers stay literal text.
pub fn parse_inline(input: &str) -> Vec<InlineNode> {
    parse_inline_bounded(input, 0)
}

fn parse_inline_bounded(input: &str, depth: usize) -> Vec<InlineNode> {
    if depth > 4 || input.is_empty() {
        return if input.is_empty() {
            Vec::new()
        } else {
            vec![InlineNode::Text(input.to_string())]
        };
    }

    let mut out = Vec::new();
    let mut plain = String::new();
    let bytes = input.as_bytes();
    let mut i = 0usize;

    let flush_plain = |plain: &mut String, out: &mut Vec<InlineNode>| {
        if !plain.is_empty() {
            out.push(InlineNode::Text(std::mem::take(plain)));
        }
    };

    while i < bytes.len() {
        let rest = &input[i..];

        // Escape sequence for common punctuation.
        if bytes[i] == b'\\'
            && let Some(next_ch) = rest[1..].chars().next()
            && matches!(
                next_ch,
                '\\' | '`' | '*' | '_' | '[' | ']' | '(' | ')' | '~' | '|'
            )
        {
            plain.push(next_ch);
            i = i.saturating_add(1).saturating_add(next_ch.len_utf8());
            continue;
        }

        // Inline code span (supports multi-backtick delimiters).
        if bytes[i] == b'`' {
            let tick_len = rest.bytes().take_while(|&b| b == b'`').count();
            let after_open = i.saturating_add(tick_len);
            if let Some(close_rel) = find_exact_backticks(&input[after_open..], tick_len) {
                let code_raw = &input[after_open..after_open.saturating_add(close_rel)];
                flush_plain(&mut plain, &mut out);
                out.push(InlineNode::Code(code_raw.to_string()));
                i = after_open
                    .saturating_add(close_rel)
                    .saturating_add(tick_len);
                continue;
            }
            plain.push_str(&rest[..tick_len]);
            i = after_open;
            continue;
        }

        // Link: [label](url).
        if bytes[i] == b'['
            && let Some((label_str, url_str, consumed)) = parse_link_at(rest)
        {
            flush_plain(&mut plain, &mut out);
            out.push(InlineNode::Link {
                label: parse_inline_bounded(label_str, depth.saturating_add(1)),
                url: url_str.to_string(),
            });
            i = i.saturating_add(consumed);
            continue;
        }

        // Strikethrough: ~~...~~.
        if rest.starts_with("~~")
            && let Some(inner_len) = find_closing_delim(&rest[2..], "~~")
            && inner_len > 0
        {
            flush_plain(&mut plain, &mut out);
            let inner = &rest[2..2usize.saturating_add(inner_len)];
            out.push(InlineNode::Strike(parse_inline_bounded(
                inner,
                depth.saturating_add(1),
            )));
            i = i.saturating_add(inner_len).saturating_add(4);
            continue;
        }

        // Bold + Italic combined: ***...*** or ___...___.
        if (rest.starts_with("***") || rest.starts_with("___"))
            && let Some(delim) = rest.get(..3)
            && let Some(inner_len) = find_closing_delim(&rest[3..], delim)
            && inner_len > 0
        {
            flush_plain(&mut plain, &mut out);
            let inner = &rest[3..3usize.saturating_add(inner_len)];
            out.push(InlineNode::Bold(vec![InlineNode::Italic(
                parse_inline_bounded(inner, depth.saturating_add(1)),
            )]));
            i = i.saturating_add(inner_len).saturating_add(6);
            continue;
        }

        // Bold: **...** or __...__.
        if (rest.starts_with("**") || rest.starts_with("__"))
            && let Some(delim) = rest.get(..2)
            && let Some(inner_len) = find_closing_delim(&rest[2..], delim)
            && inner_len > 0
        {
            let inner = &rest[2..2usize.saturating_add(inner_len)];
            // Avoid treating `__` inside snake_case_identifiers as bold.
            let prev_is_alnum = i > 0
                && input[..i]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_alphanumeric);
            let next_pos = i.saturating_add(inner_len).saturating_add(4);
            let next_is_alnum = input[next_pos..]
                .chars()
                .next()
                .is_some_and(char::is_alphanumeric);
            if delim == "**" || (!prev_is_alnum && !next_is_alnum) {
                flush_plain(&mut plain, &mut out);
                out.push(InlineNode::Bold(parse_inline_bounded(
                    inner,
                    depth.saturating_add(1),
                )));
                i = next_pos;
                continue;
            }
        }

        // Italic: *...* or _..._.
        if bytes[i] == b'*' || bytes[i] == b'_' {
            let delim_char = bytes[i] as char;
            let delim = if delim_char == '*' { "*" } else { "_" };
            let after_open = &rest[1..];
            let starts_ws = after_open.chars().next().is_some_and(char::is_whitespace);
            let prev_is_alnum = i > 0
                && input[..i]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_alphanumeric);
            if !starts_ws
                && (delim_char == '*' || !prev_is_alnum)
                && let Some(inner_len) = find_single_closing_delim(after_open, delim_char)
                && inner_len > 0
            {
                let inner = &after_open[..inner_len];
                let ends_ws = inner.chars().next_back().is_some_and(char::is_whitespace);
                let next_pos = i.saturating_add(inner_len).saturating_add(2);
                let next_is_alnum = input[next_pos..]
                    .chars()
                    .next()
                    .is_some_and(char::is_alphanumeric);
                if !ends_ws && (delim == "*" || !next_is_alnum) {
                    flush_plain(&mut plain, &mut out);
                    out.push(InlineNode::Italic(parse_inline_bounded(
                        inner,
                        depth.saturating_add(1),
                    )));
                    i = next_pos;
                    continue;
                }
            }
        }

        if let Some(ch) = rest.chars().next() {
            plain.push(ch);
            i = i.saturating_add(ch.len_utf8());
        } else {
            break;
        }
    }

    flush_plain(&mut plain, &mut out);
    out
}

fn find_exact_backticks(s: &str, count: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let run = s[i..].bytes().take_while(|&b| b == b'`').count();
            if run == count {
                return Some(i);
            }
            i = i.saturating_add(run);
        } else {
            let ch = s[i..].chars().next()?;
            i = i.saturating_add(ch.len_utf8());
        }
    }
    None
}

fn find_closing_delim(s: &str, delim: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        // Skip inline code spans so delimiters inside `code` don't close early.
        if bytes[i] == b'`' {
            let tick_len = s[i..].bytes().take_while(|&b| b == b'`').count();
            let after_open = i.saturating_add(tick_len);
            if let Some(close_rel) = find_exact_backticks(&s[after_open..], tick_len) {
                i = after_open
                    .saturating_add(close_rel)
                    .saturating_add(tick_len);
                continue;
            }
            i = after_open;
            continue;
        }
        if s[i..].starts_with(delim) {
            return Some(i);
        }
        let ch = s[i..].chars().next()?;
        i = i.saturating_add(ch.len_utf8());
    }
    None
}

fn find_single_closing_delim(s: &str, delim: char) -> Option<usize> {
    let bytes = s.as_bytes();
    let delim_byte = delim as u8;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let tick_len = s[i..].bytes().take_while(|&b| b == b'`').count();
            let after_open = i.saturating_add(tick_len);
            if let Some(close_rel) = find_exact_backticks(&s[after_open..], tick_len) {
                i = after_open
                    .saturating_add(close_rel)
                    .saturating_add(tick_len);
                continue;
            }
            i = after_open;
            continue;
        }
        if bytes[i] == delim_byte {
            let run = s[i..].bytes().take_while(|&b| b == delim_byte).count();
            if run == 1 {
                return Some(i);
            }
            i = i.saturating_add(run);
            continue;
        }
        let ch = s[i..].chars().next()?;
        i = i.saturating_add(ch.len_utf8());
    }
    None
}

fn parse_link_at(s: &str) -> Option<(&str, &str, usize)> {
    let after_open = s.strip_prefix('[')?;
    let mut depth = 1usize;
    let mut close_bracket = None;
    for (idx, ch) in after_open.char_indices() {
        match ch {
            '[' => depth = depth.saturating_add(1),
            ']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    close_bracket = Some(idx);
                    break;
                }
            }
            _ => {}
        }
    }
    let label_end = close_bracket?;
    let label = &after_open[..label_end];
    let after_label = &after_open[label_end.saturating_add(1)..];
    let after_paren = after_label.strip_prefix('(')?;

    let mut paren_depth = 1usize;
    let mut close_paren = None;
    for (idx, ch) in after_paren.char_indices() {
        match ch {
            '(' => paren_depth = paren_depth.saturating_add(1),
            ')' => {
                paren_depth = paren_depth.saturating_sub(1);
                if paren_depth == 0 {
                    close_paren = Some(idx);
                    break;
                }
            }
            '\n' => return None,
            _ => {}
        }
    }
    let url_end = close_paren?;
    let url = after_paren[..url_end].trim();
    // Total bytes consumed: `[` + label + `](` + url_raw + `)`.
    let consumed = 1usize
        .saturating_add(label_end)
        .saturating_add(2)
        .saturating_add(url_end)
        .saturating_add(1);
    Some((label, url, consumed))
}

#[derive(Debug, Clone, Copy, Default)]
struct ActiveStyle {
    bold: bool,
    italic: bool,
    strike: bool,
    code: bool,
    link: bool,
}

impl ActiveStyle {
    fn to_highlight(self, p: &ThemeTokens, base_color: Rgba) -> Option<HighlightStyle> {
        if !self.bold && !self.italic && !self.strike && !self.code && !self.link {
            return None;
        }
        let color = if self.code {
            Some(Hsla::from(p.code_inline_ink))
        } else if self.link {
            Some(Hsla::from(p.link_ink))
        } else {
            None
        };
        let background_color = if self.code {
            Some(Hsla::from(Rgba {
                a: 0.55,
                ..p.bg_raised
            }))
        } else {
            None
        };
        let underline = self.link.then(|| UnderlineStyle {
            thickness: px(1.0),
            color: Some(Hsla::from(p.link_underline)),
            wavy: false,
        });
        let strikethrough = self.strike.then(|| StrikethroughStyle {
            thickness: px(1.0),
            color: color.or(Some(Hsla::from(base_color))),
        });
        Some(HighlightStyle {
            color,
            font_weight: self.bold.then_some(FontWeight::SEMIBOLD),
            font_style: self.italic.then_some(FontStyle::Italic),
            background_color,
            underline,
            strikethrough,
            fade_out: None,
        })
    }
}

/// Flattens inline AST nodes into plain text plus strictly ascending,
/// non-overlapping UTF-8 char-boundary highlight ranges.
pub fn flatten_inlines(
    nodes: &[InlineNode],
    p: &ThemeTokens,
    base_color: Rgba,
) -> (String, Vec<(Range<usize>, HighlightStyle)>) {
    let mut text = String::new();
    let mut highlights = Vec::new();
    flatten_rec(
        nodes,
        ActiveStyle::default(),
        p,
        base_color,
        &mut text,
        &mut highlights,
    );
    (text, highlights)
}

fn flatten_rec(
    nodes: &[InlineNode],
    style: ActiveStyle,
    p: &ThemeTokens,
    base_color: Rgba,
    text: &mut String,
    highlights: &mut Vec<(Range<usize>, HighlightStyle)>,
) {
    for node in nodes {
        match node {
            InlineNode::Text(s) => {
                push_segment(s, style, p, base_color, text, highlights);
            }
            InlineNode::Code(s) => {
                let code_style = ActiveStyle {
                    code: true,
                    ..style
                };
                push_segment(s, code_style, p, base_color, text, highlights);
            }
            InlineNode::Bold(children) => {
                flatten_rec(
                    children,
                    ActiveStyle {
                        bold: true,
                        ..style
                    },
                    p,
                    base_color,
                    text,
                    highlights,
                );
            }
            InlineNode::Italic(children) => {
                flatten_rec(
                    children,
                    ActiveStyle {
                        italic: true,
                        ..style
                    },
                    p,
                    base_color,
                    text,
                    highlights,
                );
            }
            InlineNode::Strike(children) => {
                flatten_rec(
                    children,
                    ActiveStyle {
                        strike: true,
                        ..style
                    },
                    p,
                    base_color,
                    text,
                    highlights,
                );
            }
            InlineNode::Link { label, .. } => {
                flatten_rec(
                    label,
                    ActiveStyle {
                        link: true,
                        ..style
                    },
                    p,
                    base_color,
                    text,
                    highlights,
                );
            }
        }
    }
}

fn push_segment(
    s: &str,
    style: ActiveStyle,
    p: &ThemeTokens,
    base_color: Rgba,
    text: &mut String,
    highlights: &mut Vec<(Range<usize>, HighlightStyle)>,
) {
    if s.is_empty() {
        return;
    }
    let start = text.len();
    text.push_str(s);
    let end = text.len();
    if let Some(hl) = style.to_highlight(p, base_color) {
        highlights.push((start..end, hl));
    }
}

fn wrap_selectable_text(
    text: String,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
    block_id: &str,
    base_color: Rgba,
    sel_ctx: Option<&MarkdownSelectionCtx<'_>>,
) -> AnyElement {
    let Some(ctx) = sel_ctx else {
        let el = if highlights.is_empty() {
            StyledText::new(text)
        } else {
            StyledText::new(text).with_highlights(highlights)
        };
        return div()
            .w_full()
            .min_w(px(0.0))
            .text_color(base_color)
            .child(el)
            .into_any_element();
    };

    let active_range = ctx
        .selection
        .filter(|sel| sel.block_id == block_id)
        .map(ChatTextSelection::ordered_range)
        .filter(|r| r.start < r.end);

    let merged_highlights = match active_range {
        Some(range) => {
            merge_selection_highlight(&text, highlights, range, Hsla::from(ctx.selection_bg))
        }
        None => highlights,
    };

    let styled = if merged_highlights.is_empty() {
        StyledText::new(text.clone())
    } else {
        StyledText::new(text.clone()).with_highlights(merged_highlights)
    };
    let selectable = SelectableText::new(styled, block_id.to_string(), ctx.registry.clone());

    let bid = block_id.to_string();
    let sid = ctx.session_id.to_string();
    let mid = ctx.message_id.to_string();
    let author = ctx.author.to_string();
    let full_text = text;
    let view_down = ctx.view_entity.clone();

    div()
        .id(SharedString::from(format!("sel-block-{block_id}")))
        .w_full()
        .min_w(px(0.0))
        .cursor(CursorStyle::IBeam)
        .text_color(base_color)
        .on_mouse_down(
            MouseButton::Left,
            move |event: &MouseDownEvent, _window, cx| {
                cx.stop_propagation();
                let bid = bid.clone();
                let sid = sid.clone();
                let mid = mid.clone();
                let author = author.clone();
                let full_text = full_text.clone();
                let pos = event.position;
                view_down.update(cx, |this, cx| {
                    this.begin_chat_text_selection(
                        SelectionTarget {
                            block_id: bid,
                            session_id: sid,
                            message_id: mid,
                            author,
                            full_text,
                        },
                        pos,
                        cx,
                    );
                });
            },
        )
        .child(selectable)
        .into_any_element()
}

fn is_safe_http_url(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://")
}

fn open_external_url_safe(raw: &str) {
    let trimmed = raw.trim();
    if !is_safe_http_url(trimmed) {
        return;
    }
    let _ = Command::new("open")
        .arg(trimmed)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

fn plain_inline_text(nodes: &[InlineNode], out: &mut String) {
    for node in nodes {
        match node {
            InlineNode::Text(s) | InlineNode::Code(s) => out.push_str(s),
            InlineNode::Bold(c)
            | InlineNode::Italic(c)
            | InlineNode::Strike(c)
            | InlineNode::Link { label: c, .. } => plain_inline_text(c, out),
        }
    }
}

/// Extracts unique safe `http://` / `https://` links from parsed inline nodes.
pub fn extract_safe_http_links(nodes: &[InlineNode]) -> Vec<(String, String)> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    fn visit(nodes: &[InlineNode], seen: &mut HashSet<String>, out: &mut Vec<(String, String)>) {
        for node in nodes {
            match node {
                InlineNode::Link { label, url } => {
                    let clean_url = url.trim();
                    if is_safe_http_url(clean_url) && seen.insert(clean_url.to_string()) {
                        let mut label_text = String::new();
                        plain_inline_text(label, &mut label_text);
                        let display = if label_text.trim().is_empty() {
                            clean_url.to_string()
                        } else {
                            label_text.trim().to_string()
                        };
                        out.push((display, clean_url.to_string()));
                    }
                    visit(label, seen, out);
                }
                InlineNode::Bold(c) | InlineNode::Italic(c) | InlineNode::Strike(c) => {
                    visit(c, seen, out);
                }
                InlineNode::Text(_) | InlineNode::Code(_) => {}
            }
        }
    }
    visit(nodes, &mut seen, &mut out);
    out
}

/// Extracts unique local/artifact session file links (`#L10`, `#L10-L20`, `file://`,
/// `@artifact/...`, workspace-relative code & markdown paths) from parsed inline nodes.
pub fn extract_session_file_links(nodes: &[InlineNode]) -> Vec<(String, ParsedSessionFileHref)> {
    let mut seen: HashSet<(String, Option<usize>, Option<usize>)> = HashSet::new();
    let mut out = Vec::new();
    fn visit(
        nodes: &[InlineNode],
        seen: &mut HashSet<(String, Option<usize>, Option<usize>)>,
        out: &mut Vec<(String, ParsedSessionFileHref)>,
    ) {
        for node in nodes {
            match node {
                InlineNode::Link { label, url } => {
                    if let Some(parsed) = parse_session_file_href(url)
                        && seen.insert((parsed.path.clone(), parsed.line, parsed.end_line))
                    {
                        let mut label_text = String::new();
                        plain_inline_text(label, &mut label_text);
                        let base_label = if label_text.trim().is_empty() {
                            parsed.path.clone()
                        } else {
                            label_text.trim().to_string()
                        };
                        let display = match (parsed.line, parsed.end_line) {
                            (Some(s), Some(e)) if !base_label.contains(&format!(":{s}")) => {
                                format!("{base_label}:{s}-{e}")
                            }
                            (Some(s), None) if !base_label.contains(&format!(":{s}")) => {
                                format!("{base_label}:{s}")
                            }
                            _ => base_label,
                        };
                        out.push((display, parsed));
                    }
                    visit(label, seen, out);
                }
                InlineNode::Bold(c) | InlineNode::Italic(c) | InlineNode::Strike(c) => {
                    visit(c, seen, out);
                }
                InlineNode::Text(_) | InlineNode::Code(_) => {}
            }
        }
    }
    visit(nodes, &mut seen, &mut out);
    out
}

fn render_link_chips(
    nodes: &[InlineNode],
    id: &str,
    p: &ThemeTokens,
    file_link_ctx: Option<MarkdownFileLinkCtx<'_>>,
) -> Option<Div> {
    let http_links = extract_safe_http_links(nodes);
    let file_links = if file_link_ctx.is_some() {
        extract_session_file_links(nodes)
    } else {
        Vec::new()
    };
    if http_links.is_empty() && file_links.is_empty() {
        return None;
    }
    let hover_bg = p.bg_hover;
    let mut row = div().flex().flex_wrap().items_center().gap(px(5.0));
    if let Some(ctx) = file_link_ctx {
        for (idx, (label, target)) in file_links.into_iter().enumerate() {
            let entity = ctx.view_entity.clone();
            let sid = ctx.session_id.to_string();
            let target_path = target.path.clone();
            let target_line = target.line;
            let target_end = target.end_line;
            let chip_icon = if target.kind == SessionFileKind::Markdown {
                IconName::Book
            } else {
                IconName::Code
            };
            row = row.child(
                div()
                    .id(SharedString::from(format!("{id}-file-link-{idx}")))
                    .max_w(px(300.0))
                    .px(px(6.5))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .hover(move |s| s.bg(hover_bg))
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(px(11.0))
                    .text_color(p.link_ink)
                    .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                        cx.stop_propagation();
                    })
                    .on_click(move |_event, _window, cx| {
                        cx.stop_propagation();
                        let s = sid.clone();
                        let path = target_path.clone();
                        entity.update(cx, |this, cx| {
                            this.handle_open_session_file(s, path, target_line, target_end, cx);
                        });
                    })
                    .child(icon(chip_icon, p.accent_primary, px(11.0)).flex_shrink_0())
                    .child(div().min_w(px(0.0)).truncate().child(label)),
            );
        }
    }
    for (idx, (label, url)) in http_links.into_iter().enumerate() {
        let open_url = url.clone();
        row = row.child(
            div()
                .id(SharedString::from(format!("{id}-link-{idx}")))
                .max_w(px(260.0))
                .px(px(6.0))
                .py(px(2.0))
                .rounded(px(5.0))
                .border_1()
                .border_color(p.border_hairline)
                .bg(p.bg_raised)
                .hover(move |s| s.bg(hover_bg))
                .cursor_pointer()
                .flex()
                .items_center()
                .gap(px(4.0))
                .text_size(px(11.0))
                .text_color(p.link_ink)
                .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                    cx.stop_propagation();
                })
                .on_click(move |_event, _window, cx| {
                    cx.stop_propagation();
                    open_external_url_safe(&open_url);
                })
                .child(icon(IconName::ExternalLink, p.link_ink, px(11.0)).flex_shrink_0())
                .child(div().min_w(px(0.0)).truncate().child(label)),
        );
    }
    Some(row)
}

fn styled_inlines(
    nodes: &[InlineNode],
    block_id: &str,
    p: &ThemeTokens,
    base_color: Rgba,
    sel_ctx: Option<&MarkdownSelectionCtx<'_>>,
) -> AnyElement {
    let (text, highlights) = flatten_inlines(nodes, p, base_color);
    wrap_selectable_text(text, highlights, block_id, base_color, sel_ctx)
}

/// Renders Markdown content into a vertical themed GPUI column without text selection.
pub fn render_markdown(content: &str, id_prefix: &str, p: &ThemeTokens, text_color: Rgba) -> Div {
    render_markdown_full(content, id_prefix, p, text_color, None, None)
}

/// Renders Markdown content with clickable local/artifact file links (no drag selection).
pub fn render_markdown_with_file_links(
    content: &str,
    id_prefix: &str,
    p: &ThemeTokens,
    text_color: Rgba,
    file_link_ctx: Option<MarkdownFileLinkCtx<'_>>,
) -> Div {
    render_markdown_full(content, id_prefix, p, text_color, None, file_link_ctx)
}

/// Renders Markdown content with optional native drag-to-select support and automatic
/// clickable local/artifact file links when selection context is provided.
pub fn render_markdown_selectable(
    content: &str,
    id_prefix: &str,
    p: &ThemeTokens,
    text_color: Rgba,
    sel_ctx: Option<&MarkdownSelectionCtx<'_>>,
) -> Div {
    let file_link_ctx = sel_ctx.map(|s| MarkdownFileLinkCtx {
        view_entity: s.view_entity,
        session_id: s.session_id,
    });
    render_markdown_full(content, id_prefix, p, text_color, sel_ctx, file_link_ctx)
}

fn render_markdown_full(
    content: &str,
    id_prefix: &str,
    p: &ThemeTokens,
    text_color: Rgba,
    sel_ctx: Option<&MarkdownSelectionCtx<'_>>,
    file_link_ctx: Option<MarkdownFileLinkCtx<'_>>,
) -> Div {
    let blocks = parse_markdown(content);
    let mut col = div()
        .w_full()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .gap(px(8.0))
        .text_size(px(13.5))
        .line_height(px(21.0))
        .text_color(text_color);

    for (idx, block) in blocks.iter().enumerate() {
        let block_id = format!("{id_prefix}-b{idx}");
        col = col.child(render_block(
            block,
            &block_id,
            p,
            text_color,
            sel_ctx,
            file_link_ctx,
        ));
    }
    col
}

fn render_block(
    block: &MarkdownBlock,
    id: &str,
    p: &ThemeTokens,
    text_color: Rgba,
    sel_ctx: Option<&MarkdownSelectionCtx<'_>>,
    file_link_ctx: Option<MarkdownFileLinkCtx<'_>>,
) -> AnyElement {
    match block {
        MarkdownBlock::Heading { level, inlines } => {
            let (size_px, weight, pt_px) = match level {
                1 => (18.0, FontWeight::BOLD, 6.0),
                2 => (16.0, FontWeight::BOLD, 4.0),
                3 => (14.5, FontWeight::SEMIBOLD, 2.0),
                _ => (13.5, FontWeight::SEMIBOLD, 1.0),
            };
            let heading = div()
                .w_full()
                .min_w(px(0.0))
                .pt(px(pt_px))
                .text_size(px(size_px))
                .line_height(px(size_px + 7.0))
                .font_weight(weight)
                .text_color(text_color)
                .child(styled_inlines(inlines, id, p, text_color, sel_ctx));
            if let Some(chips) = render_link_chips(inlines, id, p, file_link_ctx) {
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(heading)
                    .child(chips)
                    .into_any_element()
            } else {
                heading.into_any_element()
            }
        }
        MarkdownBlock::Paragraph(inlines) => {
            let body = styled_inlines(inlines, id, p, text_color, sel_ctx);
            if let Some(chips) = render_link_chips(inlines, id, p, file_link_ctx) {
                div()
                    .w_full()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(body)
                    .child(chips)
                    .into_any_element()
            } else {
                body
            }
        }
        MarkdownBlock::HorizontalRule => div()
            .w_full()
            .h(px(1.0))
            .my(px(4.0))
            .bg(p.border_hairline)
            .into_any_element(),
        MarkdownBlock::Blockquote(inner_blocks) => {
            let mut inner = div()
                .w_full()
                .min_w(px(0.0))
                .pl(px(12.0))
                .py(px(2.0))
                .border_l_2()
                .border_color(p.border_strong)
                .flex()
                .flex_col()
                .gap(px(6.0))
                .text_color(p.text_secondary);
            for (idx, sub) in inner_blocks.iter().enumerate() {
                inner = inner.child(render_block(
                    sub,
                    &format!("{id}-q{idx}"),
                    p,
                    p.text_secondary,
                    sel_ctx,
                    file_link_ctx,
                ));
            }
            inner.into_any_element()
        }
        MarkdownBlock::BulletList(items) => {
            let mut list_col = div().w_full().min_w(px(0.0)).flex().flex_col().gap(px(4.0));
            for (item_idx, item) in items.iter().enumerate() {
                let item_id = format!("{id}-li{item_idx}");
                let marker: AnyElement = match item.task {
                    Some(checked) => div()
                        .w(px(14.0))
                        .h(px(14.0))
                        .mt(px(3.0))
                        .flex_shrink_0()
                        .rounded(px(3.0))
                        .border_1()
                        .border_color(if checked {
                            p.status_positive
                        } else {
                            p.border_strong
                        })
                        .bg(if checked {
                            Rgba {
                                a: 0.22,
                                ..p.status_positive
                            }
                        } else {
                            p.bg_raised
                        })
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(checked, |el| {
                            el.child(icon(IconName::Check, p.status_positive_ink, px(10.0)))
                        })
                        .into_any_element(),
                    None => div()
                        .w(px(14.0))
                        .flex_shrink_0()
                        .pt(px(8.0))
                        .flex()
                        .justify_center()
                        .child(div().w(px(4.0)).h(px(4.0)).rounded_full().bg(p.text_muted))
                        .into_any_element(),
                };
                list_col = list_col.child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .flex()
                        .items_start()
                        .gap(px(8.0))
                        .child(marker)
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .child(styled_inlines(
                                    &item.inlines,
                                    &item_id,
                                    p,
                                    text_color,
                                    sel_ctx,
                                ))
                                .when_some(
                                    render_link_chips(&item.inlines, &item_id, p, file_link_ctx),
                                    |el, c| el.child(c),
                                ),
                        ),
                );
            }
            list_col.into_any_element()
        }
        MarkdownBlock::OrderedList { start, items } => {
            let mut list_col = div().w_full().min_w(px(0.0)).flex().flex_col().gap(px(4.0));
            for (idx, item) in items.iter().enumerate() {
                let item_id = format!("{id}-ol{idx}");
                let num = start.saturating_add(idx);
                list_col = list_col.child(
                    div()
                        .w_full()
                        .min_w(px(0.0))
                        .flex()
                        .items_start()
                        .gap(px(8.0))
                        .child(
                            div()
                                .min_w(px(18.0))
                                .flex_shrink_0()
                                .flex()
                                .justify_end()
                                .text_size(px(12.5))
                                .text_color(p.text_muted)
                                .child(format!("{num}.")),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .gap(px(3.0))
                                .child(styled_inlines(
                                    &item.inlines,
                                    &item_id,
                                    p,
                                    text_color,
                                    sel_ctx,
                                ))
                                .when_some(
                                    render_link_chips(&item.inlines, &item_id, p, file_link_ctx),
                                    |el, c| el.child(c),
                                ),
                        ),
                );
            }
            list_col.into_any_element()
        }
        MarkdownBlock::CodeBlock { lang, code } => {
            let lang_label = if lang.trim().is_empty() {
                "code".to_string()
            } else {
                lang.trim().to_string()
            };
            let copy_code = code.clone();
            let copy_id = SharedString::from(format!("{id}-copy"));
            let code_block_id = format!("{id}-code");
            let copy_hover = Rgba {
                a: 0.08,
                ..p.text_primary
            };
            let code_display = if code.is_empty() {
                " ".to_string()
            } else {
                code.clone()
            };

            div()
                .w_full()
                .min_w(px(0.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(p.border_hairline)
                .bg(p.bg_deep)
                .overflow_hidden()
                .flex()
                .flex_col()
                .child(
                    div()
                        .w_full()
                        .px(px(10.0))
                        .py(px(5.0))
                        .border_b_1()
                        .border_color(p.border_hairline)
                        .bg(p.bg_raised)
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .font_family("Menlo")
                                .text_size(px(11.0))
                                .text_color(p.text_muted)
                                .child(lang_label),
                        )
                        .child(
                            div()
                                .id(copy_id)
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(4.0))
                                .hover(move |style| style.bg(copy_hover))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .text_size(px(11.0))
                                .text_color(p.text_secondary)
                                .on_click(move |_event, _window, cx| {
                                    cx.stop_propagation();
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        copy_code.clone(),
                                    ));
                                })
                                .child(icon(IconName::Copy, p.text_muted, px(12.0)))
                                .child("Copy"),
                        ),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("{id}-code-scroll")))
                        .w_full()
                        .min_w(px(0.0))
                        .overflow_x_scroll()
                        .px(px(12.0))
                        .py(px(10.0))
                        .font_family("Menlo")
                        .text_size(px(12.0))
                        .line_height(px(18.0))
                        .text_color(p.text_primary)
                        .child(wrap_selectable_text(
                            code_display,
                            Vec::new(),
                            &code_block_id,
                            p.text_primary,
                            sel_ctx,
                        )),
                )
                .into_any_element()
        }
        MarkdownBlock::Table { headers, rows } => {
            let col_count = headers.len();
            let mut table = div()
                .w_full()
                .min_w(px(0.0))
                .rounded(px(7.0))
                .border_1()
                .border_color(p.border_hairline)
                .overflow_hidden()
                .flex()
                .flex_col();

            let mut header_row = div()
                .w_full()
                .min_w(px(0.0))
                .bg(p.bg_raised)
                .border_b_1()
                .border_color(p.border_hairline)
                .flex()
                .items_start();
            for (c_idx, cell) in headers.iter().enumerate() {
                header_row = header_row.child(
                    div()
                        .flex_1()
                        .min_w(px(88.0))
                        .px(px(10.0))
                        .py(px(6.0))
                        .when(c_idx.saturating_add(1) < col_count, |el| {
                            el.border_r_1().border_color(p.border_hairline)
                        })
                        .text_size(px(12.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_primary)
                        .child(styled_inlines(
                            cell,
                            &format!("{id}-th{c_idx}"),
                            p,
                            p.text_primary,
                            sel_ctx,
                        )),
                );
            }
            table = table.child(header_row);

            for (row_idx, row) in rows.iter().enumerate() {
                let is_last = row_idx.saturating_add(1) == rows.len();
                let row_len = row.len().max(col_count);
                let mut tr = div()
                    .w_full()
                    .min_w(px(0.0))
                    .bg(if row_idx % 2 == 1 {
                        Rgba {
                            a: 0.35,
                            ..p.bg_raised
                        }
                    } else {
                        p.bg_card
                    })
                    .when(!is_last, |el| {
                        el.border_b_1().border_color(p.border_hairline)
                    })
                    .flex()
                    .items_start();
                for (col_idx, cell) in row.iter().enumerate() {
                    tr = tr.child(
                        div()
                            .flex_1()
                            .min_w(px(88.0))
                            .px(px(10.0))
                            .py(px(6.0))
                            .when(col_idx.saturating_add(1) < row_len, |el| {
                                el.border_r_1().border_color(p.border_hairline)
                            })
                            .text_size(px(12.0))
                            .text_color(text_color)
                            .child(styled_inlines(
                                cell,
                                &format!("{id}-tr{row_idx}-td{col_idx}"),
                                p,
                                text_color,
                                sel_ctx,
                            )),
                    );
                }
                table = table.child(tr);
            }
            div()
                .id(SharedString::from(format!("{id}-table-scroll")))
                .w_full()
                .min_w(px(0.0))
                .overflow_x_scroll()
                .child(table)
                .into_any_element()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::{ColorSchemeId, ThemeMode, palette};

    fn dark() -> &'static ThemeTokens {
        palette(ColorSchemeId::Default, ThemeMode::Dark)
    }

    fn assert_highlight_invariants(text: &str, highlights: &[(Range<usize>, HighlightStyle)]) {
        let mut prev_end = 0usize;
        for (range, _style) in highlights {
            assert!(
                range.start <= range.end,
                "reversed range {range:?} in {text:?}"
            );
            assert!(
                range.start >= prev_end,
                "overlapping/unsorted range {range:?} after {prev_end} in {text:?}"
            );
            assert!(
                range.end <= text.len(),
                "out-of-bounds range {range:?} len={} in {text:?}",
                text.len()
            );
            assert!(
                text.is_char_boundary(range.start),
                "start {} not char boundary in {text:?}",
                range.start
            );
            assert!(
                text.is_char_boundary(range.end),
                "end {} not char boundary in {text:?}",
                range.end
            );
            prev_end = range.end;
        }
    }

    #[test]
    fn parses_headings_paragraphs_and_horizontal_rule() {
        let md = "# Title\n\n## Sub\n\nHello **world**!\n\n---\n\n###### Tiny";
        let blocks = parse_markdown(md);
        assert_eq!(blocks.len(), 5);
        assert_eq!(
            blocks[0],
            MarkdownBlock::Heading {
                level: 1,
                inlines: vec![InlineNode::Text("Title".into())]
            }
        );
        assert_eq!(
            blocks[1],
            MarkdownBlock::Heading {
                level: 2,
                inlines: vec![InlineNode::Text("Sub".into())]
            }
        );
        assert_eq!(blocks[3], MarkdownBlock::HorizontalRule);
        assert_eq!(
            blocks[4],
            MarkdownBlock::Heading {
                level: 6,
                inlines: vec![InlineNode::Text("Tiny".into())]
            }
        );
    }

    #[test]
    fn parses_bullet_task_and_ordered_lists() {
        let md = "- [ ] Todo\n- [x] Done\n- Plain\n\n3. Third\n4. Fourth";
        let blocks = parse_markdown(md);
        assert_eq!(blocks.len(), 2);
        match &blocks[0] {
            MarkdownBlock::BulletList(items) => {
                assert_eq!(items.len(), 3);
                assert_eq!(items[0].task, Some(false));
                assert_eq!(items[1].task, Some(true));
                assert_eq!(items[2].task, None);
            }
            other => panic!("expected BulletList, got {other:?}"),
        }
        match &blocks[1] {
            MarkdownBlock::OrderedList { start, items } => {
                assert_eq!(*start, 3);
                assert_eq!(items.len(), 2);
            }
            other => panic!("expected OrderedList, got {other:?}"),
        }
    }

    #[test]
    fn parses_fenced_code_blocks_including_unclosed_streaming_fence() {
        let closed = "```rust\nfn main() {}\n```";
        assert_eq!(
            parse_markdown(closed),
            vec![MarkdownBlock::CodeBlock {
                lang: "rust".into(),
                code: "fn main() {}".into(),
            }]
        );

        let streaming = "```ts\nconst x = 1;";
        assert_eq!(
            parse_markdown(streaming),
            vec![MarkdownBlock::CodeBlock {
                lang: "ts".into(),
                code: "const x = 1;".into(),
            }]
        );

        let nested_fence = "````md\n```rust\nlet a = 1;\n```\n````";
        assert_eq!(
            parse_markdown(nested_fence),
            vec![MarkdownBlock::CodeBlock {
                lang: "md".into(),
                code: "```rust\nlet a = 1;\n```".into(),
            }]
        );
    }

    #[test]
    fn parses_blockquotes_and_gfm_tables_with_escaped_pipes() {
        let md = "> Quote line\n> **Bold** inside\n\n| Key | Val |\n| :--- | ---: |\n| `a\\|b` | [go](https://example.com) |";
        let blocks = parse_markdown(md);
        assert_eq!(blocks.len(), 2);
        assert!(matches!(blocks[0], MarkdownBlock::Blockquote(_)));
        match &blocks[1] {
            MarkdownBlock::Table { headers, rows } => {
                assert_eq!(headers.len(), 2);
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].len(), 2);
            }
            other => panic!("expected Table, got {other:?}"),
        }
    }

    #[test]
    fn flatten_inlines_enforces_utf8_boundaries_and_non_overlap() {
        let p = dark();
        let samples = [
            "Xin chào **Tiếng Việt** *nghiêng* ~~gạch~~ `mã nguồn` [liên kết](https://example.com)",
            "🚀 **Nested *bold italic* ~~strike~~** and ***triple***",
            "snake_case_name stays plain, **__not nested__**",
            "[**Bold** label](https://example.com/a(b))",
            "Streaming unclosed **bold and `code and [link](https://",
            "**** empty and `unclosed",
        ];
        for sample in samples {
            let nodes = parse_inline(sample);
            let (text, highlights) = flatten_inlines(&nodes, p, p.text_primary);
            assert_highlight_invariants(&text, &highlights);
        }
    }

    #[test]
    fn snake_case_identifiers_are_not_italicized() {
        let nodes = parse_inline("use foo_bar_baz today");
        assert_eq!(
            nodes,
            vec![InlineNode::Text("use foo_bar_baz today".into())]
        );
    }

    #[test]
    fn inline_code_suppresses_inner_markdown() {
        let nodes = parse_inline("Run `**not_bold**` now");
        assert_eq!(
            nodes,
            vec![
                InlineNode::Text("Run ".into()),
                InlineNode::Code("**not_bold**".into()),
                InlineNode::Text(" now".into()),
            ]
        );
    }

    #[test]
    fn extract_safe_http_links_filters_and_dedupes() {
        let nodes = parse_inline(
            "See **[Docs](https://example.com/docs)** and [dup](https://example.com/docs), \
             [http](http://localhost:7420), [js](javascript:alert(1)), \
             [file](file:///etc/passwd), and [rel](/local/path).",
        );
        assert_eq!(
            extract_safe_http_links(&nodes),
            vec![
                ("Docs".to_string(), "https://example.com/docs".to_string()),
                ("http".to_string(), "http://localhost:7420".to_string()),
            ]
        );
    }

    #[test]
    fn extract_session_file_links_parses_code_markdown_lines_and_filters_secrets() {
        let nodes = parse_inline(
            "Open [main.rs](src/main.rs#L12-L20), [plan](docs/plan.md#L5), \
             [art](@artifact/notes.md), [secret](.env), and [web](https://example.com/a.md).",
        );
        let links = extract_session_file_links(&nodes);
        assert_eq!(links.len(), 3);
        assert_eq!(links[0].0, "main.rs:12-20");
        assert_eq!(links[0].1.path, "src/main.rs");
        assert_eq!(links[0].1.line, Some(12));
        assert_eq!(links[0].1.end_line, Some(20));
        assert_eq!(links[1].0, "plan:5");
        assert_eq!(links[1].1.path, "docs/plan.md");
        assert_eq!(links[2].1.path, "@artifact/notes.md");
    }
}
