use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde::de::Deserializer;
use serde::{Deserialize, de::DeserializeOwned};

use crate::attachments::{AttachmentRecord, MessageAttachmentBinding};
use crate::automation::models::{AutomationJob, AutomationRun};
use crate::models::{
    AgentType, ChatMessage, CoreError, Project, Session, SessionBranchOrigin, SessionGroup,
    SessionLabel, SessionLifecycleState,
};
use crate::time_parse::{epoch_float_to_millis, epoch_int_to_millis, parse_flexible_timestamp_ms};
use crate::workflow::models::{WorkflowRun, WorkflowTemplate};

const LEGACY_CLIPBOARD_MARKER: &str = "Đã copy tin nhắn vào Clipboard trên Mac";

const HUB_BUCKETS_SQL: &str = "SELECT bucket, id, payload FROM kv_records WHERE bucket IN (
    'project',
    'hidden_project',
    'session',
    'session_title',
    'session_project',
    'session_pin',
    'session_label_def',
    'session_labels',
    'session_group_def',
    'session_group',
    'session_lifecycle',
    'session_parent',
    'session_completed_at',
    'deleted_session',
    'session_agent_meta',
    'workflow_template',
    'workflow_run',
    'automation_job',
    'automation_run'
)";

const HUB_WORKFLOW_BUCKETS_SQL: &str =
    "SELECT bucket, id, payload FROM kv_records WHERE bucket IN (
    'workflow_template',
    'workflow_run'
)";

const HUB_AUTOMATION_BUCKETS_SQL: &str =
    "SELECT bucket, id, payload FROM kv_records WHERE bucket IN (
    'automation_job',
    'automation_run'
)";

const HUB_BRANCH_ORIGINS_SQL: &str = "SELECT
    id,
    COALESCE(json_valid(payload), 0),
    CASE WHEN json_valid(payload) THEN json_type(payload, '$.origin') ELSE NULL END,
    CASE WHEN json_valid(payload) AND json_type(payload, '$.origin') = 'object'
         THEN json_extract(payload, '$.origin')
         ELSE NULL
    END
FROM kv_records
WHERE bucket = 'session_branch'";

/// Workspace path and display name override stored in the `session_project` bucket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionProjectOverride {
    pub workspace_path: String,
    pub project_name: String,
}

/// Hydrated active agent, model, and multi-agent status from `session_agent_meta`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SessionAgentMetaOverlay {
    pub active_agent: Option<AgentType>,
    pub model: String,
    pub model_by_agent: HashMap<String, String>,
    pub is_multi_agent: bool,
}

/// Raw collections and metadata loaded read-only from `hub.db`.
#[derive(Debug, Clone, Default)]
pub struct HubData {
    pub projects: HashMap<String, Project>,
    pub hidden_projects: HashSet<String>,
    pub sessions: HashMap<String, Session>,
    pub session_titles: HashMap<String, String>,
    pub session_projects: HashMap<String, SessionProjectOverride>,
    pub session_pins: HashMap<String, i64>,
    pub labels: HashMap<String, SessionLabel>,
    pub session_labels: HashMap<String, Vec<String>>,
    pub groups: HashMap<String, SessionGroup>,
    pub session_groups: HashMap<String, String>,
    pub session_lifecycles: HashMap<String, SessionLifecycleState>,
    pub session_parents: HashMap<String, String>,
    pub session_completed_at: HashMap<String, i64>,
    pub deleted_sessions: HashSet<String>,
    pub multi_agent_sessions: HashSet<String>,
    pub peer_owner: HashMap<String, String>,
    pub session_agent_meta: HashMap<String, SessionAgentMetaOverlay>,
    pub session_branch_origins: HashMap<String, SessionBranchOrigin>,
    pub workflow_templates: HashMap<String, WorkflowTemplate>,
    pub workflow_runs: HashMap<String, WorkflowRun>,
    pub automation_jobs: HashMap<String, AutomationJob>,
    pub automation_runs: HashMap<String, AutomationRun>,
    pub warnings: Vec<String>,
}

/// Opens a SQLite database strictly read-only with a 5-second busy timeout.
///
/// Retries briefly on transient `SQLITE_CANTOPEN` / `SQLITE_BUSY` / `SQLITE_LOCKED`
/// errors when the file exists (e.g. concurrent WAL `-shm` initialization races),
/// and includes the database path and SQLite error codes in returned errors.
pub fn open_sqlite_readonly(path: &Path) -> Result<Connection, CoreError> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let backoff_ms = [25_u64, 50_u64];
    let mut attempt = 0_usize;
    let conn = loop {
        match Connection::open_with_flags(path, flags) {
            Ok(conn) => break conn,
            Err(err)
                if attempt < backoff_ms.len() && path.exists() && is_transient_open_err(&err) =>
            {
                std::thread::sleep(Duration::from_millis(backoff_ms[attempt]));
                attempt = attempt.saturating_add(1);
            }
            Err(err) => return Err(sqlite_err_with_path(path, err)),
        }
    };
    conn.busy_timeout(Duration::from_secs(5))
        .map_err(|err| sqlite_err_with_path(path, err))?;
    Ok(conn)
}

/// Reads the 19 needed `kv_records` buckets from `hub.db` without loading `permission` or `message`.
pub fn read_hub_data(db_path: &Path) -> Result<HubData, CoreError> {
    if !db_path.exists() {
        return Ok(HubData {
            warnings: vec![format!("hub.db not found at {}", db_path.display())],
            ..Default::default()
        });
    }

    let conn = open_sqlite_readonly(db_path)?;
    let mut stmt = match conn.prepare(HUB_BUCKETS_SQL) {
        Ok(stmt) => stmt,
        Err(err) if is_missing_kv_records_table(&err) => {
            return Ok(HubData {
                warnings: vec![format!("kv_records table missing in {}", db_path.display())],
                ..Default::default()
            });
        }
        Err(err) => return Err(sqlite_err(err)),
    };

    let mut data = HubData::default();
    let mut rows = stmt.query([]).map_err(sqlite_err)?;
    while let Some(row) = rows.next().map_err(sqlite_err)? {
        let bucket: String = row.get(0).map_err(sqlite_err)?;
        let id: String = row.get(1).map_err(sqlite_err)?;
        let payload: String = row.get(2).map_err(sqlite_err)?;
        apply_hub_record(&mut data, &bucket, &id, &payload);
    }
    load_hub_branch_origins(&conn, &mut data)?;

    Ok(data)
}

/// Workflow templates and runs loaded read-only from `hub.db`.
pub(crate) type HubWorkflowData = (
    HashMap<String, WorkflowTemplate>,
    HashMap<String, WorkflowRun>,
);

/// Fast read-only query of only `'workflow_template'` and `'workflow_run'` buckets from `hub.db`.
pub(crate) fn read_hub_workflow_data(db_path: &Path) -> Result<HubWorkflowData, CoreError> {
    if !db_path.exists() {
        return Ok((HashMap::new(), HashMap::new()));
    }

    let conn = open_sqlite_readonly(db_path)?;
    let mut stmt = match conn.prepare(HUB_WORKFLOW_BUCKETS_SQL) {
        Ok(stmt) => stmt,
        Err(err) if is_missing_kv_records_table(&err) => {
            return Ok((HashMap::new(), HashMap::new()));
        }
        Err(err) => return Err(sqlite_err_with_path(db_path, err)),
    };

    let mut templates = HashMap::new();
    let mut runs = HashMap::new();
    let mut rows = stmt
        .query([])
        .map_err(|err| sqlite_err_with_path(db_path, err))?;
    while let Some(row) = rows
        .next()
        .map_err(|err| sqlite_err_with_path(db_path, err))?
    {
        let bucket: String = row
            .get(0)
            .map_err(|err| sqlite_err_with_path(db_path, err))?;
        let id: String = row
            .get(1)
            .map_err(|err| sqlite_err_with_path(db_path, err))?;
        let payload: String = row
            .get(2)
            .map_err(|err| sqlite_err_with_path(db_path, err))?;
        apply_hub_workflow_record(&mut templates, &mut runs, None, &bucket, &id, &payload);
    }
    Ok((templates, runs))
}

/// Automation jobs and runs loaded read-only from `hub.db`.
pub type HubAutomationData = (
    HashMap<String, AutomationJob>,
    HashMap<String, AutomationRun>,
);

