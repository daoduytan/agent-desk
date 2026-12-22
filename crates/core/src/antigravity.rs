use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use rusqlite::types::ValueRef;
use serde::Deserialize;
use serde_json::Value;

use crate::hub_reader::open_sqlite_readonly;
use crate::models::{AgentType, ChatMessage, CoreError, SessionStatus, SpawnedSubagentRef};
use crate::time_parse::{epoch_float_to_millis, epoch_int_to_millis, parse_flexible_timestamp_ms};

/// Time window (`10 minutes`) during which an idle Antigravity session with
/// `not_fully_idle = true` is still considered active (`Running`).
pub const STALE_NOT_FULLY_IDLE_WINDOW_MS: i64 = 10 * 60 * 1000;

/// Maximum number of subagent rows loaded per refresh from `conversation_summaries.db`.
pub const DEFAULT_SUBAGENT_SUMMARY_LIMIT: usize = 1000;

pub(crate) const MAX_SUBAGENT_LINEAGE_DEPTH: usize = 10;
const MAX_SYSTEM_TASK_CHARS: usize = 800;
const MAX_ACTIVITY_CHARS: usize = 90;
const MAX_SUMMARY_CHARS: usize = 120;
const PREVIEW_TAIL_BYTES: u64 = 64 * 1024;
const MAX_PREVIEW_CACHE_ENTRIES: usize = 2048;

const MODERN_TOP_LEVEL_SUMMARIES_SQL: &str = "SELECT conversation_id, title, workspace_uris, status, project_id, parent_conversation_id, nesting_depth, not_fully_idle, killed, last_modified_time FROM conversation_summaries WHERE COALESCE(TRIM(parent_conversation_id), '') = '' AND COALESCE(nesting_depth, 0) <= 0 ORDER BY last_modified_time DESC LIMIT ?1";
const LEGACY_TOP_LEVEL_SUMMARIES_SQL: &str = "SELECT conversation_id, title, workspace_uris, status, '' AS project_id, parent_conversation_id, nesting_depth, not_fully_idle, killed, last_modified_time FROM conversation_summaries WHERE COALESCE(TRIM(parent_conversation_id), '') = '' AND COALESCE(nesting_depth, 0) <= 0 ORDER BY last_modified_time DESC LIMIT ?1";
const MODERN_SUBAGENT_SUMMARIES_SQL: &str = "SELECT conversation_id, title, workspace_uris, status, project_id, parent_conversation_id, nesting_depth, not_fully_idle, killed, last_modified_time FROM conversation_summaries WHERE COALESCE(TRIM(parent_conversation_id), '') != '' OR COALESCE(nesting_depth, 0) > 0 ORDER BY last_modified_time DESC LIMIT ?1";
const LEGACY_SUBAGENT_SUMMARIES_SQL: &str = "SELECT conversation_id, title, workspace_uris, status, '' AS project_id, parent_conversation_id, nesting_depth, not_fully_idle, killed, last_modified_time FROM conversation_summaries WHERE COALESCE(TRIM(parent_conversation_id), '') != '' OR COALESCE(nesting_depth, 0) > 0 ORDER BY last_modified_time DESC LIMIT ?1";
const MODERN_SINGLE_SUMMARY_SQL: &str = "SELECT conversation_id, title, workspace_uris, status, project_id, parent_conversation_id, nesting_depth, not_fully_idle, killed, last_modified_time FROM conversation_summaries WHERE conversation_id = ?1 LIMIT 1";
const LEGACY_SINGLE_SUMMARY_SQL: &str = "SELECT conversation_id, title, workspace_uris, status, '' AS project_id, parent_conversation_id, nesting_depth, not_fully_idle, killed, last_modified_time FROM conversation_summaries WHERE conversation_id = ?1 LIMIT 1";
const LINEAGE_LOOKUP_SQL: &str = "SELECT parent_conversation_id, nesting_depth, title FROM conversation_summaries WHERE conversation_id = ?1 LIMIT 1";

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
    pub raw_status_running: bool,
    pub waiting_subagents_hint: bool,
}

/// Raw subagent row loaded read-only from `conversation_summaries.db`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawSubagentSummary {
    pub conversation_id: String,
    pub parent_conversation_id: String,
    pub nesting_depth: usize,
    pub title: String,
    pub status: String,
    pub updated_at_ms: i64,
    pub derived_status: SessionStatus,
    pub not_fully_idle: bool,
}

/// Combined top-level and subagent summary rows read in a single read-only pass.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AntigravitySummariesBundle {
    pub top_level: Vec<ConversationSummary>,
    pub subagents: Vec<RawSubagentSummary>,
}

/// Resolved parent lineage for a runtime subagent in `conversation_summaries.db`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentLineage {
    pub root_parent_id: String,
    pub parent_id: String,
    pub nesting_depth: usize,
    pub summary_title: String,
}

/// Subagent display name, role, and launch position extracted from a parent session's transcript tool calls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubagentHint {
    pub name: String,
    pub role: String,
    pub step_index: i64,
    pub spawn_order: usize,
}

/// Returns `true` when `tool_name` and `args` represent a subagent launch call
/// (`invoke_subagent` or `swarm(action="add")`).
pub fn is_subagent_launch_tool_call(tool_name: &str, args: Option<&Value>) -> bool {
    let lower = tool_name.trim().to_ascii_lowercase();
    lower == "invoke_subagent"
        || (lower == "swarm" && clean_tool_arg_str(args, "action").eq_ignore_ascii_case("add"))
}

/// Parsed subagent transcript messages alongside latest turn `summary` and `activity`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SubagentTranscriptDetails {
    pub messages: Vec<ChatMessage>,
    pub summary: String,
    pub activity: String,
}

/// Lightweight preview (`summary` + current turn `activity`) extracted from an Antigravity transcript.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TranscriptPreview {
    pub summary: String,
    pub activity: String,
}

#[derive(Debug, Clone)]
struct CachedTranscriptPreview {
    file_len: u64,
    modified_ns: u128,
    preview: TranscriptPreview,
}

fn transcript_preview_cache() -> &'static Mutex<HashMap<PathBuf, CachedTranscriptPreview>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedTranscriptPreview>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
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
    Ok(load_conversation_summaries_and_subagents(db_path, limit, 0, now_ms)?.top_level)
}

/// Loads both top-level conversations and runtime subagent summaries in a single
/// read-only connection to `conversation_summaries.db`.
pub fn load_conversation_summaries_and_subagents(
    db_path: &Path,
    top_level_limit: usize,
    subagent_limit: usize,
    now_ms: i64,
) -> Result<AntigravitySummariesBundle, CoreError> {
    if !db_path.exists() || (top_level_limit == 0 && subagent_limit == 0) {
        return Ok(AntigravitySummariesBundle::default());
    }

    let conn = open_sqlite_readonly(db_path)?;
    let mut top_level = if top_level_limit > 0 {
        query_top_level_summaries(&conn, top_level_limit, now_ms)?
    } else {
        Vec::new()
    };
    let mut subagents = if subagent_limit > 0 {
        query_subagent_summaries(&conn, subagent_limit, now_ms)?
    } else {
        Vec::new()
    };

    // Re-sort stably in Rust because mixed SQLite text/integer timestamps may not sort uniformly.
    top_level.sort_by_key(|summary| std::cmp::Reverse(summary.updated_at_ms));
    subagents.sort_by_key(|summary| std::cmp::Reverse(summary.updated_at_ms));

    Ok(AntigravitySummariesBundle {
        top_level,
        subagents,
    })
}

fn prepare_summaries_stmt<'conn>(
    conn: &'conn rusqlite::Connection,
    modern_sql: &str,
    legacy_sql: &str,
) -> Result<Option<rusqlite::Statement<'conn>>, CoreError> {
    match conn.prepare(modern_sql) {
        Ok(stmt) => Ok(Some(stmt)),
        Err(err) if is_missing_summaries_table(&err) => Ok(None),
        Err(err) if is_missing_project_id_column(&err) => match conn.prepare(legacy_sql) {
            Ok(stmt) => Ok(Some(stmt)),
            Err(legacy_err) if is_missing_summaries_table(&legacy_err) => Ok(None),
            Err(legacy_err) => Err(sqlite_err(legacy_err)),
        },
        Err(err) => Err(sqlite_err(err)),
    }
}

struct SummaryDbRow {
    conversation_id: String,
    title: String,
    workspace_uris: String,
    status_raw: String,
    parent_conversation_id: String,
    nesting_depth: i64,
    not_fully_idle: bool,
    killed: bool,
    updated_at_ms: i64,
}

fn read_summary_db_row(row: &rusqlite::Row<'_>) -> Result<Option<SummaryDbRow>, CoreError> {
    let conversation_id = value_to_string(row.get_ref(0).map_err(sqlite_err)?)
        .trim()
        .to_string();
    if conversation_id.is_empty() {
        return Ok(None);
    }
    let title = value_to_string(row.get_ref(1).map_err(sqlite_err)?)
        .trim()
        .to_string();
    let workspace_uris = value_to_string(row.get_ref(2).map_err(sqlite_err)?);
    let status_raw = value_to_string(row.get_ref(3).map_err(sqlite_err)?);
    let _project_id = value_to_string(row.get_ref(4).map_err(sqlite_err)?);
    let parent_conversation_id = value_to_string(row.get_ref(5).map_err(sqlite_err)?)
        .trim()
        .to_string();
    let nesting_depth = value_to_i64(row.get_ref(6).map_err(sqlite_err)?);
    let not_fully_idle = value_to_bool(row.get_ref(7).map_err(sqlite_err)?);
    let killed = value_to_bool(row.get_ref(8).map_err(sqlite_err)?);
    let updated_at_ms = value_to_timestamp_ms(row.get_ref(9).map_err(sqlite_err)?);

    Ok(Some(SummaryDbRow {
        conversation_id,
        title,
        workspace_uris,
        status_raw,
        parent_conversation_id,
        nesting_depth,
        not_fully_idle,
        killed,
        updated_at_ms,
    }))
}

