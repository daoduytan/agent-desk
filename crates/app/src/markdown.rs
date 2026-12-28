//! Pure Rust Markdown parser and GPUI renderer for Chat & StreamingTurn (Part 3).
//!
//! Zero external Markdown crates: parses common GFM blocks and inline styles into
//! a small AST, then flattens inline trees into strictly ascending,
//! non-overlapping UTF-8 char-boundary highlight ranges suitable for
//! [`gpui::StyledText::with_highlights`]. Unclosed fences and delimiters during
//! live streaming degrade gracefully without panicking.

use std::cell::{Cell, RefCell};
#[cfg(test)]
use std::collections::HashSet;
use std::ops::Range;
use std::process::{Command, Stdio};
use std::rc::Rc;

use gpui::{
    AnyElement, App, Bounds, ClipboardItem, CursorStyle, Div, Element, ElementId, Entity,
    FontStyle, FontWeight, GlobalElementId, HighlightStyle, Hitbox, HitboxBehavior, Hsla,
    InspectorElementId, IntoElement, LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, Rgba, SharedString, StrikethroughStyle, Styled, StyledText,
    TextLayout, UnderlineStyle, Window, div, prelude::*, px,
};

use crate::attachment_state::is_valid_preceding_boundary;
use crate::icons::{IconName, agent_logo, icon};
use crate::prompt_mention_bars::BUILTIN_MENTION_SPECS;
use crate::syntax::{SyntaxHighlighter, SyntaxThemeTokens};
use crate::text_select::{
    ChatTextSelection, SelectableText, SelectionTarget, TextLayoutRegistry,
    merge_selection_highlight,
};
use crate::theme::{ThemeMode, ThemeTokens};
use crate::view::AgentDeskView;
use agent_desk_core::models::AgentType;
use agent_desk_core::session_files::{ParsedSessionFileHref, parse_session_file_href};

/// Context enabling clickable local/artifact file links inside rendered Markdown.
#[derive(Clone, Copy)]
pub struct MarkdownFileLinkCtx<'a> {
    pub view_entity: &'a Entity<AgentDeskView>,
    pub session_id: &'a str,
}

/// Optional feedback context so block Copy buttons (code, table, blockquote)
/// show a transient `"Copied"` confirmation using `AgentDeskView::copied_feedback_key`.
#[derive(Clone, Copy)]
pub struct MarkdownCopyFeedbackCtx<'a> {
    pub view_entity: &'a Entity<AgentDeskView>,
    pub copied_feedback_key: Option<&'a str>,
}

/// Feature flags controlling inline badge highlighting and compact layout during Markdown parsing/rendering.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MarkdownRenderOptions {
    pub highlight_skills: bool,
    pub highlight_agent_mentions: bool,
    pub compact: bool,
}

/// Full rendering context for [`render_markdown_with_ctx`].
#[derive(Clone, Copy, Default)]
pub struct MarkdownRenderCtx<'a> {
    pub selection: Option<&'a MarkdownSelectionCtx<'a>>,
    pub file_link: Option<MarkdownFileLinkCtx<'a>>,
    pub copy_feedback: Option<MarkdownCopyFeedbackCtx<'a>>,
    pub options: MarkdownRenderOptions,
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
    Link {
        label: Vec<InlineNode>,
        url: String,
    },
    SkillToken {
        prefix: char,
        name: String,
        raw: String,
    },
    AgentMention {
        agent_type: AgentType,
        raw: String,
    },
}

/// Byte span of a detected `/skill` or `$skill` token in plain text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillTextSpan {
    pub start: usize,
    pub end: usize,
    pub prefix: char,
    pub name: String,
    pub raw: String,
}

/// Byte span of a detected built-in `@agent` mention in plain text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentMentionTextSpan {
    pub start: usize,
    pub end: usize,
    pub agent_type: AgentType,
    pub raw: String,
}

/// Parses a Markdown document into block-level AST nodes.
pub fn parse_markdown(input: &str) -> Vec<MarkdownBlock> {
    let normalized = input.replace("\r\n", "\n").replace('\r', "\n");
    let raw_lines: Vec<&str> = normalized.split('\n').collect();
    parse_blocks(&raw_lines, 0)
}

/// Parses a Markdown document and optionally highlights inline `/skill`, `$skill`,
/// and built-in `@agent` tokens outside code blocks, inline code, and links.
pub fn parse_markdown_with_options(
    input: &str,
    options: MarkdownRenderOptions,
) -> Vec<MarkdownBlock> {
    let mut blocks = parse_markdown(input);
    if options.highlight_agent_mentions || options.highlight_skills {
        apply_options_to_blocks(&mut blocks, options);
    }
    blocks
}

fn is_skill_name_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | ':' | '-')
}

fn is_dollar_skill_preceding(ch: char) -> bool {
    ch.is_whitespace() || matches!(ch, '(' | '[' | '{' | '"' | '\'')
}

fn is_dollar_skill_trailing(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            '.' | ',' | '!' | '?' | ';' | ':' | ')' | ']' | '}' | '"' | '\''
        )
}

/// Finds `/skill-name` (at line start, and at text start when `allow_leading_slash` is true)
/// and `$skill-name` (inline or line start) tokens inside plain message text,
/// matching Go's `findSkillTokensInText`.
pub fn find_skill_tokens_in_text(text: &str, allow_leading_slash: bool) -> Vec<SkillTextSpan> {
    if text.is_empty() || (!text.contains('/') && !text.contains('$')) {
        return Vec::new();
    }
    let mut spans = Vec::new();

    // 1. Line-start `/skill-name` tokens (optional leading spaces/tabs).
    if text.contains('/') {
        let mut line_start = 0usize;
        let mut is_first_line = true;
        while line_start <= text.len() {
            let line_end = text[line_start..]
                .find('\n')
                .map_or(text.len(), |rel| line_start.saturating_add(rel));
            if !is_first_line || allow_leading_slash {
                let line = &text[line_start..line_end];
                let ws_len = line
                    .bytes()
                    .take_while(|&b| b == b' ' || b == b'\t')
                    .count();
                let token_start = line_start.saturating_add(ws_len);
                if text.as_bytes().get(token_start) == Some(&b'/') {
                    let after_slash = &text[token_start.saturating_add(1)..line_end];
                    if after_slash
                        .chars()
                        .next()
                        .is_some_and(|ch| ch.is_ascii_alphabetic())
                    {
                        let name_len = after_slash
                            .char_indices()
                            .find(|(_, ch)| !is_skill_name_char(*ch))
                            .map_or(after_slash.len(), |(idx, _)| idx);
                        let token_end = token_start.saturating_add(1).saturating_add(name_len);
                        let trailing_ok = token_end == line_end
                            || text[token_end..]
                                .chars()
                                .next()
                                .is_some_and(char::is_whitespace);
                        if trailing_ok && name_len > 0 {
                            let name = &after_slash[..name_len];
                            spans.push(SkillTextSpan {
                                start: token_start,
                                end: token_end,
                                prefix: '/',
                                name: name.to_string(),
                                raw: text[token_start..token_end].to_string(),
                            });
                        }
                    }
                }
            }
            if line_end == text.len() {
                break;
            }
            line_start = line_end.saturating_add(1);
            is_first_line = false;
        }
    }

    // 2. Inline or line-start `$skill-name` tokens.
    if text.contains('$') {
        let mut search_from = 0usize;
        while search_from < text.len() {
            let Some(rel) = text[search_from..].find('$') else {
                break;
            };
            let dollar_idx = search_from.saturating_add(rel);
            let preceding_ok = dollar_idx == 0
                || text[..dollar_idx]
                    .chars()
                    .next_back()
                    .is_some_and(is_dollar_skill_preceding);
            let after_dollar = &text[dollar_idx.saturating_add(1)..];
            if preceding_ok
                && after_dollar
                    .chars()
                    .next()
                    .is_some_and(|ch| ch.is_ascii_alphabetic())
            {
                let name_len = after_dollar
                    .char_indices()
                    .find(|(_, ch)| !is_skill_name_char(*ch))
                    .map_or(after_dollar.len(), |(idx, _)| idx);
                let token_end = dollar_idx.saturating_add(1).saturating_add(name_len);
                let trailing_ok = token_end == text.len()
                    || text[token_end..]
                        .chars()
                        .next()
                        .is_some_and(is_dollar_skill_trailing);
                if trailing_ok && name_len > 0 {
                    let name = &after_dollar[..name_len];
                    spans.push(SkillTextSpan {
                        start: dollar_idx,
                        end: token_end,
                        prefix: '$',
                        name: name.to_string(),
                        raw: text[dollar_idx..token_end].to_string(),
                    });
                    search_from = token_end;
                    continue;
                }
            }
            search_from = dollar_idx.saturating_add(1);
        }
    }

    if spans.len() <= 1 {
        return spans;
    }
    spans.sort_by(|a, b| a.start.cmp(&b.start).then_with(|| b.end.cmp(&a.end)));
    let mut merged: Vec<SkillTextSpan> = Vec::with_capacity(spans.len());
    for span in spans {
        if merged.last().is_none_or(|prev| span.start >= prev.end) {
            merged.push(span);
        }
    }
    merged
}

