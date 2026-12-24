//! Pure-Rust syntax highlighting engine built on `syntect` (`default-syntaxes`
//! and `regex-fancy`), mapping file language identifiers to theme-aware GPUI
//! [`HighlightStyle`] byte ranges.

// Public API consumed by the file viewer integration task.
#![allow(dead_code)]

use std::ops::Range;
use std::sync::OnceLock;

use gpui::{FontStyle, HighlightStyle, Rgba};
use syntect::parsing::{ParseState, Scope, ScopeStack, SyntaxReference, SyntaxSet};

use crate::theme::{ColorSchemeId, ThemeMode, ThemeTokens, palette};

/// Lines longer than this byte count skip tokenization and fall back to plain
/// text to keep rendering responsive on minified or generated files.
pub const MAX_HIGHLIGHT_LINE_BYTES: usize = 4096;

/// Semantic syntax highlighting colors derived from the active [`ThemeTokens`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SyntaxThemeTokens {
    pub plain: Rgba,
    pub comment: Rgba,
    pub keyword: Rgba,
    pub string: Rgba,
    pub number: Rgba,
    pub function: Rgba,
    pub type_name: Rgba,
    pub constant: Rgba,
    pub property: Rgba,
    pub attribute: Rgba,
    pub operator: Rgba,
    pub punctuation: Rgba,
    pub tag: Rgba,
}

impl SyntaxThemeTokens {
    /// Derives syntax token colors from a theme scheme and dark/light mode.
    pub fn from_theme(scheme: ColorSchemeId, mode: ThemeMode) -> Self {
        Self::from_palette(mode, palette(scheme, mode))
    }

    /// Derives syntax token colors directly from a [`ThemeTokens`] palette.
    pub fn from_palette(_mode: ThemeMode, p: &ThemeTokens) -> Self {
        Self {
            plain: p.text_primary,
            comment: p.text_muted,
            keyword: p.accent_primary,
            string: p.status_positive_ink,
            number: p.accent_amber_ink,
            function: p.link_ink,
            type_name: p.diff_renamed_ink,
            constant: p.status_negative_ink,
            property: p.code_inline_ink,
            attribute: p.accent_amber,
            operator: p.text_secondary,
            punctuation: p.text_muted,
            tag: p.status_negative_ink,
        }
    }
}

/// High-level token category used to map TextMate scopes to [`SyntaxThemeTokens`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SyntaxTokenKind {
    Plain,
    Comment,
    Keyword,
    String,
    Number,
    Function,
    TypeName,
    Constant,
    Property,
    Attribute,
    Operator,
    Punctuation,
    Tag,
}

impl SyntaxTokenKind {
    fn to_highlight_style(self, tokens: &SyntaxThemeTokens) -> Option<HighlightStyle> {
        let color = match self {
            Self::Plain => return None,
            Self::Comment => tokens.comment,
            Self::Keyword => tokens.keyword,
            Self::String => tokens.string,
            Self::Number => tokens.number,
            Self::Function => tokens.function,
            Self::TypeName => tokens.type_name,
            Self::Constant => tokens.constant,
            Self::Property => tokens.property,
            Self::Attribute => tokens.attribute,
            Self::Operator => tokens.operator,
            Self::Punctuation => tokens.punctuation,
            Self::Tag => tokens.tag,
        };
        let font_style = if self == Self::Comment {
            Some(FontStyle::Italic)
        } else {
            None
        };
        Some(HighlightStyle {
            color: Some(color.into()),
            font_style,
            ..HighlightStyle::default()
        })
    }
}

/// One highlighted source line with exact original text and validated,
/// non-overlapping UTF-8 char-boundary highlight ranges.
#[derive(Debug, Clone, PartialEq)]
pub struct HighlightedLine {
    pub text: String,
    pub highlights: Vec<(Range<usize>, HighlightStyle)>,
}

impl HighlightedLine {
    /// Creates an unhighlighted line preserving the exact input text.
    pub fn plain(text: &str) -> Self {
        Self {
            text: text.to_string(),
            highlights: Vec::new(),
        }
    }
}

/// Reusable, lazily initialized syntax highlighter backed by `syntect`'s
/// default bundled syntax definitions (pure Rust via `regex-fancy`).
pub struct SyntaxHighlighter {
    syntax_set: &'static SyntaxSet,
}

impl Default for SyntaxHighlighter {
    fn default() -> Self {
        Self::new()
    }
}