fn query_top_level_summaries(
    conn: &rusqlite::Connection,
    limit: usize,
    now_ms: i64,
) -> Result<Vec<ConversationSummary>, CoreError> {
    let Some(mut stmt) = prepare_summaries_stmt(
        conn,
        MODERN_TOP_LEVEL_SUMMARIES_SQL,
        LEGACY_TOP_LEVEL_SUMMARIES_SQL,
    )?
    else {
        return Ok(Vec::new());
    };

    let sql_limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut rows = stmt.query([sql_limit]).map_err(sqlite_err)?;
    let mut summaries = Vec::new();

    while let Some(row) = rows.next().map_err(sqlite_err)? {
        let Some(rec) = read_summary_db_row(row)? else {
            continue;
        };
        if !rec.parent_conversation_id.is_empty() || rec.nesting_depth > 0 {
            continue;
        }
        let (_, primary_workspace_path, primary_project_name) =
            parse_workspace_uris(&rec.workspace_uris);
        let status = derive_summary_status(
            &rec.status_raw,
            rec.not_fully_idle,
            rec.killed,
            rec.updated_at_ms,
            now_ms,
        );
        let trimmed_status = rec.status_raw.trim();
        let raw_status_running = !rec.killed && trimmed_status == "CASCADE_RUN_STATUS_RUNNING";
        let waiting_subagents_hint = !rec.killed
            && trimmed_status == "CASCADE_RUN_STATUS_IDLE"
            && rec.not_fully_idle
            && rec.updated_at_ms > 0
            && now_ms.saturating_sub(rec.updated_at_ms) < STALE_NOT_FULLY_IDLE_WINDOW_MS;

        summaries.push(ConversationSummary {
            conversation_id: rec.conversation_id,
            title: rec.title,
            primary_workspace_path,
            primary_project_name,
            status,
            updated_at_ms: rec.updated_at_ms,
            raw_status_running,
            waiting_subagents_hint,
        });
    }

    Ok(summaries)
}

fn query_subagent_summaries(
    conn: &rusqlite::Connection,
    limit: usize,
    now_ms: i64,
) -> Result<Vec<RawSubagentSummary>, CoreError> {
    let Some(mut stmt) = prepare_summaries_stmt(
        conn,
        MODERN_SUBAGENT_SUMMARIES_SQL,
        LEGACY_SUBAGENT_SUMMARIES_SQL,
    )?
    else {
        return Ok(Vec::new());
    };

    let sql_limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let mut rows = stmt.query([sql_limit]).map_err(sqlite_err)?;
    let mut subagents = Vec::new();

    while let Some(row) = rows.next().map_err(sqlite_err)? {
        let Some(rec) = read_summary_db_row(row)? else {
            continue;
        };
        if rec.parent_conversation_id.is_empty() && rec.nesting_depth <= 0 {
            continue;
        }
        subagents.push(raw_subagent_from_db_row(rec, now_ms));
    }

    Ok(subagents)
}

fn raw_subagent_from_db_row(rec: SummaryDbRow, now_ms: i64) -> RawSubagentSummary {
    let derived_status = derive_summary_status(
        &rec.status_raw,
        rec.not_fully_idle,
        rec.killed,
        rec.updated_at_ms,
        now_ms,
    );
    RawSubagentSummary {
        conversation_id: rec.conversation_id,
        parent_conversation_id: rec.parent_conversation_id,
        nesting_depth: usize::try_from(rec.nesting_depth.max(0)).unwrap_or(0),
        title: rec.title,
        status: rec.status_raw.trim().to_string(),
        updated_at_ms: rec.updated_at_ms,
        derived_status,
        not_fully_idle: !rec.killed && rec.not_fully_idle,
    }
}

pub(crate) fn load_subagent_summary_by_id(
    db_path: &Path,
    conversation_id: &str,
    now_ms: i64,
) -> Result<Option<RawSubagentSummary>, CoreError> {
    let id = conversation_id.trim();
    if id.is_empty() || !db_path.exists() {
        return Ok(None);
    }
    let conn = open_sqlite_readonly(db_path)?;
    let Some(mut stmt) =
        prepare_summaries_stmt(&conn, MODERN_SINGLE_SUMMARY_SQL, LEGACY_SINGLE_SUMMARY_SQL)?
    else {
        return Ok(None);
    };
    let mut rows = stmt.query([id]).map_err(sqlite_err)?;
    let Some(row) = rows.next().map_err(sqlite_err)? else {
        return Ok(None);
    };
    let Some(rec) = read_summary_db_row(row)? else {
        return Ok(None);
    };
    Ok(Some(raw_subagent_from_db_row(rec, now_ms)))
}

/// Walks `parent_links` upward up to `10` hops with cycle detection until reaching
/// a node with no further parent or an ID in `top_level_ids`.
pub fn resolve_root_parent_id(
    start_id: &str,
    parent_links: &HashMap<String, String>,
    top_level_ids: &HashSet<String>,
) -> Option<String> {
    let mut cur = start_id.trim();
    if cur.is_empty() {
        return None;
    }
    let mut visited = HashSet::new();
    for hop in 0..=MAX_SUBAGENT_LINEAGE_DEPTH {
        if !visited.insert(cur) {
            return None;
        }
        if hop > 0 && top_level_ids.contains(cur) {
            return Some(cur.to_string());
        }
        match parent_links
            .get(cur)
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(parent) => {
                if hop == MAX_SUBAGENT_LINEAGE_DEPTH {
                    return None;
                }
                cur = parent;
            }
            None => {
                if hop == 0 {
                    return None;
                }
                return Some(cur.to_string());
            }
        }
    }
    None
}

/// Queries `conversation_summaries.db` directly (up to `10` lookups) to resolve
/// the direct and root parent lineage of `conversation_id`.
pub fn resolve_subagent_lineage(
    db_path: &Path,
    conversation_id: &str,
) -> Result<Option<SubagentLineage>, CoreError> {
    let start_id = conversation_id.trim();
    if start_id.is_empty() || !db_path.exists() {
        return Ok(None);
    }

    let conn = open_sqlite_readonly(db_path)?;
    let mut stmt = match conn.prepare(LINEAGE_LOOKUP_SQL) {
        Ok(stmt) => stmt,
        Err(err) if is_missing_summaries_table(&err) => return Ok(None),
        Err(err) => return Err(sqlite_err(err)),
    };

    let Some((first_parent, first_depth, first_title)) = query_lineage_row(&mut stmt, start_id)?
    else {
        return Ok(None);
    };
    let direct_parent = first_parent.trim().to_string();
    if direct_parent.is_empty() {
        return Ok(None);
    }
    let summary_title = first_title.trim().to_string();
    let first_nesting_depth = usize::try_from(first_depth.max(0)).unwrap_or(0);

    let mut visited = HashSet::from([start_id.to_string()]);
    let mut cur = direct_parent.clone();
    let mut hops = 1usize;

    loop {
        if !visited.insert(cur.clone()) {
            return Ok(None);
        }
        let Some((next_parent, next_depth, _)) = query_lineage_row(&mut stmt, &cur)? else {
            return Ok(Some(SubagentLineage {
                root_parent_id: cur,
                parent_id: direct_parent,
                nesting_depth: first_nesting_depth.max(hops),
                summary_title,
            }));
        };
        let next_trimmed = next_parent.trim();
        if next_trimmed.is_empty() {
            if next_depth > 0 {
                return Ok(None);
            }
            return Ok(Some(SubagentLineage {
                root_parent_id: cur,
                parent_id: direct_parent,
                nesting_depth: first_nesting_depth.max(hops),
                summary_title,
            }));
        }
        if hops >= MAX_SUBAGENT_LINEAGE_DEPTH {
            return Ok(None);
        }
        cur = next_trimmed.to_string();
        hops = hops.saturating_add(1);
    }
}

fn query_lineage_row(
    stmt: &mut rusqlite::Statement<'_>,
    conversation_id: &str,
) -> Result<Option<(String, i64, String)>, CoreError> {
    let mut rows = stmt.query([conversation_id]).map_err(sqlite_err)?;
    let Some(row) = rows.next().map_err(sqlite_err)? else {
        return Ok(None);
    };
    let parent = value_to_string(row.get_ref(0).map_err(sqlite_err)?);
    let depth = value_to_i64(row.get_ref(1).map_err(sqlite_err)?);
    let title = value_to_string(row.get_ref(2).map_err(sqlite_err)?);
    Ok(Some((parent, depth, title)))
}

