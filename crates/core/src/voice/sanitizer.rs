use std::collections::HashSet;

use crate::acp::PendingPermissionInfo;
use crate::questions::{is_ask_tool, parse_ask_question_items_from_json, split_recommended_option};
use crate::voice::settings::{VoiceCompletionVerbosity, VoiceLang};

pub const DEFAULT_SPEECH_CHUNK_CHARS: usize = 180;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceConfirmationKind {
    Approved,
    Denied,
    SelectedOption,
    CustomAnswer,
    Submitted,
}

/// Returns a short localized test utterance for the voice preview button.
pub fn test_voice_sample(lang: VoiceLang) -> &'static str {
    match lang {
        VoiceLang::ViVn => "Xin chào, chế độ giọng nói đã sẵn sàng.",
        VoiceLang::EnUs => "Hello, voice mode is ready.",
    }
}

/// Cleans a project name for natural TTS output, omitting generic `"project"` labels.
pub fn format_project_name_for_speech(project_name: &str) -> String {
    let raw = project_name.trim();
    if raw.is_empty() || raw.eq_ignore_ascii_case("project") {
        return String::new();
    }
    let cleaned = raw
        .chars()
        .map(|ch| match ch {
            '-' | '_' | '/' | '\\' => ' ',
            other => other,
        })
        .collect::<String>();
    let collapsed = collapse_whitespace(&cleaned);
    if collapsed.is_empty() || collapsed.eq_ignore_ascii_case("project") {
        return String::new();
    }
    truncate_inline(&collapsed, 40)
}

/// Removes macOS `say` embedded speech commands (`[[...]]`) and leading flag prefixes (`-v`, etc.).
pub fn sanitize_for_macos_say(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if i.saturating_add(1) < chars.len() && chars[i] == '[' && chars[i.saturating_add(1)] == '['
        {
            i = i.saturating_add(2);
            while i < chars.len() {
                if i.saturating_add(1) < chars.len()
                    && chars[i] == ']'
                    && chars[i.saturating_add(1)] == ']'
                {
                    i = i.saturating_add(2);
                    break;
                }
                i = i.saturating_add(1);
            }
            out.push(' ');
            continue;
        }
        if i.saturating_add(1) < chars.len() && chars[i] == ']' && chars[i.saturating_add(1)] == ']'
        {
            i = i.saturating_add(2);
            out.push(' ');
            continue;
        }
        out.push(chars[i]);
        i = i.saturating_add(1);
    }

    let mut collapsed = collapse_whitespace(&out);
    while collapsed.starts_with('-') {
        let rest = collapsed.trim_start_matches('-').trim_start();
        if let Some(after_flag) = strip_leading_say_flag(rest) {
            collapsed = after_flag.trim_start().to_string();
        } else {
            collapsed = rest.to_string();
        }
    }
    collapsed
}

fn strip_leading_say_flag(rest: &str) -> Option<&str> {
    let mut parts = rest.split_whitespace();
    let flag = parts.next()?;
    if flag.len() == 1
        && flag
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphabetic())
    {
        let flag_end = rest
            .find(flag)
            .map_or(0, |idx| idx.saturating_add(flag.len()));
        let after_flag = rest[flag_end..].trim_start();
        if matches!(flag, "v" | "r" | "f" | "o" | "a")
            && let Some(space_idx) = after_flag.find(char::is_whitespace)
        {
            return Some(&after_flag[space_idx..]);
        }
        return Some(after_flag);
    }
    None
}