impl SyntaxHighlighter {
    /// Returns a highlighter backed by the shared global [`SyntaxSet`].
    pub fn new() -> Self {
        static SYNTAX_SET: OnceLock<SyntaxSet> = OnceLock::new();
        let syntax_set = SYNTAX_SET.get_or_init(SyntaxSet::load_defaults_newlines);
        Self { syntax_set }
    }

    /// Highlights a slice of lines belonging to the same file, preserving
    /// multi-line state (e.g. block comments and multi-line strings) across lines.
    ///
    /// Unsupported languages and lines exceeding [`MAX_HIGHLIGHT_LINE_BYTES`]
    /// gracefully fall back to plain text.
    pub fn highlight_lines(
        &self,
        lines: &[&str],
        language: Option<&str>,
        tokens: &SyntaxThemeTokens,
    ) -> Vec<HighlightedLine> {
        self.highlight_window(lines, 0, lines.len(), language, tokens)
    }

    /// Highlights `lines[win_start..win_end]` while advancing the parser state
    /// from line 1 (`lines[0..win_start]`) so multi-line constructs entering the
    /// visible window remain accurately colored without allocating highlight
    /// buffers for lines outside the window.
    ///
    /// Unsupported languages and lines exceeding [`MAX_HIGHLIGHT_LINE_BYTES`]
    /// gracefully fall back to plain text.
    pub fn highlight_window(
        &self,
        lines: &[&str],
        win_start: usize,
        win_end: usize,
        language: Option<&str>,
        tokens: &SyntaxThemeTokens,
    ) -> Vec<HighlightedLine> {
        let clamped_end = win_end.min(lines.len());
        let clamped_start = win_start.min(clamped_end);
        if clamped_start == clamped_end {
            return Vec::new();
        }
        let Some(syntax) = self.resolve_syntax(language) else {
            return lines[clamped_start..clamped_end]
                .iter()
                .map(|line| HighlightedLine::plain(line))
                .collect();
        };

        let mut parse_state = ParseState::new(syntax);
        let mut scope_stack = ScopeStack::new();
        let mut out = Vec::with_capacity(clamped_end.saturating_sub(clamped_start));

        for (idx, &line) in lines[..clamped_end].iter().enumerate() {
            let in_window = idx >= clamped_start;
            if line.is_empty() || line.len() > MAX_HIGHLIGHT_LINE_BYTES {
                if in_window {
                    out.push(HighlightedLine::plain(line));
                }
                continue;
            }

            // `load_defaults_newlines` expects a trailing newline for line-end
            // scope transitions; strip any synthesized byte positions when
            // clamping back to `line.len()`.
            let parse_input = if line.ends_with('\n') {
                line.to_string()
            } else {
                let mut buf = String::with_capacity(line.len().saturating_add(1));
                buf.push_str(line);
                buf.push('\n');
                buf
            };

            let Ok(ops) = parse_state.parse_line(&parse_input, self.syntax_set) else {
                if in_window {
                    out.push(HighlightedLine::plain(line));
                }
                continue;
            };

            if in_window {
                let highlights =
                    ops_to_highlights(line, &parse_input, &ops, &mut scope_stack, tokens);
                out.push(HighlightedLine {
                    text: line.to_string(),
                    highlights,
                });
            } else {
                for (_, op) in ops {
                    let _ = scope_stack.apply(&op);
                }
            }
        }

        out
    }

    /// Convenience helper that splits `content` on `\n` (preserving `\r` if
    /// present) and highlights the entire document with cross-line state.
    pub fn highlight_document(
        &self,
        content: &str,
        language: Option<&str>,
        tokens: &SyntaxThemeTokens,
    ) -> Vec<HighlightedLine> {
        if content.is_empty() {
            return Vec::new();
        }
        let lines: Vec<&str> = content.split('\n').collect();
        self.highlight_lines(&lines, language, tokens)
    }

    /// Returns `true` when `language` resolves to a supported syntax definition.
    pub fn supports_language(&self, language: Option<&str>) -> bool {
        self.resolve_syntax(language).is_some()
    }

