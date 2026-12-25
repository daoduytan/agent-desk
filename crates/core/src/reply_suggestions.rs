use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use crate::models::ChatMessage;
use crate::questions::extract_questions_from_message;

const MAX_ANALYZED_CHARS: usize = 3000;
const MAX_LABEL_LEN: usize = 40;
const MIN_LIST_OPTIONS: usize = 2;
const MAX_LIST_OPTIONS: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplySuggestionKind {
    Option,
    Alternative,
    Proceed,
    Confirm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyLanguage {
    Vi,
    En,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplySuggestionCategory {
    ListedOptions,
    InlineChoice,
    Proceed,
    YesNo,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplySuggestion {
    pub id: String,
    pub label: String,
    pub text: String,
    pub kind: ReplySuggestionKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplySuggestionResult {
    pub language: ReplyLanguage,
    pub category: ReplySuggestionCategory,
    pub suggestions: Vec<ReplySuggestion>,
}

/// Detects whether `text` is Vietnamese or English based on diacritics and common ASCII hints.
pub fn detect_reply_language(text: &str) -> ReplyLanguage {
    if text.trim().is_empty() {
        return ReplyLanguage::En;
    }
    if has_vi_diacritic(text) || has_vi_ascii_hint(text) {
        ReplyLanguage::Vi
    } else {
        ReplyLanguage::En
    }
}

/// Extracts deterministic, high-precision quick-reply suggestions from an assistant message.
pub fn extract_reply_suggestions(content: &str) -> Option<ReplySuggestionResult> {
    if content.trim().is_empty() {
        return None;
    }

    let stripped = strip_fenced_code_blocks(content);
    let prose = cap_tail_window(&stripped);
    let tail = extract_tail_info(prose)?;

    let lang_sample = if tail.tail_prompt.chars().count() >= 16 {
        tail.tail_prompt.as_str()
    } else {
        tail_chars(prose, 400)
    };
    let lang = detect_reply_language(lang_sample);

    extract_listed_options(&tail.lines_above_tail, &tail.tail_prompt, lang)
        .or_else(|| extract_inline_choice(&tail.tail_sentence, lang))
        .or_else(|| extract_proceed_prompt(&tail.tail_prompt, &tail.tail_sentence, lang))
        .or_else(|| extract_yes_no_confirmation(&tail.tail_sentence, lang))
}

/// Extracts reply suggestions for the last message in a conversation, if eligible.
pub fn get_reply_suggestions_for_messages(
    messages: &[ChatMessage],
) -> Option<ReplySuggestionResult> {
    let last = messages.last()?;
    if !last.role.trim().eq_ignore_ascii_case("assistant") {
        return None;
    }
    if last.content.trim().is_empty() {
        return None;
    }
    if !extract_questions_from_message(last).is_empty() {
        return None;
    }
    extract_reply_suggestions(&last.content)
}

fn has_vi_diacritic(text: &str) -> bool {
    const VI_CHARS: &str = "àáạảãâầấậẩẫăằắặẳẵèéẹẻẽêềếệểễìíịỉĩòóọỏõôồốộổỗơờớợởỡùúụủũưừứựửữỳýỵỷỹđ\
                            ÀÁẠẢÃÂẦẤẬẨẪĂẰẮẶẲẴÈÉẸẺẼÊỀẾỆỂỄÌÍỊỈĨÒÓỌỎÕÔỒỐỘỔỖƠỜỚỢỞỠÙÚỤỦŨƯỪỨỰỬỮỲÝỴỶỸĐ";
    text.chars().any(|ch| VI_CHARS.contains(ch))
}

fn has_word_phrase(lower: &str, phrase: &str) -> bool {
    let mut start = 0usize;
    while let Some(rel) = lower[start..].find(phrase) {
        let idx = start.saturating_add(rel);
        let end = idx.saturating_add(phrase.len());
        let before_ok = lower[..idx]
            .chars()
            .next_back()
            .is_none_or(|ch| !ch.is_alphanumeric() && ch != '_');
        let after_ok = lower[end..]
            .chars()
            .next()
            .is_none_or(|ch| !ch.is_alphanumeric() && ch != '_');
        if before_ok && after_ok {
            return true;
        }
        start = idx.saturating_add(lower[idx..].chars().next().map_or(1, char::len_utf8));
    }
    false
}

fn has_any_phrase(lower: &str, phrases: &[&str]) -> bool {
    phrases.iter().any(|p| has_word_phrase(lower, p))
}

fn has_vi_ascii_hint(text: &str) -> bool {
    let lower = text.to_lowercase();
    has_any_phrase(
        &lower,
        &[
            "khong",
            "duoc khong",
            "phai khong",
            "dung khong",
            "tiep tuc",
            "trien khai",
            "phuong an",
            "huong nao",
            "cach nao",
            "lua chon",
            "ban muon",
            "ban chon",
            "ban thay",
            "minh tiep tuc",
            "nhe",
            "nha",
        ],
    )
}

fn strip_fenced_code_blocks(raw: &str) -> String {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = Vec::new();
    let mut open_char: Option<char> = None;
    let mut open_len: usize = 0;

    for line in normalized.split('\n') {
        if let Some(fence_ch) = open_char {
            let trimmed = line.trim();
            if trimmed.len() >= open_len && trimmed.chars().all(|ch| ch == fence_ch) {
                open_char = None;
                open_len = 0;
                out.push("");
            }
            continue;
        }

        let trimmed_start = line.trim_start_matches([' ', '\t']);
        let first = trimmed_start.chars().next();
        if let Some(ch @ ('`' | '~')) = first {
            let len = trimmed_start.chars().take_while(|c| *c == ch).count();
            let rest_of_line = &trimmed_start[len.saturating_mul(ch.len_utf8())..];
            // Per CommonMark §4.5, backtick fence info strings cannot contain backticks.
            if len >= 3 && (ch == '~' || !rest_of_line.contains('`')) {
                open_char = Some(ch);
                open_len = len;
                out.push("");
                continue;
            }
        }
        out.push(line);
    }

    out.join("\n")
}

fn tail_chars(text: &str, max_chars: usize) -> &str {
    let count = text.chars().count();
    if count <= max_chars {
        return text;
    }
    let skip = count.saturating_sub(max_chars);
    let byte_idx = text
        .char_indices()
        .nth(skip)
        .map_or(text.len(), |(idx, _)| idx);
    &text[byte_idx..]
}

fn cap_tail_window(text: &str) -> &str {
    let slice = tail_chars(text, MAX_ANALYZED_CHARS);
    if slice.len() == text.len() {
        return text;
    }
    if let Some(nl) = slice.find('\n')
        && slice.len().saturating_sub(nl) > 20
    {
        return &slice[nl.saturating_add(1)..];
    }
    slice
}

fn strip_markdown_links(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '['
            && let Some(close_bracket) = chars[i.saturating_add(1)..]
                .iter()
                .position(|c| *c == ']')
                .map(|p| i.saturating_add(1).saturating_add(p))
            && chars.get(close_bracket.saturating_add(1)) == Some(&'(')
            && let Some(close_paren) = chars[close_bracket.saturating_add(2)..]
                .iter()
                .position(|c| *c == ')')
                .map(|p| close_bracket.saturating_add(2).saturating_add(p))
        {
            for ch in &chars[i.saturating_add(1)..close_bracket] {
                out.push(*ch);
            }
            i = close_paren.saturating_add(1);
            continue;
        }
        out.push(chars[i]);
        i = i.saturating_add(1);
    }
    out
}

fn clean_inline_markdown(raw: &str) -> String {
    let without_links = strip_markdown_links(raw);
    let mut filtered = String::with_capacity(without_links.len());
    let chars: Vec<char> = without_links.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if matches!(ch, '*' | '`' | '~') {
            i = i.saturating_add(1);
            continue;
        }
        if ch == '_' {
            let prev = i.checked_sub(1).and_then(|idx| chars.get(idx)).copied();
            let next = chars.get(i.saturating_add(1)).copied();
            if next == Some('_') {
                i = i.saturating_add(2);
                continue;
            }
            let prev_is_word = prev.is_some_and(|c| c.is_alphanumeric());
            let next_is_word = next.is_some_and(|c| c.is_alphanumeric());
            if !prev_is_word || !next_is_word {
                i = i.saturating_add(1);
                continue;
            }
        }
        filtered.push(ch);
        i = i.saturating_add(1);
    }

    filtered.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_label(text: &str, max_len: usize) -> String {
    let clean = text.trim();
    if clean.chars().count() <= max_len {
        return clean.to_string();
    }
    let keep = max_len.saturating_sub(1);
    let prefix: String = clean.chars().take(keep).collect();
    format!("{}…", prefix.trim_end())
}

fn capitalize_first(text: &str) -> String {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out = String::with_capacity(text.len());
    for upper in first.to_uppercase() {
        out.push(upper);
    }
    out.push_str(chars.as_str());
    out
}

fn is_horizontal_rule(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
    let mut count = 0usize;
    for ch in trimmed.chars() {
        if matches!(ch, '-' | '*' | '_') {
            count = count.saturating_add(1);
        } else if !ch.is_whitespace() {
            return false;
        }
    }
    count >= 3
}

fn is_markdown_heading(trimmed: &str) -> bool {
    let hashes = trimmed.chars().take_while(|c| *c == '#').count();
    if hashes == 0 || hashes > 6 {
        return false;
    }
    trimmed[hashes..].starts_with(char::is_whitespace)
}

fn is_bullet_line(trimmed: &str) -> bool {
    let mut chars = trimmed.chars();
    matches!(chars.next(), Some('-' | '*' | '+')) && chars.next().is_some_and(char::is_whitespace)
}

fn is_structural_boundary_line(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.is_empty()
        || is_horizontal_rule(trimmed)
        || is_markdown_heading(trimmed)
        || is_bullet_line(trimmed)
        || parse_option_line(trimmed, 0).is_some()
}

fn split_tail_sentences(text: &str) -> Vec<String> {
    let protected = text
        .replace("e.g.", "e\0g\0")
        .replace("E.g.", "E\0g\0")
        .replace("i.e.", "i\0e\0")
        .replace("I.e.", "I\0e\0")
        .replace("etc.", "etc\0")
        .replace("vs.", "vs\0");

    let mut out = Vec::new();
    let mut current = String::new();
    let chars: Vec<char> = protected.chars().collect();
    for (i, ch) in chars.iter().enumerate() {
        current.push(*ch);
        if matches!(ch, '.' | '!' | '?')
            && chars
                .get(i.saturating_add(1))
                .is_some_and(|next| next.is_whitespace())
        {
            let trimmed = current.replace('\0', ".").trim().to_string();
            if !trimmed.is_empty() {
                out.push(trimmed);
            }
            current.clear();
        }
    }
    let tail = current.replace('\0', ".").trim().to_string();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

struct TailInfo {
    lines_above_tail: Vec<String>,
    tail_prompt: String,
    tail_sentence: String,
}

fn extract_tail_info(prose: &str) -> Option<TailInfo> {
    let raw_lines: Vec<&str> = prose.split('\n').collect();
    let mut end = raw_lines.len();
    while end > 0 {
        let line = raw_lines[end.saturating_sub(1)];
        if !line.trim().is_empty() && !is_horizontal_rule(line) {
            break;
        }
        end = end.saturating_sub(1);
    }
    if end == 0 {
        return None;
    }

    let end_idx = end.saturating_sub(1);
    let mut start = end_idx;
    let end_is_boundary = is_structural_boundary_line(raw_lines[end_idx]);
    while start > 0 {
        let prev = raw_lines[start.saturating_sub(1)];
        if prev.trim().is_empty() || is_horizontal_rule(prev) {
            break;
        }
        if !end_is_boundary && is_structural_boundary_line(prev) {
            break;
        }
        start = start.saturating_sub(1);
    }

    let joined = raw_lines[start..end].join(" ");
    let tail_prompt = clean_inline_markdown(&joined);
    if tail_prompt.is_empty() {
        return None;
    }

    let sentences = split_tail_sentences(&tail_prompt);
    let tail_sentence = sentences
        .last()
        .cloned()
        .unwrap_or_else(|| tail_prompt.clone());

    Some(TailInfo {
        lines_above_tail: raw_lines[..start]
            .iter()
            .map(|s| (*s).to_string())
            .collect(),
        tail_prompt,
        tail_sentence,
    })
}

fn is_explicit_choice_prompt(text: &str) -> bool {
    let lower = text.to_lowercase();
    let en_match = has_any_phrase(
        &lower,
        &[
            "which one",
            "which option",
            "which approach",
            "which way",
            "which direction",
            "which path",
            "which choice",
            "which method",
            "which strategy",
            "which plan",
            "which design",
            "which version",
            "which variant",
            "pick one",
            "pick an option",
            "pick a option",
            "pick an approach",
            "pick a way",
            "choose one",
            "choose between",
            "choose from",
            "choose an option",
            "choose an approach",
            "choose a way",
            "which do you prefer",
            "which would you prefer",
            "let me know which",
        ],
    );
    if en_match {
        return true;
    }

    let vi_direct = has_any_phrase(
        &lower,
        &[
            "hướng nào",
            "cách nào",
            "phương án nào",
            "lựa chọn nào",
            "option nào",
            "huong nao",
            "cach nao",
            "phuong an nao",
            "chọn cái nào",
            "chọn số nào",
            "chọn mục nào",
            "chon cai nao",
            "chon so nao",
            "chon muc nao",
        ],
    );
    if vi_direct {
        return true;
    }

    let vi_verbs = [
        "chọn",
        "đi theo",
        "muốn",
        "thích",
        "ưu tiên",
        "dùng",
        "chon",
        "di theo",
        "muon",
    ];
    let vi_nouns = [
        "hướng",
        "cách",
        "phương án",
        "lựa chọn",
        "option",
        "mục",
        "số",
        "cái",
        "huong",
        "cach",
        "phuong an",
        "lua chon",
    ];
    let vi_q = ["nào", "nao", "mấy", "may"];

    vi_verbs.iter().any(|v| has_word_phrase(&lower, v))
        && vi_nouns.iter().any(|n| has_word_phrase(&lower, n))
        && vi_q.iter().any(|q| has_word_phrase(&lower, q))
}

fn is_open_ended_question(sentence: &str, lang: ReplyLanguage) -> bool {
    let lower = sentence.to_lowercase();
    let en_open = has_any_phrase(
        &lower,
        &[
            "what", "which", "where", "when", "why", "how", "who", "whom", "whose",
        ],
    );
    if lang == ReplyLanguage::Vi {
        let vi_open = has_any_phrase(
            &lower,
            &[
                "gì",
                "gi",
                "nào",
                "nao",
                "sao",
                "như thế nào",
                "nhu the nao",
                "ra sao",
                "tại sao",
                "tai sao",
                "vì sao",
                "vi sao",
                "bao nhiêu",
                "bao nhieu",
                "ở đâu",
                "o dau",
                "khi nào",
                "khi nao",
                "mấy",
                "ai",
            ],
        );
        return vi_open || en_open;
    }
    en_open
}

fn is_change_seeking_question(text: &str) -> bool {
    let lower = text.to_lowercase();
    has_any_phrase(
        &lower,
        &[
            "anything else",
            "like to change",
            "like to add",
            "like to edit",
            "like to adjust",
            "like to fix",
            "like to update",
            "any changes",
            "any edits",
            "any modifications",
            "any adjustments",
            "any feedback",
            "any questions",
            "other thoughts",
            "what else",
            "anything missing",
            "change anything",
            "edit anything",
            "adjust anything",
            "fix anything",
            "update anything",
            "add anything",
            "modify anything",
            "có điểm nào",
            "có phần nào",
            "có gì",
            "có chỗ nào",
            "có tình huống nào",
            "muốn thêm gì",
            "muốn sửa gì",
            "muốn chỉnh gì",
            "muốn bổ sung gì",
            "cần sửa gì",
            "cần chỉnh gì",
            "cần thêm gì",
            "cần đổi gì",
            "ý kiến gì",
            "chỉnh sửa thêm",
            "điều chỉnh thêm",
            "sửa đổi thêm",
            "sửa thêm",
            "bổ sung thêm",
            "góp ý thêm",
            "có cần điều chỉnh",
            "có cần chỉnh sửa",
            "có cần sửa thêm",
            "có cần sửa",
            "có cần đổi",
            "có cần chỉnh",
            "muốn chỉnh sửa",
            "tweak anything",
            "something to change",
            "change something",
        ],
    )
}

fn has_binary_tail(sentence: &str) -> bool {
    let trimmed = sentence.trim();
    let Some(without_q) = trimmed.strip_suffix('?') else {
        return false;
    };
    let lower = without_q.trim_end().to_lowercase();
    [
        "or not",
        "hay không",
        "hay khong",
        "phải không",
        "phai khong",
        "đúng không",
        "dung khong",
        "hay chưa",
        "hay chua",
    ]
    .iter()
    .any(|tail| lower.ends_with(tail))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OptionFamily {
    Numbered,
    Lettered,
    Labeled,
}

struct ParsedOptionItem {
    family: OptionFamily,
    ordinal: usize,
    marker: String,
    title: String,
    line_index: usize,
}

fn extract_lead_title(raw_body: &str) -> String {
    let cleaned = clean_inline_markdown(raw_body);
    if cleaned.is_empty() {
        return String::new();
    }
    let mut dash_split = cleaned.as_str();
    for sep in [" — ", " – ", " - "] {
        if let Some(pos) = dash_split.find(sep) {
            dash_split = dash_split[..pos].trim();
            break;
        }
    }
    let lead = if let Some(colon_idx) = dash_split.find(": ")
        && colon_idx > 0
        && dash_split[..colon_idx].chars().count() <= 48
        && dash_split.len().saturating_sub(colon_idx) > 12
    {
        dash_split[..colon_idx].trim()
    } else {
        dash_split
    };
    lead.trim_end_matches(['.', ':', ';']).trim().to_string()
}

fn strip_leading_heading_or_bullet(line: &str) -> &str {
    let mut s = line.trim();
    let hashes = s.chars().take_while(|c| *c == '#').count();
    if hashes > 0 && hashes <= 6 && s[hashes..].starts_with(char::is_whitespace) {
        s = s[hashes..].trim_start();
    }
    if is_bullet_line(s) {
        s = s[1..].trim_start();
    }
    if let Some(rest) = s.strip_prefix("**") {
        s = rest;
    }
    s
}

fn parse_labeled_option(line: &str, line_index: usize) -> Option<ParsedOptionItem> {
    let s = strip_leading_heading_or_bullet(line);
    const LABELS: &[&str] = &[
        "phương án",
        "phuong an",
        "approach",
        "option",
        "method",
        "choice",
        "hướng",
        "huong",
        "cách",
        "cach",
        "way",
    ];
    let (prefix_end, _) = LABELS
        .iter()
        .find_map(|lbl| match_prefix_case_insensitive(s, lbl).map(|end| (end, *lbl)))?;
    let after_prefix = &s[prefix_end..];
    let ws_len = after_prefix
        .chars()
        .take_while(|c| c.is_whitespace())
        .map(char::len_utf8)
        .sum::<usize>();
    if ws_len == 0 {
        return None;
    }
    let rest = &after_prefix[ws_len..];
    let token_char = rest.chars().next()?;
    let ordinal = match token_char {
        '1'..='5' => (token_char as usize).saturating_sub('0' as usize),
        'A'..='E' => (token_char as usize)
            .saturating_sub('A' as usize)
            .saturating_add(1),
        'a'..='e' => (token_char as usize)
            .saturating_sub('a' as usize)
            .saturating_add(1),
        _ => return None,
    };
    let marker_end = prefix_end
        .saturating_add(ws_len)
        .saturating_add(token_char.len_utf8());
    let marker = clean_inline_markdown(&s[..marker_end]);
    let mut body = rest[token_char.len_utf8()..].trim_start();
    if let Some(stripped) = body.strip_prefix("**") {
        body = stripped;
    }
    body = body
        .trim_start_matches([':', '.', ')', '—', '–', '-'])
        .trim_start();
    let title = extract_lead_title(body);
    Some(ParsedOptionItem {
        family: OptionFamily::Labeled,
        ordinal,
        marker,
        title,
        line_index,
    })
}

fn parse_option_line(line: &str, line_index: usize) -> Option<ParsedOptionItem> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(labeled) = parse_labeled_option(trimmed, line_index) {
        return Some(labeled);
    }

    let s = strip_leading_heading_or_bullet(trimmed);
    // Numbered: "1. ...", "1) ..."
    let digit_len = s.chars().take_while(|c| c.is_ascii_digit()).count();
    if digit_len > 0 {
        let rest = &s[digit_len..];
        if let Some(after_delim) = rest.strip_prefix('.').or_else(|| rest.strip_prefix(')'))
            && after_delim.starts_with(char::is_whitespace)
            && let Ok(num) = s[..digit_len].parse::<usize>()
            && (1..=MAX_LIST_OPTIONS.saturating_add(2)).contains(&num)
        {
            let title = extract_lead_title(after_delim);
            if !title.is_empty() {
                return Some(ParsedOptionItem {
                    family: OptionFamily::Numbered,
                    ordinal: num,
                    marker: format!("{num}."),
                    title,
                    line_index,
                });
            }
        }
    }

    // Lettered: "A. ...", "A) ..."
    let mut chars = s.chars();
    if let Some(letter @ 'A'..='F') = chars.next() {
        let rest = chars.as_str();
        if let Some(after_delim) = rest.strip_prefix('.').or_else(|| rest.strip_prefix(')'))
            && after_delim.starts_with(char::is_whitespace)
        {
            let ordinal = (letter as usize)
                .saturating_sub('A' as usize)
                .saturating_add(1);
            let title = extract_lead_title(after_delim);
            if !title.is_empty() {
                return Some(ParsedOptionItem {
                    family: OptionFamily::Lettered,
                    ordinal,
                    marker: format!("{letter}."),
                    title,
                    line_index,
                });
            }
        }
    }

    None
}

fn extract_listed_options(
    lines_above_tail: &[String],
    tail_prompt: &str,
    lang: ReplyLanguage,
) -> Option<ReplySuggestionResult> {
    if !is_explicit_choice_prompt(tail_prompt) {
        return None;
    }

    let mut groups: Vec<Vec<ParsedOptionItem>> = Vec::new();
    let mut current: Vec<ParsedOptionItem> = Vec::new();

    for (i, line) in lines_above_tail.iter().enumerate() {
        let Some(parsed) = parse_option_line(line, i) else {
            continue;
        };
        if let Some(prev) = current.last() {
            let same_family = parsed.family == prev.family;
            let next_ordinal = parsed.ordinal == prev.ordinal.saturating_add(1);
            let gap = parsed.line_index.saturating_sub(prev.line_index);
            if same_family && next_ordinal && gap <= 12 {
                current.push(parsed);
                continue;
            }
            groups.push(current);
            current = vec![parsed];
        } else {
            current.push(parsed);
        }
    }
    if !current.is_empty() {
        groups.push(current);
    }

    let last_group = groups.last()?;
    if last_group.first()?.ordinal != 1
        || last_group.len() < MIN_LIST_OPTIONS
        || last_group.len() > MAX_LIST_OPTIONS
    {
        return None;
    }

    let suggestions = last_group
        .iter()
        .enumerate()
        .map(|(idx, item)| {
            let display_full = if item.title.is_empty() {
                item.marker.clone()
            } else if item.family == OptionFamily::Labeled {
                format!("{}: {}", item.marker, item.title)
            } else {
                format!("{} {}", item.marker, item.title)
            };
            let sent_text = match lang {
                ReplyLanguage::Vi => format!("Chọn {display_full}"),
                ReplyLanguage::En => format!("Go with {display_full}"),
            };
            ReplySuggestion {
                id: format!("opt-{}", idx.saturating_add(1)),
                label: truncate_label(&display_full, MAX_LABEL_LEN),
                text: sent_text,
                kind: ReplySuggestionKind::Option,
            }
        })
        .collect();

    Some(ReplySuggestionResult {
        language: lang,
        category: ReplySuggestionCategory::ListedOptions,
        suggestions,
    })
}

/// Matches `prefix_lower` (already lowercase) case-insensitively at the start of `input`,
/// returning the exact UTF-8 byte offset in `input` immediately after the matched prefix.
fn match_prefix_case_insensitive(input: &str, prefix_lower: &str) -> Option<usize> {
    let mut input_iter = input.char_indices();
    let mut prefix_iter = prefix_lower.chars().peekable();
    let mut consumed_end = 0usize;

    while prefix_iter.peek().is_some() {
        let (byte_idx, ch) = input_iter.next()?;
        for lc in ch.to_lowercase() {
            if prefix_iter.next() != Some(lc) {
                return None;
            }
        }
        consumed_end = byte_idx.saturating_add(ch.len_utf8());
    }

    Some(consumed_end)
}

fn strip_leading_phrase<'a>(input: &'a str, prefixes: &[&str]) -> &'a str {
    for prefix in prefixes {
        if let Some(end) = match_prefix_case_insensitive(input, prefix) {
            let after = &input[end..];
            if after.is_empty() || after.starts_with(char::is_whitespace) {
                return after.trim_start();
            }
        }
    }
    input
}

fn strip_inline_choice_frame(clause: &str, lang: ReplyLanguage) -> String {
    let mut s = clause.trim();
    if lang == ReplyLanguage::Vi {
        s = strip_leading_phrase(s, &["nếu vậy", "vậy", "thế"]);
        s = strip_leading_phrase(
            s,
            &[
                "bạn có muốn dùng",
                "bạn muốn dùng",
                "bạn có muốn mình",
                "bạn có muốn",
                "bạn muốn mình",
                "bạn muốn",
                "bạn thích",
                "bạn chọn",
                "bạn ưu tiên",
                "anh muốn",
                "chị muốn",
                "mình nên",
                "mình cần",
                "chúng ta nên",
                "chúng ta dùng",
                "có muốn mình",
                "có muốn",
            ],
        );
    } else {
        s = strip_leading_phrase(s, &["so", "then"]);
        s = strip_leading_phrase(
            s,
            &[
                "would you like me to",
                "would you prefer me to",
                "would you like to",
                "would you prefer to",
                "would you like",
                "would you prefer",
                "do you want me to",
                "do you prefer me to",
                "do you want to",
                "do you prefer to",
                "do you want",
                "do you prefer",
                "should we go with",
                "should i go with",
                "should we use",
                "should i use",
                "should we do",
                "should i do",
                "should we keep",
                "should i keep",
                "should we make",
                "should i make",
                "should we send",
                "should i send",
                "should we run",
                "should i run",
                "should we pick",
                "should i pick",
                "should we",
                "should i",
                "shall we go with",
                "shall i go with",
                "shall we use",
                "shall i use",
                "shall we",
                "shall i",
                "can we use",
                "can i use",
                "can we",
                "can i",
                "want me to",
            ],
        );
    }
    s.trim().to_string()
}

fn split_on_separators<'a>(text: &'a str, seps: &[&str]) -> Vec<&'a str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut prev_ws = false;
    let mut byte_pos = 0usize;

    while byte_pos < text.len() {
        let mut matched_end: Option<usize> = None;
        if prev_ws {
            let rest = &text[byte_pos..];
            for sep in seps {
                if let Some(rel_end) = match_prefix_case_insensitive(rest, sep)
                    && rest[rel_end..].starts_with(char::is_whitespace)
                {
                    matched_end = Some(byte_pos.saturating_add(rel_end));
                    break;
                }
            }
        }
        if let Some(end) = matched_end {
            parts.push(text[start..byte_pos].trim());
            start = end;
            byte_pos = end;
            prev_ws = false;
            continue;
        }
        let Some(ch) = text[byte_pos..].chars().next() else {
            break;
        };
        prev_ws = ch.is_whitespace();
        byte_pos = byte_pos.saturating_add(ch.len_utf8());
    }

    parts.push(text[start..].trim());
    parts
}