/// Fast read-only query of only `'automation_job'` and `'automation_run'` buckets from `hub.db`.
pub fn read_hub_automation_data(hub_db_path: &Path) -> Result<HubAutomationData, CoreError> {
    if !hub_db_path.exists() {
        return Ok((HashMap::new(), HashMap::new()));
    }

    let conn = open_sqlite_readonly(hub_db_path)?;
    let mut stmt = match conn.prepare(HUB_AUTOMATION_BUCKETS_SQL) {
        Ok(stmt) => stmt,
        Err(err) if is_missing_kv_records_table(&err) => {
            return Ok((HashMap::new(), HashMap::new()));
        }
        Err(err) => return Err(sqlite_err_with_path(hub_db_path, err)),
    };

    let mut jobs = HashMap::new();
    let mut runs = HashMap::new();
    let mut rows = stmt
        .query([])
        .map_err(|err| sqlite_err_with_path(hub_db_path, err))?;
    while let Some(row) = rows
        .next()
        .map_err(|err| sqlite_err_with_path(hub_db_path, err))?
    {
        let bucket: String = row
            .get(0)
            .map_err(|err| sqlite_err_with_path(hub_db_path, err))?;
        let id: String = row
            .get(1)
            .map_err(|err| sqlite_err_with_path(hub_db_path, err))?;
        let payload: String = row
            .get(2)
            .map_err(|err| sqlite_err_with_path(hub_db_path, err))?;
        apply_hub_automation_record(&mut jobs, &mut runs, None, &bucket, &id, &payload);
    }
    Ok((jobs, runs))
}

fn load_hub_branch_origins(conn: &Connection, data: &mut HubData) -> Result<(), CoreError> {
    let mut stmt = conn.prepare(HUB_BRANCH_ORIGINS_SQL).map_err(sqlite_err)?;
    let mut rows = stmt.query([]).map_err(sqlite_err)?;
    while let Some(row) = rows.next().map_err(sqlite_err)? {
        let id: String = row.get(0).map_err(sqlite_err)?;
        let trimmed_id = id.trim();
        if trimmed_id.is_empty() {
            continue;
        }
        let is_valid_json: i64 = row.get(1).map_err(sqlite_err)?;
        if is_valid_json == 0 {
            data.warnings.push(format!(
                "corrupt JSON in hub.db bucket 'session_branch' id '{id}'"
            ));
            continue;
        }
        let origin_type: Option<String> = row.get(2).map_err(sqlite_err)?;
        let Some(origin_type) = origin_type else {
            continue;
        };
        if origin_type == "null" {
            continue;
        }
        if origin_type != "object" {
            data.warnings.push(format!(
                "unexpected origin shape in hub.db bucket 'session_branch' id '{id}'"
            ));
            continue;
        }
        let Some(origin_payload) = row.get::<_, Option<String>>(3).map_err(sqlite_err)? else {
            continue;
        };
        let Some(mut origin) =
            parse_payload::<SessionBranchOrigin>(data, "session_branch", &id, &origin_payload)
        else {
            continue;
        };
        origin.source_session_id = origin.source_session_id.trim().to_string();
        origin.source_session_title = origin.source_session_title.trim().to_string();
        if origin.source_session_id.is_empty() {
            continue;
        }
        data.session_branch_origins
            .insert(trimmed_id.to_string(), origin);
    }
    Ok(())
}

/// Lazily loads and sorts `session_branch` snapshot messages for a single `session_id`.
pub fn load_hub_branch_snapshots(
    db_path: &Path,
    session_id: &str,
) -> Result<Vec<ChatMessage>, CoreError> {
    let sid = session_id.trim();
    if !db_path.exists() || sid.is_empty() {
        return Ok(Vec::new());
    }

    let conn = open_sqlite_readonly(db_path)?;
    let mut snapshots = load_branch_snapshot_messages(&conn, sid)?;
    snapshots.sort_by(compare_messages);
    Ok(snapshots)
}

/// Lazily loads branch snapshot and live chat messages for a single `session_id` from `hub.db`.
pub fn load_hub_messages(db_path: &Path, session_id: &str) -> Result<Vec<ChatMessage>, CoreError> {
    let sid = session_id.trim();
    if !db_path.exists() || sid.is_empty() {
        return Ok(Vec::new());
    }

    let conn = open_sqlite_readonly(db_path)?;
    let mut snapshots = load_branch_snapshot_messages(&conn, sid)?;
    let mut live_messages = load_live_messages(&conn, sid)?;

    snapshots.sort_by(compare_messages);
    live_messages.sort_by(|(a, a_row_id), (b, b_row_id)| {
        compare_messages(a, b).then_with(|| a_row_id.cmp(b_row_id))
    });

    snapshots.extend(live_messages.into_iter().map(|(msg, _)| msg));
    Ok(snapshots)
}

/// Reads a single `attachment` record from legacy `hub.db` strictly read-only.
/// Returns `Ok(None)` when the DB or row is absent.
pub fn load_hub_attachment_record(
    db_path: &Path,
    id: &str,
) -> Result<Option<AttachmentRecord>, CoreError> {
    let id = id.trim();
    if id.is_empty() || !db_path.exists() {
        return Ok(None);
    }
    let conn = open_sqlite_readonly(db_path)?;
    let mut stmt = match conn
        .prepare("SELECT payload FROM kv_records WHERE bucket = 'attachment' AND id = ?1")
    {
        Ok(stmt) => stmt,
        Err(err) if is_missing_kv_records_table(&err) => return Ok(None),
        Err(err) => return Err(sqlite_err(err)),
    };
    let payload: Option<String> = stmt
        .query_row([id], |row| row.get(0))
        .optional()
        .map_err(sqlite_err)?;
    let Some(raw) = payload else {
        return Ok(None);
    };
    serde_json::from_str::<AttachmentRecord>(&raw)
        .map(Some)
        .map_err(|err| CoreError::Parse(format!("corrupt hub.db attachment '{id}': {err}")))
}