/// Finds built-in `@agent` mentions (`@agy`, `@opencode`, `@codex`, `@cline`,
/// `@grok`, `@cursor`, `@devin`, and aliases) inside plain text while avoiding
/// emails and identifiers, matching Go's `findAgentMentionsInText`.
pub fn find_agent_mentions_in_text(text: &str) -> Vec<AgentMentionTextSpan> {
    if text.is_empty() || !text.contains('@') {
        return Vec::new();
    }
    let mut candidates: Vec<(&'static str, AgentType)> = Vec::new();
    for spec in BUILTIN_MENTION_SPECS {
        for &alias in spec.aliases {
            candidates.push((alias, spec.agent_type.clone()));
        }
    }
    candidates.sort_by_key(|(alias, _)| std::cmp::Reverse(alias.len()));

    let mut spans = Vec::new();
    let mut search_from = 0usize;
    while search_from < text.len() {
        let Some(rel_at) = text[search_from..].find('@') else {
            break;
        };
        let at_idx = search_from.saturating_add(rel_at);
        let after_at = at_idx.saturating_add(1);
        if is_valid_preceding_boundary(text, at_idx) {
            let tail = &text[after_at..];
            let mut matched = None;
            for (alias, agent_type) in &candidates {
                if tail.len() >= alias.len()
                    && tail.is_char_boundary(alias.len())
                    && tail[..alias.len()].eq_ignore_ascii_case(alias)
                {
                    let end_byte = after_at.saturating_add(alias.len());
                    let trailing_ok = text[end_byte..]
                        .chars()
                        .next()
                        .is_none_or(|ch| !ch.is_alphanumeric() && ch != '_');
                    if trailing_ok {
                        matched = Some((end_byte, agent_type.clone()));
                        break;
                    }
                }
            }
            if let Some((end_byte, agent_type)) = matched {
                spans.push(AgentMentionTextSpan {
                    start: at_idx,
                    end: end_byte,
                    agent_type,
                    raw: text[at_idx..end_byte].to_string(),
                });
                search_from = end_byte;
                continue;
            }
        }
        search_from = after_at;
    }
    spans
}

fn apply_options_to_blocks(blocks: &mut [MarkdownBlock], options: MarkdownRenderOptions) {
    for block in blocks {
        match block {
            MarkdownBlock::Heading { inlines, .. } | MarkdownBlock::Paragraph(inlines) => {
                *inlines = apply_options_to_inlines(std::mem::take(inlines), options, true);
            }
            MarkdownBlock::BulletList(items) | MarkdownBlock::OrderedList { items, .. } => {
                for item in items {
                    item.inlines =
                        apply_options_to_inlines(std::mem::take(&mut item.inlines), options, true);
                }
            }
            MarkdownBlock::Blockquote(inner) => apply_options_to_blocks(inner, options),
            MarkdownBlock::Table { headers, rows } => {
                for cell in headers {
                    *cell = apply_options_to_inlines(std::mem::take(cell), options, true);
                }
                for row in rows {
                    for cell in row {
                        *cell = apply_options_to_inlines(std::mem::take(cell), options, true);
                    }
                }
            }
            MarkdownBlock::CodeBlock { .. } | MarkdownBlock::HorizontalRule => {}
        }
    }
}

fn apply_options_to_inlines(
    nodes: Vec<InlineNode>,
    options: MarkdownRenderOptions,
    at_block_start: bool,
) -> Vec<InlineNode> {
    let nodes = if options.highlight_agent_mentions {
        split_inlines_for_agent_mentions(nodes)
    } else {
        nodes
    };
    if options.highlight_skills {
        split_inlines_for_skill_tokens(nodes, at_block_start)
    } else {
        nodes
    }
}

fn split_inlines_for_agent_mentions(nodes: Vec<InlineNode>) -> Vec<InlineNode> {
    let mut out = Vec::with_capacity(nodes.len());
    for node in nodes {
        match node {
            InlineNode::Text(s) => {
                let spans = find_agent_mentions_in_text(&s);
                if spans.is_empty() {
                    out.push(InlineNode::Text(s));
                } else {
                    let mut cursor = 0usize;
                    for span in spans {
                        if span.start > cursor {
                            out.push(InlineNode::Text(s[cursor..span.start].to_string()));
                        }
                        out.push(InlineNode::AgentMention {
                            agent_type: span.agent_type,
                            raw: span.raw,
                        });
                        cursor = span.end;
                    }
                    if cursor < s.len() {
                        out.push(InlineNode::Text(s[cursor..].to_string()));
                    }
                }
            }
            InlineNode::Bold(c) => out.push(InlineNode::Bold(split_inlines_for_agent_mentions(c))),
            InlineNode::Italic(c) => {
                out.push(InlineNode::Italic(split_inlines_for_agent_mentions(c)))
            }
            InlineNode::Strike(c) => {
                out.push(InlineNode::Strike(split_inlines_for_agent_mentions(c)))
            }
            other => out.push(other),
        }
    }
    out
}

fn split_inlines_for_skill_tokens(nodes: Vec<InlineNode>, at_block_start: bool) -> Vec<InlineNode> {
    let mut out = Vec::with_capacity(nodes.len());
    for (idx, node) in nodes.into_iter().enumerate() {
        let is_leading = at_block_start && idx == 0;
        match node {
            InlineNode::Text(s) => {
                let spans = find_skill_tokens_in_text(&s, is_leading);
                if spans.is_empty() {
                    out.push(InlineNode::Text(s));
                } else {
                    let mut cursor = 0usize;
                    for span in spans {
                        if span.start > cursor {
                            out.push(InlineNode::Text(s[cursor..span.start].to_string()));
                        }
                        out.push(InlineNode::SkillToken {
                            prefix: span.prefix,
                            name: span.name,
                            raw: span.raw,
                        });
                        cursor = span.end;
                    }
                    if cursor < s.len() {
                        out.push(InlineNode::Text(s[cursor..].to_string()));
                    }
                }
            }
            InlineNode::Bold(c) => out.push(InlineNode::Bold(split_inlines_for_skill_tokens(
                c, is_leading,
            ))),
            InlineNode::Italic(c) => out.push(InlineNode::Italic(split_inlines_for_skill_tokens(
                c, is_leading,
            ))),
            InlineNode::Strike(c) => out.push(InlineNode::Strike(split_inlines_for_skill_tokens(
                c, is_leading,
            ))),
            other => out.push(other),
        }
    }
    out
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

/// Target opened when clicking an inline Markdown link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineLinkTarget {
    SessionFile(ParsedSessionFileHref),
    ExternalUrl(String),
}

/// UTF-8 byte range inside flattened `StyledText` mapped to a clickable link target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineLinkSpan {
    pub range: Range<usize>,
    pub target: InlineLinkTarget,
}

fn resolve_inline_link_target(url: &str, allow_file_links: bool) -> Option<InlineLinkTarget> {
    if allow_file_links && let Some(parsed) = parse_session_file_href(url) {
        return Some(InlineLinkTarget::SessionFile(parsed));
    }
    if is_safe_http_url(url) {
        return Some(InlineLinkTarget::ExternalUrl(url.trim().to_string()));
    }
    None
}

/// Returns the first inline link target covering `byte_idx` (`start <= byte_idx < end`).
pub fn find_inline_link_at_byte(
    links: &[InlineLinkSpan],
    byte_idx: usize,
) -> Option<&InlineLinkTarget> {
    links
        .iter()
        .find(|span| span.range.start <= byte_idx && byte_idx < span.range.end)
        .map(|span| &span.target)
}

/// Flattens inline AST nodes into plain text plus strictly ascending,
/// non-overlapping UTF-8 char-boundary highlight ranges.
#[cfg(test)]
pub fn flatten_inlines(
    nodes: &[InlineNode],
    p: &ThemeTokens,
    base_color: Rgba,
) -> (String, Vec<(Range<usize>, HighlightStyle)>) {
    let (text, highlights, _) = flatten_inlines_with_links(nodes, p, base_color, false);
    (text, highlights)
}

/// Plain text, highlight ranges, and clickable link spans produced by flattening inline nodes.
pub type FlattenedInlines = (
    String,
    Vec<(Range<usize>, HighlightStyle)>,
    Vec<InlineLinkSpan>,
);

