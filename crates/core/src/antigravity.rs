use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use rusqlite::types::ValueRef;
use serde::Deserialize;
use serde_json::Value;

use crate::hub_reader::open_sqlite_readonly;
use crate::models::{AgentType, ChatMessage, CoreError, SessionStatus};
use crate::time_parse::{epoch_float_to_millis, epoch_int_to_millis, parse_flexible_timestamp_ms};

/// Time window (`10 minutes`) during which an idle Antigravity session with
/// `not_fully_idle = true` is still considered active (`Running`).
pub const STALE_NOT_FULLY_IDLE_WINDOW_MS: i64 = 10 * 60 * 1000;

const MODERN_SUMMARIES_SQL: &str = "SELECT conversation_id, title, workspace_uris, status, project_id, parent_conversation_id, nesting_depth, not_fully_idle, killed, last_modified_time FROM conversation_summaries ORDER BY last_modified_time DESC LIMIT ?1";
const LEGACY_SUMMARIES_SQL: &str = "SELECT conversation_id, title, workspace_uris, status, '' AS project_id, parent_conversation_id, nesting_depth, not_fully_idle, killed, last_modified_time FROM conversation_summaries ORDER BY last_modified_time DESC LIMIT ?1";

pub(crate) const HANDOFF_START_MARKER: &str = "[AGENT_MANAGER_HANDOFF_START]";
pub(crate) const HANDOFF_END_MARKER: &str = "[AGENT_MANAGER_HANDOFF_END]";

/// Normalized top-level conversation summary loaded read-only from `conversation_summaries.db`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConversationSummary {
    pub conversation_id: String,
    pub title: String,
    pub primary_workspace_path: String,
    pub primary_project_name: String,
    pub status: SessionStatus,
    pub updated_at_ms: i64,
}