/// Scans a parent session's `transcript.jsonl` before filtering `GENERIC`/`SYSTEM` steps
/// to bind `invoke_subagent` and `swarm(action="add")` launch hints FIFO to child UUIDs.
pub fn extract_parent_subagent_hints(
    transcript_path: &Path,
    parent_session_id: &str,
) -> HashMap<String, SubagentHint> {
    let mut hints = HashMap::new();
    if !transcript_path.exists() {
        return hints;
    }

    let parent_id = parent_session_id.trim();
    let mut pending_hints: VecDeque<SubagentHint> = VecDeque::new();
    let mut seen_hint_steps: HashSet<i64> = HashSet::new();

    let _ = stream_transcript_steps(transcript_path, |effective_step, raw_step| {
        let calls = extract_all_tool_calls(raw_step.tool_calls.as_ref());
        if !calls.is_empty() && !seen_hint_steps.contains(&effective_step) {
            let mut step_hints = Vec::new();
            let mut order = 0usize;
            for (tool_name, args_opt, _) in calls {
                let lower = tool_name.trim().to_ascii_lowercase();
                if lower == "invoke_subagent" {
                    let role = clean_tool_arg_str(args_opt.as_ref(), "Role");
                    let type_name = clean_tool_arg_str(args_opt.as_ref(), "TypeName");
                    let name = if !role.is_empty() {
                        role
                    } else {
                        type_name.clone()
                    };
                    if !name.is_empty() {
                        step_hints.push(SubagentHint {
                            name,
                            role: type_name,
                            step_index: effective_step,
                            spawn_order: order,
                        });
                        order = order.saturating_add(1);
                    }
                } else if is_subagent_launch_tool_call(&tool_name, args_opt.as_ref()) {
                    for name in expand_swarm_add_names(args_opt.as_ref()) {
                        step_hints.push(SubagentHint {
                            name,
                            role: "swarm".to_string(),
                            step_index: effective_step,
                            spawn_order: order,
                        });
                        order = order.saturating_add(1);
                    }
                }
            }
            if !step_hints.is_empty() {
                seen_hint_steps.insert(effective_step);
                pending_hints.extend(step_hints);
            }
        }

        if pending_hints.is_empty() {
            return;
        }
        let step_type = raw_step.step_type.as_deref().unwrap_or("").trim();
        let source = raw_step.source.as_deref().unwrap_or("").trim();
        let content = raw_step.content.as_deref().unwrap_or("");
        if step_type == "GENERIC"
            || source == "SYSTEM"
            || content.contains("conversationId")
            || content.contains("conversation_id")
        {
            let mut candidates = extract_conversation_id_uuids(content);
            if candidates.is_empty() {
                candidates = extract_all_uuids(content);
            }
            let mut seen_in_step = HashSet::new();
            for uid in candidates {
                if uid.is_empty()
                    || (!parent_id.is_empty() && uid.eq_ignore_ascii_case(parent_id))
                    || !seen_in_step.insert(uid.clone())
                    || hints.contains_key(&uid)
                {
                    continue;
                }
                let Some(hint) = pending_hints.pop_front() else {
                    break;
                };
                hints.insert(uid, hint);
            }
        }
    });

    hints
}

/// Resolves `(display_name, role)` for a subagent with precedence:
/// parent transcript hint -> non-empty `summary_title` (if distinct from ID) -> `"Subagent #<8 chars>"`.
pub fn resolve_subagent_display_name(
    subagent_id: &str,
    summary_title: &str,
    hints: Option<&HashMap<String, SubagentHint>>,
) -> (String, String) {
    let trimmed_id = subagent_id.trim();
    if let Some(hints_map) = hints {
        let lower_id = trimmed_id.to_ascii_lowercase();
        if let Some(hint) = hints_map
            .get(&lower_id)
            .or_else(|| hints_map.get(trimmed_id))
        {
            let name = hint.name.trim();
            if !name.is_empty() {
                return (name.to_string(), hint.role.trim().to_string());
            }
        }
    }

    let title = summary_title.trim();
    if !title.is_empty() && !title.eq_ignore_ascii_case(trimmed_id) {
        return (title.to_string(), String::new());
    }

    let short_id: String = trimmed_id.chars().take(8).collect();
    (format!("Subagent #{short_id}"), String::new())
}

/// Parses an Antigravity `transcript.jsonl` into ordered [`ChatMessage`] items,
/// recovering truncated `content` from sibling `transcript_full.jsonl` when needed.
pub fn parse_transcript(
    transcript_path: &Path,
    session_id: &str,
) -> Result<Vec<ChatMessage>, CoreError> {
    Ok(parse_transcript_internal(transcript_path, session_id, false)?.messages)
}

/// Parses a runtime subagent `transcript.jsonl` into ordered [`ChatMessage`] items,
/// keeping the opening `<SYSTEM_MESSAGE>` task as `role = "system"`.
pub fn parse_subagent_transcript(
    transcript_path: &Path,
    subagent_id: &str,
) -> Result<Vec<ChatMessage>, CoreError> {
    Ok(parse_subagent_transcript_details(transcript_path, subagent_id)?.messages)
}

/// Parses a runtime subagent `transcript.jsonl` and extracts messages, latest `summary`,
/// and current turn `activity`.
pub fn parse_subagent_transcript_details(
    transcript_path: &Path,
    subagent_id: &str,
) -> Result<SubagentTranscriptDetails, CoreError> {
    parse_transcript_internal(transcript_path, subagent_id, true)
}

/// Extracts a lightweight [`TranscriptPreview`] (`summary` and latest turn `activity`) from a
/// top-level Antigravity `transcript.jsonl`, using a process-wide `(size, mtime)` cache and
/// tail-read fast path so periodic workspace refreshes stay fast.
pub fn extract_transcript_preview(transcript_path: &Path) -> Result<TranscriptPreview, CoreError> {
    let meta = match std::fs::metadata(transcript_path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(TranscriptPreview::default());
        }
        Err(err) => return Err(err.into()),
    };
    let file_len = meta.len();
    let modified_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);

    if let Ok(cache) = transcript_preview_cache().lock()
        && let Some(entry) = cache.get(transcript_path)
        && entry.file_len == file_len
        && entry.modified_ns == modified_ns
    {
        return Ok(entry.preview.clone());
    }

    let preview = if file_len > PREVIEW_TAIL_BYTES {
        let (tail_preview, saw_user_boundary, has_non_synthetic) =
            scan_transcript_preview_from(transcript_path, file_len - PREVIEW_TAIL_BYTES)?;
        if has_non_synthetic && saw_user_boundary {
            tail_preview
        } else {
            scan_transcript_preview_from(transcript_path, 0)?.0
        }
    } else {
        scan_transcript_preview_from(transcript_path, 0)?.0
    };

    if let Ok(mut cache) = transcript_preview_cache().lock() {
        if cache.len() >= MAX_PREVIEW_CACHE_ENTRIES {
            cache.clear();
        }
        cache.insert(
            transcript_path.to_path_buf(),
            CachedTranscriptPreview {
                file_len,
                modified_ns,
                preview: preview.clone(),
            },
        );
    }

    Ok(preview)
}

#[derive(Default)]
struct ActivityAccumulator {
    turn_focus: String,
    turn_step: String,
    last_tool_activity: String,
    last_non_generic_thinking: String,
    last_was_user_prompt: bool,
    saw_user_boundary: bool,
}

impl ActivityAccumulator {
    fn observe(&mut self, pl: &ParsedTranscriptLine) {
        let is_user = pl.source.contains("USER") || pl.step_type == "USER_INPUT";
        if is_user {
            let stripped = strip_handoff_context(&pl.content);
            if extract_user_request(&pl.content).is_some() || !stripped.contains("<SYSTEM_MESSAGE>")
            {
                self.turn_focus.clear();
                self.turn_step.clear();
                self.last_tool_activity.clear();
                self.last_non_generic_thinking.clear();
                self.last_was_user_prompt = true;
                self.saw_user_boundary = true;
            }
        } else if pl.source != "SYSTEM" {
            self.last_was_user_prompt = false;
            self.last_non_generic_thinking.clear();
            let thinking_trimmed = pl.thinking.trim();
            if !thinking_trimmed.is_empty() {
                self.last_non_generic_thinking = thinking_trimmed.to_string();
            }
            for (tool_name, args_opt, _) in extract_all_tool_calls(pl.tool_calls.as_ref()) {
                let lower = tool_name.trim().to_ascii_lowercase();
                if lower == "update_focus" {
                    let focus = format_tool_activity(&tool_name, args_opt.as_ref());
                    if !focus.is_empty() {
                        self.turn_focus = focus;
                    }
                } else if lower == "update_steps" {
                    self.turn_step = format_tool_activity(&tool_name, args_opt.as_ref());
                } else {
                    let act = format_tool_activity(&tool_name, args_opt.as_ref());
                    if !act.is_empty() {
                        self.last_tool_activity = act;
                    }
                }
            }
        }
    }

    fn finish(self) -> String {
        if !self.turn_focus.is_empty() {
            self.turn_focus
        } else if !self.turn_step.is_empty() {
            self.turn_step
        } else if !self.last_tool_activity.is_empty() {
            self.last_tool_activity
        } else if !self.last_non_generic_thinking.is_empty() {
            "Đang suy nghĩ...".to_string()
        } else if self.last_was_user_prompt {
            "Đang phân tích yêu cầu...".to_string()
        } else {
            String::new()
        }
    }
}