/// Flattens inline AST nodes into plain text, highlight ranges, and clickable
/// UTF-8 byte-range link spans (safe HTTP/HTTPS and, when enabled, session files).
pub fn flatten_inlines_with_links(
    nodes: &[InlineNode],
    p: &ThemeTokens,
    base_color: Rgba,
    allow_file_links: bool,
) -> FlattenedInlines {
    let mut text = String::new();
    let mut highlights = Vec::new();
    let mut links = Vec::new();
    flatten_rec(
        nodes,
        ActiveStyle::default(),
        p,
        base_color,
        &mut text,
        &mut highlights,
        &mut links,
        allow_file_links,
    );
    (text, highlights, links)
}

#[allow(clippy::too_many_arguments)]
fn flatten_rec(
    nodes: &[InlineNode],
    style: ActiveStyle,
    p: &ThemeTokens,
    base_color: Rgba,
    text: &mut String,
    highlights: &mut Vec<(Range<usize>, HighlightStyle)>,
    links: &mut Vec<InlineLinkSpan>,
    allow_file_links: bool,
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
                    links,
                    allow_file_links,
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
                    links,
                    allow_file_links,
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
                    links,
                    allow_file_links,
                );
            }
            InlineNode::Link { label, url } => {
                let start = text.len();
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
                    links,
                    allow_file_links,
                );
                let end = text.len();
                if start < end
                    && let Some(target) = resolve_inline_link_target(url, allow_file_links)
                {
                    links.push(InlineLinkSpan {
                        range: start..end,
                        target,
                    });
                }
            }
            InlineNode::SkillToken { raw, .. } => {
                let start = text.len();
                text.push_str(raw);
                let end = text.len();
                if start < end {
                    highlights.push((
                        start..end,
                        HighlightStyle {
                            color: Some(Hsla::from(p.accent_amber_ink)),
                            font_weight: Some(FontWeight::SEMIBOLD),
                            background_color: Some(Hsla::from(p.accent_amber_surface)),
                            ..Default::default()
                        },
                    ));
                }
            }
            InlineNode::AgentMention { raw, .. } => {
                let start = text.len();
                text.push_str(raw);
                let end = text.len();
                if start < end {
                    highlights.push((
                        start..end,
                        HighlightStyle {
                            color: Some(Hsla::from(p.link_ink)),
                            font_weight: Some(FontWeight::SEMIBOLD),
                            background_color: Some(Hsla::from(Rgba {
                                a: 0.14,
                                ..p.link_ink
                            })),
                            ..Default::default()
                        },
                    ));
                }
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

const INLINE_LINK_CLICK_SLOP_PX: f32 = 4.0;

fn is_point_over_inline_link(
    layout_slot: &Rc<RefCell<Option<TextLayout>>>,
    links: &[InlineLinkSpan],
    position: Point<Pixels>,
) -> bool {
    let guard = layout_slot.borrow();
    let Some(layout) = guard.as_ref() else {
        return false;
    };
    matches!(
        layout.index_for_position(position),
        Ok(idx) if find_inline_link_at_byte(links, idx).is_some()
    )
}

fn apply_inline_link_cursor(
    hovered_link: &Cell<bool>,
    hitbox: &Hitbox,
    layout_slot: &Rc<RefCell<Option<TextLayout>>>,
    links: &[InlineLinkSpan],
    window: &mut Window,
) {
    let over = hitbox.is_hovered(window)
        && is_point_over_inline_link(layout_slot, links, window.mouse_position());
    hovered_link.set(over);
    if over {
        window.set_cursor_style(CursorStyle::PointingHand, hitbox);
    }
}

struct InlineLinkStyledText {
    inner: StyledText,
    layout_slot: Rc<RefCell<Option<TextLayout>>>,
    hovered_link: Rc<Cell<bool>>,
    links: Rc<[InlineLinkSpan]>,
}

impl IntoElement for InlineLinkStyledText {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for InlineLinkStyledText {
    type RequestLayoutState = <StyledText as Element>::RequestLayoutState;
    type PrepaintState = Hitbox;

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
        *self.layout_slot.borrow_mut() = Some(self.inner.layout().clone());
        window.insert_hitbox(bounds, HitboxBehavior::Normal)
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
            &mut (),
            window,
            cx,
        );
        apply_inline_link_cursor(
            &self.hovered_link,
            prepaint,
            &self.layout_slot,
            &self.links,
            window,
        );
    }
}

struct InlineLinkSelectableText {
    inner: SelectableText,
    layout_slot: Rc<RefCell<Option<TextLayout>>>,
    hovered_link: Rc<Cell<bool>>,
    links: Rc<[InlineLinkSpan]>,
}

impl IntoElement for InlineLinkSelectableText {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for InlineLinkSelectableText {
    type RequestLayoutState = <SelectableText as Element>::RequestLayoutState;
    type PrepaintState = Hitbox;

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
        if let Some(layout) = self.inner.layout_clone() {
            *self.layout_slot.borrow_mut() = Some(layout);
        }
        window.insert_hitbox(bounds, HitboxBehavior::Normal)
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
            &mut (),
            window,
            cx,
        );
        apply_inline_link_cursor(
            &self.hovered_link,
            prepaint,
            &self.layout_slot,
            &self.links,
            window,
        );
    }
}

/// Tracks an active left-button press on a rendered Markdown block containing
/// inline links so click detection survives GPUI re-renders between
/// `mouse_down` and `mouse_up` (for example, when `begin_chat_text_selection_with_click`
/// calls `cx.notify()`).
#[derive(Debug, Default, Clone, PartialEq)]
pub struct PendingInlineLinkPress {
    block_id: Option<String>,
    position: Option<Point<Pixels>>,
}

impl PendingInlineLinkPress {
    pub fn record(&mut self, block_id: String, position: Point<Pixels>) {
        self.block_id = Some(block_id);
        self.position = Some(position);
    }

    pub fn take_if_matches(&mut self, block_id: &str) -> Option<Point<Pixels>> {
        let matches = self.block_id.as_deref() == Some(block_id);
        let pos = self.position.take();
        self.block_id = None;
        if matches { pos } else { None }
    }

    pub fn clear(&mut self) {
        self.block_id = None;
        self.position = None;
    }
}

fn is_link_click(press_pos: Point<Pixels>, release_pos: Point<Pixels>) -> bool {
    let dx = f32::from(release_pos.x) - f32::from(press_pos.x);
    let dy = f32::from(release_pos.y) - f32::from(press_pos.y);
    dx.abs() <= INLINE_LINK_CLICK_SLOP_PX && dy.abs() <= INLINE_LINK_CLICK_SLOP_PX
}

fn dispatch_inline_link_click(
    layout_slot: &Rc<RefCell<Option<TextLayout>>>,
    links: &[InlineLinkSpan],
    position: Point<Pixels>,
    file_link_handler: &Option<(Entity<AgentDeskView>, String)>,
    cx: &mut App,
) -> bool {
    let byte_idx = {
        let guard = layout_slot.borrow();
        let Some(layout) = guard.as_ref() else {
            return false;
        };
        match layout.index_for_position(position) {
            Ok(idx) => idx,
            Err(_) => return false,
        }
    };
    let Some(target) = find_inline_link_at_byte(links, byte_idx) else {
        return false;
    };
    match target {
        InlineLinkTarget::SessionFile(parsed) => {
            if let Some((entity, sid)) = file_link_handler {
                let s = sid.clone();
                let path = parsed.path.clone();
                let line = parsed.line;
                let end_line = parsed.end_line;
                entity.update(cx, |this, cx| {
                    this.handle_open_session_file(s, path, line, end_line, cx);
                });
                return true;
            }
            false
        }
        InlineLinkTarget::ExternalUrl(url) => {
            open_external_url_safe(url);
            true
        }
    }
}

fn wrap_selectable_text(
    text: String,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
    block_id: &str,
    base_color: Rgba,
    sel_ctx: Option<&MarkdownSelectionCtx<'_>>,
    links: Vec<InlineLinkSpan>,
    file_link_ctx: Option<MarkdownFileLinkCtx<'_>>,
) -> AnyElement {
    wrap_selectable_text_sized(
        text,
        highlights,
        block_id,
        base_color,
        sel_ctx,
        true,
        links,
        file_link_ctx,
    )
}