/// Strips markdown, fenced code, tables, HTML tags, URLs, and long file paths into speech-ready text.
pub fn sanitize_for_speech(
    markdown: &str,
    max_chars: Option<usize>,
    lang: VoiceLang,
    append_more_cue: bool,
) -> String {
    if markdown.trim().is_empty() {
        return String::new();
    }

    let (without_code, had_code_block) = strip_fenced_code_blocks(markdown);
    let mut cleaned_lines = Vec::new();
    for raw_line in without_code.lines() {
        let line = raw_line.trim();
        if line.is_empty() || is_markdown_table_row(line) || is_horizontal_rule(line) {
            continue;
        }
        let no_html = strip_html_tags(line);
        let no_links = convert_markdown_links(&no_html);
        let no_urls = strip_bare_urls(&no_links);
        let no_inline_code = simplify_inline_code_spans(&no_urls);

        let trimmed = no_inline_code.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (is_structured, body) = strip_line_prefix(trimmed);
        let no_emphasis = strip_emphasis_markers(body);
        let collapsed = normalize_punctuation_spacing(&collapse_whitespace(&no_emphasis));
        if collapsed.is_empty() {
            continue;
        }
        if is_structured {
            cleaned_lines.push(ensure_terminal_punctuation(&collapsed));
        } else {
            cleaned_lines.push(collapsed);
        }
    }

    let joined = normalize_punctuation_spacing(&collapse_whitespace(&cleaned_lines.join(" ")));
    if joined.is_empty() {
        return if had_code_block {
            code_only_fallback(lang).to_string()
        } else {
            String::new()
        };
    }

    if let Some(limit) = max_chars
        && limit > 0
    {
        let cue = if append_more_cue {
            more_details_cue(lang)
        } else {
            ""
        };
        return truncate_at_sentence_boundary(&joined, limit, cue);
    }
    joined
}

/// Splits speech text into chunks of at most `max_chunk_chars` Unicode characters.
pub fn split_speech_chunks(text: &str, max_chunk_chars: usize) -> Vec<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let limit = max_chunk_chars.max(1);
    let segments = split_sentence_segments(trimmed);
    pack_within_limit(&segments, limit, true)
}

/// Builds a localized completion announcement for the active session or subagent.
pub fn build_completion_announcement(
    project_name: &str,
    summary: &str,
    last_assistant_text: Option<&str>,
    lang: VoiceLang,
    verbosity: VoiceCompletionVerbosity,
) -> String {
    let project = format_project_name_for_speech(project_name);
    let prefix = match lang {
        VoiceLang::ViVn if !project.is_empty() => format!("Dự án {project} đã xong."),
        VoiceLang::ViVn => "Đã xong.".to_string(),
        VoiceLang::EnUs if !project.is_empty() => format!("Project {project} is done."),
        VoiceLang::EnUs => "Done.".to_string(),
    };

    let (max_chars, append_more_cue) = match verbosity {
        VoiceCompletionVerbosity::Short => return prefix,
        VoiceCompletionVerbosity::Brief => (160, false),
        VoiceCompletionVerbosity::Full => (450, true),
    };

    let reply = last_assistant_text
        .map(|text| sanitize_for_speech(text, Some(max_chars), lang, append_more_cue))
        .unwrap_or_default();
    let body = if !reply.is_empty() {
        reply
    } else {
        sanitize_for_speech(summary, Some(max_chars), lang, append_more_cue)
    };
    if body.is_empty() {
        prefix
    } else {
        format!("{prefix} {body}")
    }
}

/// Builds a concise localized announcement summarizing completed background sessions.
pub fn build_completion_count_announcement(
    count: usize,
    lang: VoiceLang,
    project_names: &[String],
) -> String {
    let mut unique = Vec::new();
    let mut seen = HashSet::new();
    for raw in project_names {
        let cleaned = format_project_name_for_speech(raw);
        let key = cleaned.to_lowercase();
        if !cleaned.is_empty() && seen.insert(key) {
            unique.push(cleaned);
        }
    }

    match lang {
        VoiceLang::ViVn => match unique.as_slice() {
            [one] if count == 1 => format!("Dự án {one} đã xong."),
            [one] => format!("Dự án {one} có {count} phiên đã xong."),
            [first, second] if count == 2 => format!("Dự án {first} và {second} đã xong."),
            [first, second] => {
                format!("Dự án {first} và {second} có {count} phiên đã xong.")
            }
            [first, second, ..] => {
                format!("Có {count} phiên đã xong ở {first}, {second} và các dự án khác.")
            }
            [] => format!("Có {count} phiên đã xong."),
        },
        VoiceLang::EnUs => match unique.as_slice() {
            [one] if count == 1 => format!("Project {one} has finished."),
            [one] => format!("Project {one} has {count} finished sessions."),
            [first, second] if count == 2 => {
                format!("Projects {first} and {second} have finished.")
            }
            [first, second] => {
                format!("Projects {first} and {second} have {count} finished sessions.")
            }
            [first, second, ..] => {
                format!("{count} sessions have finished in {first}, {second}, and other projects.")
            }
            [] if count == 1 => "1 session has finished.".to_string(),
            [] => format!("{count} sessions have finished."),
        },
    }
}