fn expand_inline_comma_options<'a>(parts: Vec<&'a str>) -> Vec<&'a str> {
    if parts.len() != 2 {
        return parts;
    }
    let first = parts[0].trim_end_matches([',', ' ']);
    let second = parts[1].trim();
    if let Some((head, tail)) = first.rsplit_once(',') {
        let head = head.trim();
        let tail = tail.trim();
        if !head.is_empty() && !tail.is_empty() && !second.is_empty() && !head.contains(',') {
            return vec![head, tail, second];
        }
    }
    parts
}

fn extract_inline_choice(
    tail_sentence: &str,
    lang: ReplyLanguage,
) -> Option<ReplySuggestionResult> {
    let mut body = tail_sentence.strip_suffix('?')?.trim();
    if has_binary_tail(tail_sentence)
        || is_open_ended_question(tail_sentence, lang)
        || is_change_seeking_question(tail_sentence)
    {
        return None;
    }

    let seps: &[&str] = match lang {
        ReplyLanguage::Vi => &["hay là", "hay", "hoặc"],
        ReplyLanguage::En => &["or"],
    };

    // Only discard leading context before a comma when it is NOT a 3-option list ("A, B or C").
    let full_framed = strip_inline_choice_frame(body, lang);
    let raw_full = expand_inline_comma_options(split_on_separators(&full_framed, seps));
    let trimmed_framed: String;
    let raw_parts = if raw_full.len() == 3 {
        raw_full
    } else {
        if let Some(comma) = body.rfind(',') {
            let after_comma = body[comma.saturating_add(1)..].trim();
            if split_on_separators(after_comma, seps).len() >= 2 {
                body = after_comma;
            }
        }
        trimmed_framed = strip_inline_choice_frame(body, lang);
        expand_inline_comma_options(split_on_separators(&trimmed_framed, seps))
    };
    if raw_parts.len() < 2 || raw_parts.len() > 3 {
        return None;
    }

    let mut cleaned_parts = Vec::with_capacity(raw_parts.len());
    let mut seen = HashSet::new();
    for raw in raw_parts {
        let trimmed = raw.trim_matches(|c: char| {
            matches!(c, '"' | '\'' | '“' | '”' | '‘' | '’' | ',' | ';' | ':') || c.is_whitespace()
        });
        if trimmed.is_empty()
            || trimmed.chars().count() > 45
            || trimmed.contains(['.', '!', '?', ';', ':'])
        {
            return None;
        }
        let words = trimmed.split_whitespace().count();
        if words == 0 || words > 8 {
            return None;
        }
        let cap = capitalize_first(trimmed);
        if !seen.insert(cap.to_lowercase()) {
            return None;
        }
        cleaned_parts.push(cap);
    }

    let suggestions = cleaned_parts
        .into_iter()
        .enumerate()
        .map(|(idx, alt)| ReplySuggestion {
            id: format!("alt-{}", idx.saturating_add(1)),
            label: truncate_label(&alt, MAX_LABEL_LEN),
            text: alt,
            kind: ReplySuggestionKind::Alternative,
        })
        .collect();

    Some(ReplySuggestionResult {
        language: lang,
        category: ReplySuggestionCategory::InlineChoice,
        suggestions,
    })
}