#[allow(clippy::too_many_arguments)]
fn wrap_selectable_text_sized(
    text: String,
    highlights: Vec<(Range<usize>, HighlightStyle)>,
    block_id: &str,
    base_color: Rgba,
    sel_ctx: Option<&MarkdownSelectionCtx<'_>>,
    full_width: bool,
    links: Vec<InlineLinkSpan>,
    file_link_ctx: Option<MarkdownFileLinkCtx<'_>>,
) -> AnyElement {
    let has_links = !links.is_empty();
    let file_link_handler =
        file_link_ctx.map(|c| (c.view_entity.clone(), c.session_id.to_string()));

    let Some(ctx) = sel_ctx else {
        let el = if highlights.is_empty() {
            StyledText::new(text)
        } else {
            StyledText::new(text).with_highlights(highlights)
        };
        if !has_links {
            return div()
                .when(full_width, |d| d.w_full().min_w(px(0.0)))
                // Inline segments sit inside a `flex().flex_wrap()` row alongside
                // `flex_shrink_0()` chips/pills. Keeping `min_w(0)` with default
                // `flex_shrink: 1` lets Taffy collapse `StyledText` to 1-char-wide
                // vertical columns and miscalculate wrapped height.
                .when(!full_width, |d| d.max_w_full().flex_shrink_0())
                .text_color(base_color)
                .child(el)
                .into_any_element();
        }
        let layout_slot: Rc<RefCell<Option<TextLayout>>> = Rc::new(RefCell::new(None));
        let hovered_link: Rc<Cell<bool>> = Rc::new(Cell::new(false));
        let links_rc: Rc<[InlineLinkSpan]> = Rc::from(links);
        let layout_up = layout_slot.clone();
        let layout_move = layout_slot.clone();
        let hovered_move = hovered_link.clone();
        let links_up = links_rc.clone();
        let links_move = links_rc.clone();
        let view_for_press = file_link_ctx.map(|c| c.view_entity.clone());
        let fallback_press: Rc<Cell<Option<Point<Pixels>>>> = Rc::new(Cell::new(None));
        let view_down = view_for_press.clone();
        let view_up = view_for_press;
        let fallback_down = fallback_press.clone();
        let fallback_up = fallback_press;
        let bid_down = block_id.to_string();
        let bid_up = block_id.to_string();
        return div()
            .id(SharedString::from(format!("link-block-{block_id}")))
            .when(full_width, |d| d.w_full().min_w(px(0.0)))
            .when(!full_width, |d| d.max_w_full().flex_shrink_0())
            .text_color(base_color)
            .on_mouse_move(move |event: &MouseMoveEvent, window, _cx| {
                let over = is_point_over_inline_link(&layout_move, &links_move, event.position);
                if hovered_move.replace(over) != over {
                    window.refresh();
                }
            })
            .on_mouse_down(
                MouseButton::Left,
                move |event: &MouseDownEvent, _window, cx| {
                    let pos = if event.click_count == 1 && !event.modifiers.shift {
                        Some(event.position)
                    } else {
                        None
                    };
                    if let Some(view) = &view_down {
                        let bid = bid_down.clone();
                        view.update(cx, |this, _cx| match pos {
                            Some(p) => this.pending_link_press.record(bid, p),
                            None => this.pending_link_press.clear(),
                        });
                    } else {
                        fallback_down.set(pos);
                    }
                    cx.stop_propagation();
                },
            )
            .on_mouse_up(
                MouseButton::Left,
                move |event: &MouseUpEvent, _window, cx| {
                    let start = if let Some(view) = &view_up {
                        view.update(cx, |this, _cx| {
                            this.pending_link_press.take_if_matches(&bid_up)
                        })
                    } else {
                        fallback_up.take()
                    };
                    let Some(start) = start else {
                        return;
                    };
                    if event.click_count == 1
                        && !event.modifiers.shift
                        && is_link_click(start, event.position)
                        && dispatch_inline_link_click(
                            &layout_up,
                            &links_up,
                            event.position,
                            &file_link_handler,
                            cx,
                        )
                    {
                        cx.stop_propagation();
                    }
                },
            )
            .child(InlineLinkStyledText {
                inner: el,
                layout_slot,
                hovered_link,
                links: links_rc,
            })
            .into_any_element();
    };

    let active_range = ctx.selection.and_then(|sel| sel.range_for_block(block_id));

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
    let selectable = SelectableText::new(
        styled,
        block_id.to_string(),
        ctx.session_id.to_string(),
        text.clone(),
        ctx.registry.clone(),
    );

    let bid = block_id.to_string();
    let sid = ctx.session_id.to_string();
    let mid = ctx.message_id.to_string();
    let author = ctx.author.to_string();
    let full_text = text;
    let view_down = ctx.view_entity.clone();

    let mut container = div()
        .id(SharedString::from(format!("sel-block-{block_id}")))
        .when(full_width, |d| d.w_full().min_w(px(0.0)))
        .when(!full_width, |d| d.max_w_full().flex_shrink_0())
        .cursor(CursorStyle::IBeam)
        .text_color(base_color);

    if has_links {
        let layout_slot: Rc<RefCell<Option<TextLayout>>> = Rc::new(RefCell::new(None));
        let hovered_link: Rc<Cell<bool>> = Rc::new(Cell::new(false));
        let links_rc: Rc<[InlineLinkSpan]> = Rc::from(links);
        let layout_up = layout_slot.clone();
        let layout_move = layout_slot.clone();
        let hovered_move = hovered_link.clone();
        let links_up = links_rc.clone();
        let links_move = links_rc.clone();
        let view_up = ctx.view_entity.clone();
        let bid_up = bid.clone();
        container = container
            .on_mouse_move(move |event: &MouseMoveEvent, window, _cx| {
                let over = is_point_over_inline_link(&layout_move, &links_move, event.position);
                if hovered_move.replace(over) != over {
                    window.refresh();
                }
            })
            .on_mouse_down(
                MouseButton::Left,
                move |event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    let bid = bid.clone();
                    let bid_press = bid.clone();
                    let sid = sid.clone();
                    let mid = mid.clone();
                    let author = author.clone();
                    let full_text = full_text.clone();
                    let pos = event.position;
                    let click_count = event.click_count;
                    let shift = event.modifiers.shift;
                    view_down.update(cx, |this, cx| {
                        if click_count == 1 && !shift {
                            this.pending_link_press.record(bid_press, pos);
                        } else {
                            this.pending_link_press.clear();
                        }
                        this.begin_chat_text_selection_with_click(
                            SelectionTarget {
                                block_id: bid,
                                session_id: sid,
                                message_id: mid,
                                author,
                                full_text,
                            },
                            pos,
                            click_count,
                            shift,
                            window,
                            cx,
                        );
                    });
                },
            )
            .on_mouse_up(
                MouseButton::Left,
                move |event: &MouseUpEvent, _window, cx| {
                    let start = view_up.update(cx, |this, _cx| {
                        this.pending_link_press.take_if_matches(&bid_up)
                    });
                    let Some(start) = start else {
                        return;
                    };
                    if event.click_count == 1
                        && !event.modifiers.shift
                        && is_link_click(start, event.position)
                        && dispatch_inline_link_click(
                            &layout_up,
                            &links_up,
                            event.position,
                            &file_link_handler,
                            cx,
                        )
                    {
                        view_up.update(cx, |this, cx| {
                            if this.chat_selection.as_ref().is_some_and(|s| s.dragging) {
                                this.chat_selection = None;
                                cx.notify();
                            }
                        });
                        cx.stop_propagation();
                    }
                },
            )
            .child(InlineLinkSelectableText {
                inner: selectable,
                layout_slot,
                hovered_link,
                links: links_rc,
            });
        return container.into_any_element();
    }

    container
        .on_mouse_down(
            MouseButton::Left,
            move |event: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                let bid = bid.clone();
                let sid = sid.clone();
                let mid = mid.clone();
                let author = author.clone();
                let full_text = full_text.clone();
                let pos = event.position;
                let click_count = event.click_count;
                let shift = event.modifiers.shift;
                view_down.update(cx, |this, cx| {
                    this.begin_chat_text_selection_with_click(
                        SelectionTarget {
                            block_id: bid,
                            session_id: sid,
                            message_id: mid,
                            author,
                            full_text,
                        },
                        pos,
                        click_count,
                        shift,
                        window,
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
            InlineNode::SkillToken { raw, .. } | InlineNode::AgentMention { raw, .. } => {
                out.push_str(raw);
            }
            InlineNode::Bold(c)
            | InlineNode::Italic(c)
            | InlineNode::Strike(c)
            | InlineNode::Link { label: c, .. } => plain_inline_text(c, out),
        }
    }
}

fn escape_markdown_table_cell(raw: &str) -> String {
    let mut normalized = String::with_capacity(raw.len());
    let mut prev_ws = false;
    for ch in raw.trim().chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                normalized.push(' ');
                prev_ws = true;
            }
        } else {
            prev_ws = false;
            if ch == '|' {
                normalized.push_str("\\|");
            } else {
                normalized.push(ch);
            }
        }
    }
    normalized
}