    fn resolve_syntax(&self, language: Option<&str>) -> Option<&'static SyntaxReference> {
        let raw = language?.trim();
        if raw.is_empty() {
            return None;
        }
        let key = raw.to_ascii_lowercase();
        let candidates: &[&str] = match key.as_str() {
            "rs" | "rust" => &["rs", "Rust"],
            // Syntect's default bundle does not ship a dedicated TypeScript
            // grammar; JavaScript provides solid highlighting for TS/TSX/JSX.
            "ts" | "typescript" => &["ts", "TypeScript", "js", "JavaScript"],
            "tsx" => &["tsx", "TypeScriptReact", "jsx", "js", "JavaScript"],
            "js" | "javascript" => &["js", "JavaScript"],
            "jsx" => &["jsx", "js", "JavaScript"],
            "go" => &["go", "Go"],
            "py" | "python" => &["py", "Python"],
            "json" | "jsonc" => &["json", "JSON"],
            "yaml" | "yml" => &["yaml", "YAML"],
            // Syntect's default bundle does not ship a dedicated TOML or INI
            // grammar; YAML provides comment, string, number, and boolean spans.
            "toml" => &["toml", "TOML", "ini", "INI", "yaml", "YAML"],
            "sql" => &["sql", "SQL"],
            "html" | "htm" => &["html", "HTML"],
            "css" => &["css", "CSS"],
            "scss" => &["scss", "css", "CSS"],
            "less" => &["less", "css", "CSS"],
            "sh" | "shell" | "bash" | "zsh" | "fish" => {
                &["sh", "bash", "Bourne Again Shell (bash)"]
            }
            "c" => &["c", "C"],
            "cpp" | "c++" | "cc" | "cxx" | "hpp" => &["cpp", "C++"],
            "java" => &["java", "Java"],
            "md" | "markdown" => &["md", "Markdown"],
            "xml" | "svg" => &["xml", "XML"],
            "rb" | "ruby" => &["rb", "Ruby"],
            "php" => &["php", "PHP"],
            "cs" | "csharp" => &["cs", "C#"],
            "kt" | "kotlin" => &["kt", "Kotlin", "java", "Java"],
            "swift" => &["swift", "Swift"],
            "makefile" | "mk" => &["Makefile", "makefile"],
            "dockerfile" => &["Dockerfile", "sh"],
            "ini" | "cfg" | "conf" => &["ini", "INI"],
            "diff" | "patch" => &["diff", "Diff"],
            "lua" => &["lua", "Lua"],
            "hs" | "haskell" => &["hs", "Haskell"],
            "erl" | "erlang" => &["erl", "Erlang"],
            "scala" => &["scala", "Scala"],
            "clj" | "clojure" => &["clj", "Clojure"],
            "r" => &["r", "R"],
            "pl" | "perl" => &["pl", "Perl"],
            "tex" => &["tex", "LaTeX"],
            "rst" => &["rst", "reStructuredText"],
            "text" | "txt" | "plain" | "plaintext" => return None,
            _ => return None,
        };

        for &candidate in candidates {
            if let Some(syntax) = self.syntax_set.find_syntax_by_extension(candidate) {
                return Some(syntax);
            }
            if let Some(syntax) = self.syntax_set.find_syntax_by_name(candidate) {
                return Some(syntax);
            }
        }
        None
    }
}

fn ops_to_highlights(
    line: &str,
    parse_input: &str,
    ops: &[(usize, syntect::parsing::ScopeStackOp)],
    scope_stack: &mut ScopeStack,
    tokens: &SyntaxThemeTokens,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let line_len = line.len();
    let input_len = parse_input.len();
    let mut result: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    let mut cursor = 0usize;

    for (offset, op) in ops {
        let next = (*offset).min(input_len);
        if next > cursor {
            push_span(
                line,
                cursor,
                next,
                line_len,
                scope_stack,
                tokens,
                &mut result,
            );
            cursor = next;
        }
        let _ = scope_stack.apply(op);
    }

    if cursor < line_len {
        push_span(
            line,
            cursor,
            line_len,
            line_len,
            scope_stack,
            tokens,
            &mut result,
        );
    }

    result
}

fn push_span(
    line: &str,
    raw_start: usize,
    raw_end: usize,
    line_len: usize,
    scope_stack: &ScopeStack,
    tokens: &SyntaxThemeTokens,
    out: &mut Vec<(Range<usize>, HighlightStyle)>,
) {
    let start = clamp_char_boundary(line, raw_start.min(line_len));
    let end = clamp_char_boundary(line, raw_end.min(line_len));
    if start >= end {
        return;
    }

    let kind = classify_scope_stack(scope_stack);
    let Some(style) = kind.to_highlight_style(tokens) else {
        return;
    };

    if let Some((last_range, last_style)) = out.last_mut()
        && last_range.end == start
        && *last_style == style
    {
        last_range.end = end;
        return;
    }

    out.push((start..end, style));
}

