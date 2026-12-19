use std::collections::{HashMap, HashSet};

use crate::extensions::models::{
    ExtensionScope, MCPServerRecord, MCPTransport, derive_project_mcp_env_var_name,
};

pub const CODEX_MANAGED_MCP_BEGIN: &str = "# >>> agent-manager-managed-mcp >>>";
pub const CODEX_MANAGED_MCP_END: &str = "# <<< agent-manager-managed-mcp <<<";

/// Parsed representation of an unmanaged Codex `[mcp_servers.<name>]` entry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedCodexMCP {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub url: String,
    pub env: HashMap<String, String>,
    pub env_vars: Vec<String>,
    pub headers: HashMap<String, String>,
    pub env_http_headers: HashMap<String, String>,
    pub bearer_token_env_var: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StrState {
    None,
    Basic,
    MLBasic,
    Literal,
    MLLiteral,
}

#[derive(Debug, Clone)]
struct TomlLine {
    start: usize,
    next_start: usize,
    text: String,
}

#[derive(Debug, Clone)]
struct TomlSection {
    segments: Vec<String>,
    start_offset: usize,
    body_start: usize,
    end_offset: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnmanagedCodexSource {
    Clean,
    SharedInline,
}

#[derive(Debug, Clone)]
pub struct CodexTomlDoc {
    pub has_block: bool,
    pub begin_line_start: usize,
    pub end_line_next_start: usize,
    pub raw: String,
    pub outside_before: String,
    pub outside_after: String,
    before_sections: Vec<TomlSection>,
    after_sections: Vec<TomlSection>,
    pub unmanaged_servers: HashMap<String, UnmanagedCodexSource>,
}

fn is_bare_key_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

pub fn format_toml_basic_string(s: &str) -> String {
    let norm = s.replace("\r\n", "\n");
    let mut out = String::with_capacity(norm.len() + 2);
    out.push('"');
    for ch in norm.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            c if (c as u32) < 0x20 || c == '\u{007F}' => {
                out.push_str(&format!("\\u{:04X}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn format_toml_multiline_string(s: &str) -> String {
    let norm = s.replace("\r\n", "\n");
    let mut out = String::with_capacity(norm.len() + 8);
    out.push_str("\"\"\"\n");
    let mut quote_run = 0usize;
    for ch in norm.chars() {
        if ch == '"' {
            quote_run += 1;
            if quote_run == 3 {
                out.push_str("\\\"");
                quote_run = 0;
            } else {
                out.push('"');
            }
            continue;
        }
        quote_run = 0;
        match ch {
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push('\t'),
            '\n' => out.push('\n'),
            c if (c as u32) < 0x20 || c == '\u{007F}' => {
                out.push_str(&format!("\\u{:04X}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push_str("\"\"\"");
    out
}

pub fn format_toml_key_segment(k: &str) -> String {
    if k.is_empty() {
        return "\"\"".to_string();
    }
    if k.bytes().all(is_bare_key_char) {
        k.to_string()
    } else {
        format_toml_basic_string(k)
    }
}

fn split_lines(src: &str) -> Vec<TomlLine> {
    let mut lines = Vec::new();
    let mut pos = 0usize;
    let bytes = src.as_bytes();
    while pos < bytes.len() {
        if let Some(rel) = src[pos..].find('\n') {
            let line_end = pos + rel;
            let next_start = line_end + 1;
            let content_end = if line_end > pos && bytes[line_end - 1] == b'\r' {
                line_end - 1
            } else {
                line_end
            };
            lines.push(TomlLine {
                start: pos,
                next_start,
                text: src[pos..content_end].to_string(),
            });
            pos = next_start;
        } else {
            let content_end = if bytes.len() > pos && bytes[bytes.len() - 1] == b'\r' {
                bytes.len() - 1
            } else {
                bytes.len()
            };
            lines.push(TomlLine {
                start: pos,
                next_start: src.len(),
                text: src[pos..content_end].to_string(),
            });
            break;
        }
    }
    lines
}

fn advance_state(
    line: &str,
    mut state: StrState,
    mut bracket_depth: usize,
    mut brace_depth: usize,
) -> (StrState, usize, usize) {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        match state {
            StrState::Basic => {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    state = StrState::None;
                }
                i += 1;
            }
            StrState::Literal => {
                if bytes[i] == b'\'' {
                    state = StrState::None;
                }
                i += 1;
            }
            StrState::MLBasic => {
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if line[i..].starts_with("\"\"\"") {
                    i += 3;
                    for _ in 0..2 {
                        if i < bytes.len() && bytes[i] == b'"' {
                            i += 1;
                        }
                    }
                    state = StrState::None;
                    continue;
                }
                i += 1;
            }
            StrState::MLLiteral => {
                if line[i..].starts_with("'''") {
                    i += 3;
                    for _ in 0..2 {
                        if i < bytes.len() && bytes[i] == b'\'' {
                            i += 1;
                        }
                    }
                    state = StrState::None;
                    continue;
                }
                i += 1;
            }
            StrState::None => {
                let ch = bytes[i];
                if ch == b'#' {
                    return (state, bracket_depth, brace_depth);
                }
                if line[i..].starts_with("\"\"\"") {
                    state = StrState::MLBasic;
                    i += 3;
                    continue;
                }
                if line[i..].starts_with("'''") {
                    state = StrState::MLLiteral;
                    i += 3;
                    continue;
                }
                match ch {
                    b'"' => state = StrState::Basic,
                    b'\'' => state = StrState::Literal,
                    b'[' => bracket_depth += 1,
                    b']' => bracket_depth = bracket_depth.saturating_sub(1),
                    b'{' => brace_depth += 1,
                    b'}' => brace_depth = brace_depth.saturating_sub(1),
                    _ => {}
                }
                i += 1;
            }
        }
    }
    if matches!(state, StrState::Basic | StrState::Literal) {
        state = StrState::None;
    }
    (state, bracket_depth, brace_depth)
}

fn parse_toml_string_at(raw: &str, start: usize) -> Result<(String, usize), String> {
    let bytes = raw.as_bytes();
    if start >= bytes.len() {
        return Err("unexpected end of TOML string".to_string());
    }
    if bytes[start] == b'"' {
        let mut i = start + 1;
        let mut out = String::new();
        while i < bytes.len() {
            let ch = raw[i..].chars().next().ok_or("invalid UTF-8")?;
            if ch == '\\' {
                i += 1;
                let esc = raw[i..].chars().next().ok_or("unterminated escape")?;
                i += esc.len_utf8();
                match esc {
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    'n' => out.push('\n'),
                    'r' => out.push('\r'),
                    't' => out.push('\t'),
                    'b' => out.push('\u{0008}'),
                    'f' => out.push('\u{000C}'),
                    other => out.push(other),
                }
                continue;
            }
            if ch == '"' {
                return Ok((out, i + 1));
            }
            out.push(ch);
            i += ch.len_utf8();
        }
        Err("unterminated basic TOML string".to_string())
    } else if bytes[start] == b'\'' {
        let end_rel = raw[start + 1..]
            .find('\'')
            .ok_or_else(|| "unterminated literal TOML string".to_string())?;
        let end = start + 1 + end_rel;
        Ok((raw[start + 1..end].to_string(), end + 1))
    } else {
        Err("expected TOML string".to_string())
    }
}

fn parse_dotted_key(raw: &str) -> Result<Vec<String>, String> {
    let bytes = raw.as_bytes();
    let mut pos = 0usize;
    let mut segs = Vec::new();
    loop {
        while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
            pos += 1;
        }
        if pos >= bytes.len() {
            return Err("empty TOML key segment".to_string());
        }
        let seg = if bytes[pos] == b'"' || bytes[pos] == b'\'' {
            if raw[pos..].starts_with("\"\"\"") || raw[pos..].starts_with("'''") {
                return Err("multiline string not allowed in TOML key".to_string());
            }
            let (s, next) = parse_toml_string_at(raw, pos)?;
            pos = next;
            s
        } else {
            let start = pos;
            while pos < bytes.len() && is_bare_key_char(bytes[pos]) {
                pos += 1;
            }
            if pos == start {
                return Err("invalid TOML bare key".to_string());
            }
            raw[start..pos].to_string()
        };
        segs.push(seg);
        while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t') {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        if bytes[pos] == b'.' {
            pos += 1;
            continue;
        }
        return Err("unexpected trailing character in TOML key".to_string());
    }
    Ok(segs)
}

fn parse_section_header(line: &str) -> Option<Vec<String>> {
    let trimmed = line.trim_start_matches([' ', '\t']);
    if !trimmed.starts_with('[') || trimmed.starts_with("[[") {
        return None;
    }
    let after = &trimmed[1..];
    // Find matching closing `]` outside quotes.
    let bytes = after.as_bytes();
    let mut i = 0;
    let mut in_quote: Option<u8> = None;
    let mut close_idx = None;
    while i < bytes.len() {
        let ch = bytes[i];
        if let Some(q) = in_quote {
            if q == b'"' && ch == b'\\' {
                i += 2;
                continue;
            }
            if ch == q {
                in_quote = None;
            }
            i += 1;
            continue;
        }
        match ch {
            b'"' | b'\'' => {
                in_quote = Some(ch);
                i += 1;
            }
            b']' => {
                close_idx = Some(i);
                break;
            }
            b'#' => return None,
            _ => i += 1,
        }
    }
    let idx = close_idx?;
    let trailing = after[idx + 1..].trim_start_matches([' ', '\t']);
    if !trailing.is_empty() && !trailing.starts_with('#') {
        return None;
    }
    parse_dotted_key(&after[..idx]).ok()
}

fn parse_sections(src: &str) -> Vec<TomlSection> {
    let lines = split_lines(src);
    let mut sections: Vec<TomlSection> = Vec::new();
    let mut state = StrState::None;
    let mut bracket_depth = 0usize;
    let mut brace_depth = 0usize;

    for line in &lines {
        if state == StrState::None
            && bracket_depth == 0
            && brace_depth == 0
            && let Some(segs) = parse_section_header(&line.text)
        {
            if let Some(prev) = sections.last_mut() {
                prev.end_offset = line.start;
            }
            sections.push(TomlSection {
                segments: segs,
                start_offset: line.start,
                body_start: line.next_start,
                end_offset: src.len(),
            });
            continue;
        }
        let (ns, nb, nbr) = advance_state(&line.text, state, bracket_depth, brace_depth);
        state = ns;
        bracket_depth = nb;
        brace_depth = nbr;
    }
    sections
}

fn split_kv_line(line: &str) -> Option<(Vec<String>, String)> {
    let trimmed = line.trim_start_matches([' ', '\t']);
    if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('[') {
        return None;
    }
    let bytes = trimmed.as_bytes();
    let mut i = 0;
    let mut in_quote: Option<u8> = None;
    let mut eq_idx = None;
    while i < bytes.len() {
        let ch = bytes[i];
        if let Some(q) = in_quote {
            if q == b'"' && ch == b'\\' {
                i += 2;
                continue;
            }
            if ch == q {
                in_quote = None;
            }
            i += 1;
            continue;
        }
        match ch {
            b'"' | b'\'' => {
                in_quote = Some(ch);
                i += 1;
            }
            b'=' => {
                eq_idx = Some(i);
                break;
            }
            b'#' => return None,
            _ => i += 1,
        }
    }
    let eq = eq_idx?;
    let keys = parse_dotted_key(&trimmed[..eq]).ok()?;
    let val = strip_inline_comment(trimmed[eq + 1..].trim()).to_string();
    Some((keys, val))
}

fn strip_inline_comment(raw: &str) -> &str {
    let bytes = raw.as_bytes();
    let mut i = 0;
    let mut in_quote: Option<u8> = None;
    while i < bytes.len() {
        let ch = bytes[i];
        if let Some(q) = in_quote {
            if q == b'"' && ch == b'\\' {
                i += 2;
                continue;
            }
            if ch == q {
                in_quote = None;
            }
            i += 1;
            continue;
        }
        match ch {
            b'"' | b'\'' => {
                in_quote = Some(ch);
                i += 1;
            }
            b'#' => return raw[..i].trim(),
            _ => i += 1,
        }
    }
    raw.trim()
}

fn parse_string_array(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('[') || !trimmed.ends_with(']') {
        return Vec::new();
    }
    let inner = &trimmed[1..trimmed.len() - 1];
    let mut out = Vec::new();
    let mut i = 0;
    let bytes = inner.as_bytes();
    while i < bytes.len() {
        while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n' | b',') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if matches!(bytes[i], b'"' | b'\'')
            && let Ok((s, next)) = parse_toml_string_at(inner, i)
        {
            out.push(s);
            i = next;
            continue;
        }
        break;
    }
    out
}

fn parse_inline_string_table(raw: &str) -> HashMap<String, String> {
    let trimmed = raw.trim();
    let mut out = HashMap::new();
    if !trimmed.starts_with('{') || !trimmed.ends_with('}') {
        return out;
    }
    let inner = &trimmed[1..trimmed.len() - 1];
    for part in split_top_level_commas(inner) {
        if let Some((keys, val)) = split_kv_line(part)
            && keys.len() == 1
            && let Ok((s, _)) = parse_toml_string_at(val.trim(), 0)
        {
            out.insert(keys[0].clone(), s);
        }
    }
    out
}

fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut in_quote: Option<u8> = None;
    let mut depth = 0usize;
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let ch = bytes[i];
        if let Some(q) = in_quote {
            if q == b'"' && ch == b'\\' {
                i += 2;
                continue;
            }
            if ch == q {
                in_quote = None;
            }
            i += 1;
            continue;
        }
        match ch {
            b'"' | b'\'' => in_quote = Some(ch),
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth = depth.saturating_sub(1),
            b',' if depth == 0 => {
                parts.push(s[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    let tail = s[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

/// Parses a Codex `config.toml` into managed-block bounds and unmanaged MCP server entries.
pub fn parse_codex_toml_doc(raw: &str) -> CodexTomlDoc {
    let lines = split_lines(raw);
    let mut begin_idx = None;
    let mut end_idx = None;
    for (idx, line) in lines.iter().enumerate() {
        let t = line.text.trim();
        if t == CODEX_MANAGED_MCP_BEGIN && begin_idx.is_none() {
            begin_idx = Some(idx);
        } else if t == CODEX_MANAGED_MCP_END && begin_idx.is_some() {
            end_idx = Some(idx);
            break;
        }
    }

    let (has_block, begin_line_start, end_line_next_start, outside_before, outside_after) =
        match (begin_idx, end_idx) {
            (Some(b), Some(e)) => (
                true,
                lines[b].start,
                lines[e].next_start,
                raw[..lines[b].start].to_string(),
                raw[lines[e].next_start..].to_string(),
            ),
            _ => (false, raw.len(), raw.len(), raw.to_string(), String::new()),
        };

    let before_sections = parse_sections(&outside_before);
    let after_sections = parse_sections(&outside_after);
    let mut unmanaged = HashMap::new();

    for sec in before_sections.iter().chain(after_sections.iter()) {
        if sec.segments.len() >= 2 && sec.segments[0] == "mcp_servers" {
            unmanaged
                .entry(sec.segments[1].clone())
                .or_insert(UnmanagedCodexSource::Clean);
        } else if sec.segments.len() == 1 && sec.segments[0] == "mcp_servers" {
            let src = if sec.start_offset < outside_before.len()
                && outside_before.as_bytes().get(sec.start_offset) == Some(&b'[')
            {
                &outside_before
            } else {
                &outside_after
            };
            let body = &src[sec.body_start.min(src.len())..sec.end_offset.min(src.len())];
            for line in split_lines(body) {
                if let Some((keys, _)) = split_kv_line(&line.text)
                    && let Some(first) = keys.first()
                {
                    unmanaged.insert(first.clone(), UnmanagedCodexSource::SharedInline);
                }
            }
        }
    }

    CodexTomlDoc {
        has_block,
        begin_line_start,
        end_line_next_start,
        raw: raw.to_string(),
        outside_before,
        outside_after,
        before_sections,
        after_sections,
        unmanaged_servers: unmanaged,
    }
}

/// Discovers unmanaged MCP server definitions outside the managed block in Codex `config.toml`.
pub fn parse_codex_unmanaged_mcp_servers(raw: &str) -> Vec<ParsedCodexMCP> {
    let doc = parse_codex_toml_doc(raw);
    let mut by_name: HashMap<String, ParsedCodexMCP> = HashMap::new();
    let mut order: Vec<String> = Vec::new();

    let mut visit_sections = |src: &str, secs: &[TomlSection]| {
        for sec in secs {
            if sec.segments.len() < 2 || sec.segments[0] != "mcp_servers" {
                continue;
            }
            let name = sec.segments[1].clone();
            if !by_name.contains_key(&name) {
                order.push(name.clone());
                by_name.insert(
                    name.clone(),
                    ParsedCodexMCP {
                        name: name.clone(),
                        ..Default::default()
                    },
                );
            }
            let entry = by_name.get_mut(&name).expect("entry inserted");
            let body = &src[sec.body_start.min(src.len())..sec.end_offset.min(src.len())];
            let sub_table = sec.segments.get(2).map(|s| s.as_str());
            for line in split_lines(body) {
                let Some((keys, val)) = split_kv_line(&line.text) else {
                    continue;
                };
                if sub_table == Some("env") && keys.len() == 1 {
                    if let Ok((s, _)) = parse_toml_string_at(&val, 0) {
                        entry.env.insert(keys[0].clone(), s);
                    }
                    continue;
                }
                if sub_table == Some("http_headers") && keys.len() == 1 {
                    if let Ok((s, _)) = parse_toml_string_at(&val, 0) {
                        entry.headers.insert(keys[0].clone(), s);
                    }
                    continue;
                }
                if sub_table == Some("env_http_headers") && keys.len() == 1 {
                    if let Ok((s, _)) = parse_toml_string_at(&val, 0) {
                        entry.env_http_headers.insert(keys[0].clone(), s);
                    }
                    continue;
                }
                if sub_table.is_some() {
                    continue;
                }
                match keys.first().map(|s| s.as_str()) {
                    Some("command") if keys.len() == 1 => {
                        if let Ok((s, _)) = parse_toml_string_at(&val, 0) {
                            entry.command = s;
                        }
                    }
                    Some("url") if keys.len() == 1 => {
                        if let Ok((s, _)) = parse_toml_string_at(&val, 0) {
                            entry.url = s;
                        }
                    }
                    Some("args") if keys.len() == 1 => {
                        entry.args = parse_string_array(&val);
                    }
                    Some("env_vars") if keys.len() == 1 => {
                        entry.env_vars = parse_string_array(&val);
                    }
                    Some("bearer_token_env_var") if keys.len() == 1 => {
                        if let Ok((s, _)) = parse_toml_string_at(&val, 0) {
                            entry.bearer_token_env_var = s;
                        }
                    }
                    Some("env") if keys.len() == 1 => {
                        entry.env.extend(parse_inline_string_table(&val));
                    }
                    Some("env") if keys.len() == 2 => {
                        if let Ok((s, _)) = parse_toml_string_at(&val, 0) {
                            entry.env.insert(keys[1].clone(), s);
                        }
                    }
                    Some("http_headers") if keys.len() == 1 => {
                        entry.headers.extend(parse_inline_string_table(&val));
                    }
                    Some("http_headers") if keys.len() == 2 => {
                        if let Ok((s, _)) = parse_toml_string_at(&val, 0) {
                            entry.headers.insert(keys[1].clone(), s);
                        }
                    }
                    Some("env_http_headers") if keys.len() == 1 => {
                        entry
                            .env_http_headers
                            .extend(parse_inline_string_table(&val));
                    }
                    Some("env_http_headers") if keys.len() == 2 => {
                        if let Ok((s, _)) = parse_toml_string_at(&val, 0) {
                            entry.env_http_headers.insert(keys[1].clone(), s);
                        }
                    }
                    _ => {}
                }
            }
        }
    };

    visit_sections(&doc.outside_before, &doc.before_sections);
    visit_sections(&doc.outside_after, &doc.after_sections);

    order
        .into_iter()
        .filter_map(|name| by_name.remove(&name))
        .collect()
}

/// Renders one managed Codex `[mcp_servers.<name>]` section.
///
/// For `ExtensionScope::Project`, secret env vars and secret headers are strictly emitted
/// by env-var reference (`env_vars`, `bearer_token_env_var`, `env_http_headers`) so plaintext
/// secrets never land in a repository's `.codex/config.toml`.
pub fn render_codex_mcp_server_toml(srv: &MCPServerRecord, scope: ExtensionScope) -> String {
    let mut out = String::new();
    let header_key = format_toml_key_segment(&srv.name);
    out.push_str(&format!("[mcp_servers.{header_key}]\n"));

    match srv.transport {
        MCPTransport::Stdio => {
            out.push_str(&format!(
                "command = {}\n",
                format_toml_basic_string(&srv.command)
            ));
            if !srv.args.is_empty() {
                let rendered_args: Vec<String> = srv
                    .args
                    .iter()
                    .map(|a| format_toml_basic_string(a))
                    .collect();
                out.push_str(&format!("args = [{}]\n", rendered_args.join(", ")));
            }
            if scope == ExtensionScope::Project {
                let (secret_vars, plain_env) = partition_env(srv);
                if !secret_vars.is_empty() {
                    let rendered: Vec<String> = secret_vars
                        .iter()
                        .map(|k| format_toml_basic_string(k))
                        .collect();
                    out.push_str(&format!("env_vars = [{}]\n", rendered.join(", ")));
                }
                if !plain_env.is_empty() {
                    out.push_str(&format!("\n[mcp_servers.{header_key}.env]\n"));
                    for (k, v) in sorted_pairs(&plain_env) {
                        out.push_str(&format!(
                            "{} = {}\n",
                            format_toml_key_segment(&k),
                            format_toml_basic_string(&v)
                        ));
                    }
                }
            } else if !srv.env.is_empty() {
                out.push_str(&format!("\n[mcp_servers.{header_key}.env]\n"));
                for (k, v) in sorted_pairs(&srv.env) {
                    out.push_str(&format!(
                        "{} = {}\n",
                        format_toml_key_segment(&k),
                        format_toml_basic_string(&v)
                    ));
                }
            }
        }
        MCPTransport::Http => {
            out.push_str(&format!("url = {}\n", format_toml_basic_string(&srv.url)));
            if scope == ExtensionScope::Project {
                let (bearer_var, env_headers, plain_headers) = partition_headers(srv);
                if let Some(bv) = bearer_var {
                    out.push_str(&format!(
                        "bearer_token_env_var = {}\n",
                        format_toml_basic_string(&bv)
                    ));
                }
                if !plain_headers.is_empty() {
                    out.push_str(&format!("\n[mcp_servers.{header_key}.http_headers]\n"));
                    for (k, v) in sorted_pairs(&plain_headers) {
                        out.push_str(&format!(
                            "{} = {}\n",
                            format_toml_key_segment(&k),
                            format_toml_basic_string(&v)
                        ));
                    }
                }
                if !env_headers.is_empty() {
                    out.push_str(&format!("\n[mcp_servers.{header_key}.env_http_headers]\n"));
                    for (k, v) in sorted_pairs(&env_headers) {
                        out.push_str(&format!(
                            "{} = {}\n",
                            format_toml_key_segment(&k),
                            format_toml_basic_string(&v)
                        ));
                    }
                }
            } else if !srv.headers.is_empty() {
                out.push_str(&format!("\n[mcp_servers.{header_key}.http_headers]\n"));
                for (k, v) in sorted_pairs(&srv.headers) {
                    out.push_str(&format!(
                        "{} = {}\n",
                        format_toml_key_segment(&k),
                        format_toml_basic_string(&v)
                    ));
                }
            }
        }
    }
    out
}

/// Patches `orig` Codex `config.toml`, updating only the managed block and optionally
/// stripping unmanaged `[mcp_servers.<name>]` sections for names in `force_adopt_names`.
pub fn patch_codex_toml_mcp(
    orig: &str,
    managed_servers: &[MCPServerRecord],
    scope: ExtensionScope,
    force_adopt_names: &HashSet<String>,
) -> Result<String, String> {
    let doc = parse_codex_toml_doc(orig);
    for name in force_adopt_names {
        if doc.unmanaged_servers.get(name) == Some(&UnmanagedCodexSource::SharedInline) {
            return Err(format!(
                "cannot force-adopt shared inline [mcp_servers] entry \"{name}\"; edit config.toml manually"
            ));
        }
    }
    let mut before =
        strip_unmanaged_sections(&doc.outside_before, &doc.before_sections, force_adopt_names);
    let mut after =
        strip_unmanaged_sections(&doc.outside_after, &doc.after_sections, force_adopt_names);

    // Trim only excessive trailing/leading blank lines around the splice point.
    while before.ends_with("\n\n\n") {
        before.pop();
    }
    while after.starts_with("\n\n") {
        after.remove(0);
    }

    let mut sorted_servers: Vec<&MCPServerRecord> = managed_servers.iter().collect();
    sorted_servers.sort_by(|a, b| a.name.cmp(&b.name));

    let block = if sorted_servers.is_empty() {
        String::new()
    } else {
        let mut b = String::new();
        b.push_str(CODEX_MANAGED_MCP_BEGIN);
        b.push('\n');
        for (idx, srv) in sorted_servers.iter().enumerate() {
            if idx > 0 {
                b.push('\n');
            }
            b.push_str(&render_codex_mcp_server_toml(srv, scope));
        }
        b.push_str(CODEX_MANAGED_MCP_END);
        b.push('\n');
        b
    };

    let mut out = String::new();
    if !before.is_empty() {
        out.push_str(&before);
        if !block.is_empty() {
            if !out.ends_with('\n') {
                out.push('\n');
            }
            if !out.ends_with("\n\n") && !out.trim().is_empty() {
                out.push('\n');
            }
        }
    }
    out.push_str(&block);
    if !after.is_empty() {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        if !block.is_empty() && !after.starts_with('\n') {
            out.push('\n');
        }
        out.push_str(&after);
    }
    Ok(out)
}

fn strip_unmanaged_sections(
    src: &str,
    sections: &[TomlSection],
    force_adopt_names: &HashSet<String>,
) -> String {
    if force_adopt_names.is_empty() {
        return src.to_string();
    }
    let mut ranges: Vec<(usize, usize)> = sections
        .iter()
        .filter(|sec| {
            sec.segments.len() >= 2
                && sec.segments[0] == "mcp_servers"
                && force_adopt_names.contains(&sec.segments[1])
        })
        .map(|sec| (sec.start_offset, sec.end_offset))
        .collect();
    if ranges.is_empty() {
        return src.to_string();
    }
    ranges.sort_by_key(|r| r.0);
    let mut out = String::with_capacity(src.len());
    let mut cursor = 0usize;
    for (start, end) in ranges {
        if start > cursor {
            out.push_str(&src[cursor..start]);
        }
        cursor = cursor.max(end);
    }
    if cursor < src.len() {
        out.push_str(&src[cursor..]);
    }
    out
}

pub(crate) fn partition_env(srv: &MCPServerRecord) -> (Vec<String>, HashMap<String, String>) {
    let secret_set: HashSet<String> = srv
        .secret_env_keys
        .iter()
        .map(|k| k.trim().to_string())
        .filter(|k| !k.is_empty())
        .collect();
    let mut plain = HashMap::new();
    for (k, v) in &srv.env {
        let tk = k.trim();
        if !tk.is_empty() && !secret_set.contains(tk) {
            plain.insert(tk.to_string(), v.clone());
        }
    }
    let mut secrets: Vec<String> = secret_set.into_iter().collect();
    secrets.sort();
    (secrets, plain)
}

pub(crate) fn is_bearer_auth_header(key: &str, val: &str) -> bool {
    if !key.trim().eq_ignore_ascii_case("authorization") {
        return false;
    }
    let trimmed = val.trim();
    trimmed.is_empty() || trimmed.to_ascii_lowercase().starts_with("bearer ")
}

pub(crate) fn partition_headers(
    srv: &MCPServerRecord,
) -> (
    Option<String>,
    HashMap<String, String>,
    HashMap<String, String>,
) {
    let mut secret_by_lower: HashMap<String, String> = HashMap::new();
    for raw_k in &srv.secret_header_keys {
        let tk = raw_k.trim();
        if !tk.is_empty() {
            secret_by_lower
                .entry(tk.to_ascii_lowercase())
                .or_insert_with(|| tk.to_string());
        }
    }
    let mut plain = HashMap::new();
    let mut secret_vals: HashMap<String, String> = HashMap::new();
    for (k, v) in sorted_pairs(&srv.headers) {
        let tk = k.trim();
        if tk.is_empty() {
            continue;
        }
        let lower = tk.to_ascii_lowercase();
        if secret_by_lower.contains_key(&lower) {
            secret_by_lower.insert(lower.clone(), tk.to_string());
            secret_vals.insert(lower, v);
        } else {
            plain.insert(tk.to_string(), v);
        }
    }
    let mut bearer_var = None;
    let mut env_headers = HashMap::new();
    let mut lowers: Vec<String> = secret_by_lower.keys().cloned().collect();
    lowers.sort();
    for lower in lowers {
        let orig_key = secret_by_lower[&lower].clone();
        let val = secret_vals.get(&lower).map(|s| s.as_str()).unwrap_or("");
        let env_var = derive_project_mcp_env_var_name(&srv.name, &orig_key);
        if bearer_var.is_none() && is_bearer_auth_header(&orig_key, val) {
            bearer_var = Some(env_var);
        } else {
            env_headers.insert(orig_key, env_var);
        }
    }
    (bearer_var, env_headers, plain)
}

fn sorted_pairs(map: &HashMap<String, String>) -> Vec<(String, String)> {
    let mut pairs: Vec<(String, String)> =
        map.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    pairs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patches_toml_preserving_comments_and_force_adopting_unmanaged() {
        let orig = r#"model = "gpt-5"
# keep this comment

[mcp_servers.docs]
command = "old-docs"
args = ["--stdio"]

[features]
fast = true
"#;
        let doc = parse_codex_toml_doc(orig);
        assert_eq!(
            doc.unmanaged_servers.get("docs"),
            Some(&UnmanagedCodexSource::Clean)
        );
        let parsed = parse_codex_unmanaged_mcp_servers(orig);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].command, "old-docs");
        assert_eq!(parsed[0].args, vec!["--stdio"]);

        let srv = MCPServerRecord {
            name: "docs".to_string(),
            transport: MCPTransport::Stdio,
            command: "npx".to_string(),
            args: vec!["-y".to_string(), "docs-mcp".to_string()],
            env: HashMap::from([
                ("API_KEY".to_string(), "super-secret".to_string()),
                ("LOG_LEVEL".to_string(), "info".to_string()),
            ]),
            secret_env_keys: vec!["API_KEY".to_string()],
            ..Default::default()
        };
        let force: HashSet<String> = ["docs".to_string()].into_iter().collect();
        let patched = patch_codex_toml_mcp(orig, &[srv], ExtensionScope::Project, &force).unwrap();
        assert!(patched.contains("# keep this comment"));
        assert!(patched.contains("[features]"));
        assert!(patched.contains(CODEX_MANAGED_MCP_BEGIN));
        assert!(!patched.contains("old-docs"));
        // Project scope must NEVER leak secret values!
        assert!(!patched.contains("super-secret"));
        assert!(patched.contains("env_vars = [\"API_KEY\"]"));
        assert!(patched.contains("LOG_LEVEL = \"info\""));
    }

    #[test]
    fn project_scope_http_uses_bearer_token_env_var_and_env_http_headers() {
        let srv = MCPServerRecord {
            name: "gitlab-api".to_string(),
            transport: MCPTransport::Http,
            url: "https://gitlab.example.com/mcp".to_string(),
            headers: HashMap::from([
                ("Authorization".to_string(), "Bearer glpat-xyz".to_string()),
                ("X-API-Key".to_string(), "k-123".to_string()),
                ("X-Env".to_string(), "staging".to_string()),
            ]),
            secret_header_keys: vec!["Authorization".to_string(), "X-API-Key".to_string()],
            ..Default::default()
        };
        let rendered = render_codex_mcp_server_toml(&srv, ExtensionScope::Project);
        assert!(!rendered.contains("glpat-xyz"));
        assert!(!rendered.contains("k-123"));
        assert!(rendered.contains("bearer_token_env_var = \"MCP_GITLAB_API_AUTHORIZATION\""));
        assert!(rendered.contains("X-API-Key = \"MCP_GITLAB_API_X_API_KEY\""));
        assert!(rendered.contains("X-Env = \"staging\""));
    }
}