/// Serializes a parsed Markdown table into a clean GFM Markdown table string,
/// matching Go's `extractTableMarkdown`.
pub fn serialize_table_markdown(
    headers: &[Vec<InlineNode>],
    rows: &[Vec<Vec<InlineNode>>],
) -> String {
    let max_row_cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    let col_count = headers.len().max(max_row_cols);
    if col_count == 0 {
        return String::new();
    }

    let format_row = |cells: &[Vec<InlineNode>]| -> String {
        let mut parts = Vec::with_capacity(col_count);
        for idx in 0..col_count {
            if let Some(cell) = cells.get(idx) {
                let mut text = String::new();
                plain_inline_text(cell, &mut text);
                parts.push(escape_markdown_table_cell(&text));
            } else {
                parts.push(String::new());
            }
        }
        format!("| {} |", parts.join(" | "))
    };

    let sep = format!("| {} |", vec!["---"; col_count].join(" | "));
    let mut lines = Vec::with_capacity(rows.len().saturating_add(2));
    lines.push(format_row(headers));
    lines.push(sep);
    for row in rows {
        lines.push(format_row(row));
    }
    lines.join("\n")
}

/// Serializes nested blockquote blocks into clean readable plain text,
/// preserving line breaks between paragraphs and list items.
pub fn serialize_blockquote_text(blocks: &[MarkdownBlock]) -> String {
    let mut sections: Vec<String> = Vec::new();
    for block in blocks {
        match block {
            MarkdownBlock::Heading { inlines, .. } | MarkdownBlock::Paragraph(inlines) => {
                let mut text = String::new();
                plain_inline_text(inlines, &mut text);
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    sections.push(trimmed.to_string());
                }
            }
            MarkdownBlock::BulletList(items) => {
                let mut list_lines = Vec::new();
                for item in items {
                    let mut text = String::new();
                    plain_inline_text(&item.inlines, &mut text);
                    let trimmed = text.trim();
                    let prefix = match item.task {
                        Some(true) => "- [x] ",
                        Some(false) => "- [ ] ",
                        None => "- ",
                    };
                    list_lines.push(format!("{prefix}{trimmed}"));
                }
                if !list_lines.is_empty() {
                    sections.push(list_lines.join("\n"));
                }
            }
            MarkdownBlock::OrderedList { start, items } => {
                let mut list_lines = Vec::new();
                for (idx, item) in items.iter().enumerate() {
                    let mut text = String::new();
                    plain_inline_text(&item.inlines, &mut text);
                    let num = start.saturating_add(idx);
                    list_lines.push(format!("{num}. {}", text.trim()));
                }
                if !list_lines.is_empty() {
                    sections.push(list_lines.join("\n"));
                }
            }
            MarkdownBlock::Blockquote(inner) => {
                let inner_text = serialize_blockquote_text(inner);
                if !inner_text.is_empty() {
                    sections.push(inner_text);
                }
            }
            MarkdownBlock::CodeBlock { code, .. } => {
                let trimmed = code.trim_end_matches('\n');
                if !trimmed.is_empty() {
                    sections.push(trimmed.to_string());
                }
            }
            MarkdownBlock::Table { headers, rows } => {
                let table_md = serialize_table_markdown(headers, rows);
                if !table_md.is_empty() {
                    sections.push(table_md);
                }
            }
            MarkdownBlock::HorizontalRule => {
                sections.push("---".to_string());
            }
        }
    }
    sections.join("\n\n")
}

/// Extracts unique safe `http://` / `https://` links from parsed inline nodes.
#[cfg(test)]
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
                InlineNode::Text(_)
                | InlineNode::Code(_)
                | InlineNode::SkillToken { .. }
                | InlineNode::AgentMention { .. } => {}
            }
        }
    }
    visit(nodes, &mut seen, &mut out);
    out
}

/// Extracts unique local/artifact session file links (`#L10`, `#L10-L20`, `file://`,
/// `@artifact/...`, workspace-relative code & markdown paths) from parsed inline nodes.
#[cfg(test)]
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
                        let display = format_session_file_link_label(label, &parsed);
                        out.push((display, parsed));
                    }
                    visit(label, seen, out);
                }
                InlineNode::Bold(c) | InlineNode::Italic(c) | InlineNode::Strike(c) => {
                    visit(c, seen, out);
                }
                InlineNode::Text(_)
                | InlineNode::Code(_)
                | InlineNode::SkillToken { .. }
                | InlineNode::AgentMention { .. } => {}
            }
        }
    }
    visit(nodes, &mut seen, &mut out);
    out
}

#[cfg(test)]
fn format_session_file_link_label(label: &[InlineNode], parsed: &ParsedSessionFileHref) -> String {
    let mut label_text = String::new();
    plain_inline_text(label, &mut label_text);
    let base_label = if label_text.trim().is_empty() {
        parsed.path.clone()
    } else {
        label_text.trim().to_string()
    };
    match (parsed.line, parsed.end_line) {
        (Some(s), Some(e)) if !base_label.contains(&format!(":{s}")) => {
            format!("{base_label}:{s}-{e}")
        }
        (Some(s), None) if !base_label.contains(&format!(":{s}")) => {
            format!("{base_label}:{s}")
        }
        _ => base_label,
    }
}

enum InlinePiece {
    Text {
        text: String,
        style: ActiveStyle,
        link_target: Option<InlineLinkTarget>,
    },
    Skill {
        raw: String,
    },
    Agent {
        agent_type: AgentType,
        raw: String,
    },
}

fn has_inline_widgets(nodes: &[InlineNode]) -> bool {
    for node in nodes {
        match node {
            InlineNode::SkillToken { .. } | InlineNode::AgentMention { .. } => return true,
            InlineNode::Link { label, .. } => {
                if has_inline_widgets(label) {
                    return true;
                }
            }
            InlineNode::Bold(c) | InlineNode::Italic(c) | InlineNode::Strike(c) => {
                if has_inline_widgets(c) {
                    return true;
                }
            }
            InlineNode::Text(_) | InlineNode::Code(_) => {}
        }
    }
    false
}

fn collect_inline_pieces(
    nodes: &[InlineNode],
    style: ActiveStyle,
    link_target: Option<&InlineLinkTarget>,
    allow_file_links: bool,
    out: &mut Vec<InlinePiece>,
) {
    for node in nodes {
        match node {
            InlineNode::Text(s) => {
                if !s.is_empty() {
                    out.push(InlinePiece::Text {
                        text: s.clone(),
                        style,
                        link_target: link_target.cloned(),
                    });
                }
            }
            InlineNode::Code(s) => {
                if !s.is_empty() {
                    out.push(InlinePiece::Text {
                        text: s.clone(),
                        style: ActiveStyle {
                            code: true,
                            ..style
                        },
                        link_target: link_target.cloned(),
                    });
                }
            }
            InlineNode::Bold(c) => collect_inline_pieces(
                c,
                ActiveStyle {
                    bold: true,
                    ..style
                },
                link_target,
                allow_file_links,
                out,
            ),
            InlineNode::Italic(c) => collect_inline_pieces(
                c,
                ActiveStyle {
                    italic: true,
                    ..style
                },
                link_target,
                allow_file_links,
                out,
            ),
            InlineNode::Strike(c) => collect_inline_pieces(
                c,
                ActiveStyle {
                    strike: true,
                    ..style
                },
                link_target,
                allow_file_links,
                out,
            ),
            InlineNode::Link { label, url } => {
                let resolved = resolve_inline_link_target(url, allow_file_links);
                let next_target = resolved.as_ref().or(link_target);
                collect_inline_pieces(
                    label,
                    ActiveStyle {
                        link: true,
                        ..style
                    },
                    next_target,
                    allow_file_links,
                    out,
                );
            }
            InlineNode::SkillToken { raw, .. } => {
                out.push(InlinePiece::Skill { raw: raw.clone() });
            }
            InlineNode::AgentMention { agent_type, raw } => {
                out.push(InlinePiece::Agent {
                    agent_type: agent_type.clone(),
                    raw: raw.clone(),
                });
            }
        }
    }
}

fn render_skill_pill(raw: String, p: &ThemeTokens) -> AnyElement {
    div()
        .flex_shrink_0()
        .px(px(6.5))
        .py(px(1.0))
        .rounded(px(999.0))
        .border_1()
        .border_color(p.accent_amber_border)
        .bg(p.accent_amber_surface)
        .flex()
        .items_center()
        .gap(px(4.0))
        .font_family("Menlo")
        .text_size(px(11.5))
        .line_height(px(15.5))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.accent_amber_ink)
        .child(icon(IconName::Command, p.accent_amber_ink, px(11.0)).flex_shrink_0())
        .child(raw)
        .into_any_element()
}