fn scan_transcript_preview_from(
    transcript_path: &Path,
    start_offset: u64,
) -> Result<(TranscriptPreview, bool, bool), CoreError> {
    let mut by_step = BTreeMap::new();
    let mut subagent_system_step: Option<i64> = None;
    let mut activity_acc = ActivityAccumulator::default();

    stream_transcript_steps_from_offset(
        transcript_path,
        start_offset,
        |effective_step, raw_step| {
            let step_type = raw_step.step_type.as_deref().unwrap_or("").trim();
            let source = raw_step.source.as_deref().unwrap_or("").trim();
            let is_user = source.contains("USER") || step_type == "USER_INPUT";
            if step_type == "GENERIC" || (!is_user && source == "SYSTEM") {
                return;
            }
            let pl = ParsedTranscriptLine {
                effective_step,
                source: source.to_string(),
                step_type: step_type.to_string(),
                status: raw_step.status.as_deref().unwrap_or("").trim().to_string(),
                created_at: raw_step.created_at,
                content: raw_step.content.unwrap_or_default(),
                thinking: raw_step.thinking.unwrap_or_default(),
                model: raw_step.model.as_deref().unwrap_or("").trim().to_string(),
                tool_calls: raw_step.tool_calls,
                content_truncated: false,
            };
            activity_acc.observe(&pl);
            if let Some((step, msg)) = build_chat_message("", pl, false, &mut subagent_system_step)
            {
                by_step.insert(step, msg);
            }
        },
    )?;

    let messages: Vec<ChatMessage> = by_step.into_values().collect();
    let (summary, has_non_synthetic) = extract_summary_from_messages_with_kind(&messages);
    let saw_user_boundary = activity_acc.saw_user_boundary;
    let activity = activity_acc.finish();
    Ok((
        TranscriptPreview { summary, activity },
        saw_user_boundary,
        has_non_synthetic,
    ))
}

fn parse_transcript_internal(
    transcript_path: &Path,
    session_id: &str,
    is_subagent: bool,
) -> Result<SubagentTranscriptDetails, CoreError> {
    if !transcript_path.exists() {
        return Ok(SubagentTranscriptDetails::default());
    }

    let (mut parsed_lines, need_full_content) =
        read_compact_transcript_lines(transcript_path, is_subagent)?;
    if !need_full_content.is_empty() {
        apply_full_transcript_recovery(transcript_path, &need_full_content, &mut parsed_lines);
    }

    let mut by_step = BTreeMap::new();
    let mut subagent_system_step: Option<i64> = None;
    let mut activity_acc = ActivityAccumulator::default();

    for pl in parsed_lines {
        if is_subagent {
            activity_acc.observe(&pl);
        }

        if let Some((effective_step, msg)) =
            build_chat_message(session_id, pl, is_subagent, &mut subagent_system_step)
        {
            by_step.insert(effective_step, msg);
        }
    }

    if !is_subagent {
        attach_spawned_subagents(transcript_path, session_id, &mut by_step);
    }

    let messages: Vec<ChatMessage> = by_step.into_values().collect();
    if !is_subagent {
        return Ok(SubagentTranscriptDetails {
            messages,
            summary: String::new(),
            activity: String::new(),
        });
    }
    let summary = extract_summary_from_messages(&messages);
    let activity = activity_acc.finish();

    Ok(SubagentTranscriptDetails {
        messages,
        summary,
        activity,
    })
}

fn read_compact_transcript_lines(
    transcript_path: &Path,
    is_subagent: bool,
) -> Result<(Vec<ParsedTranscriptLine>, HashSet<i64>), CoreError> {
    let mut need_full_content = HashSet::new();
    let mut parsed_lines = Vec::new();

    stream_transcript_steps(transcript_path, |effective_step, raw_step| {
        let step_type = raw_step.step_type.as_deref().unwrap_or("").trim();
        let source = raw_step.source.as_deref().unwrap_or("").trim();
        let is_user = source.contains("USER") || step_type == "USER_INPUT";
        if step_type == "GENERIC" || (!is_user && source == "SYSTEM" && !is_subagent) {
            return;
        }

        let raw_content = raw_step.content.as_deref().unwrap_or("");
        let truncated_fields = raw_step.truncated_field_names();
        let content_truncated = is_truncated_content(&truncated_fields, raw_content);

        let keep_for_recovery = is_user
            || source != "SYSTEM"
            || (is_subagent
                && (step_type == "SYSTEM_MESSAGE" || raw_content.contains("<SYSTEM_MESSAGE>")));
        if keep_for_recovery {
            if content_truncated {
                need_full_content.insert(effective_step);
            } else {
                need_full_content.remove(&effective_step);
            }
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

fn build_chat_message(
    session_id: &str,
    pl: ParsedTranscriptLine,
    is_subagent: bool,
    subagent_system_step: &mut Option<i64>,
) -> Option<(i64, ChatMessage)> {
    let is_user = pl.source.contains("USER") || pl.step_type == "USER_INPUT";
    let (role, content) = if is_user {
        if let Some(inner) = extract_user_request(&pl.content) {
            ("user", strip_handoff_context(&inner).trim().to_string())
        } else {
            let stripped = strip_handoff_context(&pl.content);
            if stripped.contains("<SYSTEM_MESSAGE>") {
                if is_subagent
                    && (subagent_system_step.is_none()
                        || *subagent_system_step == Some(pl.effective_step))
                {
                    let task = extract_system_message_task(stripped);
                    if task.is_empty() {
                        return None;
                    }
                    *subagent_system_step = Some(pl.effective_step);
                    ("system", task)
                } else {
                    return None;
                }
            } else {
                ("user", stripped.trim().to_string())
            }
        }
    } else if pl.source == "SYSTEM" {
        if is_subagent
            && (subagent_system_step.is_none() || *subagent_system_step == Some(pl.effective_step))
            && (pl.step_type == "SYSTEM_MESSAGE" || pl.content.contains("<SYSTEM_MESSAGE>"))
        {
            let task = extract_system_message_task(&pl.content);
            if task.is_empty() {
                return None;
            }
            *subagent_system_step = Some(pl.effective_step);
            ("system", task)
        } else {
            return None;
        }
    } else {
        ("assistant", pl.content.trim().to_string())
    };

    let (tool_name, tool_args_value, tool_args) = select_primary_tool_call(pl.tool_calls.as_ref());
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
            backend_session_id: String::new(),
            source_step_index: None,
            is_branch_context: false,
            spawned_subagents: Vec::new(),
            created_at_ms,
        },
    ))
}

fn stream_transcript_steps<F>(path: &Path, on_step: F) -> Result<(), CoreError>
where
    F: FnMut(i64, RawTranscriptStep),
{
    stream_transcript_steps_from_offset(path, 0, on_step)
}

fn stream_transcript_steps_from_offset<F>(
    path: &Path,
    start_offset: u64,
    mut on_step: F,
) -> Result<(), CoreError>
where
    F: FnMut(i64, RawTranscriptStep),
{
    let mut file = File::open(path)?;
    if start_offset > 0 {
        file.seek(SeekFrom::Start(start_offset))?;
    }
    let mut reader = BufReader::new(file);
    let mut line_buf = Vec::new();
    if start_offset > 0 {
        // Discard the partial first line after seeking into the middle of the file.
        let _ = reader.read_until(b'\n', &mut line_buf)?;
    }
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

fn expand_swarm_add_names(args: Option<&Value>) -> Vec<String> {
    const MAX_SHARDED_SWARM_AGENTS: usize = 64;

    let name = clean_tool_arg_str(args, "name");
    if name.is_empty() {
        return Vec::new();
    }

    let obj = args.and_then(Value::as_object);
    let task_count = obj
        .and_then(|o| o.get("tasks"))
        .and_then(Value::as_array)
        .filter(|arr| !arr.is_empty())
        .map(|arr| arr.len().min(MAX_SHARDED_SWARM_AGENTS));

    let shard_count = task_count.or_else(|| {
        obj.and_then(|o| o.get("n"))
            .and_then(|val| {
                val.as_u64()
                    .or_else(|| val.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
            })
            .filter(|&n| n > 1)
            .map(|n| {
                usize::try_from(n.min(MAX_SHARDED_SWARM_AGENTS as u64))
                    .unwrap_or(MAX_SHARDED_SWARM_AGENTS)
            })
    });

    match shard_count {
        Some(k) => (1..=k).map(|idx| format!("{name}-{idx}")).collect(),
        None => vec![name],
    }
}

fn attach_spawned_subagents(
    transcript_path: &Path,
    session_id: &str,
    by_step: &mut BTreeMap<i64, ChatMessage>,
) {
    let hints = extract_parent_subagent_hints(transcript_path, session_id);
    if hints.is_empty() {
        return;
    }

    let mut grouped: HashMap<i64, Vec<(usize, SpawnedSubagentRef)>> = HashMap::new();
    for (uid, hint) in hints {
        let trimmed_uid = uid.trim();
        if trimmed_uid.is_empty() {
            continue;
        }
        grouped.entry(hint.step_index).or_default().push((
            hint.spawn_order,
            SpawnedSubagentRef {
                id: trimmed_uid.to_string(),
                name: hint.name,
                role: hint.role,
            },
        ));
    }

    for (step_idx, mut refs) in grouped {
        refs.sort_by(|(order_a, ref_a), (order_b, ref_b)| {
            order_a.cmp(order_b).then_with(|| ref_a.id.cmp(&ref_b.id))
        });
        if let Some(msg) = by_step.get_mut(&step_idx) {
            msg.spawned_subagents = refs.into_iter().map(|(_, item)| item).collect();
        }
    }
}

fn select_primary_tool_call(raw: Option<&Value>) -> (String, Option<Value>, String) {
    let calls = extract_all_tool_calls(raw);
    if let Some(non_launch) = calls
        .iter()
        .find(|(name, args, _)| !is_subagent_launch_tool_call(name, args.as_ref()))
    {
        return non_launch.clone();
    }
    calls
        .into_iter()
        .next()
        .unwrap_or_else(|| (String::new(), None, String::new()))
}

fn extract_all_tool_calls(raw: Option<&Value>) -> Vec<(String, Option<Value>, String)> {
    let Some(arr) = raw.and_then(Value::as_array) else {
        return Vec::new();
    };

    let mut calls = Vec::with_capacity(arr.len());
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

        calls.push((name.to_string(), normalized_args, serialized_args));
    }

    calls
}

fn clean_tool_arg_str(args: Option<&Value>, key: &str) -> String {
    let Some(obj) = args.and_then(Value::as_object) else {
        return String::new();
    };
    let Some(val) = obj.get(key) else {
        return String::new();
    };
    let raw = match val {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Null | Value::Array(_) | Value::Object(_) => return String::new(),
    };
    raw.trim().trim_matches('"').trim().to_string()
}

fn truncate_chars_with_ellipsis(input: &str, max_chars: usize) -> String {
    if input.chars().count() <= max_chars {
        return input.to_string();
    }
    if max_chars <= 3 {
        return input.chars().take(max_chars).collect();
    }
    let mut out: String = input.chars().take(max_chars.saturating_sub(3)).collect();
    out.push_str("...");
    out
}

fn collapse_whitespace_and_truncate(raw: &str, max_chars: usize) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return String::new();
    }
    truncate_chars_with_ellipsis(&collapsed, max_chars)
}