fn extract_proceed_prompt(
    tail_prompt: &str,
    tail_sentence: &str,
    lang: ReplyLanguage,
) -> Option<ReplySuggestionResult> {
    if is_change_seeking_question(tail_prompt) || is_change_seeking_question(tail_sentence) {
        return None;
    }
    if tail_sentence.ends_with('?') && is_open_ended_question(tail_sentence, lang) {
        return None;
    }

    let matched = match lang {
        ReplyLanguage::Vi => {
            let l1 = tail_sentence.to_lowercase();
            let l2 = tail_prompt.to_lowercase();
            let is_vi_proceed = |l: &str| {
                let has_action = has_any_phrase(
                    l,
                    &[
                        "tiếp tục",
                        "triển khai",
                        "thực hiện",
                        "bắt đầu làm",
                        "làm tiếp",
                        "làm luôn",
                        "tiep tuc",
                        "trien khai",
                        "duyệt",
                    ],
                );
                let trimmed = l.trim_end_matches(['?', '.', '!']).trim_end();
                let has_trailing_approval = l.trim_end().ends_with('?')
                    || ["nhé", "nha", "chứ", "nhe", "không", "khong"]
                        .iter()
                        .any(|ending| trimmed.ends_with(ending));
                let has_soft = has_any_phrase(l, &["thấy ổn", "đồng ý", "duyệt"])
                    && has_any_phrase(
                        l,
                        &[
                            "báo mình",
                            "nhắn mình",
                            "triển khai",
                            "tiếp tục",
                            "làm tiếp",
                            "nhé",
                        ],
                    )
                    && (l.trim_end().ends_with('?')
                        || has_any_phrase(l, &["nhé", "nha", "nhe", "báo mình", "nhắn mình"]));
                (has_action && has_trailing_approval) || has_soft
            };
            is_vi_proceed(&l1) || is_vi_proceed(&l2)
        }
        ReplyLanguage::En => {
            let l1 = tail_sentence.to_lowercase();
            let l2 = tail_prompt.to_lowercase();
            let is_en_proceed = |l: &str| {
                let base_match = has_any_phrase(
                    l,
                    &[
                        "ready to proceed",
                        "ready to continue",
                        "ready to start",
                        "ready to implement",
                        "ready to go ahead",
                        "shall i proceed",
                        "shall we proceed",
                        "shall i continue",
                        "shall we continue",
                        "shall i go ahead",
                        "shall we go ahead",
                        "should i proceed",
                        "should we proceed",
                        "should i continue",
                        "should we continue",
                        "should i go ahead",
                        "should we go ahead",
                        "like me to proceed",
                        "like me to continue",
                        "like me to go ahead",
                        "like me to implement",
                        "like me to start",
                        "like me to apply",
                        "like me to build",
                        "want me to proceed",
                        "want me to continue",
                        "want me to go ahead",
                        "want me to implement",
                        "want me to start",
                        "want me to apply",
                        "approve this plan",
                        "approve the plan",
                        "approve this design",
                        "approve the design",
                        "approve this spec",
                        "approve the spec",
                    ],
                );
                let look_good_prompt = has_word_phrase(l, "look good")
                    && (l.trim_end().ends_with('?')
                        || has_any_phrase(l, &["let me know if", "if this", "if it", "if that"]));
                base_match || look_good_prompt
            };
            is_en_proceed(&l1) || is_en_proceed(&l2)
        }
    };

    if !matched {
        return None;
    }

    let suggestions = match lang {
        ReplyLanguage::Vi => vec![
            ReplySuggestion {
                id: "proceed-yes".to_string(),
                label: "Có, tiếp tục".to_string(),
                text: "Có, tiếp tục".to_string(),
                kind: ReplySuggestionKind::Proceed,
            },
            ReplySuggestion {
                id: "proceed-no".to_string(),
                label: "Không".to_string(),
                text: "Không".to_string(),
                kind: ReplySuggestionKind::Confirm,
            },
        ],
        ReplyLanguage::En => vec![
            ReplySuggestion {
                id: "proceed-yes".to_string(),
                label: "Yes, proceed".to_string(),
                text: "Yes, proceed".to_string(),
                kind: ReplySuggestionKind::Proceed,
            },
            ReplySuggestion {
                id: "proceed-no".to_string(),
                label: "No".to_string(),
                text: "No".to_string(),
                kind: ReplySuggestionKind::Confirm,
            },
        ],
    };

    Some(ReplySuggestionResult {
        language: lang,
        category: ReplySuggestionCategory::Proceed,
        suggestions,
    })
}