fn render_agent_mention_pill(agent_type: &AgentType, raw: String, p: &ThemeTokens) -> AnyElement {
    div()
        .flex_shrink_0()
        .px(px(6.0))
        .py(px(1.0))
        .rounded(px(999.0))
        .border_1()
        .border_color(Rgba {
            a: 0.28,
            ..p.link_ink
        })
        .bg(Rgba {
            a: 0.13,
            ..p.link_ink
        })
        .flex()
        .items_center()
        .gap(px(4.0))
        .text_size(px(11.5))
        .line_height(px(15.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.link_ink)
        .child(agent_logo(agent_type, p.link_ink, px(12.0)))
        .child(raw)
        .into_any_element()
}

fn styled_inlines_with_widgets(
    nodes: &[InlineNode],
    block_id: &str,
    p: &ThemeTokens,
    base_color: Rgba,
    sel_ctx: Option<&MarkdownSelectionCtx<'_>>,
    file_link_ctx: Option<MarkdownFileLinkCtx<'_>>,
) -> AnyElement {
    let allow_file_links = file_link_ctx.is_some();
    if !has_inline_widgets(nodes) {
        let (text, highlights, links) =
            flatten_inlines_with_links(nodes, p, base_color, allow_file_links);
        return wrap_selectable_text(
            text,
            highlights,
            block_id,
            base_color,
            sel_ctx,
            links,
            file_link_ctx,
        );
    }

    let mut pieces = Vec::new();
    collect_inline_pieces(
        nodes,
        ActiveStyle::default(),
        None,
        allow_file_links,
        &mut pieces,
    );

    // Split pieces on explicit `\n` so multi-line user prompts and paragraphs
    // preserve line breaks cleanly while keeping badges inline on each line.
    let mut lines: Vec<Vec<InlinePiece>> = vec![Vec::new()];
    for piece in pieces {
        match piece {
            InlinePiece::Text {
                text,
                style,
                link_target,
            } if text.contains('\n') => {
                let mut parts = text.split('\n').peekable();
                while let Some(part) = parts.next() {
                    if !part.is_empty()
                        && let Some(cur) = lines.last_mut()
                    {
                        cur.push(InlinePiece::Text {
                            text: part.to_string(),
                            style,
                            link_target: link_target.clone(),
                        });
                    }
                    if parts.peek().is_some() {
                        lines.push(Vec::new());
                    }
                }
            }
            other => {
                if let Some(cur) = lines.last_mut() {
                    cur.push(other);
                }
            }
        }
    }

    let mut rendered_lines: Vec<AnyElement> = Vec::with_capacity(lines.len());

    for (line_idx, line_pieces) in lines.into_iter().enumerate() {
        let mut row = div()
            .w_full()
            .min_w(px(0.0))
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x(px(4.0))
            .gap_y(px(3.0));

        let mut seg_text = String::new();
        let mut seg_highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
        let mut seg_links: Vec<InlineLinkSpan> = Vec::new();
        let mut seg_idx = 0usize;

        let flush_text_seg = |row: &mut Div,
                              seg_text: &mut String,
                              seg_highlights: &mut Vec<(Range<usize>, HighlightStyle)>,
                              seg_links: &mut Vec<InlineLinkSpan>,
                              seg_idx: &mut usize| {
            let trimmed = seg_text.trim();
            if trimmed.is_empty() {
                seg_text.clear();
                seg_highlights.clear();
                seg_links.clear();
                return;
            }
            let raw = std::mem::take(seg_text);
            let hls = std::mem::take(seg_highlights);
            let raw_links = std::mem::take(seg_links);
            // Trim single leading/trailing spaces next to pill gaps while keeping highlight bounds valid.
            let trim_start = raw.len().saturating_sub(raw.trim_start_matches(' ').len());
            let trimmed_end = raw.trim_end_matches(' ').len();
            let (clean_text, clean_hls, clean_links) = if trim_start < trimmed_end {
                let slice = raw[trim_start..trimmed_end].to_string();
                let shifted = hls
                    .into_iter()
                    .filter_map(|(r, st)| {
                        let s = r.start.max(trim_start).saturating_sub(trim_start);
                        let e = r.end.min(trimmed_end).saturating_sub(trim_start);
                        (s < e && slice.is_char_boundary(s) && slice.is_char_boundary(e))
                            .then_some((s..e, st))
                    })
                    .collect();
                let shifted_links = raw_links
                    .into_iter()
                    .filter_map(|l| {
                        let s = l.range.start.max(trim_start).saturating_sub(trim_start);
                        let e = l.range.end.min(trimmed_end).saturating_sub(trim_start);
                        (s < e && slice.is_char_boundary(s) && slice.is_char_boundary(e)).then_some(
                            InlineLinkSpan {
                                range: s..e,
                                target: l.target,
                            },
                        )
                    })
                    .collect();
                (slice, shifted, shifted_links)
            } else {
                (raw, hls, raw_links)
            };
            let sub_id = format!("{block_id}-l{line_idx}-s{}", *seg_idx);
            *seg_idx = seg_idx.saturating_add(1);
            let el = wrap_selectable_text_sized(
                clean_text,
                clean_hls,
                &sub_id,
                base_color,
                sel_ctx,
                false,
                clean_links,
                file_link_ctx,
            );
            *row = std::mem::replace(row, div()).child(el);
        };

        for piece in line_pieces {
            match piece {
                InlinePiece::Text {
                    text,
                    style,
                    link_target,
                } => {
                    let start = seg_text.len();
                    push_segment(
                        &text,
                        style,
                        p,
                        base_color,
                        &mut seg_text,
                        &mut seg_highlights,
                    );
                    let end = seg_text.len();
                    if start < end
                        && let Some(target) = link_target
                    {
                        seg_links.push(InlineLinkSpan {
                            range: start..end,
                            target,
                        });
                    }
                }
                InlinePiece::Skill { raw } => {
                    flush_text_seg(
                        &mut row,
                        &mut seg_text,
                        &mut seg_highlights,
                        &mut seg_links,
                        &mut seg_idx,
                    );
                    row = row.child(render_skill_pill(raw, p));
                }
                InlinePiece::Agent { agent_type, raw } => {
                    flush_text_seg(
                        &mut row,
                        &mut seg_text,
                        &mut seg_highlights,
                        &mut seg_links,
                        &mut seg_idx,
                    );
                    row = row.child(render_agent_mention_pill(&agent_type, raw, p));
                }
            }
        }
        flush_text_seg(
            &mut row,
            &mut seg_text,
            &mut seg_highlights,
            &mut seg_links,
            &mut seg_idx,
        );
        rendered_lines.push(row.into_any_element());
    }

    if rendered_lines.len() == 1 {
        rendered_lines
            .into_iter()
            .next()
            .unwrap_or_else(|| div().into_any_element())
    } else {
        let mut col = div().w_full().min_w(px(0.0)).flex().flex_col().gap(px(3.0));
        for line_el in rendered_lines {
            col = col.child(line_el);
        }
        col.into_any_element()
    }
}

fn render_block_copy_button(
    copy_id: String,
    copy_key: String,
    copy_text: String,
    p: &ThemeTokens,
    copy_feedback: Option<MarkdownCopyFeedbackCtx<'_>>,
) -> AnyElement {
    let is_copied = copy_feedback.and_then(|c| c.copied_feedback_key) == Some(copy_key.as_str());
    let copy_hover = Rgba {
        a: 0.08,
        ..p.text_primary
    };
    let feedback_entity = copy_feedback.map(|c| c.view_entity.clone());

    let btn = if is_copied {
        div()
            .id(SharedString::from(copy_id))
            .px(px(6.0))
            .py(px(2.0))
            .rounded(px(4.0))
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
        div()
            .id(SharedString::from(copy_id))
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
            .child(icon(IconName::Copy, p.text_muted, px(11.5)))
            .child("Copy")
    };

    btn.on_mouse_down(MouseButton::Left, |_event, _window, cx| {
        cx.stop_propagation();
    })
    .on_click(move |_event, _window, cx| {
        cx.stop_propagation();
        cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()));
        if let Some(entity) = &feedback_entity {
            let key = copy_key.clone();
            entity.update(cx, |this, cx| {
                this.trigger_copied_feedback(key, cx);
            });
        }
    })
    .into_any_element()
}

/// Renders Markdown content with clickable local/artifact file links (no drag selection).
pub fn render_markdown_with_file_links(
    content: &str,
    id_prefix: &str,
    p: &ThemeTokens,
    text_color: Rgba,
    file_link_ctx: Option<MarkdownFileLinkCtx<'_>>,
) -> Div {
    render_markdown_with_ctx(
        content,
        id_prefix,
        p,
        text_color,
        MarkdownRenderCtx {
            file_link: file_link_ctx,
            ..Default::default()
        },
    )
}