/// Builds a localized announcement for an `ask_question` step or tool approval request.
pub fn build_permission_announcement(
    perm: &PendingPermissionInfo,
    step_index: usize,
    project_name: &str,
    lang: VoiceLang,
) -> String {
    let project = format_project_name_for_speech(project_name);
    let is_question = is_ask_tool(&perm.tool_name) || !perm.questions.is_empty();

    if is_question {
        let questions = if !perm.questions.is_empty() {
            perm.questions.clone()
        } else {
            parse_ask_question_items_from_json(&perm.args_json)
        };
        if !questions.is_empty() {
            let idx = step_index.min(questions.len().saturating_sub(1));
            let current = &questions[idx];
            let q_clean = sanitize_for_speech(&current.question, None, lang, false);
            let q_text = if q_clean.is_empty() {
                current.question.trim().to_string()
            } else {
                q_clean
            };
            let prefix = match lang {
                VoiceLang::ViVn if !project.is_empty() => format!("Dự án {project} có câu hỏi:"),
                VoiceLang::ViVn => "Agent có câu hỏi:".to_string(),
                VoiceLang::EnUs if !project.is_empty() => {
                    format!("Project {project} has a question:")
                }
                VoiceLang::EnUs => "Agent has a question:".to_string(),
            };
            let mut parts = vec![format!("{prefix} {}", ensure_terminal_punctuation(&q_text))];

            for (opt_idx, opt) in current.options.iter().take(4).enumerate() {
                let (_, label) = split_recommended_option(opt);
                let clean_label = sanitize_for_speech(&label, None, lang, false);
                let display = if clean_label.is_empty() {
                    label.trim().to_string()
                } else {
                    clean_label
                };
                let opt_label = match lang {
                    VoiceLang::ViVn => format!("Phương án {}:", opt_idx.saturating_add(1)),
                    VoiceLang::EnUs => format!("Option {}:", opt_idx.saturating_add(1)),
                };
                parts.push(format!(
                    "{opt_label} {}",
                    ensure_terminal_punctuation(&display)
                ));
            }
            if current.options.len() > 4 {
                parts.push(match lang {
                    VoiceLang::ViVn => "và các lựa chọn khác trên màn hình.".to_string(),
                    VoiceLang::EnUs => "and more options on screen.".to_string(),
                });
            }
            return parts.join(" ");
        }
    }

    match lang {
        VoiceLang::ViVn if !project.is_empty() => format!("Dự án {project} có yêu cầu cần duyệt."),
        VoiceLang::ViVn => "Có yêu cầu cần duyệt.".to_string(),
        VoiceLang::EnUs if !project.is_empty() => {
            format!("Project {project} requires approval.")
        }
        VoiceLang::EnUs => "Approval required.".to_string(),
    }
}

/// Builds a localized announcement when a session enters an error state.
pub fn build_error_announcement(summary: &str, project_name: &str, lang: VoiceLang) -> String {
    let project = format_project_name_for_speech(project_name);
    let sanitized = sanitize_for_speech(summary, None, lang, false);
    let short = truncate_inline(&sanitized, 120);
    match lang {
        VoiceLang::ViVn => {
            let subject = if project.is_empty() {
                "Phiên".to_string()
            } else {
                format!("Dự án {project}")
            };
            if short.is_empty() {
                format!("{subject} đang gặp lỗi.")
            } else {
                format!(
                    "{subject} đang gặp lỗi: {}",
                    ensure_terminal_punctuation(&short)
                )
            }
        }
        VoiceLang::EnUs => {
            let subject = if project.is_empty() {
                "Session".to_string()
            } else {
                format!("Project {project}")
            };
            if short.is_empty() {
                format!("{subject} encountered an error.")
            } else {
                format!(
                    "{subject} encountered an error: {}",
                    ensure_terminal_punctuation(&short)
                )
            }
        }
    }
}