fn extract_yes_no_confirmation(
    tail_sentence: &str,
    lang: ReplyLanguage,
) -> Option<ReplySuggestionResult> {
    if !tail_sentence.ends_with('?') {
        return None;
    }
    if is_open_ended_question(tail_sentence, lang)
        || is_change_seeking_question(tail_sentence)
        || is_explicit_choice_prompt(tail_sentence)
    {
        return None;
    }

    let lower = tail_sentence.to_lowercase();
    let matched = match lang {
        ReplyLanguage::Vi => {
            let trimmed = lower.trim_end_matches('?').trim_end();
            [
                "được không",
                "đúng không",
                "phải không",
                "không",
                "nhé",
                "nha",
                "chưa",
                "khong",
                "nhe",
            ]
            .iter()
            .any(|ending| trimmed.ends_with(ending))
        }
        ReplyLanguage::En => {
            let core = strip_leading_phrase(&lower, &["so,", "so", "also,", "also", "and", "then"]);
            [
                "should i",
                "should we",
                "would you like me to",
                "would you like to",
                "do you want me to",
                "do you want to",
                "want me to",
                "want to",
                "can i",
                "can we",
                "may i",
                "shall i",
                "shall we",
                "is it ok to",
                "is it okay to",
                "is it ok if",
                "is it okay if",
                "are you ok with",
                "are you okay with",
                "did you mean",
                "do you mind if",
            ]
            .iter()
            .any(|prefix| core.starts_with(prefix))
        }
    };

    if !matched {
        return None;
    }

    let suggestions = match lang {
        ReplyLanguage::Vi => vec![
            ReplySuggestion {
                id: "confirm-yes".to_string(),
                label: "Có".to_string(),
                text: "Có".to_string(),
                kind: ReplySuggestionKind::Confirm,
            },
            ReplySuggestion {
                id: "confirm-no".to_string(),
                label: "Không".to_string(),
                text: "Không".to_string(),
                kind: ReplySuggestionKind::Confirm,
            },
        ],
        ReplyLanguage::En => vec![
            ReplySuggestion {
                id: "confirm-yes".to_string(),
                label: "Yes".to_string(),
                text: "Yes".to_string(),
                kind: ReplySuggestionKind::Confirm,
            },
            ReplySuggestion {
                id: "confirm-no".to_string(),
                label: "No".to_string(),
                text: "No".to_string(),
                kind: ReplySuggestionKind::Confirm,
            },
        ],
    };

    Some(ReplySuggestionResult {
        language: lang,
        category: ReplySuggestionCategory::YesNo,
        suggestions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assistant_msg(id: &str, step_index: i64, content: &str) -> ChatMessage {
        ChatMessage {
            id: id.to_string(),
            session_id: "sess-1".to_string(),
            step_index,
            role: "assistant".to_string(),
            content: content.to_string(),
            ..ChatMessage::default()
        }
    }

    #[test]
    fn listed_options_en_numbered_and_lettered() {
        let content = "\
We can build this two ways:

1. Shared Rust analyzer — single source of truth in core
2. Separate TS port — faster short-term

Which approach would you like to go with?";
        let res = extract_reply_suggestions(content).expect("expected listed_options");
        assert_eq!(res.language, ReplyLanguage::En);
        assert_eq!(res.category, ReplySuggestionCategory::ListedOptions);
        assert_eq!(res.suggestions.len(), 2);
        assert_eq!(res.suggestions[0].kind, ReplySuggestionKind::Option);
        assert_eq!(res.suggestions[0].label, "1. Shared Rust analyzer");
        assert_eq!(res.suggestions[0].text, "Go with 1. Shared Rust analyzer");
        assert_eq!(res.suggestions[1].text, "Go with 2. Separate TS port");

        let lettered = "\
A) Minimal patch
B) Full refactor

Pick one.";
        let res2 = extract_reply_suggestions(lettered).expect("expected lettered options");
        assert_eq!(res2.category, ReplySuggestionCategory::ListedOptions);
        assert_eq!(res2.suggestions.len(), 2);
        assert_eq!(res2.suggestions[0].label, "A. Minimal patch");
    }

    #[test]
    fn listed_options_vi_labeled_and_truncates_long_label() {
        let content = "\
Có 2 hướng xử lý:

### Phương án 1: Dùng bộ phân tích Rust thuần cực kỳ nhanh và ổn định không tốn quota
### Phương án 2: Port sang TypeScript

Bạn chọn phương án nào?";
        let res = extract_reply_suggestions(content).expect("expected vi listed_options");
        assert_eq!(res.language, ReplyLanguage::Vi);
        assert_eq!(res.category, ReplySuggestionCategory::ListedOptions);
        assert_eq!(res.suggestions.len(), 2);
        assert!(res.suggestions[0].label.ends_with('…'));
        assert!(res.suggestions[0].label.chars().count() <= 40);
        assert!(
            res.suggestions[0]
                .text
                .starts_with("Chọn Phương án 1: Dùng bộ phân tích Rust thuần")
        );
        assert_eq!(
            res.suggestions[1].text,
            "Chọn Phương án 2: Port sang TypeScript"
        );
    }

    #[test]
    fn listed_options_rejects_single_or_too_many() {
        let single = "1. Only one\n\nWhich option do you prefer?";
        assert_eq!(extract_reply_suggestions(single), None);

        let six = "\
1. One
2. Two
3. Three
4. Four
5. Five
6. Six

Which option do you prefer?";
        assert_eq!(extract_reply_suggestions(six), None);
    }

    #[test]
    fn inline_choice_en_and_vi() {
        let en = extract_reply_suggestions("Send immediately or fill the input box?")
            .expect("expected inline_choice en");
        assert_eq!(en.language, ReplyLanguage::En);
        assert_eq!(en.category, ReplySuggestionCategory::InlineChoice);
        assert_eq!(en.suggestions.len(), 2);
        assert_eq!(en.suggestions[0].label, "Send immediately");
        assert_eq!(en.suggestions[1].label, "Fill the input box");

        let vi = extract_reply_suggestions("Bạn muốn gửi thẳng hay điền vào ô chat?")
            .expect("expected inline_choice vi");
        assert_eq!(vi.language, ReplyLanguage::Vi);
        assert_eq!(vi.category, ReplySuggestionCategory::InlineChoice);
        assert_eq!(vi.suggestions.len(), 2);
        assert_eq!(vi.suggestions[0].label, "Gửi thẳng");
        assert_eq!(vi.suggestions[1].label, "Điền vào ô chat");
    }

    #[test]
    fn inline_choice_rejects_binary_tail_and_falls_back_to_yes_no() {
        let en =
            extract_reply_suggestions("Should I commit or not?").expect("expected yes_no fallback");
        assert_eq!(en.category, ReplySuggestionCategory::YesNo);
        assert_eq!(en.suggestions[0].label, "Yes");
        assert_eq!(en.suggestions[1].label, "No");
    }

    #[test]
    fn proceed_prompts_en_and_vi() {
        let en_q = extract_reply_suggestions("Ready to proceed?").expect("expected proceed en");
        assert_eq!(en_q.language, ReplyLanguage::En);
        assert_eq!(en_q.category, ReplySuggestionCategory::Proceed);
        assert_eq!(en_q.suggestions[0].label, "Yes, proceed");
        assert_eq!(en_q.suggestions[1].label, "No");

        let en_soft = extract_reply_suggestions("Let me know if you'd like me to proceed.")
            .expect("expected soft proceed en");
        assert_eq!(en_soft.category, ReplySuggestionCategory::Proceed);

        let vi_soft = extract_reply_suggestions("Bạn thấy ổn thì báo mình triển khai nhé.")
            .expect("expected soft proceed vi");
        assert_eq!(vi_soft.language, ReplyLanguage::Vi);
        assert_eq!(vi_soft.category, ReplySuggestionCategory::Proceed);
        assert_eq!(vi_soft.suggestions[0].label, "Có, tiếp tục");
        assert_eq!(vi_soft.suggestions[1].label, "Không");
    }

    #[test]
    fn yes_no_confirmations_en_and_vi() {
        let en = extract_reply_suggestions("Should I run the tests?").expect("expected yes_no en");
        assert_eq!(en.language, ReplyLanguage::En);
        assert_eq!(en.category, ReplySuggestionCategory::YesNo);
        assert_eq!(en.suggestions[0].label, "Yes");
        assert_eq!(en.suggestions[1].label, "No");

        let vi = extract_reply_suggestions("Bạn có muốn mình commit luôn không?")
            .expect("expected yes_no vi");
        assert_eq!(vi.language, ReplyLanguage::Vi);
        assert_eq!(vi.category, ReplySuggestionCategory::YesNo);
        assert_eq!(vi.suggestions[0].label, "Có");
        assert_eq!(vi.suggestions[1].label, "Không");
    }

    #[test]
    fn anti_false_positives_and_review_focus() {
        // Open-ended questions
        assert_eq!(
            extract_reply_suggestions("What should this feature do?"),
            None
        );
        assert_eq!(
            extract_reply_suggestions("Bạn muốn tính năng này trông như thế nào?"),
            None
        );

        // Completed-work numbered list + yes/no -> YesNo, never ListedOptions
        let done_plus_yn = "1. Fixed bug\n2. Added test\n\nShould I commit?";
        let res = extract_reply_suggestions(done_plus_yn).expect("expected yes_no");
        assert_eq!(res.category, ReplySuggestionCategory::YesNo);

        // Completed-work numbered list + plain closing sentence -> None
        let done_plain = "1. Fixed bug\n2. Added test\n\nDone.";
        assert_eq!(extract_reply_suggestions(done_plain), None);

        // Fenced code blocks ignored
        let code_only = "```rust\n// 1. foo\n// 2. bar\n// Should I commit?\n```";
        assert_eq!(extract_reply_suggestions(code_only), None);

        // Change-seeking questions never emit bare Yes/Có
        assert_eq!(
            extract_reply_suggestions("Is there anything you'd like to change?"),
            None
        );
        assert_eq!(
            extract_reply_suggestions("Có điểm nào cần sửa thêm không?"),
            None
        );
    }

    #[test]
    fn get_reply_suggestions_for_messages_guards() {
        assert_eq!(get_reply_suggestions_for_messages(&[]), None);

        let user_last = [ChatMessage {
            id: "u1".to_string(),
            role: "user".to_string(),
            content: "Should I run?".to_string(),
            ..ChatMessage::default()
        }];
        assert_eq!(get_reply_suggestions_for_messages(&user_last), None);

        let empty_assistant = [assistant_msg("a1", 1, "   ")];
        assert_eq!(get_reply_suggestions_for_messages(&empty_assistant), None);

        let tool_only = [ChatMessage {
            id: "a2".to_string(),
            role: "assistant".to_string(),
            content: String::new(),
            tool_name: "read_file".to_string(),
            ..ChatMessage::default()
        }];
        assert_eq!(get_reply_suggestions_for_messages(&tool_only), None);

        let ask_q = [ChatMessage {
            id: "a3".to_string(),
            role: "assistant".to_string(),
            content: "Should I proceed?".to_string(),
            tool_name: "ask_question".to_string(),
            tool_args: r#"{"questions":[{"question":"Pick?","options":["A","B"]}]}"#.to_string(),
            ..ChatMessage::default()
        }];
        assert_eq!(get_reply_suggestions_for_messages(&ask_q), None);

        let valid = [assistant_msg("a4", 2, "Should I commit?")];
        let got = get_reply_suggestions_for_messages(&valid).expect("expected suggestion");
        assert_eq!(got.category, ReplySuggestionCategory::YesNo);
    }

    #[test]
    fn json_serialization_uses_expected_case() {
        let res = extract_reply_suggestions("Ready to proceed?").expect("expected proceed");
        let val = serde_json::to_value(&res).expect("serialize");
        assert_eq!(val["language"], "en");
        assert_eq!(val["category"], "proceed");
        assert_eq!(val["suggestions"][0]["kind"], "proceed");
        assert_eq!(val["suggestions"][0]["label"], "Yes, proceed");
    }

    #[test]
    fn review_fixes_utf8_safety_and_false_positives() {
        // Critical 1: Unicode case-expansion/contraction must never panic or corrupt slices
        let _ = extract_reply_suggestions("İİ or Ω?");
        let _ = extract_reply_suggestions("İİ hay ở?");
        let imm = extract_reply_suggestions("İmmediately or later?")
            .expect("expected inline_choice for İmmediately or later?");
        assert_eq!(imm.suggestions[0].label, "İmmediately");
        assert_eq!(imm.suggestions[1].label, "Later");

        // Critical 2: Kelvin sign 'K' in prefix must never panic or mis-slice
        let _ = extract_reply_suggestions("Should I picK A or B?");
        let _ = extract_reply_suggestions("Should I Keep A or B?");

        // Important 4: plain declarative statements must not emit Proceed chips
        assert_eq!(extract_reply_suggestions("The tests look good."), None);
        assert_eq!(extract_reply_suggestions("Both diffs look good."), None);
        assert_eq!(
            extract_reply_suggestions("Mình không tiếp tục triển khai phần này."),
            None
        );
        assert_eq!(extract_reply_suggestions("Báo cáo đã được duyệt."), None);

        // Important 5: 3-option comma lists emit all 3 alternatives cleanly
        let oxford = extract_reply_suggestions("Should I use Redis, Postgres, or SQLite?")
            .expect("expected 3-option inline choice");
        assert_eq!(oxford.category, ReplySuggestionCategory::InlineChoice);
        assert_eq!(
            oxford
                .suggestions
                .iter()
                .map(|s| s.label.as_str())
                .collect::<Vec<_>>(),
            vec!["Redis", "Postgres", "SQLite"]
        );

        let non_oxford = extract_reply_suggestions("Should I use Redis, Postgres or SQLite?")
            .expect("expected 3-option non-oxford inline choice");
        assert_eq!(
            non_oxford
                .suggestions
                .iter()
                .map(|s| s.label.as_str())
                .collect::<Vec<_>>(),
            vec!["Redis", "Postgres", "SQLite"]
        );

        let vi_three = extract_reply_suggestions("Bạn muốn dùng Redis, Postgres, hay SQLite?")
            .expect("expected 3-option vi inline choice");
        assert_eq!(
            vi_three
                .suggestions
                .iter()
                .map(|s| s.label.as_str())
                .collect::<Vec<_>>(),
            vec!["Redis", "Postgres", "SQLite"]
        );

        // Important 6: short VI change-seeking & mixed EN proceed/change prompts
        assert_eq!(extract_reply_suggestions("Có cần sửa không?"), None);
        assert_eq!(extract_reply_suggestions("Có cần đổi không?"), None);
        assert_eq!(
            extract_reply_suggestions("Ready to proceed, or would you like to tweak anything?"),
            None
        );
        assert_eq!(
            extract_reply_suggestions("Does this look good, or is there something to change?"),
            None
        );

        // Important 7: line-leading inline triple-backtick code span does not open a fence
        let inline_code =
            extract_reply_suggestions("```foo``` is a literal token.\n\nShould I commit?")
                .expect("expected yes_no after inline triple-backtick");
        assert_eq!(inline_code.category, ReplySuggestionCategory::YesNo);
    }
}