/// Renders Markdown content using compact typography suitable for cards, task descriptions,
/// spec previews, and inspector panels.
pub fn render_markdown_compact(
    content: &str,
    id_prefix: &str,
    p: &ThemeTokens,
    text_color: Rgba,
) -> Div {
    render_markdown_with_ctx(
        content,
        id_prefix,
        p,
        text_color,
        MarkdownRenderCtx {
            options: MarkdownRenderOptions {
                compact: true,
                ..Default::default()
            },
            ..Default::default()
        },
    )
}

/// Renders Markdown content with full control over selection, clickable inline file links,
/// block copy feedback, and user-message skill/agent-mention badge highlighting.
pub fn render_markdown_with_ctx(
    content: &str,
    id_prefix: &str,
    p: &ThemeTokens,
    text_color: Rgba,
    ctx: MarkdownRenderCtx<'_>,
) -> Div {
    let blocks = parse_markdown_with_options(content, ctx.options);
    let (gap_px, text_px, line_px) = if ctx.options.compact {
        (4.0, 12.0, 17.5)
    } else {
        (8.0, 13.5, 21.0)
    };
    let mut col = div()
        .w_full()
        .min_w(px(0.0))
        .flex()
        .flex_col()
        .gap(px(gap_px))
        .text_size(px(text_px))
        .line_height(px(line_px))
        .text_color(text_color);

    for (idx, block) in blocks.iter().enumerate() {
        let block_id = format!("{id_prefix}-b{idx}");
        col = col.child(render_block(block, &block_id, p, text_color, ctx));
    }
    col
}

/// Highlights a fenced Markdown code block using the shared syntax engine.
///
/// Returns byte-range highlight spans relative to `code`, or an empty list when
/// the language is missing/unsupported so the block renders as plain monospace.
pub fn highlight_fenced_code(
    code: &str,
    lang: &str,
    p: &ThemeTokens,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let trimmed_lang = lang.trim();
    if code.is_empty() || trimmed_lang.is_empty() {
        return Vec::new();
    }
    let highlighter = SyntaxHighlighter::new();
    let tokens = SyntaxThemeTokens::from_palette(ThemeMode::Dark, p);
    let highlighted_lines = highlighter.highlight_document(code, Some(trimmed_lang), &tokens);
    let mut spans = Vec::new();
    let mut line_offset = 0usize;
    for line in highlighted_lines {
        for (range, style) in line.highlights {
            let start = line_offset.saturating_add(range.start);
            let end = line_offset.saturating_add(range.end);
            if start < end
                && end <= code.len()
                && code.is_char_boundary(start)
                && code.is_char_boundary(end)
            {
                spans.push((start..end, style));
            }
        }
        line_offset = line_offset
            .saturating_add(line.text.len())
            .saturating_add(1);
    }
    spans
}