fn clamp_char_boundary(text: &str, byte_idx: usize) -> usize {
    let mut idx = byte_idx.min(text.len());
    while idx > 0 && !text.is_char_boundary(idx) {
        idx = idx.saturating_sub(1);
    }
    idx
}

fn classify_scope_stack(stack: &ScopeStack) -> SyntaxTokenKind {
    // Walk from innermost scope outward so specific tokens (e.g. a string
    // escape or comment inside a block) win over outer container scopes.
    for scope in stack.as_slice().iter().rev() {
        if let Some(kind) = classify_scope(*scope) {
            return kind;
        }
    }
    SyntaxTokenKind::Plain
}

fn classify_scope(scope: Scope) -> Option<SyntaxTokenKind> {
    let name = scope.build_string();
    if name.starts_with("comment") {
        return Some(SyntaxTokenKind::Comment);
    }
    if name.starts_with("string") || name.starts_with("markup.inline.raw") {
        return Some(SyntaxTokenKind::String);
    }
    if name.starts_with("constant.numeric") {
        return Some(SyntaxTokenKind::Number);
    }
    if name.starts_with("constant") || name.starts_with("variable.language") {
        return Some(SyntaxTokenKind::Constant);
    }
    if name.starts_with("keyword.operator") {
        return Some(SyntaxTokenKind::Operator);
    }
    if name.starts_with("keyword") || name.starts_with("storage") {
        return Some(SyntaxTokenKind::Keyword);
    }
    if name.starts_with("entity.name.function") || name.starts_with("support.function") {
        return Some(SyntaxTokenKind::Function);
    }
    if name.starts_with("entity.name.type")
        || name.starts_with("entity.name.struct")
        || name.starts_with("entity.name.enum")
        || name.starts_with("entity.name.trait")
        || name.starts_with("entity.name.class")
        || name.starts_with("support.type")
        || name.starts_with("support.class")
    {
        return Some(SyntaxTokenKind::TypeName);
    }
    if name.starts_with("entity.name.tag") || name.starts_with("markup.heading") {
        return Some(SyntaxTokenKind::Tag);
    }
    if name.starts_with("entity.other.attribute-name") || name.starts_with("meta.annotation") {
        return Some(SyntaxTokenKind::Attribute);
    }
    if name.starts_with("support.type.property-name")
        || name.starts_with("meta.mapping.key")
        || name.starts_with("variable.other.member")
    {
        return Some(SyntaxTokenKind::Property);
    }
    if name.starts_with("punctuation") {
        return Some(SyntaxTokenKind::Punctuation);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn default_tokens() -> SyntaxThemeTokens {
        SyntaxThemeTokens::from_theme(ColorSchemeId::Default, ThemeMode::Dark)
    }

    fn assert_line_invariants(original: &str, highlighted: &HighlightedLine) {
        assert_eq!(highlighted.text, original, "exact original text preserved");
        let mut prev_end = 0usize;
        for (range, _style) in &highlighted.highlights {
            assert!(
                range.start < range.end,
                "empty/inverted range {range:?} in {original:?}"
            );
            assert!(
                range.end <= original.len(),
                "out-of-bounds range {range:?} for len {} in {original:?}",
                original.len()
            );
            assert!(
                original.is_char_boundary(range.start),
                "start {} not char boundary in {original:?}",
                range.start
            );
            assert!(
                original.is_char_boundary(range.end),
                "end {} not char boundary in {original:?}",
                range.end
            );
            assert!(
                range.start >= prev_end,
                "overlapping/unsorted range {range:?} after {prev_end} in {original:?}"
            );
            prev_end = range.end;
        }
    }

    #[test]
    fn highlights_rust_code_and_preserves_utf8_boundaries() {
        let highlighter = SyntaxHighlighter::new();
        let tokens = default_tokens();
        let lines = [
            "fn greet(name: &str) -> String {",
            "    // Xin chào thế giới",
            "    let msg = \"Xin chào 🚀\";",
            "    msg.to_string()",
            "}",
        ];

        let highlighted = highlighter.highlight_lines(&lines, Some("rs"), &tokens);
        assert_eq!(highlighted.len(), lines.len());
        for (orig, hl) in lines.iter().zip(&highlighted) {
            assert_line_invariants(orig, hl);
        }

        // Keyword `fn` should use keyword color.
        let fn_style = highlighted[0]
            .highlights
            .iter()
            .find(|(r, _)| &lines[0][r.clone()] == "fn")
            .map(|(_, s)| *s)
            .expect("fn keyword highlighted");
        assert_eq!(fn_style.color, Some(tokens.keyword.into()));

        // Comment line should be italic with comment color.
        assert!(
            highlighted[1]
                .highlights
                .iter()
                .any(|(_, s)| s.color == Some(tokens.comment.into())
                    && s.font_style == Some(FontStyle::Italic)),
            "comment line should be colored and italic: {:?}",
            highlighted[1].highlights
        );

        // String literal containing multibyte UTF-8 should use string color.
        assert!(
            highlighted[2]
                .highlights
                .iter()
                .any(|(r, s)| lines[2][r.clone()].contains("Xin chào")
                    && s.color == Some(tokens.string.into())),
            "string literal should be highlighted: {:?}",
            highlighted[2].highlights
        );
    }

    #[test]
    fn highlights_typescript_json_and_shell() {
        let highlighter = SyntaxHighlighter::new();
        let tokens = default_tokens();

        let ts_lines = ["export const count: number = 42;"];
        let ts_hl = highlighter.highlight_lines(&ts_lines, Some("ts"), &tokens);
        assert_line_invariants(ts_lines[0], &ts_hl[0]);
        assert!(!ts_hl[0].highlights.is_empty(), "ts should produce spans");

        let json_lines = [r#"{"name": "agent-desk", "port": 7420, "enabled": true}"#];
        let json_hl = highlighter.highlight_lines(&json_lines, Some("json"), &tokens);
        assert_line_invariants(json_lines[0], &json_hl[0]);
        assert!(
            json_hl[0]
                .highlights
                .iter()
                .any(|(_, s)| s.color == Some(tokens.number.into())),
            "json number should be highlighted: {:?}",
            json_hl[0].highlights
        );

        let sh_lines = ["#!/usr/bin/env bash", "echo \"hello\" # trailing comment"];
        let sh_hl = highlighter.highlight_lines(&sh_lines, Some("sh"), &tokens);
        for (orig, hl) in sh_lines.iter().zip(&sh_hl) {
            assert_line_invariants(orig, hl);
        }
        assert!(
            sh_hl[1]
                .highlights
                .iter()
                .any(|(r, s)| sh_lines[1][r.clone()].contains("trailing comment")
                    && s.color == Some(tokens.comment.into())),
            "shell comment should be highlighted: {:?}",
            sh_hl[1].highlights
        );
    }

    #[test]
    fn unknown_language_empty_lines_and_long_lines_fall_back_to_plain_text() {
        let highlighter = SyntaxHighlighter::new();
        let tokens = default_tokens();

        let lines = ["let x = 1;", "", "plain text"];
        for lang in [None, Some(""), Some("unknown-lang"), Some("text")] {
            let hl = highlighter.highlight_lines(&lines, lang, &tokens);
            assert_eq!(hl.len(), lines.len());
            for (orig, item) in lines.iter().zip(&hl) {
                assert_line_invariants(orig, item);
                assert!(
                    item.highlights.is_empty(),
                    "expected plain fallback for lang={lang:?}"
                );
            }
        }

        // Empty line inside a supported file preserves text and has no spans.
        let rust_empty = highlighter.highlight_lines(&[""], Some("rs"), &tokens);
        assert_line_invariants("", &rust_empty[0]);
        assert!(rust_empty[0].highlights.is_empty());

        // Overlong line triggers byte-cap guard and preserves exact text.
        let long_line = format!("let s = \"{}\";", "a".repeat(MAX_HIGHLIGHT_LINE_BYTES + 16));
        let long_hl = highlighter.highlight_lines(&[long_line.as_str()], Some("rs"), &tokens);
        assert_line_invariants(&long_line, &long_hl[0]);
        assert!(
            long_hl[0].highlights.is_empty(),
            "overlong line must fall back to plain text"
        );
    }

    #[test]
    fn preserves_multiline_comments_and_strings_across_lines() {
        let highlighter = SyntaxHighlighter::new();
        let tokens = default_tokens();

        let comment_lines = [
            "/* start comment",
            "   still inside comment",
            "   end comment */",
            "let after = 1;",
        ];
        let comment_hl = highlighter.highlight_lines(&comment_lines, Some("rs"), &tokens);
        for (orig, hl) in comment_lines.iter().zip(&comment_hl) {
            assert_line_invariants(orig, hl);
        }
        assert!(
            comment_hl[1]
                .highlights
                .iter()
                .all(|(_, s)| s.color == Some(tokens.comment.into()))
                && !comment_hl[1].highlights.is_empty(),
            "middle line of block comment must stay comment-colored: {:?}",
            comment_hl[1].highlights
        );
        assert!(
            comment_hl[3]
                .highlights
                .iter()
                .any(|(_, s)| s.color == Some(tokens.number.into())),
            "code after block comment should resume normal highlighting"
        );

        let string_lines = ["let s = \"first line", "second line", "third line\";"];
        let string_hl = highlighter.highlight_lines(&string_lines, Some("rs"), &tokens);
        for (orig, hl) in string_lines.iter().zip(&string_hl) {
            assert_line_invariants(orig, hl);
        }
        assert!(
            string_hl[1]
                .highlights
                .iter()
                .all(|(_, s)| s.color == Some(tokens.string.into()))
                && !string_hl[1].highlights.is_empty(),
            "middle line of multiline string must stay string-colored: {:?}",
            string_hl[1].highlights
        );
    }

    #[test]
    fn theme_switching_updates_highlight_colors() {
        let highlighter = SyntaxHighlighter::new();
        let lines = ["fn main() { let x = \"ok\"; }"];

        let dark_default = SyntaxThemeTokens::from_theme(ColorSchemeId::Default, ThemeMode::Dark);
        let light_gruvbox = SyntaxThemeTokens::from_theme(ColorSchemeId::Gruvbox, ThemeMode::Light);

        let hl_dark = highlighter.highlight_lines(&lines, Some("rs"), &dark_default);
        let hl_light = highlighter.highlight_lines(&lines, Some("rs"), &light_gruvbox);

        assert_line_invariants(lines[0], &hl_dark[0]);
        assert_line_invariants(lines[0], &hl_light[0]);
        assert_ne!(
            hl_dark[0].highlights, hl_light[0].highlights,
            "switching theme/mode must update syntax colors"
        );

        let dark_fn = hl_dark[0]
            .highlights
            .iter()
            .find(|(r, _)| &lines[0][r.clone()] == "fn")
            .expect("dark fn span")
            .1;
        let light_fn = hl_light[0]
            .highlights
            .iter()
            .find(|(r, _)| &lines[0][r.clone()] == "fn")
            .expect("light fn span")
            .1;
        assert_ne!(dark_fn.color, light_fn.color);
    }

    #[test]
    fn supports_common_format_language_label_ids() {
        let highlighter = SyntaxHighlighter::new();
        for lang in [
            "rs", "ts", "tsx", "js", "jsx", "go", "py", "json", "yaml", "toml", "sql", "html",
            "css", "sh", "c", "cpp", "java", "md",
        ] {
            assert!(
                highlighter.supports_language(Some(lang)),
                "expected language '{lang}' to be supported"
            );
        }
        assert!(!highlighter.supports_language(Some("unknown")));
        assert!(!highlighter.supports_language(Some("text")));
        assert!(!highlighter.supports_language(None));
    }

    #[test]
    fn highlight_window_preserves_multiline_state_from_line_one() {
        let highlighter = SyntaxHighlighter::new();
        let tokens = default_tokens();
        let mut lines: Vec<&str> = Vec::new();
        lines.push("/* block comment start");
        lines.extend(std::iter::repeat_n("   still inside comment", 700));
        lines.push("   comment ends here */");
        lines.push("let after = 42;");

        let win_start = 695usize;
        let win_end = lines.len();
        let windowed =
            highlighter.highlight_window(&lines, win_start, win_end, Some("rs"), &tokens);
        let full = highlighter.highlight_lines(&lines, Some("rs"), &tokens);

        assert_eq!(windowed.len(), win_end - win_start);
        assert_eq!(windowed, full[win_start..win_end].to_vec());
        assert!(
            windowed[0]
                .highlights
                .iter()
                .all(|(_, s)| s.color == Some(tokens.comment.into()))
                && !windowed[0].highlights.is_empty(),
            "line entering window inside block comment must stay comment-colored"
        );
        assert!(
            windowed
                .last()
                .expect("last line")
                .highlights
                .iter()
                .any(|(_, s)| s.color == Some(tokens.number.into())),
            "code line after block comment must resume normal syntax highlighting"
        );
    }
}