/// Builds a brief localized confirmation after executing a voice command.
pub fn build_command_confirmation(
    kind: VoiceConfirmationKind,
    lang: VoiceLang,
    option_number: Option<usize>,
    wait_for_confirm: bool,
) -> String {
    match lang {
        VoiceLang::ViVn => {
            let wait_cue = if wait_for_confirm {
                " Nói gửi để xác nhận."
            } else {
                ""
            };
            match kind {
                VoiceConfirmationKind::Approved => "Đã duyệt.".to_string(),
                VoiceConfirmationKind::Denied => "Đã bỏ qua.".to_string(),
                VoiceConfirmationKind::SelectedOption => match option_number {
                    Some(num) => format!("Đã chọn phương án {num}.{wait_cue}"),
                    None => format!("Đã chọn phương án.{wait_cue}"),
                },
                VoiceConfirmationKind::CustomAnswer => {
                    format!("Đã điền câu trả lời.{wait_cue}")
                }
                VoiceConfirmationKind::Submitted => "Đã gửi.".to_string(),
            }
        }
        VoiceLang::EnUs => {
            let wait_cue = if wait_for_confirm {
                " Say submit to confirm."
            } else {
                ""
            };
            match kind {
                VoiceConfirmationKind::Approved => "Approved.".to_string(),
                VoiceConfirmationKind::Denied => "Skipped.".to_string(),
                VoiceConfirmationKind::SelectedOption => match option_number {
                    Some(num) => format!("Selected option {num}.{wait_cue}"),
                    None => format!("Selected option.{wait_cue}"),
                },
                VoiceConfirmationKind::CustomAnswer => {
                    format!("Filled custom answer.{wait_cue}")
                }
                VoiceConfirmationKind::Submitted => "Submitted.".to_string(),
            }
        }
    }
}

fn code_only_fallback(lang: VoiceLang) -> &'static str {
    match lang {
        VoiceLang::ViVn => "Agent đã gửi đoạn mã trên màn hình.",
        VoiceLang::EnUs => "The agent sent code on screen.",
    }
}

fn more_details_cue(lang: VoiceLang) -> &'static str {
    match lang {
        VoiceLang::ViVn => "Chi tiết xem thêm trên màn hình.",
        VoiceLang::EnUs => "See more details on screen.",
    }
}

fn strip_fenced_code_blocks(input: &str) -> (String, bool) {
    let mut out = String::with_capacity(input.len());
    let mut active_fence: Option<&'static str> = None;
    let mut had_code = false;

    for line in input.lines() {
        let trimmed = line.trim_start();
        if let Some(fence) = active_fence {
            if trimmed.starts_with(fence) {
                active_fence = None;
            }
            continue;
        }
        if trimmed.starts_with("```") {
            active_fence = Some("```");
            had_code = true;
            out.push('\n');
            continue;
        }
        if trimmed.starts_with("~~~") {
            active_fence = Some("~~~");
            had_code = true;
            out.push('\n');
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }
    (out, had_code)
}

fn is_markdown_table_row(line: &str) -> bool {
    line.starts_with('|') && line.ends_with('|') && line.len() >= 2
}

fn is_horizontal_rule(line: &str) -> bool {
    let chars: Vec<char> = line.chars().filter(|c| !c.is_whitespace()).collect();
    if chars.len() < 3 {
        return false;
    }
    let first = chars[0];
    matches!(first, '-' | '*' | '_') && chars.iter().all(|&c| c == first)
}

fn strip_html_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => {
                in_tag = true;
                out.push(' ');
            }
            '>' if in_tag => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

fn convert_markdown_links(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '!'
            && i.saturating_add(1) < chars.len()
            && chars[i.saturating_add(1)] == '['
            && let Some((label, end_idx)) = parse_md_link(&chars, i.saturating_add(1))
        {
            out.push_str(&label);
            i = end_idx;
            continue;
        }
        if chars[i] == '['
            && let Some((label, end_idx)) = parse_md_link(&chars, i)
        {
            out.push_str(&label);
            i = end_idx;
            continue;
        }
        out.push(chars[i]);
        i = i.saturating_add(1);
    }
    out
}