/// Decodes a JSON array of workspace `file://` URIs into normalized filesystem paths,
/// returning `(paths, primary_workspace_path, primary_project_name)`.
pub fn parse_workspace_uris(raw: &str) -> (Vec<String>, String, String) {
    if raw.trim().is_empty() {
        return (Vec::new(), String::new(), String::new());
    }
    let Ok(raw_uris) = serde_json::from_str::<Vec<String>>(raw) else {
        return (Vec::new(), String::new(), String::new());
    };
    if raw_uris.is_empty() {
        return (Vec::new(), String::new(), String::new());
    }

    let mut paths = Vec::with_capacity(raw_uris.len());
    for entry in raw_uris {
        let trimmed = entry.trim();
        if trimmed.is_empty() {
            continue;
        }
        let without_scheme = if let Some(rest) = trimmed.strip_prefix("file://") {
            rest
        } else if trimmed.contains("://") {
            continue;
        } else {
            trimmed
        };

        let decoded = percent_decode_utf8(without_scheme);
        let normalized = if decoded == "/" {
            decoded
        } else {
            decoded.trim_end_matches('/').to_string()
        };
        if !normalized.is_empty() {
            paths.push(normalized);
        }
    }

    if paths.is_empty() {
        return (Vec::new(), String::new(), String::new());
    }

    let primary_workspace_path = paths[0].clone();
    let primary_project_name = Path::new(&primary_workspace_path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_string();

    (paths, primary_workspace_path, primary_project_name)
}

/// Derives the normalized [`SessionStatus`] from Antigravity summary columns and staleness window.
pub fn derive_summary_status(
    status: &str,
    not_fully_idle: bool,
    killed: bool,
    updated_at_ms: i64,
    now_ms: i64,
) -> SessionStatus {
    if killed {
        return SessionStatus::Idle;
    }
    let status = status.trim();
    if status == "CASCADE_RUN_STATUS_RUNNING" {
        return SessionStatus::Running;
    }
    if status == "CASCADE_RUN_STATUS_IDLE"
        && not_fully_idle
        && updated_at_ms > 0
        && now_ms.saturating_sub(updated_at_ms) < STALE_NOT_FULLY_IDLE_WINDOW_MS
    {
        return SessionStatus::Running;
    }
    if status.to_ascii_uppercase().contains("ERROR") {
        return SessionStatus::Error;
    }
    SessionStatus::Idle
}

/// Loads top-level conversation summaries strictly read-only from `conversation_summaries.db`.
pub fn load_conversation_summaries(
    db_path: &Path,
    limit: usize,
    now_ms: i64,
) -> Result<Vec<ConversationSummary>, CoreError> {
    if !db_path.exists() || limit == 0 {
        return Ok(Vec::new());
    }

    let conn = open_sqlite_readonly(db_path)?;
    let mut stmt = match conn.prepare(MODERN_SUMMARIES_SQL) {
        Ok(stmt) => stmt,
        Err(err) if is_missing_summaries_table(&err) => return Ok(Vec::new()),
        Err(err) if is_missing_project_id_column(&err) => {
            match conn.prepare(LEGACY_SUMMARIES_SQL) {
                Ok(stmt) => stmt,
                Err(legacy_err) if is_missing_summaries_table(&legacy_err) => {
                    return Ok(Vec::new());
                }
                Err(legacy_err) => return Err(sqlite_err(legacy_err)),
            }
        }
        Err(err) => return Err(sqlite_err(err)),
    };

    let sql_limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut rows = stmt.query([sql_limit]).map_err(sqlite_err)?;
    let mut summaries = Vec::new();

    while let Some(row) = rows.next().map_err(sqlite_err)? {
        let conversation_id = value_to_string(row.get_ref(0).map_err(sqlite_err)?)
            .trim()
            .to_string();
        if conversation_id.is_empty() {
            continue;
        }

        let parent_conversation_id = value_to_string(row.get_ref(5).map_err(sqlite_err)?);
        let nesting_depth = value_to_i64(row.get_ref(6).map_err(sqlite_err)?);
        if !parent_conversation_id.trim().is_empty() || nesting_depth > 0 {
            continue;
        }

        let title = value_to_string(row.get_ref(1).map_err(sqlite_err)?)
            .trim()
            .to_string();
        let workspace_uris = value_to_string(row.get_ref(2).map_err(sqlite_err)?);
        let status_raw = value_to_string(row.get_ref(3).map_err(sqlite_err)?);
        let _project_id = value_to_string(row.get_ref(4).map_err(sqlite_err)?);
        let not_fully_idle = value_to_bool(row.get_ref(7).map_err(sqlite_err)?);
        let killed = value_to_bool(row.get_ref(8).map_err(sqlite_err)?);
        let updated_at_ms = value_to_timestamp_ms(row.get_ref(9).map_err(sqlite_err)?);

        let (_, primary_workspace_path, primary_project_name) =
            parse_workspace_uris(&workspace_uris);
        let status =
            derive_summary_status(&status_raw, not_fully_idle, killed, updated_at_ms, now_ms);

        summaries.push(ConversationSummary {
            conversation_id,
            title,
            primary_workspace_path,
            primary_project_name,
            status,
            updated_at_ms,
        });
    }

    // Re-sort stably in Rust because mixed SQLite text/integer timestamps may not sort uniformly.
    summaries.sort_by_key(|summary| std::cmp::Reverse(summary.updated_at_ms));
    Ok(summaries)
}

/// Parses an Antigravity `transcript.jsonl` into ordered [`ChatMessage`] items,
/// recovering truncated `content` from sibling `transcript_full.jsonl` when needed.
pub fn parse_transcript(
    transcript_path: &Path,
    session_id: &str,
) -> Result<Vec<ChatMessage>, CoreError> {
    if !transcript_path.exists() {
        return Ok(Vec::new());
    }

    let (mut parsed_lines, need_full_content) = read_compact_transcript_lines(transcript_path)?;
    if !need_full_content.is_empty() {
        apply_full_transcript_recovery(transcript_path, &need_full_content, &mut parsed_lines);
    }

    let mut by_step = BTreeMap::new();
    for pl in parsed_lines {
        if let Some((effective_step, msg)) = build_chat_message(session_id, pl) {
            by_step.insert(effective_step, msg);
        }
    }
    Ok(by_step.into_values().collect())
}

fn read_compact_transcript_lines(
    transcript_path: &Path,
) -> Result<(Vec<ParsedTranscriptLine>, HashSet<i64>), CoreError> {
    let mut need_full_content = HashSet::new();
    let mut parsed_lines = Vec::new();

    stream_transcript_steps(transcript_path, |effective_step, raw_step| {
        let step_type = raw_step.step_type.as_deref().unwrap_or("").trim();
        let source = raw_step.source.as_deref().unwrap_or("").trim();
        let is_user = source.contains("USER") || step_type == "USER_INPUT";
        if step_type == "GENERIC" || (!is_user && source == "SYSTEM") {
            return;
        }

        let raw_content = raw_step.content.as_deref().unwrap_or("");
        let truncated_fields = raw_step.truncated_field_names();
        let content_truncated = is_truncated_content(&truncated_fields, raw_content);

        if content_truncated {
            need_full_content.insert(effective_step);
        } else {
            need_full_content.remove(&effective_step);
        }

        parsed_lines.push(ParsedTranscriptLine {
            effective_step,
            source: source.to_string(),
            step_type: step_type.to_string(),
            status: raw_step.status.as_deref().unwrap_or("").trim().to_string(),
            created_at: raw_step.created_at,
            content: raw_content.to_string(),
            thinking: raw_step.thinking.unwrap_or_default(),
            model: raw_step.model.as_deref().unwrap_or("").trim().to_string(),
            tool_calls: raw_step.tool_calls,
            content_truncated,
        });
    })?;

    Ok((parsed_lines, need_full_content))
}

fn apply_full_transcript_recovery(
    transcript_path: &Path,
    need_full: &HashSet<i64>,
    parsed_lines: &mut [ParsedTranscriptLine],
) {
    let recovered = recover_full_transcript_steps(transcript_path, need_full);
    if recovered.is_empty() {
        return;
    }
    for pl in parsed_lines {
        if !pl.content_truncated || !need_full.contains(&pl.effective_step) {
            continue;
        }
        if let Some(rec) = recovered.get(&pl.effective_step) {
            // Do not overwrite a completed step with an incomplete full-log draft.
            if pl.status == "DONE" && !rec.status.is_empty() && rec.status != "DONE" {
                continue;
            }
            pl.content = rec.content.clone();
        }
    }
}

fn build_chat_message(session_id: &str, pl: ParsedTranscriptLine) -> Option<(i64, ChatMessage)> {
    let is_user = pl.source.contains("USER") || pl.step_type == "USER_INPUT";
    let (role, content) = if is_user {
        if let Some(inner) = extract_user_request(&pl.content) {
            ("user", strip_handoff_context(&inner).trim().to_string())
        } else {
            let stripped = strip_handoff_context(&pl.content);
            if stripped.contains("<SYSTEM_MESSAGE>") {
                return None;
            }
            ("user", stripped.trim().to_string())
        }
    } else if pl.source == "SYSTEM" {
        return None;
    } else {
        ("assistant", pl.content.trim().to_string())
    };

    let (tool_name, tool_args_value, tool_args) = extract_first_tool_call(pl.tool_calls.as_ref());
    let content = if content.is_empty() && !tool_name.is_empty() {
        synthesize_tool_content(&tool_name, tool_args_value.as_ref())
    } else {
        content
    };

    let thinking = pl.thinking.trim().to_string();
    if content.is_empty() && thinking.is_empty() && tool_name.is_empty() {
        return None;
    }

    let created_at_ms = pl
        .created_at
        .as_ref()
        .and_then(parse_json_timestamp_ms)
        .unwrap_or(0);

    Some((
        pl.effective_step,
        ChatMessage {
            id: format!("{session_id}-{}", pl.effective_step),
            session_id: session_id.to_string(),
            step_index: pl.effective_step,
            role: role.to_string(),
            content,
            attachments: Vec::new(),
            thinking,
            tool_name,
            tool_args,
            agent_type: Some(AgentType::Antigravity),
            model: pl.model,
            is_branch_context: false,
            created_at_ms,
        },
    ))
}

fn stream_transcript_steps<F>(path: &Path, mut on_step: F) -> Result<(), CoreError>
where
    F: FnMut(i64, RawTranscriptStep),
{
    let file = File::open(path)?;
    let mut reader = BufReader::new(file);
    let mut line_buf = Vec::new();
    let mut tracker = EffectiveStepTracker::default();

    loop {
        line_buf.clear();
        let read_bytes = reader.read_until(b'\n', &mut line_buf)?;
        if read_bytes == 0 {
            break;
        }
        let trimmed = line_buf.trim_ascii();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(raw_step) = serde_json::from_slice::<RawTranscriptStep>(trimmed) else {
            continue;
        };
        if !raw_step.has_step_signal() {
            continue;
        }
        let effective_step = tracker.next(raw_step.step_index);
        on_step(effective_step, raw_step);
    }

    Ok(())
}

#[derive(Default)]
struct EffectiveStepTracker {
    has_last: bool,
    last_raw_step: i64,
    max_effective_step: i64,
    step_offset: i64,
}

impl EffectiveStepTracker {
    fn next(&mut self, raw_step: Option<i64>) -> i64 {
        match raw_step {
            Some(raw) => {
                if self.has_last && raw < self.last_raw_step {
                    self.step_offset = self
                        .max_effective_step
                        .saturating_add(1)
                        .saturating_sub(raw);
                }
                let eff = raw.saturating_add(self.step_offset);
                self.last_raw_step = raw;
                if !self.has_last || eff > self.max_effective_step {
                    self.max_effective_step = eff;
                }
                self.has_last = true;
                eff
            }
            None => {
                let eff = if self.has_last {
                    self.max_effective_step.saturating_add(1)
                } else {
                    0
                };
                self.last_raw_step = eff.saturating_sub(self.step_offset);
                self.max_effective_step = eff;
                self.has_last = true;
                eff
            }
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawTranscriptStep {
    step_index: Option<i64>,
    source: Option<String>,
    #[serde(rename = "type")]
    step_type: Option<String>,
    status: Option<String>,
    created_at: Option<Value>,
    content: Option<String>,
    thinking: Option<String>,
    model: Option<String>,
    tool_calls: Option<Value>,
    truncated_fields: Option<Vec<Option<String>>>,
}

impl RawTranscriptStep {
    fn has_step_signal(&self) -> bool {
        self.step_index.is_some()
            || self.source.is_some()
            || self.step_type.is_some()
            || self.content.is_some()
            || self.thinking.is_some()
            || self.tool_calls.as_ref().is_some_and(|v| !v.is_null())
    }

    fn truncated_field_names(&self) -> Vec<&str> {
        self.truncated_fields
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .filter_map(|opt| opt.as_deref())
            .collect()
    }
}

struct ParsedTranscriptLine {
    effective_step: i64,
    source: String,
    step_type: String,
    status: String,
    created_at: Option<Value>,
    content: String,
    thinking: String,
    model: String,
    tool_calls: Option<Value>,
    content_truncated: bool,
}

struct RecoveredStep {
    content: String,
    status: String,
}

fn recover_full_transcript_steps(
    transcript_path: &Path,
    needed: &HashSet<i64>,
) -> BTreeMap<i64, RecoveredStep> {
    let mut recovered = BTreeMap::new();
    if needed.is_empty() {
        return recovered;
    }

    let Some(full_path) = sibling_full_transcript_path(transcript_path) else {
        return recovered;
    };
    if !full_path.exists() {
        return recovered;
    }

    let _ = stream_transcript_steps(&full_path, |eff, step| {
        if needed.contains(&eff)
            && let Some(content) = step.content
            && !content.is_empty()
        {
            recovered.insert(
                eff,
                RecoveredStep {
                    content,
                    status: step.status.as_deref().unwrap_or("").trim().to_string(),
                },
            );
        }
    });

    recovered
}

fn sibling_full_transcript_path(transcript_path: &Path) -> Option<PathBuf> {
    if transcript_path
        .file_name()
        .is_some_and(|name| name == "transcript_full.jsonl")
    {
        return None;
    }
    let dir = transcript_path.parent()?;
    let full_path = dir.join("transcript_full.jsonl");
    if full_path == transcript_path {
        return None;
    }
    Some(full_path)
}

fn is_truncated_content(truncated_fields: &[&str], content: &str) -> bool {
    if truncated_fields
        .iter()
        .any(|field| field.trim() == "content")
    {
        return true;
    }
    contains_truncated_marker(content)
}

fn contains_truncated_marker(content: &str) -> bool {
    const PREFIX: &str = "<truncated ";
    const SUFFIX: &str = " bytes>";
    let mut rest = content;
    while let Some(pos) = rest.find(PREFIX) {
        let after_prefix = &rest[pos + PREFIX.len()..];
        let digits = after_prefix
            .bytes()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if digits > 0 && after_prefix[digits..].starts_with(SUFFIX) {
            return true;
        }
        rest = &rest[pos + PREFIX.len()..];
    }
    false
}

fn extract_user_request(raw: &str) -> Option<String> {
    const START_TAG: &str = "<USER_REQUEST>";
    const END_TAG: &str = "</USER_REQUEST>";
    let start = raw.find(START_TAG)?;
    let inner_start = start + START_TAG.len();
    let rel_end = raw[inner_start..].find(END_TAG)?;
    Some(raw[inner_start..inner_start + rel_end].trim().to_string())
}

pub(crate) fn strip_handoff_context(text: &str) -> &str {
    let trimmed_left = text.trim_start_matches([' ', '\t', '\r', '\n']);
    let Some(rest) = trimmed_left.strip_prefix(HANDOFF_START_MARKER) else {
        return text;
    };
    let Some(end_idx) = rest.find(HANDOFF_END_MARKER) else {
        return text;
    };
    let mut after = &rest[end_idx + HANDOFF_END_MARKER.len()..];
    while let Some(nl) = after.find('\n') {
        if after[..nl].trim().is_empty() {
            after = &after[nl + 1..];
        } else {
            return after;
        }
    }
    if after.trim().is_empty() { "" } else { after }
}

fn extract_first_tool_call(raw: Option<&Value>) -> (String, Option<Value>, String) {
    let Some(arr) = raw.and_then(Value::as_array) else {
        return (String::new(), None, String::new());
    };

    for item in arr {
        let Some(obj) = item.as_object() else {
            continue;
        };

        let (name_raw, args_raw) =
            if let Some(func) = obj.get("function").and_then(Value::as_object) {
                (
                    func.get("name").and_then(Value::as_str),
                    func.get("arguments").or_else(|| func.get("args")),
                )
            } else {
                (
                    obj.get("name").and_then(Value::as_str),
                    obj.get("args").or_else(|| obj.get("arguments")),
                )
            };

        let name = name_raw.unwrap_or("").trim();
        if name.is_empty() {
            continue;
        }

        let normalized_args = normalize_tool_args(args_raw);
        let serialized_args = normalized_args
            .as_ref()
            .and_then(|v| serde_json::to_string(v).ok())
            .unwrap_or_default();

        return (name.to_string(), normalized_args, serialized_args);
    }

    (String::new(), None, String::new())
}

fn normalize_tool_args(raw: Option<&Value>) -> Option<Value> {
    let val = raw?;
    match val {
        Value::Null => None,
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return None;
            }
            serde_json::from_str::<Value>(trimmed)
                .ok()
                .filter(|v| !v.is_null())
                .or_else(|| Some(Value::String(s.clone())))
        }
        other => Some(other.clone()),
    }
}

fn synthesize_tool_content(tool_name: &str, args: Option<&Value>) -> String {
    if let Some(obj) = args.and_then(Value::as_object) {
        if let Some(cmd) = obj
            .get("CommandLine")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return format!("Running command: {cmd}");
        }
        if let Some(path) = obj
            .get("Path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return format!("{tool_name}: {}", path_basename(path));
        }
    }
    format!("Tool: {tool_name}")
}

fn path_basename(raw_path: &str) -> &str {
    if raw_path == "/" {
        return "/";
    }
    Path::new(raw_path)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(raw_path)
}

fn parse_json_timestamp_ms(val: &Value) -> Option<i64> {
    match val {
        Value::String(raw) => parse_flexible_timestamp_ms(raw),
        Value::Number(num) => num
            .as_i64()
            .and_then(epoch_int_to_millis)
            .or_else(|| {
                num.as_u64()
                    .and_then(|u| i64::try_from(u).ok())
                    .and_then(epoch_int_to_millis)
            })
            .or_else(|| num.as_f64().and_then(epoch_float_to_millis)),
        _ => None,
    }
}

fn percent_decode_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'%' {
            let start = i;
            let mut decoded = Vec::new();
            while i + 2 < bytes.len() && bytes[i] == b'%' {
                let Some(byte) = decode_hex_byte(bytes[i + 1], bytes[i + 2]) else {
                    break;
                };
                decoded.push(byte);
                i += 3;
            }
            if !decoded.is_empty() {
                match std::str::from_utf8(&decoded) {
                    Ok(text) => out.push_str(text),
                    Err(_) => out.push_str(&input[start..i]),
                }
                continue;
            }
            out.push('%');
            i += 1;
            continue;
        }
        if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }

    out
}