fn extract_system_message_task(raw: &str) -> String {
    let mut text = raw.trim();
    if let Some(start_idx) = text.find("<SYSTEM_MESSAGE>") {
        let after_start = &text[start_idx + "<SYSTEM_MESSAGE>".len()..];
        text = if let Some(end_rel) = after_start.find("</SYSTEM_MESSAGE>") {
            after_start[..end_rel].trim()
        } else {
            after_start.trim()
        };
    }

    if text.starts_with("[Message]") {
        let header_line = text.split('\n').next().unwrap_or(text);
        if let Some(content_pos) = header_line.find("content=") {
            text = text[content_pos + "content=".len()..].trim();
        }
    }

    truncate_chars_with_ellipsis(text, MAX_SYSTEM_TASK_CHARS)
}

#[derive(Deserialize)]
struct RawStepChecklistItem {
    #[serde(default)]
    title: String,
    #[serde(default)]
    status: String,
}

fn extract_active_step_title(raw: Option<&Value>) -> String {
    let Some(val) = raw else {
        return String::new();
    };
    let items: Vec<RawStepChecklistItem> = match val {
        Value::Array(_) => serde_json::from_value(val.clone()).unwrap_or_default(),
        Value::String(s) => serde_json::from_str(s.trim()).unwrap_or_default(),
        _ => Vec::new(),
    };
    let active = items
        .iter()
        .filter(|item| item.status.trim().eq_ignore_ascii_case("in_progress"))
        .map(|item| item.title.trim())
        .rfind(|title| !title.is_empty())
        .unwrap_or("");
    collapse_whitespace_and_truncate(active, MAX_ACTIVITY_CHARS)
}

fn format_tool_activity(tool_name: &str, args: Option<&Value>) -> String {
    let trimmed_name = tool_name.trim();
    if trimmed_name.is_empty() {
        return String::new();
    }
    match trimmed_name.to_ascii_lowercase().as_str() {
        "update_focus" => {
            collapse_whitespace_and_truncate(&clean_tool_arg_str(args, "focus"), MAX_ACTIVITY_CHARS)
        }
        "update_steps" => extract_active_step_title(
            args.and_then(|v| v.as_object())
                .and_then(|m| m.get("steps")),
        ),
        "run_command" => {
            let summary = collapse_whitespace_and_truncate(
                &clean_tool_arg_str(args, "toolSummary"),
                MAX_ACTIVITY_CHARS,
            );
            if !summary.is_empty() {
                return summary;
            }
            let cmd =
                collapse_whitespace_and_truncate(&clean_tool_arg_str(args, "CommandLine"), 64);
            let cmd = if cmd.is_empty() {
                collapse_whitespace_and_truncate(&clean_tool_arg_str(args, "command"), 64)
            } else {
                cmd
            };
            if !cmd.is_empty() {
                format!("Đang chạy: {cmd}")
            } else {
                "Đang chạy lệnh...".to_string()
            }
        }
        "read_file" | "edit_file" | "write_file" => {
            let path = clean_tool_arg_str(args, "Path");
            let path = if path.is_empty() {
                clean_tool_arg_str(args, "path")
            } else {
                path
            };
            if !path.is_empty() {
                format!("{trimmed_name}: {}", path_basename(&path))
            } else {
                trimmed_name.to_string()
            }
        }
        "search_web" => {
            let q = collapse_whitespace_and_truncate(&clean_tool_arg_str(args, "query"), 56);
            if !q.is_empty() {
                format!("Đang tìm web: {q}")
            } else {
                "Đang tìm web...".to_string()
            }
        }
        "invoke_subagent" => {
            let role = clean_tool_arg_str(args, "Role");
            let role = if role.is_empty() {
                clean_tool_arg_str(args, "TypeName")
            } else {
                role
            };
            let role = collapse_whitespace_and_truncate(&role, 56);
            if !role.is_empty() {
                format!("Đang gọi subagent: {role}")
            } else {
                "Đang gọi subagent...".to_string()
            }
        }
        "run_workflow" => {
            let desc =
                collapse_whitespace_and_truncate(&clean_tool_arg_str(args, "Description"), 64);
            if !desc.is_empty() {
                format!("Đang chạy workflow: {desc}")
            } else {
                "Đang chạy workflow...".to_string()
            }
        }
        "swarm" => "Đang điều phối swarm...".to_string(),
        "ask_question" => "Đang chờ trả lời".to_string(),
        _ => {
            let path = clean_tool_arg_str(args, "Path");
            let path = if path.is_empty() {
                clean_tool_arg_str(args, "path")
            } else {
                path
            };
            if !path.is_empty() {
                format!("{trimmed_name}: {}", path_basename(&path))
            } else {
                format!("Đang chạy {trimmed_name}")
            }
        }
    }
}

fn is_synthetic_tool_summary(content: &str, tool_name: &str) -> bool {
    if tool_name.trim().is_empty() {
        return false;
    }
    content.starts_with("Running command:")
        || content.starts_with("Tool:")
        || content.starts_with("Chạy lệnh:")
        || content.starts_with("Công cụ:")
        || content.starts_with(&format!("{tool_name}:"))
}

/// Cleans arbitrary message text into a concise single-line session summary,
/// stripping handoff markers and truncating cleanly at `120` Unicode scalar chars.
pub fn clean_session_summary(content: &str) -> String {
    let stripped = strip_handoff_context(content);
    let trimmed_left = stripped.trim_start_matches([' ', '\t', '\r', '\n']);
    if trimmed_left.starts_with(HANDOFF_START_MARKER) {
        return String::new();
    }
    let first_line = stripped
        .trim()
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    truncate_chars_with_ellipsis(first_line, MAX_SUMMARY_CHARS)
}

/// Extracts the latest meaningful single-line summary from ordered chat messages,
/// preferring non-synthetic non-system messages and falling back to the last message if needed.
pub fn extract_summary_from_messages(messages: &[ChatMessage]) -> String {
    extract_summary_from_messages_with_kind(messages).0
}

fn extract_summary_from_messages_with_kind(messages: &[ChatMessage]) -> (String, bool) {
    for msg in messages.iter().rev() {
        if msg.is_branch_context || msg.role == "system" {
            continue;
        }
        let trimmed = msg.content.trim();
        if trimmed.is_empty() || is_synthetic_tool_summary(trimmed, &msg.tool_name) {
            continue;
        }
        let cleaned = clean_session_summary(trimmed);
        if !cleaned.is_empty() {
            return (cleaned, true);
        }
    }
    for msg in messages.iter().rev() {
        if msg.is_branch_context || msg.role == "system" {
            continue;
        }
        let cleaned = clean_session_summary(&msg.content);
        if !cleaned.is_empty() {
            return (cleaned, false);
        }
    }
    // For subagent transcripts that only have an opening system task message.
    if let Some(last) = messages.last()
        && !last.is_branch_context
    {
        let cleaned = clean_session_summary(&last.content);
        if !cleaned.is_empty() {
            return (cleaned, false);
        }
    }
    (String::new(), false)
}