fn parse_md_link(chars: &[char], open_bracket: usize) -> Option<(String, usize)> {
    let mut close_bracket = None;
    let mut i = open_bracket.saturating_add(1);
    while i < chars.len() {
        if chars[i] == ']' {
            close_bracket = Some(i);
            break;
        }
        i = i.saturating_add(1);
    }
    let close_b = close_bracket?;
    let open_p = close_b.saturating_add(1);
    if open_p >= chars.len() || chars[open_p] != '(' {
        return None;
    }
    let mut close_p = None;
    let mut j = open_p.saturating_add(1);
    while j < chars.len() {
        if chars[j] == ')' {
            close_p = Some(j);
            break;
        }
        j = j.saturating_add(1);
    }
    let end_p = close_p?;
    let label: String = chars[open_bracket.saturating_add(1)..close_b]
        .iter()
        .collect();
    Some((label, end_p.saturating_add(1)))
}

fn strip_bare_urls(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut remaining = input;
    while !remaining.is_empty() {
        let next_http = remaining.find("http://");
        let next_https = remaining.find("https://");
        let pos = match (next_http, next_https) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => {
                out.push_str(remaining);
                break;
            }
        };
        out.push_str(&remaining[..pos]);
        let after_start = &remaining[pos..];
        let url_end = after_start
            .find(|ch: char| ch.is_whitespace() || matches!(ch, ')' | '>' | ']' | '"' | '\'' | '`'))
            .unwrap_or(after_start.len());
        remaining = &after_start[url_end..];
    }
    out
}

fn simplify_inline_code_spans(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(open) = rest.find('`') {
        out.push_str(&rest[..open]);
        let after_open = &rest[open.saturating_add(1)..];
        if let Some(close) = after_open.find('`') {
            let inner = &after_open[..close];
            out.push_str(&simplify_inline_code(inner));
            rest = &after_open[close.saturating_add(1)..];
        } else {
            out.push('`');
            out.push_str(after_open);
            rest = "";
        }
    }
    out.push_str(rest);
    out
}

fn simplify_inline_code(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if !trimmed.contains(char::is_whitespace) {
        if trimmed.contains('/') || trimmed.contains('\\') {
            return simplify_path_token(trimmed).to_string();
        }
        return if trimmed.chars().count() > 40 {
            String::new()
        } else {
            trimmed.to_string()
        };
    }
    if trimmed.contains('/') || trimmed.contains('\\') {
        return trimmed
            .split_whitespace()
            .map(simplify_path_token)
            .collect::<Vec<_>>()
            .join(" ");
    }
    trimmed.to_string()
}

fn simplify_path_token(token: &str) -> &str {
    if !token.contains('/') && !token.contains('\\') {
        return token;
    }
    let stripped = token.trim_end_matches(['/', '\\']);
    stripped
        .rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .unwrap_or(token)
}

fn strip_line_prefix(line: &str) -> (bool, &str) {
    let hash_count = line.chars().take_while(|&c| c == '#').count();
    if (1..=6).contains(&hash_count) {
        let after = &line[hash_count..];
        if after.starts_with(char::is_whitespace) {
            return (true, after.trim_start());
        }
    }
    if line.starts_with('>') {
        return (true, line.trim_start_matches('>').trim_start());
    }
    if let Some(first) = line.chars().next()
        && matches!(first, '-' | '*' | '+')
        && line.len() > 1
        && line[1..].starts_with(char::is_whitespace)
    {
        return (true, line[1..].trim_start());
    }
    let digit_bytes = line.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digit_bytes > 0 {
        let after_digits = &line[digit_bytes..];
        if (after_digits.starts_with(". ") || after_digits.starts_with(") "))
            && after_digits.len() > 2
        {
            return (true, after_digits[2..].trim_start());
        }
    }
    (false, line)
}

fn strip_emphasis_markers(input: &str) -> String {
    let mut s = strip_paired_marker(input, "~~");
    s = strip_paired_marker(&s, "**");
    s = strip_word_safe_marker(&s, "__");
    s = strip_word_safe_marker(&s, "*");
    strip_word_safe_marker(&s, "_")
}

fn strip_paired_marker(input: &str, marker: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(open) = rest.find(marker) {
        out.push_str(&rest[..open]);
        let after_open = &rest[open.saturating_add(marker.len())..];
        if let Some(close) = after_open.find(marker)
            && close > 0
        {
            out.push_str(&after_open[..close]);
            rest = &after_open[close.saturating_add(marker.len())..];
        } else {
            out.push_str(marker);
            rest = after_open;
        }
    }
    out.push_str(rest);
    out
}