fn decode_hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_hex_byte(hi: u8, lo: u8) -> Option<u8> {
    Some((decode_hex_nibble(hi)? << 4) | decode_hex_nibble(lo)?)
}

fn value_to_string(val: ValueRef<'_>) -> String {
    match val {
        ValueRef::Null => String::new(),
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => {
            String::from_utf8_lossy(bytes).into_owned()
        }
        ValueRef::Integer(n) => n.to_string(),
        ValueRef::Real(f) => f.to_string(),
    }
}

fn value_to_i64(val: ValueRef<'_>) -> i64 {
    match val {
        ValueRef::Null | ValueRef::Blob(_) => 0,
        ValueRef::Integer(n) => n,
        ValueRef::Real(f) => {
            if f.is_finite() {
                f as i64
            } else {
                0
            }
        }
        ValueRef::Text(bytes) => std::str::from_utf8(bytes)
            .ok()
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(0),
    }
}

fn value_to_bool(val: ValueRef<'_>) -> bool {
    match val {
        ValueRef::Null | ValueRef::Blob(_) => false,
        ValueRef::Integer(n) => n != 0,
        ValueRef::Real(f) => f.is_finite() && f != 0.0,
        ValueRef::Text(bytes) => std::str::from_utf8(bytes)
            .map(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
            .unwrap_or(false),
    }
}

fn value_to_timestamp_ms(val: ValueRef<'_>) -> i64 {
    match val {
        ValueRef::Null | ValueRef::Blob(_) => 0,
        ValueRef::Integer(n) => epoch_int_to_millis(n).unwrap_or(0),
        ValueRef::Real(f) => epoch_float_to_millis(f).unwrap_or(0),
        ValueRef::Text(bytes) => std::str::from_utf8(bytes)
            .ok()
            .and_then(parse_flexible_timestamp_ms)
            .unwrap_or(0),
    }
}

fn is_missing_summaries_table(err: &rusqlite::Error) -> bool {
    err.to_string()
        .to_ascii_lowercase()
        .contains("no such table: conversation_summaries")
}

fn is_missing_project_id_column(err: &rusqlite::Error) -> bool {
    err.to_string()
        .to_ascii_lowercase()
        .contains("no such column: project_id")
}

fn sqlite_err(err: rusqlite::Error) -> CoreError {
    CoreError::Sqlite(err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{AgentType, SessionStatus};
    use rusqlite::Connection;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "agent-desk-antigravity-{}-{}-{}",
                std::process::id(),
                seq,
                label
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self { path: dir }
        }

        fn path(&self) -> &std::path::Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn parse_workspace_uris_decodes_file_urls_and_percent_encoding() {
        let (paths, primary, project) =
            parse_workspace_uris(r#"["file:///Users/dev/My%20Project/"]"#);
        assert_eq!(paths, vec!["/Users/dev/My Project"]);
        assert_eq!(primary, "/Users/dev/My Project");
        assert_eq!(project, "My Project");

        let (utf8_paths, utf8_primary, utf8_project) = parse_workspace_uris(
            r#"["https://example.com/skip", "file:///Users/dev/Caf%C3%A9%20App/"]"#,
        );
        assert_eq!(utf8_paths, vec!["/Users/dev/Café App"]);
        assert_eq!(utf8_primary, "/Users/dev/Café App");
        assert_eq!(utf8_project, "Café App");

        let (bad_pct, bad_primary, bad_project) =
            parse_workspace_uris(r#"["file:///Users/dev/100%ZZdone/"]"#);
        assert_eq!(bad_pct, vec!["/Users/dev/100%ZZdone"]);
        assert_eq!(bad_primary, "/Users/dev/100%ZZdone");
        assert_eq!(bad_project, "100%ZZdone");

        let (root_paths, root_primary, root_project) = parse_workspace_uris(r#"["file:///"]"#);
        assert_eq!(root_paths, vec!["/"]);
        assert_eq!(root_primary, "/");
        assert_eq!(root_project, "");

        assert_eq!(
            parse_workspace_uris(""),
            (vec![], String::new(), String::new())
        );
        assert_eq!(
            parse_workspace_uris("[]"),
            (vec![], String::new(), String::new())
        );
        assert_eq!(
            parse_workspace_uris("{invalid"),
            (vec![], String::new(), String::new())
        );
    }

    #[test]
    fn derive_summary_status_matches_go_rules_and_stale_window() {
        let now_ms: i64 = 1_796_816_000_000;
        let five_min = 5 * 60 * 1000;
        let ten_min = STALE_NOT_FULLY_IDLE_WINDOW_MS;
        let eleven_min = 11 * 60 * 1000;

        assert_eq!(
            derive_summary_status("CASCADE_RUN_STATUS_RUNNING", true, true, now_ms, now_ms),
            SessionStatus::Idle
        );
        assert_eq!(
            derive_summary_status("CASCADE_RUN_STATUS_RUNNING", false, false, now_ms, now_ms),
            SessionStatus::Running
        );
        assert_eq!(
            derive_summary_status(
                "CASCADE_RUN_STATUS_IDLE",
                true,
                false,
                now_ms - five_min,
                now_ms
            ),
            SessionStatus::Running
        );
        assert_eq!(
            derive_summary_status(
                "CASCADE_RUN_STATUS_IDLE",
                true,
                false,
                now_ms - ten_min,
                now_ms
            ),
            SessionStatus::Idle
        );
        assert_eq!(
            derive_summary_status(
                "CASCADE_RUN_STATUS_IDLE",
                true,
                false,
                now_ms - eleven_min,
                now_ms
            ),
            SessionStatus::Idle
        );
        assert_eq!(
            derive_summary_status("CASCADE_RUN_STATUS_ERROR", false, false, now_ms, now_ms),
            SessionStatus::Error
        );
        assert_eq!(
            derive_summary_status("CASCADE_RUN_STATUS_IDLE", false, false, now_ms, now_ms),
            SessionStatus::Idle
        );
    }

    #[test]
    fn load_conversation_summaries_supports_modern_and_legacy_schema_and_filters_subagents() {
        let dir = TempDir::new("summaries");
        let now_ms: i64 = 1_796_816_200_000;

        // Missing DB and zero limit return empty gracefully.
        let missing = dir.path().join("missing.db");
        assert!(
            load_conversation_summaries(&missing, 300, now_ms)
                .unwrap()
                .is_empty()
        );

        // Modern schema with project_id.
        let modern_db = dir.path().join("modern.db");
        {
            let conn = Connection::open(&modern_db).unwrap();
            conn.execute_batch(
                "CREATE TABLE conversation_summaries (
                    conversation_id TEXT PRIMARY KEY,
                    title TEXT,
                    workspace_uris TEXT,
                    status TEXT,
                    project_id TEXT,
                    parent_conversation_id TEXT,
                    nesting_depth INTEGER,
                    not_fully_idle INTEGER,
                    killed INTEGER,
                    last_modified_time
                );",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                (
                    "c1",
                    "First Task",
                    r#"["file:///Users/dev/proj-a/"]"#,
                    "CASCADE_RUN_STATUS_RUNNING",
                    "proj-uuid-1",
                    "",
                    0_i64,
                    1_i64,
                    0_i64,
                    1_796_815_800_i64,
                ),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                (
                    "c2",
                    "Newest Task",
                    r#"["file:///Users/dev/My%20Repo"]"#,
                    "CASCADE_RUN_STATUS_IDLE",
                    "proj-uuid-2",
                    "",
                    0_i64,
                    "true",
                    "0",
                    "2026-12-09T11:35:00Z",
                ),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                (
                    "c_killed",
                    "Killed Task",
                    "[]",
                    "CASCADE_RUN_STATUS_RUNNING",
                    "",
                    "",
                    0_i64,
                    1_i64,
                    1_i64,
                    1_796_815_700_000_i64,
                ),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                (
                    "sub-parent",
                    "Sub With Parent",
                    "[]",
                    "CASCADE_RUN_STATUS_RUNNING",
                    "",
                    "p1",
                    0_i64,
                    0_i64,
                    0_i64,
                    1_796_815_900_000_i64,
                ),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                (
                    "sub-depth",
                    "Sub With Depth",
                    "[]",
                    "CASCADE_RUN_STATUS_IDLE",
                    "",
                    "",
                    1_i64,
                    0_i64,
                    0_i64,
                    1_796_815_950_000_i64,
                ),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                (
                    "   ",
                    "Blank ID",
                    "[]",
                    "CASCADE_RUN_STATUS_IDLE",
                    "",
                    "",
                    0_i64,
                    0_i64,
                    0_i64,
                    1_796_815_999_000_i64,
                ),
            )
            .unwrap();
        }

        assert!(
            load_conversation_summaries(&modern_db, 0, now_ms)
                .unwrap()
                .is_empty()
        );

        let modern = load_conversation_summaries(&modern_db, 300, now_ms).unwrap();
        assert_eq!(modern.len(), 3);
        assert_eq!(modern[0].conversation_id, "c2");
        assert_eq!(modern[0].title, "Newest Task");
        assert_eq!(modern[0].primary_workspace_path, "/Users/dev/My Repo");
        assert_eq!(modern[0].primary_project_name, "My Repo");
        // not_fully_idle = "true" and updated_at_ms is within the 10-minute stale window.
        assert_eq!(modern[0].status, SessionStatus::Running);
        assert_eq!(modern[0].updated_at_ms, 1_796_816_100_000);

        assert_eq!(modern[1].conversation_id, "c1");
        assert_eq!(modern[1].primary_project_name, "proj-a");
        assert_eq!(modern[1].status, SessionStatus::Running);
        assert_eq!(modern[1].updated_at_ms, 1_796_815_800_000);

        assert_eq!(modern[2].conversation_id, "c_killed");
        assert_eq!(modern[2].status, SessionStatus::Idle);
        assert_eq!(modern[2].updated_at_ms, 1_796_815_700_000);

        let limited = load_conversation_summaries(&modern_db, 1, now_ms).unwrap();
        assert_eq!(limited.len(), 1);
        assert_eq!(limited[0].conversation_id, "c2");

        // Legacy schema without project_id column.
        let legacy_db = dir.path().join("legacy.db");
        {
            let conn = Connection::open(&legacy_db).unwrap();
            conn.execute_batch(
                "CREATE TABLE conversation_summaries (
                    conversation_id TEXT PRIMARY KEY,
                    title TEXT,
                    workspace_uris TEXT,
                    status TEXT,
                    parent_conversation_id TEXT,
                    nesting_depth INTEGER,
                    not_fully_idle INTEGER,
                    killed INTEGER,
                    last_modified_time INTEGER
                );
                INSERT INTO conversation_summaries VALUES
                    ('leg1', 'Legacy Top', '[\"file:///tmp/legacy-proj\"]', 'CASCADE_RUN_STATUS_IDLE', '', 0, 1, 0, 1796815800000),
                    ('leg-sub', 'Legacy Sub', '[]', 'CASCADE_RUN_STATUS_IDLE', 'p1', 1, 0, 0, 1796815900000);",
            )
            .unwrap();
        }

        let legacy = load_conversation_summaries(&legacy_db, 300, now_ms).unwrap();
        assert_eq!(legacy.len(), 1);
        assert_eq!(legacy[0].conversation_id, "leg1");
        assert_eq!(legacy[0].primary_workspace_path, "/tmp/legacy-proj");
        assert_eq!(legacy[0].primary_project_name, "legacy-proj");
        assert_eq!(legacy[0].status, SessionStatus::Running);

        // SQLite DB without conversation_summaries table returns empty.
        let no_table_db = dir.path().join("no_table.db");
        {
            let conn = Connection::open(&no_table_db).unwrap();
            conn.execute_batch("CREATE TABLE other (id TEXT);").unwrap();
        }
        assert!(
            load_conversation_summaries(&no_table_db, 300, now_ms)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn parse_transcript_handles_user_request_step_reset_truncation_recovery_and_tools() {
        let dir = TempDir::new("transcript");
        let transcript_path = dir.path().join("transcript.jsonl");
        let full_path = dir.path().join("transcript_full.jsonl");

        let compact = [
            r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-12-09T11:30:00Z","content":"prefix\n<USER_REQUEST>\n  hello world  \n</USER_REQUEST>"}"#,
            r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-12-09T11:30:05Z","thinking":"checking code","content":"partial...\n<truncated 20 bytes>","truncated_fields":["content"],"tool_calls":[{"name":"read_file","args":{"Path":"/tmp/foo.rs"}}]}"#,
            r#"{"step_index":3,"source":"MODEL","type":"GENERIC","content":"internal generic note"}"#,
            r#"{"step_index":4,"source":"SYSTEM","type":"SYSTEM_MESSAGE","content":"internal system note"}"#,
            r#"{"step_index":5,"source":"USER","type":"USER_INPUT","content":"<SYSTEM_MESSAGE>hidden prompt</SYSTEM_MESSAGE>"}"#,
            r#"{"step_index":0,"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-12-09T11:30:10Z","content":"post-reset answer"}"#,
        ]
        .join("\n");

        let full = [
            r#"{"step_index":1,"content":"unused"}"#,
            r#"{"step_index":2,"content":"full recovered answer"}"#,
            r#"{"step_index":3,"content":"generic"}"#,
            r#"{"step_index":4,"content":"sys"}"#,
            r#"{"step_index":5,"content":"sys user"}"#,
            r#"{"step_index":0,"content":"post-reset answer"}"#,
        ]
        .join("\n");

        std::fs::write(&transcript_path, compact).unwrap();
        std::fs::write(&full_path, full).unwrap();

        let msgs = parse_transcript(&transcript_path, "sess-1").unwrap();
        assert_eq!(msgs.len(), 3);

        assert_eq!(msgs[0].id, "sess-1-1");
        assert_eq!(msgs[0].session_id, "sess-1");
        assert_eq!(msgs[0].step_index, 1);
        assert_eq!(msgs[0].role, "user");
        assert_eq!(msgs[0].content, "hello world");
        assert_eq!(msgs[0].agent_type, Some(AgentType::Antigravity));
        assert_eq!(msgs[0].created_at_ms, 1_796_815_800_000);

        assert_eq!(msgs[1].id, "sess-1-2");
        assert_eq!(msgs[1].step_index, 2);
        assert_eq!(msgs[1].role, "assistant");
        assert_eq!(msgs[1].thinking, "checking code");
        assert_eq!(msgs[1].content, "full recovered answer");
        assert_eq!(msgs[1].tool_name, "read_file");
        assert_eq!(msgs[1].tool_args, r#"{"Path":"/tmp/foo.rs"}"#);
        assert_eq!(msgs[1].agent_type, Some(AgentType::Antigravity));

        // Raw step_index 0 after step 5 -> effective step 6 (never overwrites 1 or 2).
        assert_eq!(msgs[2].id, "sess-1-6");
        assert_eq!(msgs[2].step_index, 6);
        assert_eq!(msgs[2].role, "assistant");
        assert_eq!(msgs[2].content, "post-reset answer");
    }

    #[test]
    fn parse_transcript_handles_function_tools_fallbacks_missing_steps_and_malformed_lines() {
        let dir = TempDir::new("transcript-edge");
        let missing = dir.path().join("missing.jsonl");
        assert!(parse_transcript(&missing, "sess-x").unwrap().is_empty());

        let transcript_path = dir.path().join("transcript.jsonl");
        let lines = [
            "",
            "{malformed json",
            r#"{"type":"USER_INPUT","content":"first without step_index"}"#,
            r#"{"type":"PLANNER_RESPONSE","content":"","tool_calls":[{"name":"run_command","args":{"CommandLine":"cargo test"}}]}"#,
            r#"{"step_index":2,"type":"PLANNER_RESPONSE","content":"","tool_calls":[{"function":{"name":"write_file","arguments":"{\"Path\":\"/tmp/out.txt\"}"}}]}"#,
            r#"{"step_index":3,"type":"PLANNER_RESPONSE","content":"draft step 3"}"#,
            r#"{"step_index":3,"type":"PLANNER_RESPONSE","content":"final step 3","tool_calls":[{"function":{"name":"ping","arguments":{}}}]}"#,
            r#"{"step_index":4,"type":"PLANNER_RESPONSE","content":"","tool_calls":[{"function":{"name":"ping","arguments":{}}}]}"#,
            r#"{"step_index":5,"type":"PLANNER_RESPONSE","content":"   ","thinking":"  "}"#,
        ]
        .join("\n");
        std::fs::write(&transcript_path, lines).unwrap();

        let msgs = parse_transcript(&transcript_path, "sess-edge").unwrap();
        assert_eq!(msgs.len(), 5);

        assert_eq!(msgs[0].step_index, 0);
        assert_eq!(msgs[0].role, "user");
        assert_eq!(msgs[0].content, "first without step_index");

        assert_eq!(msgs[1].step_index, 1);
        assert_eq!(msgs[1].role, "assistant");
        assert_eq!(msgs[1].tool_name, "run_command");
        assert_eq!(msgs[1].content, "Running command: cargo test");

        // OpenAI-style function.arguments JSON string + Path basename fallback.
        assert_eq!(msgs[2].step_index, 2);
        assert_eq!(msgs[2].tool_name, "write_file");
        assert_eq!(msgs[2].tool_args, r#"{"Path":"/tmp/out.txt"}"#);
        assert_eq!(msgs[2].content, "write_file: out.txt");

        // Later update to step 3 wins.
        assert_eq!(msgs[3].step_index, 3);
        assert_eq!(msgs[3].content, "final step 3");
        assert_eq!(msgs[3].tool_name, "ping");
        assert_eq!(msgs[3].tool_args, "{}");

        // Fallback "Tool: <tool_name>" when no CommandLine or Path arg.
        assert_eq!(msgs[4].step_index, 4);
        assert_eq!(msgs[4].tool_name, "ping");
        assert_eq!(msgs[4].content, "Tool: ping");
    }

    #[test]
    fn parse_transcript_ignores_self_recovery_and_does_not_downgrade_done_steps() {
        let dir = TempDir::new("transcript-guard");
        let transcript_path = dir.path().join("transcript.jsonl");
        let full_path = dir.path().join("transcript_full.jsonl");

        let compact = [
            r#"{"step_index":1,"type":"PLANNER_RESPONSE","status":"DONE","content":"done compact <truncated 12 bytes>","truncated_fields":["content"]}"#,
            r#"{"step_index":2,"type":"PLANNER_RESPONSE","status":"DONE","content":"inline <truncated 5 bytes>"}"#,
        ]
        .join("\n");
        let full = [
            r#"{"step_index":1,"status":"RUNNING","content":"incomplete draft in full log"}"#,
            r#"{"step_index":2,"status":"DONE","content":"full done content"}"#,
        ]
        .join("\n");

        std::fs::write(&transcript_path, compact).unwrap();
        std::fs::write(&full_path, full).unwrap();

        let msgs = parse_transcript(&transcript_path, "sess-guard").unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].content, "done compact <truncated 12 bytes>");
        assert_eq!(msgs[1].content, "full done content");

        // Passing transcript_full.jsonl itself does not recurse or fail.
        let self_msgs = parse_transcript(&full_path, "sess-full").unwrap();
        assert_eq!(self_msgs.len(), 2);
    }
}