fn is_ascii_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_uuid_8_4_4_4_12(bytes: &[u8]) -> bool {
    if bytes.len() != 36 {
        return false;
    }
    for (idx, &b) in bytes.iter().enumerate() {
        if matches!(idx, 8 | 13 | 18 | 23) {
            if b != b'-' {
                return false;
            }
        } else if !b.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

fn is_uuid_boundary_pair(bytes: &[u8], start: usize) -> bool {
    let end = start + 36;
    if end > bytes.len() || !is_uuid_8_4_4_4_12(&bytes[start..end]) {
        return false;
    }
    let left_ok = start == 0 || !is_ascii_word_byte(bytes[start - 1]);
    let right_ok = end == bytes.len() || !is_ascii_word_byte(bytes[end]);
    left_ok && right_ok
}

fn extract_conversation_id_uuids(content: &str) -> Vec<String> {
    let bytes = content.as_bytes();
    let mut matches = Vec::new();
    let mut i = 0usize;

    while i < bytes.len() {
        let key_len = if bytes[i..].len() >= 15
            && bytes[i..i + 15].eq_ignore_ascii_case(b"conversation_id")
        {
            15
        } else if bytes[i..].len() >= 14 && bytes[i..i + 14].eq_ignore_ascii_case(b"conversationid")
        {
            14
        } else {
            0
        };

        if key_len > 0 && (i == 0 || !is_ascii_word_byte(bytes[i - 1])) {
            let mut pos = i + key_len;
            let sep_start = pos;
            while pos < bytes.len()
                && matches!(
                    bytes[pos],
                    b'"' | b'\'' | b' ' | b'\t' | b'\r' | b'\n' | b':' | b'='
                )
            {
                pos += 1;
            }
            if pos > sep_start
                && pos + 36 <= bytes.len()
                && is_uuid_8_4_4_4_12(&bytes[pos..pos + 36])
                && (pos + 36 == bytes.len() || !is_ascii_word_byte(bytes[pos + 36]))
            {
                if let Ok(uuid_str) = std::str::from_utf8(&bytes[pos..pos + 36]) {
                    matches.push(uuid_str.to_ascii_lowercase());
                }
                i = pos + 36;
                continue;
            }
        }
        i += 1;
    }

    matches
}

fn extract_all_uuids(content: &str) -> Vec<String> {
    let bytes = content.as_bytes();
    let mut matches = Vec::new();
    let mut i = 0usize;
    while i + 36 <= bytes.len() {
        if is_uuid_boundary_pair(bytes, i) {
            if let Ok(uuid_str) = std::str::from_utf8(&bytes[i..i + 36]) {
                matches.push(uuid_str.to_ascii_lowercase());
            }
            i += 36;
        } else {
            i += 1;
        }
    }
    matches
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

    #[test]
    fn load_conversation_summaries_top_level_not_starved_by_newer_subagents() {
        let dir = TempDir::new("top-level-starvation");
        let now_ms: i64 = 1_796_816_200_000;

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
                    "top-1",
                    "Top One",
                    r#"["file:///ws/repo"]"#,
                    "CASCADE_RUN_STATUS_RUNNING",
                    "p1",
                    "",
                    0_i64,
                    0_i64,
                    0_i64,
                    1_796_815_100_000_i64,
                ),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                (
                    "top-2",
                    "Top Two",
                    r#"["file:///ws/repo"]"#,
                    "CASCADE_RUN_STATUS_IDLE",
                    "p1",
                    "",
                    0_i64,
                    1_i64,
                    0_i64,
                    1_796_816_000_000_i64,
                ),
            )
            .unwrap();
            for i in 1..=5_i64 {
                let (parent, depth) = if i % 2 == 0 {
                    ("top-1", 1_i64)
                } else {
                    ("", 1_i64)
                };
                conn.execute(
                    "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                    (
                        format!("sub-newer-{i}"),
                        format!("Sub {i}"),
                        "[]",
                        "CASCADE_RUN_STATUS_RUNNING",
                        "p1",
                        parent,
                        depth,
                        0_i64,
                        0_i64,
                        1_796_816_100_000_i64 + i * 1_000,
                    ),
                )
                .unwrap();
            }
        }

        let top = load_conversation_summaries(&modern_db, 2, now_ms).unwrap();
        assert_eq!(top.len(), 2);
        assert_eq!(top[0].conversation_id, "top-2");
        assert!(!top[0].raw_status_running);
        assert!(top[0].waiting_subagents_hint);
        assert_eq!(top[1].conversation_id, "top-1");
        assert!(top[1].raw_status_running);
        assert!(!top[1].waiting_subagents_hint);

        let bundle = load_conversation_summaries_and_subagents(
            &modern_db,
            2,
            DEFAULT_SUBAGENT_SUMMARY_LIMIT,
            now_ms,
        )
        .unwrap();
        assert_eq!(bundle.top_level.len(), 2);
        assert_eq!(bundle.subagents.len(), 5);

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
                );",
            )
            .unwrap();
            for (id, parent, depth, ts) in [
                ("leg-top-1", "", 0_i64, 1_796_815_100_000_i64),
                ("leg-top-2", "", 0_i64, 1_796_815_200_000_i64),
                ("leg-sub-1", "leg-top-1", 1_i64, 1_796_816_001_000_i64),
                ("leg-sub-2", "leg-top-1", 1_i64, 1_796_816_002_000_i64),
                ("leg-sub-3", "", 2_i64, 1_796_816_003_000_i64),
                ("leg-sub-4", "leg-top-2", 0_i64, 1_796_816_004_000_i64),
                ("leg-sub-5", "leg-top-2", 1_i64, 1_796_816_005_000_i64),
            ] {
                conn.execute(
                    "INSERT INTO conversation_summaries VALUES (?1, 'T', '[]', 'CASCADE_RUN_STATUS_IDLE', ?2, ?3, 0, 0, ?4)",
                    (id, parent, depth, ts),
                )
                .unwrap();
            }
        }
        let legacy_top = load_conversation_summaries(&legacy_db, 2, now_ms).unwrap();
        assert_eq!(legacy_top.len(), 2);
        assert_eq!(legacy_top[0].conversation_id, "leg-top-2");
        assert_eq!(legacy_top[1].conversation_id, "leg-top-1");

        let legacy_bundle =
            load_conversation_summaries_and_subagents(&legacy_db, 2, 10, now_ms).unwrap();
        assert_eq!(legacy_bundle.top_level.len(), 2);
        assert_eq!(legacy_bundle.subagents.len(), 5);
    }

    #[test]
    fn load_bundle_resolves_nested_lineage_cycles_and_parent_hints() {
        let mut links = std::collections::HashMap::new();
        links.insert("sub-1".to_string(), "root".to_string());
        links.insert("sub-2".to_string(), "sub-1".to_string());
        links.insert("sub-3".to_string(), "sub-2".to_string());
        links.insert("cyc-a".to_string(), "cyc-b".to_string());
        links.insert("cyc-b".to_string(), "cyc-a".to_string());
        for i in 1..=12_usize {
            let parent = if i == 1 {
                "root".to_string()
            } else {
                format!("chain-{}", i - 1)
            };
            links.insert(format!("chain-{i}"), parent);
        }
        let top_ids = HashSet::from(["root".to_string()]);

        assert_eq!(
            resolve_root_parent_id("sub-2", &links, &top_ids).as_deref(),
            Some("root")
        );
        assert_eq!(
            resolve_root_parent_id("sub-3", &links, &top_ids).as_deref(),
            Some("root")
        );
        assert_eq!(resolve_root_parent_id("cyc-a", &links, &top_ids), None);
        assert_eq!(
            resolve_root_parent_id("chain-10", &links, &top_ids).as_deref(),
            Some("root")
        );
        assert_eq!(resolve_root_parent_id("chain-11", &links, &top_ids), None);
        assert_eq!(resolve_root_parent_id("chain-12", &links, &top_ids), None);

        let dir = TempDir::new("lineage-and-hints");
        let db_path = dir.path().join("summaries.db");
        {
            let conn = Connection::open(&db_path).unwrap();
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
                    last_modified_time INTEGER
                );",
            )
            .unwrap();
            for (id, title, parent, depth) in [
                ("root", "Root", "", 0_i64),
                ("sub-1", "Level 1", "root", 1_i64),
                ("sub-2", "Level 2", "sub-1", 2_i64),
                ("sub-3", "Level 3", "sub-2", 3_i64),
                ("cyc-a", "Cycle A", "cyc-b", 1_i64),
                ("cyc-b", "Cycle B", "cyc-a", 1_i64),
            ] {
                conn.execute(
                    "INSERT INTO conversation_summaries VALUES (?1, ?2, '[]', 'CASCADE_RUN_STATUS_IDLE', 'p1', ?3, ?4, 0, 0, 1796816000000)",
                    (id, title, parent, depth),
                )
                .unwrap();
            }
            for i in 1..=11_i64 {
                let parent = if i == 1 {
                    "root".to_string()
                } else {
                    format!("deep-{}", i - 1)
                };
                conn.execute(
                    "INSERT INTO conversation_summaries VALUES (?1, 'Deep', '[]', 'CASCADE_RUN_STATUS_IDLE', 'p1', ?2, ?3, 0, 0, 1796816000000)",
                    (format!("deep-{i}"), parent, i),
                )
                .unwrap();
            }
        }

        let lin2 = resolve_subagent_lineage(&db_path, "sub-2")
            .unwrap()
            .expect("2-level lineage");
        assert_eq!(lin2.root_parent_id, "root");
        assert_eq!(lin2.parent_id, "sub-1");
        assert_eq!(lin2.nesting_depth, 2);

        let lin3 = resolve_subagent_lineage(&db_path, "sub-3")
            .unwrap()
            .expect("3-level lineage");
        assert_eq!(lin3.root_parent_id, "root");
        assert_eq!(lin3.parent_id, "sub-2");
        assert_eq!(lin3.nesting_depth, 3);

        assert_eq!(resolve_subagent_lineage(&db_path, "cyc-a").unwrap(), None);
        assert_eq!(resolve_subagent_lineage(&db_path, "deep-11").unwrap(), None);
        assert_eq!(resolve_subagent_lineage(&db_path, "root").unwrap(), None);

        let parent_tx = dir.path().join("parent.jsonl");
        let lines = [
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>Audit</USER_REQUEST>"}"#,
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","content":"Launching","tool_calls":[{"name":"invoke_subagent","args":{"Role":"Codebase Researcher","TypeName":"research"}},{"name":"invoke_subagent","args":{"Role":"  ","TypeName":"browser"}}]}"#,
            r#"{"step_index":2,"source":"MODEL","type":"GENERIC","content":"{\"requestId\":\"99999999-9999-9999-9999-999999999999\",\"conversationId\":\"11111111-1111-1111-1111-111111111111\"}"}"#,
            r#"{"step_index":3,"source":"MODEL","type":"GENERIC","content":"Previous 11111111-1111-1111-1111-111111111111; spawned {\"conversationId\":\"22222222-2222-2222-2222-222222222222\"}"}"#,
            r#"{"step_index":4,"source":"MODEL","type":"PLANNER_RESPONSE","content":"Swarm","tool_calls":[{"name":"swarm","args":{"action":"ADD","name":"worker-1"}}]}"#,
            r#"{"step_index":5,"source":"SYSTEM","type":"SYSTEM_MESSAGE","content":"Spawned 33333333-3333-3333-3333-333333333333 under 00000000-0000-0000-0000-000000000000"}"#,
        ]
        .join("\n");
        std::fs::write(&parent_tx, lines).unwrap();

        let hints =
            extract_parent_subagent_hints(&parent_tx, "00000000-0000-0000-0000-000000000000");
        assert_eq!(
            hints.get("11111111-1111-1111-1111-111111111111"),
            Some(&SubagentHint {
                name: "Codebase Researcher".to_string(),
                role: "research".to_string(),
                step_index: 1,
                spawn_order: 0,
            })
        );
        assert_eq!(
            hints.get("22222222-2222-2222-2222-222222222222"),
            Some(&SubagentHint {
                name: "browser".to_string(),
                role: "browser".to_string(),
                step_index: 1,
                spawn_order: 1,
            })
        );
        assert_eq!(
            hints.get("33333333-3333-3333-3333-333333333333"),
            Some(&SubagentHint {
                name: "worker-1".to_string(),
                role: "swarm".to_string(),
                step_index: 4,
                spawn_order: 0,
            })
        );
        assert!(!hints.contains_key("99999999-9999-9999-9999-999999999999"));
        assert!(!hints.contains_key("00000000-0000-0000-0000-000000000000"));

        assert_eq!(
            resolve_subagent_display_name(
                "11111111-1111-1111-1111-111111111111",
                "Summary Ignored",
                Some(&hints),
            ),
            ("Codebase Researcher".to_string(), "research".to_string())
        );
        assert_eq!(
            resolve_subagent_display_name(
                "44444444-4444-4444-4444-444444444444",
                "Custom Title",
                Some(&hints),
            ),
            ("Custom Title".to_string(), String::new())
        );
        assert_eq!(
            resolve_subagent_display_name("phở-1234567890", "phở-1234567890", Some(&hints),),
            ("Subagent #phở-1234".to_string(), String::new())
        );
    }

    #[test]
    fn parse_subagent_transcript_details_keeps_first_system_task_and_recovers_full() {
        let dir = TempDir::new("subagent-transcript");
        let tx_path = dir.path().join("transcript.jsonl");
        let full_path = dir.path().join("transcript_full.jsonl");

        let long_vn_task = format!(
            "[Message] timestamp=2026-12-15T10:00:00Z sender=root priority=HIGH content={}",
            "Kiểm tra tiếng Việt có dấu để đảm bảo cắt biên ký tự an toàn. ".repeat(20)
        );
        let full_sys = format!("<SYSTEM_MESSAGE>\n{long_vn_task}\n</SYSTEM_MESSAGE>");
        let compact = [
            r#"{"step_index":0,"source":"SYSTEM","type":"SYSTEM_MESSAGE","status":"DONE","content":"<SYSTEM_MESSAGE>\n<truncated 4000 bytes>","truncated_fields":["content"]}"#,
            r#"{"step_index":1,"source":"USER","type":"USER_INPUT","status":"DONE","content":"<SYSTEM_MESSAGE>\nSecond system message must be dropped\n</SYSTEM_MESSAGE>"}"#,
            r#"{"step_index":2,"source":"SYSTEM","type":"SYSTEM_MESSAGE","status":"DONE","content":"<SYSTEM_MESSAGE>\nThird system message must be dropped\n</SYSTEM_MESSAGE>"}"#,
            r#"{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","content":"Đang đọc file cấu hình...","tool_calls":[{"name":"read_file","args":{"Path":"/repo/crates/core/src/lib.rs"}}]}"#,
            r#"{"step_index":4,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","content":"","tool_calls":[{"name":"update_focus","args":{"focus":"Phân tích cấu trúc module"}},{"name":"run_command","args":{"CommandLine":"cargo check"}}]}"#,
            r#"{"step_index":5,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","content":"partial...\n<truncated 200 bytes>","truncated_fields":["content"]}"#,
        ]
        .join("\n");
        let full = [
            serde_json::json!({
                "step_index": 0,
                "source": "SYSTEM",
                "type": "SYSTEM_MESSAGE",
                "status": "DONE",
                "content": full_sys,
            })
            .to_string(),
            r#"{"step_index":5,"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","content":"Đã xác định xong ranh giới crate."}"#.to_string(),
        ]
        .join("\n");

        std::fs::write(&tx_path, compact).unwrap();
        std::fs::write(&full_path, full).unwrap();

        let details = parse_subagent_transcript_details(&tx_path, "sub-1").unwrap();
        assert_eq!(details.messages.len(), 4);
        assert_eq!(details.messages[0].role, "system");
        assert!(
            details.messages[0]
                .content
                .starts_with("Kiểm tra tiếng Việt có dấu")
        );
        assert!(details.messages[0].content.chars().count() <= 800);
        assert!(!details.messages[0].content.contains("<SYSTEM_MESSAGE>"));
        assert!(!details.messages[0].content.contains("timestamp="));

        assert_eq!(details.messages[1].role, "assistant");
        assert_eq!(details.messages[2].tool_name, "update_focus");
        assert_eq!(
            details.messages[3].content,
            "Đã xác định xong ranh giới crate."
        );
        assert_eq!(details.summary, "Đã xác định xong ranh giới crate.");
        assert_eq!(details.activity, "Phân tích cấu trúc module");

        let msgs_only = parse_subagent_transcript(&tx_path, "sub-1").unwrap();
        assert_eq!(msgs_only, details.messages);
    }

    #[test]
    fn extract_parent_subagent_hints_records_step_index_spawn_order_and_sharded_swarm() {
        let dir = TempDir::new("parent-hints-sharded");
        let parent_tx = dir.path().join("parent.jsonl");
        let lines = [
            r#"{"step_index":0,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>Run audits</USER_REQUEST>"}"#,
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","content":"Launching","tool_calls":[{"name":"invoke_subagent","args":{"Role":"Codebase Researcher","TypeName":"research"}},{"name":"invoke_subagent","args":{"Role":"","TypeName":"browser"}}]}"#,
            r#"{"step_index":2,"source":"MODEL","type":"GENERIC","content":"{\"conversationId\":\"11111111-1111-1111-1111-111111111111\"}"}"#,
            r#"{"step_index":3,"source":"MODEL","type":"GENERIC","content":"{\"conversationId\":\"22222222-2222-2222-2222-222222222222\"}"}"#,
            r#"{"step_index":4,"source":"MODEL","type":"PLANNER_RESPONSE","content":"Sharded tasks","tool_calls":[{"name":"swarm","args":{"action":"add","name":"audit","tasks":["a","b"]}}]}"#,
            r#"{"step_index":5,"source":"MODEL","type":"GENERIC","content":"{\"conversationId\":\"33333333-3333-3333-3333-333333333333\"}"}"#,
            r#"{"step_index":6,"source":"MODEL","type":"GENERIC","content":"{\"conversationId\":\"44444444-4444-4444-4444-444444444444\"}"}"#,
            r#"{"step_index":7,"source":"MODEL","type":"PLANNER_RESPONSE","content":"Sharded n","tool_calls":[{"name":"swarm","args":{"action":"add","name":"worker","n":2}}]}"#,
            r#"{"step_index":8,"source":"MODEL","type":"GENERIC","content":"{\"conversationId\":\"55555555-5555-5555-5555-555555555555\"}"}"#,
            r#"{"step_index":9,"source":"MODEL","type":"GENERIC","content":"{\"conversationId\":\"66666666-6666-6666-6666-666666666666\"}"}"#,
        ]
        .join("\n");
        std::fs::write(&parent_tx, lines).unwrap();

        let hints =
            extract_parent_subagent_hints(&parent_tx, "00000000-0000-0000-0000-000000000000");
        assert_eq!(
            hints.get("11111111-1111-1111-1111-111111111111"),
            Some(&SubagentHint {
                name: "Codebase Researcher".to_string(),
                role: "research".to_string(),
                step_index: 1,
                spawn_order: 0,
            })
        );
        assert_eq!(
            hints.get("22222222-2222-2222-2222-222222222222"),
            Some(&SubagentHint {
                name: "browser".to_string(),
                role: "browser".to_string(),
                step_index: 1,
                spawn_order: 1,
            })
        );
        assert_eq!(
            hints.get("33333333-3333-3333-3333-333333333333"),
            Some(&SubagentHint {
                name: "audit-1".to_string(),
                role: "swarm".to_string(),
                step_index: 4,
                spawn_order: 0,
            })
        );
        assert_eq!(
            hints.get("44444444-4444-4444-4444-444444444444"),
            Some(&SubagentHint {
                name: "audit-2".to_string(),
                role: "swarm".to_string(),
                step_index: 4,
                spawn_order: 1,
            })
        );
        assert_eq!(
            hints.get("55555555-5555-5555-5555-555555555555"),
            Some(&SubagentHint {
                name: "worker-1".to_string(),
                role: "swarm".to_string(),
                step_index: 7,
                spawn_order: 0,
            })
        );
        assert_eq!(
            hints.get("66666666-6666-6666-6666-666666666666"),
            Some(&SubagentHint {
                name: "worker-2".to_string(),
                role: "swarm".to_string(),
                step_index: 7,
                spawn_order: 1,
            })
        );
    }

    #[test]
    fn parse_transcript_attaches_spawned_subagents_prefers_non_subagent_tool_and_skips_unmatched_midflight()
     {
        let dir = TempDir::new("parse-transcript-subagents");
        let tx_path = dir.path().join("transcript.jsonl");
        let lines = [
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","content":"","tool_calls":[{"name":"invoke_subagent","args":{"Role":"Researcher","TypeName":"research"}},{"name":"invoke_subagent","args":{"Role":"Auditor","TypeName":"audit"}}]}"#,
            r#"{"step_index":2,"source":"MODEL","type":"GENERIC","content":"Spawned AAAAaaaa-1111-2222-3333-444444444444 and bbbbbbbb-1111-2222-3333-444444444444"}"#,
            r#"{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","content":"","tool_calls":[{"name":"invoke_subagent","args":{"Role":"Explorer","TypeName":"research"}},{"name":"read_file","args":{"Path":"/repo/lib.rs"}}]}"#,
            r#"{"step_index":4,"source":"MODEL","type":"GENERIC","content":"{\"conversationId\":\"cccccccc-1111-2222-3333-444444444444\"}"}"#,
            r#"{"step_index":5,"source":"MODEL","type":"PLANNER_RESPONSE","content":"","tool_calls":[{"name":"invoke_subagent","args":{"Role":"Midflight","TypeName":"self"}}]}"#,
        ]
        .join("\n");
        std::fs::write(&tx_path, lines).unwrap();

        let msgs = parse_transcript(&tx_path, "00000000-0000-0000-0000-000000000000").unwrap();
        assert_eq!(msgs.len(), 3);

        assert_eq!(msgs[0].step_index, 1);
        assert_eq!(msgs[0].tool_name, "invoke_subagent");
        assert_eq!(
            msgs[0].spawned_subagents,
            vec![
                crate::models::SpawnedSubagentRef {
                    id: "aaaaaaaa-1111-2222-3333-444444444444".to_string(),
                    name: "Researcher".to_string(),
                    role: "research".to_string(),
                },
                crate::models::SpawnedSubagentRef {
                    id: "bbbbbbbb-1111-2222-3333-444444444444".to_string(),
                    name: "Auditor".to_string(),
                    role: "audit".to_string(),
                },
            ]
        );

        assert_eq!(msgs[1].step_index, 3);
        assert_eq!(msgs[1].tool_name, "read_file");
        assert_eq!(msgs[1].content, "read_file: lib.rs");
        assert_eq!(
            msgs[1].spawned_subagents,
            vec![crate::models::SpawnedSubagentRef {
                id: "cccccccc-1111-2222-3333-444444444444".to_string(),
                name: "Explorer".to_string(),
                role: "research".to_string(),
            }]
        );

        assert_eq!(msgs[2].step_index, 5);
        assert_eq!(msgs[2].tool_name, "invoke_subagent");
        assert!(msgs[2].spawned_subagents.is_empty());
    }

    #[test]
    fn clean_session_summary_strips_handoff_markers_and_truncates() {
        let with_handoff = format!(
            "{HANDOFF_START_MARKER}\nContext block\n{HANDOFF_END_MARKER}\n\n  Đã xong phần kiểm tra.\nDòng hai"
        );
        assert_eq!(
            clean_session_summary(&with_handoff),
            "Đã xong phần kiểm tra."
        );

        let unterminated = format!("{HANDOFF_START_MARKER}\nTruncated context without end marker");
        assert_eq!(clean_session_summary(&unterminated), "");

        let long = "a".repeat(150);
        let cleaned = clean_session_summary(&long);
        assert_eq!(cleaned.chars().count(), MAX_SUMMARY_CHARS);
        assert!(cleaned.ends_with("..."));
    }

    #[test]
    fn extract_summary_from_messages_skips_synthetic_system_and_branch_context() {
        let msgs = vec![
            ChatMessage {
                role: "system".to_string(),
                content: "System instruction".to_string(),
                ..ChatMessage::default()
            },
            ChatMessage {
                role: "user".to_string(),
                content: "Kiểm tra bug".to_string(),
                ..ChatMessage::default()
            },
            ChatMessage {
                role: "assistant".to_string(),
                content: "Đã tìm thấy nguyên nhân ở workspace.rs\nChi tiết thêm".to_string(),
                ..ChatMessage::default()
            },
            ChatMessage {
                role: "assistant".to_string(),
                content: "Running command: cargo test".to_string(),
                tool_name: "run_command".to_string(),
                ..ChatMessage::default()
            },
            ChatMessage {
                role: "assistant".to_string(),
                content: "Branch context summary".to_string(),
                is_branch_context: true,
                ..ChatMessage::default()
            },
        ];
        assert_eq!(
            extract_summary_from_messages(&msgs),
            "Đã tìm thấy nguyên nhân ở workspace.rs"
        );

        let only_tool = vec![ChatMessage {
            role: "assistant".to_string(),
            content: "Running command: ls".to_string(),
            tool_name: "run_command".to_string(),
            ..ChatMessage::default()
        }];
        assert_eq!(
            extract_summary_from_messages(&only_tool),
            "Running command: ls"
        );
    }

    #[test]
    fn extract_transcript_preview_reads_summary_activity_large_tail_and_updates_on_change() {
        let dir = TempDir::new("transcript-preview");
        let tx_path = dir.path().join("transcript.jsonl");
        let lines = [
            r#"{"step_index":0,"source":"USER","type":"USER_INPUT","content":"<USER_REQUEST>\nKiểm tra session description\n</USER_REQUEST>"}"#,
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","content":"Đã xác định xong nguyên nhân thiếu description.\nChi tiết...","tool_calls":[{"name":"read_file","args":{"Path":"/repo/workspace.rs"}}]}"#,
            r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","content":"","tool_calls":[{"name":"run_command","args":{"CommandLine":"cargo test","toolSummary":"Chạy unit test"}}]}"#,
        ]
        .join("\n");
        std::fs::write(&tx_path, &lines).unwrap();

        let preview = extract_transcript_preview(&tx_path).unwrap();
        assert_eq!(
            preview.summary,
            "Đã xác định xong nguyên nhân thiếu description."
        );
        assert_eq!(preview.activity, "Chạy unit test");

        // Appending a new reply invalidates the cache and refreshes preview.
        let updated = format!(
            "{lines}\n{}",
            r#"{"step_index":3,"source":"MODEL","type":"PLANNER_RESPONSE","content":"Hoàn tất cập nhật và toàn bộ test đã xanh."}"#
        );
        std::fs::write(&tx_path, updated).unwrap();
        let refreshed = extract_transcript_preview(&tx_path).unwrap();
        assert_eq!(
            refreshed.summary,
            "Hoàn tất cập nhật và toàn bộ test đã xanh."
        );

        // Large file (> 64 KiB) whose tail only has synthetic tool calls falls back cleanly.
        let large_path = dir.path().join("large_transcript.jsonl");
        let mut large = String::new();
        large.push_str(
            r#"{"step_index":0,"source":"USER","type":"USER_INPUT","content":"<USER_REQUEST>\nPrompt đầu tiên\n</USER_REQUEST>"}"#,
        );
        large.push('\n');
        large.push_str(
            r#"{"step_index":1,"source":"MODEL","type":"PLANNER_RESPONSE","content":"Tóm tắt quan trọng trước loạt tool dài."}"#,
        );
        large.push('\n');
        let padding_arg = "x".repeat(4096);
        for step in 2..24 {
            large.push_str(&format!(
                r#"{{"step_index":{step},"source":"MODEL","type":"PLANNER_RESPONSE","content":"","tool_calls":[{{"name":"read_file","args":{{"Path":"/repo/{padding_arg}.rs"}}}}]}}"#
            ));
            large.push('\n');
        }
        std::fs::write(&large_path, large).unwrap();
        let large_preview = extract_transcript_preview(&large_path).unwrap();
        assert_eq!(
            large_preview.summary,
            "Tóm tắt quan trọng trước loạt tool dài."
        );
    }
}