fn strip_word_safe_marker(input: &str, marker: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let chars: Vec<char> = input.chars().collect();
    let mchars: Vec<char> = marker.chars().collect();
    let mlen = mchars.len();
    let mut i = 0usize;

    while i < chars.len() {
        let prev_is_word = i > 0 && is_word_char(chars[i.saturating_sub(1)]);
        if !prev_is_word && starts_with_chars(&chars[i..], &mchars) {
            let start = i.saturating_add(mlen);
            let mut close = None;
            let mut j = start;
            while j < chars.len() {
                if starts_with_chars(&chars[j..], &mchars) {
                    let after_idx = j.saturating_add(mlen);
                    let next_is_word = after_idx < chars.len() && is_word_char(chars[after_idx]);
                    if j > start && !next_is_word {
                        close = Some(j);
                        break;
                    }
                }
                j = j.saturating_add(1);
            }
            if let Some(close_idx) = close {
                for &ch in &chars[start..close_idx] {
                    out.push(ch);
                }
                i = close_idx.saturating_add(mlen);
                continue;
            }
        }
        out.push(chars[i]);
        i = i.saturating_add(1);
    }
    out
}

fn starts_with_chars(haystack: &[char], needle: &[char]) -> bool {
    haystack.len() >= needle.len() && haystack[..needle.len()] == *needle
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn collapse_whitespace(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn normalize_punctuation_spacing(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        if matches!(ch, '.' | ',' | '!' | '?' | ';' | ':') && out.ends_with(' ') {
            out.pop();
        }
        out.push(ch);
    }
    out.trim().to_string()
}

fn ensure_terminal_punctuation(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.ends_with(['.', '!', '?', '…']) {
        trimmed.to_string()
    } else {
        format!("{trimmed}.")
    }
}

fn truncate_inline(text: &str, max_chars: usize) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= max_chars {
        return trimmed.to_string();
    }
    let prefix: String = trimmed.chars().take(max_chars).collect();
    let half = max_chars / 2;
    let cut = if let Some(space_idx) = prefix.rfind(' ')
        && prefix[..space_idx].chars().count() > half
    {
        &prefix[..space_idx]
    } else {
        prefix.as_str()
    };
    cut.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ':'))
        .to_string()
}

fn truncate_at_sentence_boundary(text: &str, max_chars: usize, cue: &str) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let window: String = text.chars().take(max_chars).collect();
    let chars: Vec<char> = window.chars().collect();
    let mut last_end = None;
    for (idx, &ch) in chars.iter().enumerate() {
        if matches!(ch, '.' | '!' | '?' | ';' | '…')
            && (idx.saturating_add(1) == chars.len()
                || chars
                    .get(idx.saturating_add(1))
                    .is_some_and(|next| next.is_whitespace()))
        {
            last_end = Some(idx.saturating_add(1));
        }
    }

    let head = if let Some(end) = last_end {
        chars[..end].iter().collect::<String>().trim().to_string()
    } else {
        let min_cut = (max_chars * 4) / 10;
        let cut = if let Some(space_idx) = window.rfind(' ')
            && window[..space_idx].chars().count() > min_cut
        {
            &window[..space_idx]
        } else {
            window.as_str()
        };
        let cleaned =
            cut.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ':'));
        ensure_terminal_punctuation(cleaned)
    };

    if cue.is_empty() {
        head
    } else if head.is_empty() {
        cue.to_string()
    } else {
        format!("{head} {cue}")
    }
}

fn split_sentence_segments(input: &str) -> Vec<String> {
    let mut segments = Vec::new();
    let mut current = String::new();
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0usize;

    while i < chars.len() {
        let ch = chars[i];
        if ch == '\n' {
            let trimmed = current.trim();
            if !trimmed.is_empty() {
                segments.push(trimmed.to_string());
            }
            current.clear();
            i = i.saturating_add(1);
            continue;
        }
        current.push(ch);
        if matches!(ch, '.' | '!' | '?' | ';' | ':' | '…')
            && chars
                .get(i.saturating_add(1))
                .is_some_and(|next| next.is_whitespace())
        {
            let trimmed = current.trim();
            if !trimmed.is_empty() {
                segments.push(trimmed.to_string());
            }
            current.clear();
        }
        i = i.saturating_add(1);
    }

    let trimmed = current.trim();
    if !trimmed.is_empty() {
        segments.push(trimmed.to_string());
    }
    segments
}