/// Reads the `session_msg_attachments` binding list for `session_id` from
/// legacy `hub.db` strictly read-only. Returns an empty vec when absent.
pub fn load_hub_message_attachment_bindings(
    db_path: &Path,
    session_id: &str,
) -> Result<Vec<MessageAttachmentBinding>, CoreError> {
    let sid = session_id.trim();
    if sid.is_empty() || !db_path.exists() {
        return Ok(Vec::new());
    }
    let conn = open_sqlite_readonly(db_path)?;
    let mut stmt = match conn.prepare(
        "SELECT payload FROM kv_records WHERE bucket = 'session_msg_attachments' AND id = ?1",
    ) {
        Ok(stmt) => stmt,
        Err(err) if is_missing_kv_records_table(&err) => return Ok(Vec::new()),
        Err(err) => return Err(sqlite_err(err)),
    };
    let payload: Option<String> = stmt
        .query_row([sid], |row| row.get(0))
        .optional()
        .map_err(sqlite_err)?;
    let Some(raw) = payload else {
        return Ok(Vec::new());
    };
    serde_json::from_str::<Vec<MessageAttachmentBinding>>(&raw).map_err(|err| {
        CoreError::Parse(format!(
            "corrupt hub.db session_msg_attachments '{sid}': {err}"
        ))
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileFingerprint {
    len: u64,
    modified: Option<SystemTime>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HubDbFingerprint {
    db: FileFingerprint,
    wal: Option<FileFingerprint>,
}

fn file_fingerprint(path: &Path) -> Option<FileFingerprint> {
    let meta = std::fs::metadata(path).ok()?;
    Some(FileFingerprint {
        len: meta.len(),
        modified: meta.modified().ok(),
    })
}

fn hub_db_wal_path(db_path: &Path) -> PathBuf {
    let mut wal = db_path.as_os_str().to_os_string();
    wal.push("-wal");
    PathBuf::from(wal)
}

fn hub_db_fingerprint(db_path: &Path) -> Option<HubDbFingerprint> {
    let db = file_fingerprint(db_path)?;
    let wal = file_fingerprint(&hub_db_wal_path(db_path));
    Some(HubDbFingerprint { db, wal })
}

struct CachedHubAgentMetas {
    fingerprint: HubDbFingerprint,
    rows: HashMap<String, String>,
    #[cfg(test)]
    reload_count: usize,
}

fn hub_agent_meta_cache() -> &'static Mutex<HashMap<PathBuf, CachedHubAgentMetas>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedHubAgentMetas>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn load_hub_agent_meta_rows_from_db(db_path: &Path) -> Result<HashMap<String, String>, CoreError> {
    let conn = open_sqlite_readonly(db_path)?;
    let mut stmt = match conn
        .prepare("SELECT id, payload FROM kv_records WHERE bucket = 'session_agent_meta'")
    {
        Ok(stmt) => stmt,
        Err(err) if is_missing_kv_records_table(&err) => return Ok(HashMap::new()),
        Err(err) => return Err(sqlite_err(err)),
    };
    let mut rows = stmt.query([]).map_err(sqlite_err)?;
    let mut map = HashMap::new();
    while let Some(row) = rows.next().map_err(sqlite_err)? {
        let primary_id: String = row.get(0).map_err(sqlite_err)?;
        let primary_trimmed = primary_id.trim();
        if primary_trimmed.is_empty() {
            continue;
        }
        let payload: String = row.get(1).map_err(sqlite_err)?;
        map.insert(primary_trimmed.to_string(), payload);
    }
    Ok(map)
}

fn with_cached_hub_agent_meta_rows<T>(
    db_path: &Path,
    f: impl FnOnce(&HashMap<String, String>) -> Result<T, CoreError>,
) -> Result<T, CoreError> {
    let Some(fingerprint) = hub_db_fingerprint(db_path) else {
        let mut cache = hub_agent_meta_cache()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        cache.remove(db_path);
        let empty = HashMap::new();
        return f(&empty);
    };

    {
        let cache = hub_agent_meta_cache()
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = cache.get(db_path)
            && entry.fingerprint == fingerprint
        {
            return f(&entry.rows);
        }
    }

    let rows = load_hub_agent_meta_rows_from_db(db_path)?;
    let result = f(&rows);

    let mut cache = hub_agent_meta_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    #[cfg(test)]
    let reload_count = cache
        .get(db_path)
        .map(|entry| entry.reload_count.saturating_add(1))
        .unwrap_or(1);
    cache.insert(
        db_path.to_path_buf(),
        CachedHubAgentMetas {
            fingerprint,
            rows,
            #[cfg(test)]
            reload_count,
        },
    );
    result
}

#[cfg(test)]
fn hub_agent_meta_reload_count(db_path: &Path) -> usize {
    let cache = hub_agent_meta_cache()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache
        .get(db_path)
        .map(|entry| entry.reload_count)
        .unwrap_or(0)
}

/// Reads the full `session_agent_meta/{session_id}` record from legacy `hub.db` strictly read-only.
///
/// Results are served from an in-memory cache keyed by the `hub.db` and `hub.db-wal` file
/// fingerprints so frequent pollers do not repeatedly open the large WAL database.
pub fn load_hub_session_agent_meta(
    db_path: &Path,
    session_id: &str,
) -> Result<Option<crate::handoff::SessionAgentMeta>, CoreError> {
    let sid = session_id.trim();
    if sid.is_empty() || !db_path.exists() {
        return Ok(None);
    }
    with_cached_hub_agent_meta_rows(db_path, |rows| {
        let Some(raw) = rows.get(sid) else {
            return Ok(None);
        };
        let meta =
            serde_json::from_str::<crate::handoff::SessionAgentMeta>(raw).map_err(|err| {
                CoreError::Parse(format!("corrupt hub.db session_agent_meta '{sid}': {err}"))
            })?;
        Ok(Some(meta))
    })
}

/// Scans `session_agent_meta` in legacy `hub.db` strictly read-only and returns `{ peer_id -> primary_id }`.
///
/// Reuses the same fingerprint-keyed in-memory cache as [`load_hub_session_agent_meta`].
pub fn load_hub_peer_owners(db_path: &Path) -> Result<HashMap<String, String>, CoreError> {
    if !db_path.exists() {
        return Ok(HashMap::new());
    }
    with_cached_hub_agent_meta_rows(db_path, |rows| {
        let mut owners = HashMap::new();
        for (primary_id, payload) in rows {
            let Ok(meta) = serde_json::from_str::<crate::handoff::SessionAgentMeta>(payload) else {
                continue;
            };
            for peer_id in meta.all_peer_session_ids() {
                if peer_id != *primary_id {
                    owners.insert(peer_id, primary_id.clone());
                }
            }
        }
        Ok(owners)
    })
}

fn load_branch_snapshot_messages(
    conn: &Connection,
    session_id: &str,
) -> Result<Vec<ChatMessage>, CoreError> {
    let mut stmt = match conn
        .prepare("SELECT payload FROM kv_records WHERE bucket = 'session_branch' AND id = ?1")
    {
        Ok(stmt) => stmt,
        Err(err) if is_missing_kv_records_table(&err) => return Ok(Vec::new()),
        Err(err) => return Err(sqlite_err(err)),
    };

    let payload: Option<String> = stmt
        .query_row([session_id], |row| row.get(0))
        .optional()
        .map_err(sqlite_err)?;

    let Some(raw) = payload else {
        return Ok(Vec::new());
    };
    let Ok(mut branch) = serde_json::from_str::<SessionBranchPayload>(&raw) else {
        return Ok(Vec::new());
    };

    for msg in &mut branch.snapshot_messages {
        msg.is_branch_context = true;
    }
    Ok(branch.snapshot_messages)
}

fn load_live_messages(
    conn: &Connection,
    session_id: &str,
) -> Result<Vec<(ChatMessage, String)>, CoreError> {
    let mut stmt = match conn.prepare(
        "SELECT id, payload FROM kv_records WHERE bucket = 'message' AND id LIKE ?1 ESCAPE '\\'",
    ) {
        Ok(stmt) => stmt,
        Err(err) if is_missing_kv_records_table(&err) => return Ok(Vec::new()),
        Err(err) => return Err(sqlite_err(err)),
    };

    let pattern = format!("{}:%", escape_sql_like(session_id));
    let mut rows = stmt.query([pattern]).map_err(sqlite_err)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(sqlite_err)? {
        let row_id: String = row.get(0).map_err(sqlite_err)?;
        // SQLite LIKE is ASCII case-insensitive by default, so enforce exact `session_id:` prefix.
        if !row_id
            .strip_prefix(session_id)
            .is_some_and(|rest| rest.starts_with(':'))
        {
            continue;
        }
        let payload: String = row.get(1).map_err(sqlite_err)?;
        let Ok(msg) = serde_json::from_str::<ChatMessage>(&payload) else {
            continue;
        };
        if is_legacy_clipboard_system_message(&msg) {
            continue;
        }
        out.push((msg, row_id));
    }

    Ok(out)
}

fn apply_hub_record(data: &mut HubData, bucket: &str, id: &str, payload: &str) {
    let trimmed_id = id.trim();
    match bucket {
        "project" => {
            let Some(mut proj) = parse_payload::<Project>(data, bucket, id, payload) else {
                return;
            };
            let proj_id = proj.id.trim().to_string();
            if proj_id.is_empty() {
                return;
            }
            proj.id = proj_id.clone();
            let raw_path = proj.path.trim();
            proj.path = if raw_path.is_empty() {
                String::new()
            } else {
                clean_unix_path(raw_path)
            };
            data.projects.insert(proj_id, proj);
        }
        "hidden_project" if !trimmed_id.is_empty() => {
            data.hidden_projects.insert(trimmed_id.to_lowercase());
        }
        "session" => {
            let Some(mut sess) = parse_payload::<Session>(data, bucket, id, payload) else {
                return;
            };
            let sess_id = sess.id.trim().to_string();
            if sess_id.is_empty() {
                return;
            }
            sess.id = sess_id.clone();
            data.sessions.insert(sess_id, sess);
        }
        "session_title" => {
            let Some(rec) = parse_payload::<SessionTitlePayload>(data, bucket, id, payload) else {
                return;
            };
            let title = rec.title.trim();
            if !trimmed_id.is_empty() && !title.is_empty() {
                data.session_titles
                    .insert(trimmed_id.to_string(), title.to_string());
            }
        }
        "session_project" => {
            let Some(rec) = parse_payload::<SessionProjectPayload>(data, bucket, id, payload)
            else {
                return;
            };
            let ws_raw = rec.workspace_path.trim();
            if trimmed_id.is_empty() || ws_raw.is_empty() {
                return;
            }
            let workspace_path = clean_unix_path(ws_raw);
            let pn_trimmed = rec.project_name.trim();
            let project_name = if pn_trimmed.is_empty() {
                path_basename(&workspace_path)
            } else {
                pn_trimmed.to_string()
            };
            data.session_projects.insert(
                trimmed_id.to_string(),
                SessionProjectOverride {
                    workspace_path,
                    project_name,
                },
            );
        }
        "session_pin" => {
            let Some(rec) = parse_payload::<SessionPinPayload>(data, bucket, id, payload) else {
                return;
            };
            insert_positive_timestamp(&mut data.session_pins, trimmed_id, rec.pinned_at.as_ref());
        }
        "session_label_def" => {
            let Some(mut lbl) = parse_payload::<SessionLabel>(data, bucket, id, payload) else {
                return;
            };
            let lbl_id = lbl.id.trim().to_string();
            if lbl_id.is_empty() {
                return;
            }
            lbl.id = lbl_id.clone();
            data.labels.insert(lbl_id, lbl);
        }
        "session_labels" => {
            let Some(rec) = parse_payload::<SessionLabelsPayload>(data, bucket, id, payload) else {
                return;
            };
            if trimmed_id.is_empty() {
                return;
            }
            let deduped = dedupe_trimmed_non_empty(&rec.label_ids);
            if !deduped.is_empty() {
                data.session_labels.insert(trimmed_id.to_string(), deduped);
            }
        }
        "session_group_def" => {
            let Some(mut grp) = parse_payload::<SessionGroup>(data, bucket, id, payload) else {
                return;
            };
            let grp_id = grp.id.trim().to_string();
            if grp_id.is_empty() {
                return;
            }
            grp.id = grp_id.clone();
            grp.project_id = grp.project_id.trim().to_string();
            data.groups.insert(grp_id, grp);
        }
        "session_group" => {
            let Some(rec) = parse_payload::<SessionGroupPayload>(data, bucket, id, payload) else {
                return;
            };
            let group_id = rec.group_id.trim();
            if !trimmed_id.is_empty() && !group_id.is_empty() {
                data.session_groups
                    .insert(trimmed_id.to_string(), group_id.to_string());
            }
        }
        "session_lifecycle" => {
            let Some(rec) = parse_payload::<SessionLifecyclePayload>(data, bucket, id, payload)
            else {
                return;
            };
            if trimmed_id.is_empty() {
                return;
            }
            if let Some(state) = parse_lifecycle_state(&rec.state) {
                data.session_lifecycles
                    .insert(trimmed_id.to_string(), state);
            }
        }
        "session_parent" => {
            let Some(rec) = parse_payload::<SessionParentPayload>(data, bucket, id, payload) else {
                return;
            };
            let parent_id = rec.parent_session_id.trim();
            if !trimmed_id.is_empty() && !parent_id.is_empty() && trimmed_id != parent_id {
                data.session_parents
                    .insert(trimmed_id.to_string(), parent_id.to_string());
            }
        }
        "session_completed_at" => {
            let Some(rec) = parse_payload::<SessionCompletedAtPayload>(data, bucket, id, payload)
            else {
                return;
            };
            insert_positive_timestamp(
                &mut data.session_completed_at,
                trimmed_id,
                rec.completed_at.as_ref(),
            );
        }
        "deleted_session" => {
            if parse_payload::<serde_json::Value>(data, bucket, id, payload).is_none() {
                return;
            }
            if !trimmed_id.is_empty() {
                data.deleted_sessions.insert(trimmed_id.to_string());
            }
        }
        "session_agent_meta" => {
            let Some(rec) = parse_payload::<SessionAgentMetaPayload>(data, bucket, id, payload)
            else {
                return;
            };
            if trimmed_id.is_empty() {
                return;
            }
            let Some(peers) = extract_peer_sessions(data, id, rec.peer_sessions) else {
                return;
            };
            let is_multi_agent = !peers.is_empty();
            if is_multi_agent {
                data.multi_agent_sessions.insert(trimmed_id.to_string());
                for peer_id in peers {
                    if peer_id != trimmed_id {
                        data.peer_owner.insert(peer_id, trimmed_id.to_string());
                    }
                }
            }
            let overlay = SessionAgentMetaOverlay {
                active_agent: AgentType::from_non_empty_str(&rec.active_agent),
                model: rec.model.trim().to_string(),
                model_by_agent: normalize_model_by_agent(rec.model_by_agent),
                is_multi_agent,
            };
            data.session_agent_meta
                .insert(trimmed_id.to_string(), overlay);
        }
        "workflow_template" | "workflow_run" => {
            apply_hub_workflow_record(
                &mut data.workflow_templates,
                &mut data.workflow_runs,
                Some(&mut data.warnings),
                bucket,
                id,
                payload,
            );
        }
        "automation_job" | "automation_run" => {
            apply_hub_automation_record(
                &mut data.automation_jobs,
                &mut data.automation_runs,
                Some(&mut data.warnings),
                bucket,
                id,
                payload,
            );
        }
        _ => {}
    }
}

fn apply_hub_workflow_record(
    templates: &mut HashMap<String, WorkflowTemplate>,
    runs: &mut HashMap<String, WorkflowRun>,
    warnings: Option<&mut Vec<String>>,
    bucket: &str,
    id: &str,
    payload: &str,
) {
    let trimmed_id = id.trim();
    match bucket {
        "workflow_template" => match serde_json::from_str::<WorkflowTemplate>(payload) {
            Ok(mut tpl) => {
                let tpl_id = if tpl.id.trim().is_empty() {
                    trimmed_id.to_string()
                } else {
                    tpl.id.trim().to_string()
                };
                if !tpl_id.is_empty() {
                    tpl.id = tpl_id.clone();
                    templates.insert(tpl_id, tpl);
                }
            }
            Err(err) => {
                if let Some(w) = warnings {
                    w.push(format!(
                        "corrupt JSON in hub.db bucket '{bucket}' id '{id}': {err}"
                    ));
                }
            }
        },
        "workflow_run" => match serde_json::from_str::<WorkflowRun>(payload) {
            Ok(mut run) => {
                let run_id = if run.id.trim().is_empty() {
                    trimmed_id.to_string()
                } else {
                    run.id.trim().to_string()
                };
                if !run_id.is_empty() {
                    run.id = run_id.clone();
                    runs.insert(run_id, run);
                }
            }
            Err(err) => {
                if let Some(w) = warnings {
                    w.push(format!(
                        "corrupt JSON in hub.db bucket '{bucket}' id '{id}': {err}"
                    ));
                }
            }
        },
        _ => {}
    }
}

fn apply_hub_automation_record(
    jobs: &mut HashMap<String, AutomationJob>,
    runs: &mut HashMap<String, AutomationRun>,
    warnings: Option<&mut Vec<String>>,
    bucket: &str,
    id: &str,
    payload: &str,
) {
    let trimmed_id = id.trim();
    match bucket {
        "automation_job" => match serde_json::from_str::<AutomationJob>(payload) {
            Ok(mut job) => {
                let job_id = if job.id.trim().is_empty() {
                    trimmed_id.to_string()
                } else {
                    job.id.trim().to_string()
                };
                if !job_id.is_empty() {
                    job.id = job_id.clone();
                    jobs.insert(job_id, job);
                }
            }
            Err(err) => {
                if let Some(w) = warnings {
                    w.push(format!(
                        "corrupt JSON in hub.db bucket '{bucket}' id '{id}': {err}"
                    ));
                }
            }
        },
        "automation_run" => match serde_json::from_str::<AutomationRun>(payload) {
            Ok(mut run) => {
                let run_id = if run.id.trim().is_empty() {
                    trimmed_id.to_string()
                } else {
                    run.id.trim().to_string()
                };
                if !run_id.is_empty() {
                    run.id = run_id.clone();
                    runs.insert(run_id, run);
                }
            }
            Err(err) => {
                if let Some(w) = warnings {
                    w.push(format!(
                        "corrupt JSON in hub.db bucket '{bucket}' id '{id}': {err}"
                    ));
                }
            }
        },
        _ => {}
    }
}

fn parse_payload<T: DeserializeOwned>(
    data: &mut HubData,
    bucket: &str,
    id: &str,
    payload: &str,
) -> Option<T> {
    match serde_json::from_str::<T>(payload) {
        Ok(val) => Some(val),
        Err(err) => {
            data.warnings.push(format!(
                "corrupt JSON in hub.db bucket '{bucket}' id '{id}': {err}"
            ));
            None
        }
    }
}

fn normalize_model_by_agent(raw: HashMap<String, Option<String>>) -> HashMap<String, String> {
    let mut out = HashMap::with_capacity(raw.len());
    for (agent_key, model_opt) in raw {
        let Some(agent) = AgentType::from_non_empty_str(&agent_key) else {
            continue;
        };
        let Some(model_raw) = model_opt else {
            continue;
        };
        let model_trimmed = model_raw.trim();
        if model_trimmed.is_empty() {
            continue;
        }
        out.insert(agent.as_str().to_string(), model_trimmed.to_string());
    }
    out
}

fn extract_peer_sessions(
    data: &mut HubData,
    id: &str,
    raw: Option<serde_json::Value>,
) -> Option<Vec<String>> {
    let items: Vec<String> = match raw {
        None | Some(serde_json::Value::Null) => return Some(Vec::new()),
        Some(serde_json::Value::Array(arr)) => arr
            .into_iter()
            .filter_map(|v| match v {
                serde_json::Value::String(s) => Some(s),
                _ => None,
            })
            .collect(),
        Some(serde_json::Value::Object(map)) => map
            .into_iter()
            .filter(|(k, _)| !k.trim().is_empty())
            .filter_map(|(_, v)| match v {
                serde_json::Value::String(s) => Some(s),
                _ => None,
            })
            .collect(),
        Some(_) => {
            data.warnings.push(format!(
                "unexpected peerSessions shape in hub.db bucket 'session_agent_meta' id '{id}'"
            ));
            return None;
        }
    };
    Some(dedupe_trimmed_non_empty(&items))
}

fn parse_lifecycle_state(raw: &str) -> Option<SessionLifecycleState> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "active" => Some(SessionLifecycleState::Active),
        "on_hold" => Some(SessionLifecycleState::OnHold),
        "complete" => Some(SessionLifecycleState::Complete),
        "dropped" => Some(SessionLifecycleState::Dropped),
        _ => None,
    }
}

fn insert_positive_timestamp(
    target: &mut HashMap<String, i64>,
    session_id: &str,
    raw: Option<&serde_json::Value>,
) {
    if session_id.is_empty() {
        return;
    }
    if let Some(ms) = raw.and_then(parse_json_timestamp_ms).filter(|&ms| ms > 0) {
        target.insert(session_id.to_string(), ms);
    }
}

fn parse_json_timestamp_ms(val: &serde_json::Value) -> Option<i64> {
    match val {
        serde_json::Value::String(raw) => parse_flexible_timestamp_ms(raw),
        serde_json::Value::Number(num) => num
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

pub(crate) fn dedupe_trimmed_non_empty(raw_ids: &[String]) -> Vec<String> {
    let mut seen = HashSet::with_capacity(raw_ids.len());
    let mut out = Vec::with_capacity(raw_ids.len());
    for raw in raw_ids {
        let trimmed = raw.trim();
        if trimmed.is_empty() || !seen.insert(trimmed) {
            continue;
        }
        out.push(trimmed.to_string());
    }
    out
}

pub(crate) fn clean_unix_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let rooted = trimmed.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for seg in trimmed.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if let Some(&last) = parts.last() {
                    if last != ".." {
                        parts.pop();
                    } else if !rooted {
                        parts.push("..");
                    }
                } else if !rooted {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    if rooted {
        if parts.is_empty() {
            "/".to_string()
        } else {
            format!("/{}", parts.join("/"))
        }
    } else if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    }
}

pub(crate) fn path_basename(clean_path: &str) -> String {
    if clean_path.is_empty() {
        return String::new();
    }
    if clean_path == "/" {
        return "/".to_string();
    }
    clean_path
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(clean_path)
        .to_string()
}

fn escape_sql_like(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

fn is_legacy_clipboard_system_message(msg: &ChatMessage) -> bool {
    msg.role == "system" && msg.content.contains(LEGACY_CLIPBOARD_MARKER)
}

fn compare_messages(a: &ChatMessage, b: &ChatMessage) -> std::cmp::Ordering {
    a.step_index
        .cmp(&b.step_index)
        .then_with(|| a.created_at_ms.cmp(&b.created_at_ms))
        .then_with(|| a.id.cmp(&b.id))
}

fn is_missing_kv_records_table(err: &rusqlite::Error) -> bool {
    err.to_string()
        .to_ascii_lowercase()
        .contains("no such table: kv_records")
}

fn sqlite_err(err: rusqlite::Error) -> CoreError {
    CoreError::Sqlite(err.to_string())
}

pub(crate) fn sqlite_err_with_path(path: &Path, err: rusqlite::Error) -> CoreError {
    match &err {
        rusqlite::Error::SqliteFailure(ffi, _) => CoreError::Sqlite(format!(
            "{err} (path={}, code={:?}/{})",
            path.display(),
            ffi.code,
            ffi.extended_code
        )),
        _ => CoreError::Sqlite(format!("{err} (path={})", path.display())),
    }
}

fn is_transient_open_err(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(ffi, _)
            if matches!(
                ffi.code,
                rusqlite::ErrorCode::CannotOpen
                    | rusqlite::ErrorCode::DatabaseBusy
                    | rusqlite::ErrorCode::DatabaseLocked
            )
    )
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct SessionTitlePayload {
    #[serde(deserialize_with = "deserialize_null_default")]
    title: String,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct SessionProjectPayload {
    #[serde(deserialize_with = "deserialize_null_default")]
    workspace_path: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    project_name: String,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct SessionPinPayload {
    #[serde(rename = "pinnedAt", alias = "pinnedAtMs")]
    pinned_at: Option<serde_json::Value>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct SessionLabelsPayload {
    #[serde(deserialize_with = "deserialize_null_default")]
    label_ids: Vec<String>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct SessionGroupPayload {
    #[serde(deserialize_with = "deserialize_null_default")]
    group_id: String,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct SessionLifecyclePayload {
    #[serde(deserialize_with = "deserialize_null_default")]
    state: String,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct SessionParentPayload {
    #[serde(deserialize_with = "deserialize_null_default")]
    parent_session_id: String,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct SessionCompletedAtPayload {
    #[serde(rename = "completedAt", alias = "completedAtMs")]
    completed_at: Option<serde_json::Value>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct SessionAgentMetaPayload {
    #[serde(deserialize_with = "deserialize_null_default")]
    active_agent: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    model: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    model_by_agent: HashMap<String, Option<String>>,
    peer_sessions: Option<serde_json::Value>,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct SessionBranchPayload {
    #[serde(deserialize_with = "deserialize_null_default")]
    snapshot_messages: Vec<ChatMessage>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{AgentType, ChatMessage, SessionLifecycleState, SessionStatus};
    use rusqlite::Connection;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_DB_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDb {
        path: PathBuf,
    }

    impl TempDb {
        fn new(label: &str) -> Self {
            let seq = TEST_DB_COUNTER.fetch_add(1, Ordering::Relaxed);
            let filename = format!(
                "agent-desk-hub-reader-{}-{}-{}.db",
                std::process::id(),
                seq,
                label
            );
            let path = std::env::temp_dir().join(filename);
            let _ = std::fs::remove_file(&path);
            Self { path }
        }

        fn path(&self) -> &std::path::Path {
            &self.path
        }

        fn create_kv_db(&self) -> Connection {
            let conn = Connection::open(&self.path).unwrap();
            conn.execute_batch(
                "CREATE TABLE kv_records (
                    bucket TEXT NOT NULL,
                    id TEXT NOT NULL,
                    payload TEXT NOT NULL,
                    updated_at TEXT NOT NULL,
                    PRIMARY KEY (bucket, id)
                );",
            )
            .unwrap();
            conn
        }
    }

    impl Drop for TempDb {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
            let wal = PathBuf::from(format!("{}-wal", self.path.display()));
            let shm = PathBuf::from(format!("{}-shm", self.path.display()));
            let _ = std::fs::remove_file(wal);
            let _ = std::fs::remove_file(shm);
        }
    }

    fn insert_kv(conn: &Connection, bucket: &str, id: &str, payload: &str) {
        conn.execute(
            "INSERT INTO kv_records (bucket, id, payload, updated_at) VALUES (?1, ?2, ?3, '2026-12-09T11:30:00Z')",
            (bucket, id, payload),
        )
        .unwrap();
    }

    #[test]
    fn missing_hub_db_returns_empty_data_with_warning() {
        let missing = TempDb::new("missing");
        assert!(!missing.path().exists());

        let data = read_hub_data(missing.path()).unwrap();
        assert!(data.projects.is_empty());
        assert!(data.hidden_projects.is_empty());
        assert!(data.sessions.is_empty());
        assert!(data.session_titles.is_empty());
        assert!(data.session_projects.is_empty());
        assert!(data.session_pins.is_empty());
        assert!(data.labels.is_empty());
        assert!(data.session_labels.is_empty());
        assert!(data.groups.is_empty());
        assert!(data.session_groups.is_empty());
        assert!(data.session_lifecycles.is_empty());
        assert!(data.session_parents.is_empty());
        assert!(data.session_completed_at.is_empty());
        assert!(data.deleted_sessions.is_empty());
        assert!(data.multi_agent_sessions.is_empty());
        assert!(data.peer_owner.is_empty());
        assert!(data.session_agent_meta.is_empty());
        assert_eq!(data.warnings.len(), 1);
    }

    #[test]
    fn reads_needed_buckets_and_ignores_permission_and_corrupt_rows() {
        let db = TempDb::new("all-buckets");
        let conn = db.create_kv_db();

        insert_kv(
            &conn,
            "project",
            "p1",
            r#"{"id":"p1","name":"Alpha","path":" /tmp/ws/../ws/alpha/ ","nodeId":"n1","source":"local","createdAt":"2026-12-09T11:30:00Z"}"#,
        );
        insert_kv(&conn, "hidden_project", "  Secret-Proj ", "true");
        insert_kv(
            &conn,
            "session",
            "s1",
            r#"{"id":"s1","agentType":"cursor","title":"Orig","status":"running","updatedAt":1796815800}"#,
        );
        insert_kv(&conn, "session_title", "s1", r#"{"title":"  New Title  "}"#);
        insert_kv(
            &conn,
            "session_project",
            "s1",
            r#"{"workspacePath":" /Users/dev/ws/my-app/ ","projectName":""}"#,
        );
        insert_kv(
            &conn,
            "session_project",
            "s2",
            r#"{"workspacePath":"/Users/dev/ws/other","projectName":"Explicit Name"}"#,
        );
        insert_kv(
            &conn,
            "session_pin",
            "s1",
            r#"{"pinnedAt":"2026-12-09T11:30:00Z"}"#,
        );
        insert_kv(
            &conn,
            "session_pin",
            "s_zero",
            r#"{"pinnedAt":"0001-01-01T00:00:00Z"}"#,
        );
        insert_kv(
            &conn,
            "session_label_def",
            "lbl_1",
            r#"{"id":"lbl_1","name":"Bug","color":"red"}"#,
        );
        insert_kv(
            &conn,
            "session_labels",
            "s1",
            r#"{"labelIds":[" lbl_1 ","","lbl_2","lbl_1"]}"#,
        );
        insert_kv(
            &conn,
            "session_group_def",
            "grp_1",
            r#"{"id":"grp_1","projectId":"p1","name":"Sprint 1"}"#,
        );
        insert_kv(&conn, "session_group", "s1", r#"{"groupId":" grp_1 "}"#);
        insert_kv(&conn, "session_lifecycle", "s1", r#"{"state":"on_hold"}"#);
        insert_kv(
            &conn,
            "session_lifecycle",
            "s_invalid_lc",
            r#"{"state":"mystery"}"#,
        );
        insert_kv(
            &conn,
            "session_parent",
            "s_child",
            r#"{"parentSessionId":" s1 "}"#,
        );
        insert_kv(&conn, "session_parent", "s1", r#"{"parentSessionId":"s1"}"#);
        insert_kv(
            &conn,
            "session_completed_at",
            "s1",
            r#"{"completedAt":1796815800}"#,
        );
        insert_kv(
            &conn,
            "deleted_session",
            " s_del ",
            r#"{"deletedAt":"2026-12-09T11:30:00Z"}"#,
        );
        insert_kv(
            &conn,
            "session_agent_meta",
            "s_multi",
            r#"{"peerSessions":[" s_peer_1 ","s_multi",""]}"#,
        );

        // Ignored bucket with corrupt JSON must NOT produce any warning.
        insert_kv(&conn, "permission", "perm_1", "{not valid json");
        // Corrupt JSON in included bucket MUST produce 1 warning without aborting valid rows.
        insert_kv(&conn, "session", "s_corrupt", "{corrupt session json");
        drop(conn);

        let data = read_hub_data(db.path()).unwrap();

        assert_eq!(data.projects.len(), 1);
        assert_eq!(data.projects["p1"].path, "/tmp/ws/alpha");
        assert!(data.hidden_projects.contains("secret-proj"));
        assert_eq!(data.sessions.len(), 1);
        assert_eq!(data.sessions["s1"].agent_type, AgentType::Cursor);
        assert_eq!(data.sessions["s1"].status, SessionStatus::Running);
        assert_eq!(
            data.session_titles.get("s1").map(String::as_str),
            Some("New Title")
        );
        assert_eq!(
            data.session_projects.get("s1"),
            Some(&SessionProjectOverride {
                workspace_path: "/Users/dev/ws/my-app".to_string(),
                project_name: "my-app".to_string(),
            })
        );
        assert_eq!(
            data.session_projects.get("s2"),
            Some(&SessionProjectOverride {
                workspace_path: "/Users/dev/ws/other".to_string(),
                project_name: "Explicit Name".to_string(),
            })
        );
        assert_eq!(data.session_pins.get("s1"), Some(&1_796_815_800_000));
        assert!(!data.session_pins.contains_key("s_zero"));
        assert_eq!(data.labels["lbl_1"].name, "Bug");
        assert_eq!(
            data.session_labels.get("s1"),
            Some(&vec!["lbl_1".to_string(), "lbl_2".to_string()])
        );
        assert_eq!(data.groups["grp_1"].name, "Sprint 1");
        assert_eq!(
            data.session_groups.get("s1").map(String::as_str),
            Some("grp_1")
        );
        assert_eq!(
            data.session_lifecycles.get("s1"),
            Some(&SessionLifecycleState::OnHold)
        );
        assert!(!data.session_lifecycles.contains_key("s_invalid_lc"));
        assert_eq!(
            data.session_parents.get("s_child").map(String::as_str),
            Some("s1")
        );
        assert!(!data.session_parents.contains_key("s1"));
        assert_eq!(
            data.session_completed_at.get("s1"),
            Some(&1_796_815_800_000)
        );
        assert!(data.deleted_sessions.contains("s_del"));
        assert!(data.multi_agent_sessions.contains("s_multi"));
        assert_eq!(
            data.peer_owner.get("s_peer_1").map(String::as_str),
            Some("s_multi")
        );
        assert!(!data.peer_owner.contains_key("s_multi"));
        assert_eq!(data.warnings.len(), 1);
    }

    #[test]
    fn load_hub_messages_escapes_like_wildcards_and_prepends_branch_snapshots() {
        let db = TempDb::new("messages");
        let conn = db.create_kv_db();

        insert_kv(
            &conn,
            "session_branch",
            "s_1",
            r#"{"snapshotMessages":[{"id":"s_1:branch:0","sessionId":"s_1","stepIndex":-1,"role":"assistant","content":"branched context","isBranchContext":false,"createdAt":"2026-12-09T11:29:00Z"}]}"#,
        );
        insert_kv(
            &conn,
            "message",
            "s_1:0",
            r#"{"id":"m2","sessionId":"s_1","stepIndex":2,"role":"assistant","content":"later","createdAt":"2026-12-09T11:31:00Z"}"#,
        );
        insert_kv(
            &conn,
            "message",
            "s_1:2",
            r#"{"id":"m1","sessionId":"s_1","stepIndex":0,"role":"user","content":"first","createdAt":"2026-12-09T11:30:00Z"}"#,
        );
        insert_kv(
            &conn,
            "message",
            "s_1:clip",
            r#"{"id":"m_clip","sessionId":"s_1","stepIndex":1,"role":"system","content":"Đã copy tin nhắn vào Clipboard trên Mac!"}"#,
        );
        insert_kv(
            &conn,
            "message",
            "sa1:0",
            r#"{"id":"m_sa1","sessionId":"sa1","stepIndex":0,"role":"user","content":"should not leak sa1"}"#,
        );
        insert_kv(
            &conn,
            "message",
            "s%1:0",
            r#"{"id":"m_pct","sessionId":"s%1","stepIndex":0,"role":"user","content":"should not leak s%1"}"#,
        );
        insert_kv(
            &conn,
            "message",
            r"s\1:0",
            r#"{"id":"m_bs","sessionId":"s\\1","stepIndex":0,"role":"user","content":"should not leak s\\1"}"#,
        );
        drop(conn);

        let msgs = load_hub_messages(db.path(), "s_1").unwrap();
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[0].content, "branched context");
        assert!(msgs[0].is_branch_context);
        assert_eq!(msgs[1].content, "first");
        assert_eq!(msgs[1].step_index, 0);
        assert!(!msgs[1].is_branch_context);
        assert_eq!(msgs[2].content, "later");
        assert_eq!(msgs[2].step_index, 2);
        assert!(!msgs[2].is_branch_context);

        let pct_msgs = load_hub_messages(db.path(), "s%1").unwrap();
        assert_eq!(pct_msgs.len(), 1);
        assert_eq!(pct_msgs[0].content, "should not leak s%1");

        let bs_msgs = load_hub_messages(db.path(), r"s\1").unwrap();
        assert_eq!(bs_msgs.len(), 1);
        assert_eq!(bs_msgs[0].content, r"should not leak s\1");
    }

    #[test]
    fn session_agent_meta_supports_go_map_and_empty_payloads() {
        let db = TempDb::new("agent-meta-map");
        let conn = db.create_kv_db();

        insert_kv(
            &conn,
            "session_agent_meta",
            "s_map",
            r#"{"primaryBackendAgent":"antigravity","activeAgent":"opencode","peerSessions":{"opencode":" peer_oc ","codex":"peer_cx"}}"#,
        );
        insert_kv(
            &conn,
            "session_agent_meta",
            "s_empty",
            r#"{"peerSessions":{}}"#,
        );
        insert_kv(
            &conn,
            "session_agent_meta",
            "s_null",
            r#"{"peerSessions":null}"#,
        );
        drop(conn);

        let data = read_hub_data(db.path()).unwrap();
        assert!(data.warnings.is_empty());
        assert!(data.multi_agent_sessions.contains("s_map"));
        assert!(!data.multi_agent_sessions.contains("s_empty"));
        assert!(!data.multi_agent_sessions.contains("s_null"));
        assert_eq!(
            data.peer_owner.get("peer_oc").map(String::as_str),
            Some("s_map")
        );
        assert_eq!(
            data.peer_owner.get("peer_cx").map(String::as_str),
            Some("s_map")
        );
    }

    #[test]
    fn empty_sqlite_db_without_kv_records_table_degrades_gracefully() {
        let db = TempDb::new("no-kv-table");
        let conn = Connection::open(db.path()).unwrap();
        conn.execute_batch("CREATE TABLE other (x INTEGER);")
            .unwrap();
        drop(conn);

        let data = read_hub_data(db.path()).unwrap();
        assert!(data.sessions.is_empty());
        assert_eq!(data.warnings.len(), 1);

        let msgs = load_hub_messages(db.path(), "s1").unwrap();
        assert!(msgs.is_empty());

        let missing = TempDb::new("missing-msgs");
        assert!(load_hub_messages(missing.path(), "s1").unwrap().is_empty());
        assert!(load_hub_messages(db.path(), "   ").unwrap().is_empty());
    }

    #[test]
    fn load_hub_messages_sorts_snapshots_and_tie_breaks_live_messages() {
        let db = TempDb::new("msg-sort");
        let conn = db.create_kv_db();

        insert_kv(
            &conn,
            "session_branch",
            "s1",
            r#"{"snapshotMessages":[{"id":"b2","stepIndex":0,"content":"snap-2"},{"id":"b1","stepIndex":-1,"content":"snap-1"}]}"#,
        );
        insert_kv(
            &conn,
            "message",
            "s1:a",
            r#"{"id":"m_b","stepIndex":1,"content":"same-time-b","createdAt":1796815800000}"#,
        );
        insert_kv(
            &conn,
            "message",
            "s1:b",
            r#"{"id":"m_a","stepIndex":1,"content":"same-time-a","createdAt":1796815800000}"#,
        );
        insert_kv(
            &conn,
            "message",
            "s1:c",
            r#"{"id":"m_early","stepIndex":1,"content":"earlier-time","createdAt":1796815700000}"#,
        );
        insert_kv(&conn, "message", "s1:corrupt", "{bad json");
        drop(conn);

        let msgs: Vec<ChatMessage> = load_hub_messages(db.path(), "s1").unwrap();
        let contents: Vec<&str> = msgs.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(
            contents,
            vec![
                "snap-1",
                "snap-2",
                "earlier-time",
                "same-time-a",
                "same-time-b"
            ]
        );
        assert!(msgs[0].is_branch_context);
        assert!(msgs[1].is_branch_context);
        assert!(!msgs[2].is_branch_context);
    }

    #[test]
    fn open_sqlite_readonly_opens_valid_db_and_rejects_writes() {
        let db = TempDb::new("readonly");
        let conn = db.create_kv_db();
        drop(conn);

        let ro = open_sqlite_readonly(db.path()).unwrap();
        let write_res = ro.execute("DELETE FROM kv_records", []);
        assert!(write_res.is_err());
    }

    #[test]
    fn open_sqlite_readonly_error_includes_path_and_code() {
        let db = TempDb::new("missing-readonly");
        let err = open_sqlite_readonly(db.path()).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains(&db.path().display().to_string()),
            "expected db path in error message, got: {msg}"
        );
        assert!(
            msg.contains("code="),
            "expected SQLite error code in error message, got: {msg}"
        );
    }

    #[test]
    fn load_hub_messages_filters_session_id_prefix_case_sensitively() {
        let db = TempDb::new("case-prefix");
        let conn = db.create_kv_db();

        insert_kv(
            &conn,
            "message",
            "ses_Ab1:0",
            r#"{"id":"m_upper","sessionId":"ses_Ab1","stepIndex":0,"role":"user","content":"exact case match"}"#,
        );
        insert_kv(
            &conn,
            "message",
            "ses_ab1:0",
            r#"{"id":"m_lower","sessionId":"ses_ab1","stepIndex":0,"role":"user","content":"wrong case leak"}"#,
        );
        insert_kv(
            &conn,
            "message",
            "ses_Ab1_extra:0",
            r#"{"id":"m_prefix","sessionId":"ses_Ab1_extra","stepIndex":0,"role":"user","content":"prefix without colon"}"#,
        );
        drop(conn);

        let msgs = load_hub_messages(db.path(), "ses_Ab1").unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].id, "m_upper");
        assert_eq!(msgs[0].content, "exact case match");
    }

    #[test]
    fn session_agent_meta_parses_active_agent_model_and_model_by_agent() {
        let db = TempDb::new("agent-meta-fields");
        let conn = db.create_kv_db();

        insert_kv(
            &conn,
            "session_agent_meta",
            "s_full",
            r#"{
                "activeAgent":" OpenCode ",
                "model":" openai/gpt-5 ",
                "modelByAgent":{"antigravity":" gemini-2.5-pro ","opencode":" claude-sonnet-4 ","codex":"   ","bad":null},
                "peerSessions":{"opencode":"peer_1"}
            }"#,
        );
        insert_kv(
            &conn,
            "session_agent_meta",
            "s_single",
            r#"{
                "activeAgent":"   ",
                "model":" gemini-2.5-flash ",
                "modelByAgent":{"antigravity":" gemini-2.5-pro "}
            }"#,
        );
        insert_kv(
            &conn,
            "session_agent_meta",
            "s_cursor_custom",
            r#"{
                "activeAgent":"cursor",
                "model":"",
                "modelByAgent":{"cursor":"grok-4"}
            }"#,
        );
        drop(conn);

        let data = read_hub_data(db.path()).unwrap();
        assert!(data.warnings.is_empty());

        let full = data.session_agent_meta.get("s_full").unwrap();
        assert_eq!(full.active_agent, Some(AgentType::OpenCode));
        assert_eq!(full.model, "openai/gpt-5");
        assert_eq!(
            full.model_by_agent.get("antigravity").map(String::as_str),
            Some("gemini-2.5-pro")
        );
        assert_eq!(
            full.model_by_agent.get("opencode").map(String::as_str),
            Some("claude-sonnet-4")
        );
        assert!(!full.model_by_agent.contains_key("codex"));
        assert!(!full.model_by_agent.contains_key("bad"));
        assert!(full.is_multi_agent);

        let single = data.session_agent_meta.get("s_single").unwrap();
        assert_eq!(single.active_agent, None);
        assert_eq!(single.model, "gemini-2.5-flash");
        assert_eq!(
            single.model_by_agent.get("antigravity").map(String::as_str),
            Some("gemini-2.5-pro")
        );
        assert!(!single.is_multi_agent);

        let cursor_meta = data.session_agent_meta.get("s_cursor_custom").unwrap();
        assert_eq!(cursor_meta.active_agent, Some(AgentType::Cursor));
        assert!(cursor_meta.model.is_empty());
        assert_eq!(
            cursor_meta.model_by_agent.get("cursor").map(String::as_str),
            Some("grok-4")
        );
        assert!(!cursor_meta.is_multi_agent);
    }

    #[test]
    fn load_hub_branch_snapshots_returns_sorted_snapshots_only() {
        let db = TempDb::new("branch-snapshots");
        let conn = db.create_kv_db();
        insert_kv(
            &conn,
            "session_branch",
            "s1",
            r#"{"snapshotMessages":[{"id":"b2","stepIndex":1,"content":"second"},{"id":"b1","stepIndex":0,"content":"first"}]}"#,
        );
        insert_kv(
            &conn,
            "message",
            "s1:0",
            r#"{"id":"m1","stepIndex":2,"content":"live message"}"#,
        );
        drop(conn);

        let snaps = load_hub_branch_snapshots(db.path(), "s1").unwrap();
        assert_eq!(snaps.len(), 2);
        assert_eq!(snaps[0].content, "first");
        assert!(snaps[0].is_branch_context);
        assert_eq!(snaps[1].content, "second");
        assert!(snaps[1].is_branch_context);

        let missing = TempDb::new("branch-missing");
        assert!(
            load_hub_branch_snapshots(missing.path(), "s1")
                .unwrap()
                .is_empty()
        );
        assert!(
            load_hub_branch_snapshots(db.path(), "  ")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn read_hub_data_loads_session_branch_origins_without_failing_on_corrupt_rows() {
        let db = TempDb::new("branch-origins");
        let conn = db.create_kv_db();

        // Include invalid ChatMessage shape inside snapshotMessages to prove read_hub_data
        // reads only $.origin without deserializing snapshotMessages.
        insert_kv(
            &conn,
            "session_branch",
            "s_branched",
            r#"{
                "origin":{
                    "sourceSessionId":"s_src",
                    "sourceSessionTitle":"Source Title",
                    "sourceStepIndex":4,
                    "snapshotCount":2,
                    "createdAt":"2026-12-09T11:30:00Z"
                },
                "snapshotMessages":[{"stepIndex":"ignored-not-an-int"}]
            }"#,
        );
        insert_kv(&conn, "session_branch", "s_corrupt", "{corrupt branch json");
        insert_kv(
            &conn,
            "session_branch",
            "s_no_origin",
            r#"{"snapshotMessages":[]}"#,
        );
        drop(conn);

        let data = read_hub_data(db.path()).unwrap();
        assert_eq!(
            data.session_branch_origins.get("s_branched"),
            Some(&crate::models::SessionBranchOrigin {
                source_session_id: "s_src".to_string(),
                source_session_title: "Source Title".to_string(),
                source_step_index: 4,
                snapshot_count: 2,
                created_at_ms: 1_796_815_800_000,
            })
        );
        assert!(!data.session_branch_origins.contains_key("s_corrupt"));
        assert!(!data.session_branch_origins.contains_key("s_no_origin"));
        assert_eq!(data.warnings.len(), 1);
    }

    #[test]
    fn read_hub_data_loads_workflow_buckets_and_warns_on_corrupt_json() {
        let db = TempDb::new("workflow-buckets");
        let conn = db.create_kv_db();

        insert_kv(
            &conn,
            "workflow_template",
            "wft-1",
            r#"{
                "id":"wft-1",
                "name":"Review Flow",
                "defaultAgent":"",
                "steps":[{"id":"s1","kind":"agent_prompt","prompt":"Review","agentType":"","sessionMode":""}],
                "createdAt":"2026-12-10T08:00:00Z",
                "updatedAt":"2026-12-10T09:00:00Z"
            }"#,
        );
        insert_kv(&conn, "workflow_template", "wft-bad", "{not json");
        insert_kv(
            &conn,
            "workflow_run",
            "wfr-1",
            r#"{
                "id":"wfr-1",
                "name":"Run 1",
                "nodeId":"mac-mini-local",
                "projectName":"agent-desk",
                "workspacePath":"/ws/agent-desk",
                "defaultAgent":"",
                "status":"paused",
                "currentStepIndex":0,
                "steps":[{"id":"s1","kind":"agent_prompt","prompt":"Review","status":"pending"}],
                "createdAt":"2026-12-10T08:00:00Z",
                "updatedAt":"2026-12-10T09:30:00Z"
            }"#,
        );
        insert_kv(&conn, "workflow_run", "wfr-bad", "{bad run json");
        drop(conn);

        let data = read_hub_data(db.path()).unwrap();
        assert_eq!(data.workflow_templates.len(), 1);
        assert_eq!(data.workflow_templates["wft-1"].name, "Review Flow");
        assert_eq!(data.workflow_templates["wft-1"].default_agent, None);
        assert_eq!(data.workflow_runs.len(), 1);
        assert_eq!(data.workflow_runs["wfr-1"].name, "Run 1");
        assert_eq!(data.warnings.len(), 2);

        let (fast_tpls, fast_runs) = read_hub_workflow_data(db.path()).unwrap();
        assert_eq!(fast_tpls.len(), 1);
        assert_eq!(fast_runs.len(), 1);
    }

    #[test]
    fn read_hub_data_and_fast_reader_load_automation_buckets_and_warn_on_corrupt_json() {
        let db = TempDb::new("automation-buckets");
        let conn = db.create_kv_db();

        insert_kv(
            &conn,
            "automation_job",
            "aut-1",
            r#"{
                "id":"aut-1",
                "name":"Morning Review",
                "enabled":true,
                "triggerKind":"schedule",
                "schedule":{"kind":"once","runAt":"2026-12-17T09:30:00+07:00"},
                "action":{"kind":"session","prompt":"Check repo"},
                "nextRunAt":"2026-12-17T02:30:00Z",
                "createdAt":"2026-12-10T08:00:00Z",
                "updatedAt":"2026-12-10T09:00:00Z"
            }"#,
        );
        insert_kv(&conn, "automation_job", "aut-bad", "{not json");
        insert_kv(
            &conn,
            "automation_run",
            "aur-1",
            r#"{
                "id":"aur-1",
                "jobId":"aut-1",
                "jobName":"Morning Review",
                "triggerSource":"schedule",
                "status":"dispatching",
                "actionKind":"session",
                "startedAt":"2026-12-17T02:30:00Z"
            }"#,
        );
        insert_kv(&conn, "automation_run", "aur-bad", "{bad run json");
        drop(conn);

        let data = read_hub_data(db.path()).unwrap();
        assert_eq!(data.automation_jobs.len(), 1);
        assert_eq!(data.automation_jobs["aut-1"].name, "Morning Review");
        assert!(data.automation_jobs["aut-1"].enabled);
        assert_eq!(data.automation_runs.len(), 1);
        assert_eq!(data.automation_runs["aur-1"].job_id, "aut-1");
        assert_eq!(
            data.automation_runs["aur-1"].status,
            crate::automation::models::AutomationRunStatus::Dispatching
        );
        assert_eq!(data.warnings.len(), 2);

        let (jobs, runs) = read_hub_automation_data(db.path()).unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(runs.len(), 1);

        let missing = TempDb::new("automation-missing");
        assert!(!missing.path().exists());
        let (missing_jobs, missing_runs) = read_hub_automation_data(missing.path()).unwrap();
        assert!(missing_jobs.is_empty());
        assert!(missing_runs.is_empty());
    }

    #[test]
    fn load_hub_session_agent_meta_caches_until_db_changes() {
        let db = TempDb::new("agent-meta-cache");
        let conn = db.create_kv_db();
        insert_kv(
            &conn,
            "session_agent_meta",
            "sess-1",
            r#"{"activeAgent":"antigravity","peerSessions":{"antigravity":"agy-peer-1"},"isMultiAgent":true}"#,
        );
        insert_kv(&conn, "session_agent_meta", "sess-bad", "{not valid json");
        drop(conn);

        let before = hub_agent_meta_reload_count(db.path());
        let first = load_hub_session_agent_meta(db.path(), "sess-1")
            .unwrap()
            .expect("sess-1 should exist");
        assert_eq!(
            first.peer_sessions.get("antigravity").map(String::as_str),
            Some("agy-peer-1")
        );
        assert_eq!(hub_agent_meta_reload_count(db.path()), before + 1);

        // Second lookup and missing session lookup must hit cache without reopening hub.db.
        let second = load_hub_session_agent_meta(db.path(), "sess-1")
            .unwrap()
            .expect("sess-1 should still exist");
        assert_eq!(second, first);
        assert!(
            load_hub_session_agent_meta(db.path(), "sess-missing")
                .unwrap()
                .is_none()
        );
        assert_eq!(hub_agent_meta_reload_count(db.path()), before + 1);

        // Peer owners lookup reuses the same cached snapshot.
        let owners = load_hub_peer_owners(db.path()).unwrap();
        assert_eq!(owners.get("agy-peer-1").map(String::as_str), Some("sess-1"));
        assert_eq!(hub_agent_meta_reload_count(db.path()), before + 1);

        // Corrupt row still returns CoreError::Parse without poisoning valid cached rows.
        let err = load_hub_session_agent_meta(db.path(), "sess-bad")
            .expect_err("corrupt JSON row must return parse error");
        assert!(matches!(err, CoreError::Parse(_)));

        // Updating hub.db invalidates the cache on the next read.
        let conn = Connection::open(db.path()).unwrap();
        conn.execute(
            "UPDATE kv_records SET payload = ?2 WHERE bucket = 'session_agent_meta' AND id = ?1",
            [
                "sess-1",
                r#"{"activeAgent":"antigravity","peerSessions":{"antigravity":"agy-peer-2"},"isMultiAgent":true}"#,
            ],
        )
        .unwrap();
        drop(conn);

        let updated = load_hub_session_agent_meta(db.path(), "sess-1")
            .unwrap()
            .expect("sess-1 should exist after update");
        assert_eq!(
            updated.peer_sessions.get("antigravity").map(String::as_str),
            Some("agy-peer-2")
        );
        assert_eq!(hub_agent_meta_reload_count(db.path()), before + 2);
    }
}