fn render_block(
    block: &MarkdownBlock,
    id: &str,
    p: &ThemeTokens,
    text_color: Rgba,
    ctx: MarkdownRenderCtx<'_>,
) -> AnyElement {
    let sel_ctx = ctx.selection;
    let file_link_ctx = ctx.file_link;
    let copy_feedback = ctx.copy_feedback;

    match block {
        MarkdownBlock::Heading { level, inlines } => {
            let (size_px, weight, pt_px, lh_extra) = if ctx.options.compact {
                match level {
                    1 => (14.5, FontWeight::BOLD, 3.0, 5.5),
                    2 => (13.5, FontWeight::BOLD, 2.0, 5.0),
                    3 => (12.5, FontWeight::SEMIBOLD, 1.5, 5.0),
                    _ => (12.0, FontWeight::SEMIBOLD, 1.0, 5.0),
                }
            } else {
                match level {
                    1 => (18.0, FontWeight::BOLD, 6.0, 7.0),
                    2 => (16.0, FontWeight::BOLD, 4.0, 7.0),
                    3 => (14.5, FontWeight::SEMIBOLD, 2.0, 7.0),
                    _ => (13.5, FontWeight::SEMIBOLD, 1.0, 7.0),
                }
            };
            div()
                .w_full()
                .min_w(px(0.0))
                .pt(px(pt_px))
                .text_size(px(size_px))
                .line_height(px(size_px + lh_extra))
                .font_weight(weight)
                .text_color(text_color)
                .child(styled_inlines_with_widgets(
                    inlines,
                    id,
                    p,
                    text_color,
                    sel_ctx,
                    file_link_ctx,
                ))
                .into_any_element()
        }
        MarkdownBlock::Paragraph(inlines) => {
            styled_inlines_with_widgets(inlines, id, p, text_color, sel_ctx, file_link_ctx)
        }
        MarkdownBlock::HorizontalRule => div()
            .w_full()
            .h(px(1.0))
            .my(px(4.0))
            .bg(p.border_hairline)
            .into_any_element(),
        MarkdownBlock::Blockquote(inner_blocks) => {
            let quote_text = serialize_blockquote_text(inner_blocks);
            let quote_group = SharedString::from(format!("{id}-quote-grp"));
            let copy_key = format!("{id}-quote-copy");
            let is_copied =
                copy_feedback.and_then(|c| c.copied_feedback_key) == Some(copy_key.as_str());

            let mut content_col = div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(6.0))
                .text_color(p.text_secondary);
            for (idx, sub) in inner_blocks.iter().enumerate() {
                content_col = content_col.child(render_block(
                    sub,
                    &format!("{id}-q{idx}"),
                    p,
                    p.text_secondary,
                    ctx,
                ));
            }

            div()
                .group(quote_group.clone())
                .w_full()
                .min_w(px(0.0))
                .pl(px(12.0))
                .py(px(2.0))
                .border_l_2()
                .border_color(p.border_strong)
                .flex()
                .items_start()
                .gap(px(8.0))
                .child(content_col)
                .when(!quote_text.trim().is_empty(), |el| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .opacity(if is_copied { 1.0 } else { 0.45 })
                            .group_hover(quote_group, |s| s.opacity(1.0))
                            .child(render_block_copy_button(
                                format!("{id}-quote-copy-btn"),
                                copy_key,
                                quote_text,
                                p,
                                copy_feedback,
                            )),
                    )
                })
                .into_any_element()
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
                                .child(styled_inlines_with_widgets(
                                    &item.inlines,
                                    &item_id,
                                    p,
                                    text_color,
                                    sel_ctx,
                                    file_link_ctx,
                                )),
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
                                .child(styled_inlines_with_widgets(
                                    &item.inlines,
                                    &item_id,
                                    p,
                                    text_color,
                                    sel_ctx,
                                    file_link_ctx,
                                )),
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
            let copy_key = format!("{id}-code-copy");
            let code_block_id = format!("{id}-code");
            let code_display = if code.is_empty() {
                " ".to_string()
            } else {
                code.clone()
            };
            let code_highlights = if code.is_empty() {
                Vec::new()
            } else {
                highlight_fenced_code(code, lang, p)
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
                        .child(render_block_copy_button(
                            format!("{id}-copy"),
                            copy_key,
                            copy_code,
                            p,
                            copy_feedback,
                        )),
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
                            code_highlights,
                            &code_block_id,
                            p.text_primary,
                            sel_ctx,
                            Vec::new(),
                            None,
                        )),
                )
                .into_any_element()
        }
        MarkdownBlock::Table { headers, rows } => {
            let col_count = headers.len();
            let table_md = serialize_table_markdown(headers, rows);
            let table_group = SharedString::from(format!("{id}-table-grp"));
            let copy_key = format!("{id}-table-copy");
            let is_copied =
                copy_feedback.and_then(|c| c.copied_feedback_key) == Some(copy_key.as_str());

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
                        .child(styled_inlines_with_widgets(
                            cell,
                            &format!("{id}-th{c_idx}"),
                            p,
                            p.text_primary,
                            sel_ctx,
                            file_link_ctx,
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
                            .child(styled_inlines_with_widgets(
                                cell,
                                &format!("{id}-tr{row_idx}-td{col_idx}"),
                                p,
                                text_color,
                                sel_ctx,
                                file_link_ctx,
                            )),
                    );
                }
                table = table.child(tr);
            }

            div()
                .group(table_group.clone())
                .w_full()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .when(!table_md.trim().is_empty(), |el| {
                    el.child(
                        div()
                            .w_full()
                            .flex()
                            .items_center()
                            .justify_end()
                            .opacity(if is_copied { 1.0 } else { 0.55 })
                            .group_hover(table_group, |s| s.opacity(1.0))
                            .child(render_block_copy_button(
                                format!("{id}-table-copy-btn"),
                                copy_key,
                                table_md,
                                p,
                                copy_feedback,
                            )),
                    )
                })
                .child(
                    div()
                        .id(SharedString::from(format!("{id}-table-scroll")))
                        .w_full()
                        .min_w(px(0.0))
                        .overflow_x_scroll()
                        .child(table),
                )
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
    fn flatten_inlines_with_links_tracks_utf8_ranges_and_filters_targets() {
        let p = dark();
        let nodes = parse_inline(
            "Xem [kế hoạch **chi tiết**](@artifact/plan.md#L12-L20), \
             [tài liệu](https://example.com/docs), [mã](file:///tmp/app.rs#L3), \
             [ẩn](.env), và [xấu](javascript:alert(1)).",
        );
        let (text, highlights, links) = flatten_inlines_with_links(&nodes, p, p.text_primary, true);
        assert_highlight_invariants(&text, &highlights);
        assert_eq!(links.len(), 3);

        let art_slice = &text[links[0].range.clone()];
        assert_eq!(art_slice, "kế hoạch chi tiết");
        assert!(matches!(
            &links[0].target,
            InlineLinkTarget::SessionFile(parsed)
                if parsed.path == "@artifact/plan.md"
                    && parsed.line == Some(12)
                    && parsed.end_line == Some(20)
        ));
        assert_eq!(
            find_inline_link_at_byte(&links, links[0].range.start),
            Some(&links[0].target)
        );
        assert_eq!(find_inline_link_at_byte(&links, links[0].range.end), None);

        assert_eq!(&text[links[1].range.clone()], "tài liệu");
        assert_eq!(
            links[1].target,
            InlineLinkTarget::ExternalUrl("https://example.com/docs".to_string())
        );

        assert_eq!(&text[links[2].range.clone()], "mã");
        assert!(matches!(
            &links[2].target,
            InlineLinkTarget::SessionFile(parsed)
                if parsed.path == "/tmp/app.rs" && parsed.line == Some(3)
        ));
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

    #[test]
    fn finds_skill_tokens_at_line_start_and_inline_dollar_while_ignoring_paths() {
        let spans = find_skill_tokens_in_text(
            "/brainstorming thiết kế UI rồi dùng $plan và $test-driven-development.\n  /verification-before-completion\nĐừng khớp /Users/dev/file.rs hoặc a/b hoặc /foo.bar",
            true,
        );
        let raw_tokens: Vec<(char, &str)> =
            spans.iter().map(|s| (s.prefix, s.raw.as_str())).collect();
        assert_eq!(
            raw_tokens,
            vec![
                ('/', "/brainstorming"),
                ('$', "$plan"),
                ('$', "$test-driven-development"),
                ('/', "/verification-before-completion"),
            ]
        );

        // Mid-block text without leading newline does not match slash token, only dollar token.
        let mid = find_skill_tokens_in_text("/plan and $codex-skill", false);
        assert_eq!(mid.len(), 1);
        assert_eq!(mid[0].raw, "$codex-skill");
    }

    #[test]
    fn finds_agent_mentions_and_ignores_emails_and_identifiers() {
        let spans = find_agent_mentions_in_text(
            "Nhờ @agy và @codex, sau đó @grok-build và @OC kiểm tra; bỏ qua test@codex.dev và foo@agy và @codex123",
        );
        let pairs: Vec<(AgentType, &str)> = spans
            .iter()
            .map(|s| (s.agent_type.clone(), s.raw.as_str()))
            .collect();
        assert_eq!(
            pairs,
            vec![
                (AgentType::Antigravity, "@agy"),
                (AgentType::Codex, "@codex"),
                (AgentType::Cursor, "@grok-build"),
                (AgentType::OpenCode, "@OC"),
            ]
        );
    }

    #[test]
    fn parse_markdown_with_options_highlights_skills_and_mentions_outside_code_and_links() {
        let opts = MarkdownRenderOptions {
            highlight_skills: true,
            highlight_agent_mentions: true,
            compact: false,
        };
        let blocks = parse_markdown_with_options(
            "/plan dùng @codex và $tdd nhưng bỏ qua `@agy` `/nope` [link @codex](https://example.com)",
            opts,
        );
        assert_eq!(blocks.len(), 1);
        let MarkdownBlock::Paragraph(inlines) = &blocks[0] else {
            panic!("expected paragraph");
        };
        assert!(inlines.iter().any(|n| matches!(
            n,
            InlineNode::SkillToken { prefix: '/', name, raw }
                if name == "plan" && raw == "/plan"
        )));
        assert!(inlines.iter().any(|n| matches!(
            n,
            InlineNode::AgentMention { agent_type, raw }
                if *agent_type == AgentType::Codex && raw == "@codex"
        )));
        assert!(inlines.iter().any(|n| matches!(
            n,
            InlineNode::SkillToken { prefix: '$', name, raw }
                if name == "tdd" && raw == "$tdd"
        )));
        // Code spans remain literal Code nodes.
        assert!(
            inlines
                .iter()
                .any(|n| matches!(n, InlineNode::Code(s) if s == "@agy"))
        );
        assert!(
            inlines
                .iter()
                .any(|n| matches!(n, InlineNode::Code(s) if s == "/nope"))
        );
        // Links keep inner text untouched (no nested AgentMention).
        assert!(inlines.iter().any(|n| matches!(
            n,
            InlineNode::Link { label, .. }
                if !label.iter().any(|c| matches!(c, InlineNode::AgentMention { .. }))
        )));
    }

    #[test]
    fn highlight_fenced_code_highlights_supported_language_and_maps_multiline_offsets() {
        let code = "fn greet() {\n    // Xin chào thế giới\n    let msg = \"hi\";\n}";
        let hl = highlight_fenced_code(code, "rust", dark());
        assert_highlight_invariants(code, &hl);

        let tokens =
            crate::syntax::SyntaxThemeTokens::from_theme(ColorSchemeId::Default, ThemeMode::Dark);
        let fn_style = hl
            .iter()
            .find(|(r, _)| &code[r.clone()] == "fn")
            .map(|(_, s)| *s)
            .expect("fn keyword should be highlighted");
        assert_eq!(fn_style.color, Some(tokens.keyword.into()));

        let comment_style = hl
            .iter()
            .find(|(r, _)| code[r.clone()].contains("Xin chào"))
            .map(|(_, s)| *s)
            .expect("comment on second line should be highlighted");
        assert_eq!(comment_style.color, Some(tokens.comment.into()));
    }

    #[test]
    fn highlight_fenced_code_falls_back_for_missing_or_unknown_language_and_follows_theme() {
        let code = "const x = 1;";
        for lang in ["", "unknown-lang", "text"] {
            let hl = highlight_fenced_code(code, lang, dark());
            assert!(
                hl.is_empty(),
                "expected plain fallback for lang {lang:?}, got {hl:?}"
            );
        }
        assert!(highlight_fenced_code("", "rust", dark()).is_empty());

        let rust = "fn main() { let x = \"ok\"; }";
        let dark_hl = highlight_fenced_code(rust, "rust", dark());
        let light_p = palette(ColorSchemeId::Gruvbox, ThemeMode::Light);
        let light_hl = highlight_fenced_code(rust, "rust", light_p);
        assert_highlight_invariants(rust, &dark_hl);
        assert_highlight_invariants(rust, &light_hl);
        assert_ne!(
            dark_hl, light_hl,
            "syntax colors should follow the active theme palette"
        );
    }

    #[test]
    fn serialize_table_markdown_and_blockquote_text_format_cleanly() {
        let md = "| Col A | Col B |\n| --- | --- |\n| `a|b` | **Bold** text |\n| c\\|d | plain |\n\n> Line one\n> **Bold** two\n>\n> - Item 1\n> - Item 2";
        let blocks = parse_markdown(md);
        assert_eq!(blocks.len(), 2);

        let MarkdownBlock::Table { headers, rows } = &blocks[0] else {
            panic!("expected table");
        };
        assert_eq!(
            serialize_table_markdown(headers, rows),
            "| Col A | Col B |\n| --- | --- |\n| a\\|b | Bold text |\n| c\\|d | plain |"
        );

        let MarkdownBlock::Blockquote(inner) = &blocks[1] else {
            panic!("expected blockquote");
        };
        assert_eq!(
            serialize_blockquote_text(inner),
            "Line one\nBold two\n\n- Item 1\n- Item 2"
        );
    }

    #[test]
    fn pending_inline_link_press_matches_clears_and_ignores_other_blocks() {
        let mut press = PendingInlineLinkPress::default();
        let pos = gpui::point(px(42.0), px(18.0));

        assert_eq!(press.take_if_matches("block-a"), None);

        press.record("block-a".to_string(), pos);
        // Releasing over a different block clears the stale press and returns None.
        assert_eq!(press.take_if_matches("block-b"), None);
        assert_eq!(press.take_if_matches("block-a"), None);

        press.record("block-a".to_string(), pos);
        assert_eq!(press.take_if_matches("block-a"), Some(pos));
        // Consumed once.
        assert_eq!(press.take_if_matches("block-a"), None);

        press.record("block-a".to_string(), pos);
        press.clear();
        assert_eq!(press.take_if_matches("block-a"), None);
    }
}