fn pack_within_limit(items: &[String], limit: usize, allow_word_split: bool) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut current = String::new();

    for item in items {
        let item_len = item.chars().count();
        if item_len > limit {
            if !current.is_empty() {
                chunks.push(std::mem::take(&mut current));
            }
            if allow_word_split {
                let words: Vec<String> = item.split_whitespace().map(ToString::to_string).collect();
                chunks.extend(pack_within_limit(&words, limit, false));
            } else {
                let chars: Vec<char> = item.chars().collect();
                for slice in chars.chunks(limit) {
                    chunks.push(slice.iter().collect());
                }
            }
            continue;
        }

        if current.is_empty() {
            current.push_str(item);
        } else {
            let next_len = current
                .chars()
                .count()
                .saturating_add(1)
                .saturating_add(item_len);
            if next_len <= limit {
                current.push(' ');
                current.push_str(item);
            } else {
                chunks.push(std::mem::take(&mut current));
                current.push_str(item);
            }
        }
    }

    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::PendingPermissionInfo;
    use crate::questions::AskQuestionItem;
    use crate::voice::settings::{VoiceCompletionVerbosity, VoiceLang};

    #[test]
    fn sanitize_strips_code_blocks_and_uses_localized_fallback() {
        let code_only = "```rust\nfn main() { println!(\"hi\"); }\n```";
        assert_eq!(
            sanitize_for_speech(code_only, None, VoiceLang::ViVn, true),
            "Agent đã gửi đoạn mã trên màn hình."
        );
        assert_eq!(
            sanitize_for_speech(code_only, None, VoiceLang::EnUs, true),
            "The agent sent code on screen."
        );
    }

    #[test]
    fn sanitize_cleans_markdown_urls_paths_and_preserves_snake_case() {
        let md = "## Kết quả\n- Đã sửa `src/components/ChatScreen.tsx` và giữ `snake_case_id`.\n\nXem [tài liệu](https://example.com/a) và https://foo.bar/baz\n| a | b |\n|---|---|\n--- \n<div>OK</div>";
        let out = sanitize_for_speech(md, None, VoiceLang::ViVn, true);
        assert!(!out.contains("https://"));
        assert!(!out.contains("src/components/"));
        assert!(out.contains("ChatScreen.tsx"));
        assert!(out.contains("snake_case_id"));
        assert!(out.contains("tài liệu"));
        assert!(!out.contains("<div>"));
        assert!(!out.contains('|'));
    }

    #[test]
    fn sanitize_truncates_at_sentence_boundary_with_optional_cue() {
        let text = "Câu một rất ngắn. Câu hai cũng dài hơn một chút để vượt giới hạn.";
        let with_cue = sanitize_for_speech(text, Some(25), VoiceLang::ViVn, true);
        assert_eq!(
            with_cue,
            "Câu một rất ngắn. Chi tiết xem thêm trên màn hình."
        );
        let no_cue = sanitize_for_speech(text, Some(25), VoiceLang::ViVn, false);
        assert_eq!(no_cue, "Câu một rất ngắn.");
    }

    #[test]
    fn sanitize_for_macos_say_strips_embedded_directives_and_leading_flags() {
        assert_eq!(
            sanitize_for_macos_say("[[rate 400]] xin chào [[slnc 1000]]"),
            "xin chào"
        );
        assert_eq!(sanitize_for_macos_say("[[volm 0]] ok ]]"), "ok");
        let flagged = sanitize_for_macos_say("-v Albert hello");
        assert!(!flagged.starts_with('-'));
        assert!(flagged.contains("hello"));
    }

    #[test]
    fn split_speech_chunks_respects_max_length() {
        let long = format!(
            "{} {} {}",
            "Câu thứ nhất có độ dài vừa phải để kiểm tra tách đoạn.",
            "Câu thứ hai cũng có độ dài tương đối dài để ghép chunk chính xác.",
            "Câu thứ ba chắc chắn sẽ đẩy tổng ký tự vượt ngưỡng một trăm tám mươi."
        );
        let chunks = split_speech_chunks(&long, 90);
        assert!(chunks.len() >= 2);
        assert!(chunks.iter().all(|c| c.chars().count() <= 90));
    }

    #[test]
    fn completion_announcements_cover_verbosity_and_project_counts() {
        let reply = "Đã hoàn thành bước một. Đây là mô tả rất dài về chi tiết kỹ thuật để kiểm tra mức độ brief so với short và full.";
        assert_eq!(
            build_completion_announcement(
                "agent-desk",
                "summary",
                Some(reply),
                VoiceLang::ViVn,
                VoiceCompletionVerbosity::Short
            ),
            "Dự án agent desk đã xong."
        );
        let brief = build_completion_announcement(
            "agent-desk",
            "summary",
            Some(reply),
            VoiceLang::ViVn,
            VoiceCompletionVerbosity::Brief,
        );
        assert!(brief.starts_with("Dự án agent desk đã xong. "));
        assert!(!brief.contains("Chi tiết xem thêm trên màn hình."));

        let full = build_completion_announcement(
            "agent-desk",
            "summary",
            Some("```js\n1\n```\nĐã cập nhật logic."),
            VoiceLang::EnUs,
            VoiceCompletionVerbosity::Full,
        );
        assert_eq!(full, "Project agent desk is done. Đã cập nhật logic.");

        assert_eq!(
            build_completion_count_announcement(1, VoiceLang::ViVn, &["Project".to_string()]),
            "Có 1 phiên đã xong."
        );
        assert_eq!(
            build_completion_count_announcement(1, VoiceLang::ViVn, &["agent-desk".to_string()]),
            "Dự án agent desk đã xong."
        );
        assert_eq!(
            build_completion_count_announcement(
                2,
                VoiceLang::ViVn,
                &["api-one".to_string(), "web-two".to_string()]
            ),
            "Dự án api one và web two đã xong."
        );
        assert_eq!(
            build_completion_count_announcement(
                4,
                VoiceLang::EnUs,
                &["a".to_string(), "b".to_string(), "c".to_string()]
            ),
            "4 sessions have finished in a, b, and other projects."
        );
    }

    #[test]
    fn permission_and_error_announcements_and_confirmations() {
        let q_perm = PendingPermissionInfo {
            id: "p1".to_string(),
            session_id: "s1".to_string(),
            tool_name: "ask_question".to_string(),
            summary: "Ask".to_string(),
            args_json: "{}".to_string(),
            created_at_ms: 0,
            questions: vec![AskQuestionItem {
                question: "Chọn hướng?".to_string(),
                options: vec![
                    "(Recommended) Cách A".to_string(),
                    "Cách B".to_string(),
                    "Cách C".to_string(),
                    "Cách D".to_string(),
                    "Cách E".to_string(),
                ],
                is_multi_select: false,
            }],
            parent_session_id: None,
            subagent_name: None,
        };
        let q_text = build_permission_announcement(&q_perm, 0, "agent-desk", VoiceLang::ViVn);
        assert!(q_text.contains("Dự án agent desk có câu hỏi:"));
        assert!(q_text.contains("Phương án 1: Cách A."));
        assert!(q_text.contains("Phương án 4: Cách D."));
        assert!(!q_text.contains("Cách E"));
        assert!(q_text.contains("và các lựa chọn khác trên màn hình."));

        let tool_perm = PendingPermissionInfo {
            id: "p2".to_string(),
            session_id: "s1".to_string(),
            tool_name: "run_command".to_string(),
            summary: "cargo test".to_string(),
            args_json: "{}".to_string(),
            created_at_ms: 0,
            questions: vec![],
            parent_session_id: None,
            subagent_name: None,
        };
        assert_eq!(
            build_permission_announcement(&tool_perm, 0, "agent-desk", VoiceLang::EnUs),
            "Project agent desk requires approval."
        );
        assert_eq!(
            build_error_announcement("timeout", "agent-desk", VoiceLang::ViVn),
            "Dự án agent desk đang gặp lỗi: timeout."
        );
        assert_eq!(
            build_command_confirmation(
                VoiceConfirmationKind::SelectedOption,
                VoiceLang::ViVn,
                Some(2),
                true
            ),
            "Đã chọn phương án 2. Nói gửi để xác nhận."
        );
    }
}
