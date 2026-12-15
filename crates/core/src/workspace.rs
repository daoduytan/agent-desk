use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::AppInfo;
use crate::antigravity::{ConversationSummary, load_conversation_summaries, parse_transcript};
use crate::hub_reader::{HubData, load_hub_branch_snapshots, load_hub_messages, read_hub_data};
pub use crate::metadata::{
    StateOverrides, TitleOverride, apply_state_overrides_to_session, is_deleted_in_state_overrides,
    normalize_session_hierarchy_and_groups, read_state_overrides,
};
use crate::metadata::{
    load_state_branch_snapshots, merge_effective_groups, merge_effective_labels,
    resolve_base_title_or_fallback,
};
use crate::models::{
    AgentType, ChatMessage, CoreError, Project, Session, SessionLifecycleState, WorkspaceSnapshot,
};
use crate::settings_store::SettingsStore;

/// Maximum number of top-level Antigravity conversation summaries loaded per refresh.
pub const DEFAULT_SUMMARY_LIMIT: usize = 300;

/// Filesystem locations for the read-only desktop workspace databases and transcripts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspacePaths {
    pub hub_db: PathBuf,
    pub antigravity_summaries_db: PathBuf,
    pub antigravity_brain_dir: PathBuf,
}

impl WorkspacePaths {
    /// Resolves default workspace paths beneath `home_dir`.
    pub fn from_home(home_dir: &Path) -> Self {
        let antigravity_root = home_dir.join(".gemini").join("antigravity");
        Self {
            hub_db: AppInfo::default().default_data_dir(home_dir).join("hub.db"),
            antigravity_summaries_db: antigravity_root.join("conversation_summaries.db"),
            antigravity_brain_dir: antigravity_root.join("brain"),
        }
    }
}

/// Loads and merges read-only `hub.db` overlays with Antigravity conversation summaries.
pub fn load_workspace_snapshot(
    paths: &WorkspacePaths,
    now_ms: i64,
) -> Result<WorkspaceSnapshot, CoreError> {
    load_workspace_snapshot_with_store(paths, None, now_ms)
}

/// Loads and merges read-only `hub.db` overlays, optional writable `state.db` overrides,
/// and Antigravity conversation summaries.
pub fn load_workspace_snapshot_with_store(
    paths: &WorkspacePaths,
    store: Option<&SettingsStore>,
    now_ms: i64,
) -> Result<WorkspaceSnapshot, CoreError> {
    let mut hub_data = read_hub_data(&paths.hub_db)?;
    let mut warnings = std::mem::take(&mut hub_data.warnings);

    let local_overrides = if let Some(store) = store {
        let (overrides, mut store_warnings) = read_state_overrides(store)?;
        warnings.append(&mut store_warnings);
        overrides
    } else {
        StateOverrides::default()
    };

    let labels = merge_effective_labels(std::mem::take(&mut hub_data.labels), &local_overrides);
    let valid_label_ids: HashSet<String> = labels.iter().map(|l| l.id.clone()).collect();

    let (summaries, summaries_available) =
        load_summaries_with_fallback(&paths.antigravity_summaries_db, now_ms, &mut warnings);

    let mut merged = merge_sessions(
        &hub_data,
        &local_overrides.deleted_sessions,
        summaries,
        summaries_available,
    );
    for sess in merged.values_mut() {
        let base_title = sess.title.clone();
        apply_session_overlays(sess, &hub_data);
        apply_state_overrides_to_session(sess, &base_title, &local_overrides, &valid_label_ids);
    }

    let visible: Vec<Session> = merged
        .into_values()
        .filter(|sess| {
            !is_project_hidden(
                &hub_data.hidden_projects,
                &sess.project_name,
                &sess.workspace_path,
            )
        })
        .collect();

    let mut sessions = dedupe_agy_placeholders(visible);
    sessions.sort_by(|a, b| {
        b.updated_at_ms
            .cmp(&a.updated_at_ms)
            .then_with(|| a.id.cmp(&b.id))
    });

    let projects = collect_projects(
        std::mem::take(&mut hub_data.projects),
        &hub_data.hidden_projects,
        &sessions,
    );

    let groups = merge_effective_groups(
        std::mem::take(&mut hub_data.groups),
        &local_overrides,
        &projects,
    );
    normalize_session_hierarchy_and_groups(&mut sessions, &groups, &projects);

    Ok(WorkspaceSnapshot {
        projects,
        labels,
        groups,
        sessions,
        warnings,
    })
}

/// Lazily loads chat history for a single session, routing multi-agent sessions to `hub.db`
/// and prepending `session_branch` snapshots when loading Antigravity `transcript.jsonl`.
pub fn load_session_messages(
    paths: &WorkspacePaths,
    session: &Session,
) -> Result<Vec<ChatMessage>, CoreError> {
    load_session_messages_with_store(paths, session, None)
}

/// Lazily loads chat history for a single session, prioritizing `state.db` branch snapshots
/// over `hub.db` and returning Antigravity branch snapshots even before `transcript.jsonl` exists.
pub fn load_session_messages_with_store(
    paths: &WorkspacePaths,
    session: &Session,
    store: Option<&SettingsStore>,
) -> Result<Vec<ChatMessage>, CoreError> {
    let sid = session.id.trim();
    if sid.is_empty() {
        return Ok(Vec::new());
    }

    if session.is_multi_agent {
        return load_hub_messages(&paths.hub_db, sid);
    }

    if session.agent_type == AgentType::Antigravity && is_safe_brain_dir_component(sid) {
        let tx_path = paths
            .antigravity_brain_dir
            .join(sid)
            .join(".system_generated")
            .join("logs")
            .join("transcript.jsonl");
        let tx_msgs = if tx_path.exists() {
            parse_transcript(&tx_path, sid)?
        } else {
            Vec::new()
        };

        let state_snaps = match store {
            Some(store) => load_state_branch_snapshots(store, sid)?,
            None => None,
        };
        if let Some(mut snaps) = state_snaps {
            if !tx_msgs.is_empty() || !snaps.is_empty() {
                snaps.extend(tx_msgs);
                return Ok(snaps);
            }
        } else if !tx_msgs.is_empty() {
            let mut combined = load_hub_branch_snapshots(&paths.hub_db, sid)?;
            combined.extend(tx_msgs);
            return Ok(combined);
        }
    }

    load_hub_messages(&paths.hub_db, sid)
}

fn is_safe_brain_dir_component(session_id: &str) -> bool {
    !session_id.is_empty()
        && session_id != "."
        && session_id != ".."
        && !session_id.contains('/')
        && !session_id.contains('\\')
}

fn load_summaries_with_fallback(
    db_path: &Path,
    now_ms: i64,
    warnings: &mut Vec<String>,
) -> (Vec<ConversationSummary>, bool) {
    if !db_path.exists() {
        warnings.push(format!(
            "antigravity conversation_summaries.db not found at {}",
            db_path.display()
        ));
        return (Vec::new(), false);
    }

    match load_conversation_summaries(db_path, DEFAULT_SUMMARY_LIMIT, now_ms) {
        Ok(items) => (items, true),
        Err(err) => {
            warnings.push(format!(
                "failed to read antigravity conversation_summaries.db at {}: {err}",
                db_path.display()
            ));
            (Vec::new(), false)
        }
    }
}

fn merge_sessions(
    hub_data: &HubData,
    local_deleted: &HashSet<String>,
    summaries: Vec<ConversationSummary>,
    summaries_available: bool,
) -> HashMap<String, Session> {
    let mut merged = HashMap::new();

    for (id, sess) in &hub_data.sessions {
        if is_excluded_session_id(hub_data, local_deleted, id) {
            continue;
        }
        if sess.agent_type == AgentType::Antigravity
            && !hub_data.multi_agent_sessions.contains(id)
            && summaries_available
        {
            continue;
        }
        merged.insert(id.clone(), sess.clone());
    }

    for summary in summaries {
        if is_excluded_session_id(hub_data, local_deleted, &summary.conversation_id) {
            continue;
        }
        if let Some(existing) = merged.get_mut(&summary.conversation_id) {
            backfill_session_from_summary(existing, &summary);
        } else {
            let id = summary.conversation_id.clone();
            merged.insert(
                id,
                Session {
                    id: summary.conversation_id,
                    agent_type: AgentType::Antigravity,
                    workspace_path: summary.primary_workspace_path,
                    project_name: summary.primary_project_name,
                    title: summary.title,
                    status: summary.status,
                    lifecycle_state: SessionLifecycleState::Active,
                    updated_at_ms: summary.updated_at_ms,
                    ..Session::default()
                },
            );
        }
    }

    merged
}

fn is_excluded_session_id(
    hub_data: &HubData,
    local_deleted: &HashSet<String>,
    session_id: &str,
) -> bool {
    hub_data.deleted_sessions.contains(session_id)
        || local_deleted.contains(session_id)
        || hub_data.peer_owner.contains_key(session_id)
}

fn backfill_session_from_summary(sess: &mut Session, summary: &ConversationSummary) {
    if sess.title.trim().is_empty() && !summary.title.trim().is_empty() {
        sess.title = summary.title.clone();
    }
    if sess.workspace_path.trim().is_empty() && !summary.primary_workspace_path.trim().is_empty() {
        sess.workspace_path = summary.primary_workspace_path.clone();
    }
    if sess.project_name.trim().is_empty() && !summary.primary_project_name.trim().is_empty() {
        sess.project_name = summary.primary_project_name.clone();
    }
    if sess.updated_at_ms == 0 && summary.updated_at_ms > 0 {
        sess.updated_at_ms = summary.updated_at_ms;
    }
}

fn apply_session_overlays(sess: &mut Session, hub_data: &HubData) {
    if let Some(title) = hub_data.session_titles.get(&sess.id) {
        let trimmed = title.trim();
        if !trimmed.is_empty() {
            sess.title = trimmed.to_string();
        }
    }

    if let Some(proj_override) = hub_data.session_projects.get(&sess.id) {
        sess.workspace_path = proj_override.workspace_path.clone();
        sess.project_name = proj_override.project_name.clone();
    }

    if let Some(&pin_ms) = hub_data.session_pins.get(&sess.id) {
        sess.pinned_at_ms = Some(pin_ms);
    }

    if let Some(label_ids) = hub_data.session_labels.get(&sess.id) {
        sess.label_ids = label_ids.clone();
    }

    if let Some(group_id) = hub_data.session_groups.get(&sess.id) {
        sess.group_id = group_id.clone();
    }

    if let Some(&lifecycle) = hub_data.session_lifecycles.get(&sess.id) {
        sess.lifecycle_state = lifecycle;
    }

    if let Some(parent_id) = hub_data.session_parents.get(&sess.id)
        && !hub_data.deleted_sessions.contains(parent_id)
        && parent_id != &sess.id
    {
        sess.parent_session_id = parent_id.clone();
    }
    if !sess.parent_session_id.is_empty()
        && (hub_data.deleted_sessions.contains(&sess.parent_session_id)
            || sess.parent_session_id == sess.id)
    {
        sess.parent_session_id.clear();
    }

    if let Some(origin) = hub_data.session_branch_origins.get(&sess.id) {
        sess.branch_origin = Some(origin.clone());
    }

    if let Some(&completed_ms) = hub_data.session_completed_at.get(&sess.id) {
        sess.last_completed_at_ms = Some(completed_ms);
    }

    if let Some(meta) = hub_data.session_agent_meta.get(&sess.id) {
        sess.is_multi_agent =
            meta.is_multi_agent || hub_data.multi_agent_sessions.contains(&sess.id);
        if let Some(active_agent) = &meta.active_agent {
            sess.agent_type = active_agent.clone();
        }
        if let Some(agent_model) = meta
            .model_by_agent
            .get(sess.agent_type.as_str())
            .map(|m| m.trim())
            .filter(|m| !m.is_empty())
        {
            sess.model = agent_model.to_string();
        } else if !meta.model.is_empty() {
            sess.model = meta.model.clone();
        }
    } else if hub_data.multi_agent_sessions.contains(&sess.id) {
        sess.is_multi_agent = true;
    }

    if sess.project_name.trim().is_empty() && !sess.workspace_path.trim().is_empty() {
        sess.project_name = workspace_basename(&sess.workspace_path);
    }

    if sess.title.trim().is_empty() {
        sess.title = resolve_base_title_or_fallback("", &sess.id);
    }
}

fn is_project_hidden(
    hidden_projects: &HashSet<String>,
    project_name: &str,
    workspace_path: &str,
) -> bool {
    if hidden_projects.is_empty() {
        return false;
    }

    let name_key = project_name.trim().to_lowercase();
    if !name_key.is_empty() && hidden_projects.contains(&name_key) {
        return true;
    }

    let ws_trimmed = workspace_path.trim();
    if ws_trimmed.is_empty() {
        return false;
    }

    if hidden_projects.contains(&ws_trimmed.to_lowercase()) {
        return true;
    }

    let ws_stripped = ws_trimmed.trim_end_matches('/');
    if !ws_stripped.is_empty() && hidden_projects.contains(&ws_stripped.to_lowercase()) {
        return true;
    }

    let base_key = workspace_basename(ws_trimmed).to_lowercase();
    !base_key.is_empty() && hidden_projects.contains(&base_key)
}

fn dedupe_agy_placeholders(sessions: Vec<Session>) -> Vec<Session> {
    let real_keys: HashSet<(String, String)> = sessions
        .iter()
        .filter(|sess| !sess.id.starts_with("agy-"))
        .map(session_dedupe_key)
        .collect();

    if real_keys.is_empty() {
        return sessions;
    }

    sessions
        .into_iter()
        .filter(|sess| {
            !sess.id.starts_with("agy-") || !real_keys.contains(&session_dedupe_key(sess))
        })
        .collect()
}

fn session_dedupe_key(sess: &Session) -> (String, String) {
    (
        sess.project_name.trim().to_lowercase(),
        sess.title.trim().to_lowercase(),
    )
}

fn collect_projects(
    hub_projects: HashMap<String, Project>,
    hidden_projects: &HashSet<String>,
    sessions: &[Session],
) -> Vec<Project> {
    let mut projects = Vec::new();
    let mut name_to_index: HashMap<String, usize> = HashMap::new();

    for proj in hub_projects.into_values() {
        if is_project_hidden(hidden_projects, &proj.name, &proj.path) {
            continue;
        }
        let name_key = proj.name.trim().to_lowercase();
        let idx = projects.len();
        projects.push(proj);
        if !name_key.is_empty() {
            name_to_index.entry(name_key).or_insert(idx);
        }
    }

    for sess in sessions {
        let pname = sess.project_name.trim();
        if pname.is_empty() || is_project_hidden(hidden_projects, pname, &sess.workspace_path) {
            continue;
        }
        let name_key = pname.to_lowercase();
        if let Some(&idx) = name_to_index.get(&name_key) {
            if projects[idx].path.trim().is_empty() && !sess.workspace_path.trim().is_empty() {
                projects[idx].path = sess.workspace_path.clone();
            }
            continue;
        }

        let idx = projects.len();
        name_to_index.insert(name_key.clone(), idx);
        projects.push(Project {
            id: format!("inferred:{name_key}"),
            name: pname.to_string(),
            path: sess.workspace_path.clone(),
            source: "inferred".to_string(),
            ..Project::default()
        });
    }

    projects.sort_by(|a, b| compare_name_then_id(&a.name, &a.id, &b.name, &b.id));
    projects
}

pub(crate) fn workspace_basename(raw_path: &str) -> String {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let stripped = trimmed.trim_end_matches('/');
    if stripped.is_empty() {
        return "/".to_string();
    }
    Path::new(stripped)
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(stripped)
        .to_string()
}

pub(crate) fn compare_name_then_id(
    a_name: &str,
    a_id: &str,
    b_name: &str,
    b_id: &str,
) -> std::cmp::Ordering {
    a_name
        .to_lowercase()
        .cmp(&b_name.to_lowercase())
        .then_with(|| a_id.cmp(b_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{AgentType, Session, SessionLifecycleState, SessionStatus};
    use rusqlite::Connection;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempHome {
        path: PathBuf,
    }

    impl TempHome {
        fn new(label: &str) -> Self {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "agent-desk-workspace-{}-{}-{}",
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

    impl Drop for TempHome {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn create_hub_db(path: &std::path::Path) -> Connection {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let conn = Connection::open(path).unwrap();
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

    fn insert_kv(conn: &Connection, bucket: &str, id: &str, payload: &str) {
        conn.execute(
            "INSERT INTO kv_records (bucket, id, payload, updated_at) VALUES (?1, ?2, ?3, '2026-12-09T11:30:00Z')",
            (bucket, id, payload),
        )
        .unwrap();
    }

    fn create_summaries_db(path: &std::path::Path) -> Connection {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let conn = Connection::open(path).unwrap();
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
        conn
    }

    #[test]
    fn merges_hub_and_summaries_with_precedence_overlays_and_filters() {
        let home = TempHome::new("merge");
        let paths = WorkspacePaths::from_home(home.path());
        let now_ms: i64 = 1_796_816_200_000;

        {
            let conn = create_hub_db(&paths.hub_db);
            insert_kv(
                &conn,
                "project",
                "p-alpha",
                r#"{"id":"p-alpha","name":"Alpha","path":"/ws/alpha","nodeId":"n1","source":"local"}"#,
            );
            insert_kv(
                &conn,
                "project",
                "p-secret",
                r#"{"id":"p-secret","name":"Secret-Proj","path":"/ws/secret-proj","nodeId":"n1","source":"local"}"#,
            );
            insert_kv(&conn, "hidden_project", "secret-proj", "true");
            insert_kv(
                &conn,
                "session_label_def",
                "lbl-1",
                r#"{"id":"lbl-1","name":"Bug","color":"red"}"#,
            );

            // Stale running non-multi-agent Antigravity session (must be superseded by summary).
            insert_kv(
                &conn,
                "session",
                "s-agy",
                r#"{"id":"s-agy","agentType":"antigravity","workspacePath":"/ws/alpha","projectName":"Alpha","title":"Stale Hub Title","status":"running","updatedAt":1796815000}"#,
            );
            // Multi-agent Antigravity session (must stay anchored to hub.db).
            insert_kv(
                &conn,
                "session",
                "s-multi",
                r#"{"id":"s-multi","agentType":"antigravity","workspacePath":"/ws/alpha","projectName":"Alpha","title":"Multi Agent Lead","status":"running","updatedAt":1796815850}"#,
            );
            insert_kv(
                &conn,
                "session_agent_meta",
                "s-multi",
                r#"{"peerSessions":["s-peer"]}"#,
            );
            // Peer session (must be excluded via peer_owner).
            insert_kv(
                &conn,
                "session",
                "s-peer",
                r#"{"id":"s-peer","agentType":"opencode","workspacePath":"/ws/alpha","projectName":"Alpha","title":"Peer Worker","status":"idle","updatedAt":1796815860}"#,
            );
            // Cursor / Grok Build session (must survive with inferred project).
            insert_kv(
                &conn,
                "session",
                "s-grok",
                r#"{"id":"s-grok","agentType":"cursor","workspacePath":"/ws/grok-repo","projectName":"grok-repo","title":"Grok Build Task","status":"waiting_permission","updatedAt":1796815840}"#,
            );
            // Deleted session (must be excluded).
            insert_kv(
                &conn,
                "session",
                "s-del",
                r#"{"id":"s-del","agentType":"opencode","workspacePath":"/ws/alpha","projectName":"Alpha","title":"Deleted Task","status":"idle","updatedAt":1796815900}"#,
            );
            insert_kv(
                &conn,
                "deleted_session",
                "s-del",
                r#"{"deletedAt":"2026-12-09T11:30:00Z"}"#,
            );
            // Hidden project session (must be excluded).
            insert_kv(
                &conn,
                "session",
                "s-hidden",
                r#"{"id":"s-hidden","agentType":"opencode","workspacePath":"/ws/secret-proj","projectName":"Secret-Proj","title":"Secret Task","status":"idle","updatedAt":1796815950}"#,
            );
            // Duplicate agy-* placeholder matching s-agy's (project, title).
            insert_kv(
                &conn,
                "session",
                "agy-dup",
                r#"{"id":"agy-dup","agentType":"antigravity","workspacePath":"/ws/alpha","projectName":"Alpha","title":"Custom Agy Title","status":"running","updatedAt":1796815700}"#,
            );

            // Overlays targeting s-agy.
            insert_kv(
                &conn,
                "session_title",
                "s-agy",
                r#"{"title":"Custom Agy Title"}"#,
            );
            insert_kv(&conn, "session_pin", "s-agy", r#"{"pinnedAt":1796815990}"#);
            insert_kv(
                &conn,
                "session_labels",
                "s-agy",
                r#"{"labelIds":["lbl-1"]}"#,
            );
            insert_kv(
                &conn,
                "session_lifecycle",
                "s-agy",
                r#"{"state":"on_hold"}"#,
            );
            insert_kv(
                &conn,
                "session_completed_at",
                "s-agy",
                r#"{"completedAt":"2026-12-09T11:32:00Z"}"#,
            );
        }

        {
            let conn = create_summaries_db(&paths.antigravity_summaries_db);
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                (
                    "s-agy",
                    "Summary Title",
                    r#"["file:///ws/alpha"]"#,
                    "CASCADE_RUN_STATUS_IDLE",
                    "p1",
                    "",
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
                    "s-new",
                    "Summary Only Session",
                    r#"["file:///ws/zeta-repo/"]"#,
                    "CASCADE_RUN_STATUS_RUNNING",
                    "p2",
                    "",
                    0_i64,
                    0_i64,
                    0_i64,
                    1_796_816_000_000_i64,
                ),
            )
            .unwrap();
            // Even if summaries also has an entry for s-multi, hub.db remains authoritative.
            conn.execute(
                "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                (
                    "s-multi",
                    "Ignored Summary Title",
                    r#"["file:///ws/ignored"]"#,
                    "CASCADE_RUN_STATUS_IDLE",
                    "p1",
                    "",
                    0_i64,
                    0_i64,
                    0_i64,
                    1_796_815_999_000_i64,
                ),
            )
            .unwrap();
        }

        let snapshot = load_workspace_snapshot(&paths, now_ms).unwrap();
        assert!(snapshot.warnings.is_empty());

        let ids: Vec<&str> = snapshot.sessions.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["s-new", "s-agy", "s-multi", "s-grok"]);

        let s_agy = &snapshot.sessions[1];
        assert_eq!(s_agy.status, SessionStatus::Idle);
        assert_eq!(s_agy.title, "Custom Agy Title");
        assert_eq!(s_agy.pinned_at_ms, Some(1_796_815_990_000));
        assert_eq!(s_agy.label_ids, vec!["lbl-1"]);
        assert_eq!(s_agy.lifecycle_state, SessionLifecycleState::OnHold);
        assert_eq!(s_agy.last_completed_at_ms, Some(1_796_815_920_000));
        assert_eq!(s_agy.updated_at_ms, 1_796_815_900_000);

        let s_multi = &snapshot.sessions[2];
        assert_eq!(s_multi.status, SessionStatus::Running);
        assert_eq!(s_multi.title, "Multi Agent Lead");
        assert_eq!(s_multi.workspace_path, "/ws/alpha");
        assert_eq!(s_multi.updated_at_ms, 1_796_815_850_000);

        let s_grok = &snapshot.sessions[3];
        assert_eq!(s_grok.agent_type, AgentType::Cursor);
        assert_eq!(s_grok.status, SessionStatus::WaitingPermission);

        let proj_names: Vec<&str> = snapshot.projects.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(proj_names, vec!["Alpha", "grok-repo", "zeta-repo"]);
        assert_eq!(snapshot.projects[0].source, "local");
        assert_eq!(snapshot.projects[1].id, "inferred:grok-repo");
        assert_eq!(snapshot.projects[1].source, "inferred");
        assert_eq!(snapshot.projects[2].id, "inferred:zeta-repo");
        assert_eq!(snapshot.projects[2].path, "/ws/zeta-repo");
        assert_eq!(snapshot.labels.len(), 1);
        assert_eq!(snapshot.labels[0].name, "Bug");
    }

    #[test]
    fn load_session_messages_prefers_transcript_for_antigravity_and_falls_back_to_hub() {
        let home = TempHome::new("messages");
        let paths = WorkspacePaths::from_home(home.path());

        {
            let conn = create_hub_db(&paths.hub_db);
            insert_kv(
                &conn,
                "message",
                "s-agy-tx:0",
                r#"{"id":"m-hub-stale","sessionId":"s-agy-tx","stepIndex":0,"role":"user","content":"hub stale message"}"#,
            );
            insert_kv(
                &conn,
                "message",
                "s-agy-fallback:0",
                r#"{"id":"m-agy-fb","sessionId":"s-agy-fallback","stepIndex":0,"role":"user","content":"hub fallback message"}"#,
            );
            insert_kv(
                &conn,
                "message",
                "s-agy-empty-tx:0",
                r#"{"id":"m-agy-empty","sessionId":"s-agy-empty-tx","stepIndex":0,"role":"assistant","content":"hub fallback on empty transcript"}"#,
            );
            insert_kv(
                &conn,
                "message",
                "s-cursor:0",
                r#"{"id":"m-cur","sessionId":"s-cursor","stepIndex":0,"role":"user","content":"cursor message from hub"}"#,
            );
            insert_kv(
                &conn,
                "message",
                "s-opencode:0",
                r#"{"id":"m-oc","sessionId":"s-opencode","stepIndex":0,"role":"assistant","content":"opencode message from hub"}"#,
            );
        }

        let tx_dir = paths
            .antigravity_brain_dir
            .join("s-agy-tx")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&tx_dir).unwrap();
        std::fs::write(
            tx_dir.join("transcript.jsonl"),
            concat!(
                r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>hello from transcript</USER_REQUEST>"}"#,
                "\n",
                r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","content":"transcript reply"}"#,
                "\n"
            ),
        )
        .unwrap();

        let empty_tx_dir = paths
            .antigravity_brain_dir
            .join("s-agy-empty-tx")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&empty_tx_dir).unwrap();
        std::fs::write(
            empty_tx_dir.join("transcript.jsonl"),
            r#"{"step_index":1,"type":"GENERIC","content":"ignored"}"#,
        )
        .unwrap();

        let s_agy_tx = Session {
            id: "s-agy-tx".to_string(),
            agent_type: AgentType::Antigravity,
            ..Default::default()
        };
        let tx_msgs = load_session_messages(&paths, &s_agy_tx).unwrap();
        assert_eq!(tx_msgs.len(), 2);
        assert_eq!(tx_msgs[0].content, "hello from transcript");
        assert_eq!(tx_msgs[1].content, "transcript reply");

        let s_agy_fb = Session {
            id: "s-agy-fallback".to_string(),
            agent_type: AgentType::Antigravity,
            ..Default::default()
        };
        let fb_msgs = load_session_messages(&paths, &s_agy_fb).unwrap();
        assert_eq!(fb_msgs.len(), 1);
        assert_eq!(fb_msgs[0].content, "hub fallback message");

        let s_agy_empty = Session {
            id: "s-agy-empty-tx".to_string(),
            agent_type: AgentType::Antigravity,
            ..Default::default()
        };
        let empty_fb_msgs = load_session_messages(&paths, &s_agy_empty).unwrap();
        assert_eq!(empty_fb_msgs.len(), 1);
        assert_eq!(empty_fb_msgs[0].content, "hub fallback on empty transcript");

        let s_cursor = Session {
            id: "s-cursor".to_string(),
            agent_type: AgentType::Cursor,
            ..Default::default()
        };
        let cursor_msgs = load_session_messages(&paths, &s_cursor).unwrap();
        assert_eq!(cursor_msgs.len(), 1);
        assert_eq!(cursor_msgs[0].content, "cursor message from hub");

        let s_opencode = Session {
            id: "s-opencode".to_string(),
            agent_type: AgentType::OpenCode,
            ..Default::default()
        };
        let oc_msgs = load_session_messages(&paths, &s_opencode).unwrap();
        assert_eq!(oc_msgs.len(), 1);
        assert_eq!(oc_msgs[0].content, "opencode message from hub");
    }

    #[test]
    fn load_workspace_snapshot_handles_missing_both_databases_gracefully() {
        let home = TempHome::new("empty-home");
        let paths = WorkspacePaths::from_home(home.path());

        assert_eq!(
            paths.hub_db,
            home.path().join(".agent-manager").join("hub.db")
        );
        assert_eq!(
            paths.antigravity_summaries_db,
            home.path()
                .join(".gemini")
                .join("antigravity")
                .join("conversation_summaries.db")
        );
        assert_eq!(
            paths.antigravity_brain_dir,
            home.path()
                .join(".gemini")
                .join("antigravity")
                .join("brain")
        );

        let snapshot = load_workspace_snapshot(&paths, 1_796_816_000_000).unwrap();
        assert!(snapshot.sessions.is_empty());
        assert!(snapshot.projects.is_empty());
        assert!(snapshot.labels.is_empty());
        assert!(snapshot.groups.is_empty());
        assert_eq!(snapshot.warnings.len(), 2);
    }

    #[test]
    fn applies_remaining_overlays_fallbacks_dedupes_agy_and_sorts_deterministically() {
        let home = TempHome::new("overlays-and-dedupe");
        let paths = WorkspacePaths::from_home(home.path());
        let now_ms: i64 = 1_796_816_200_000;

        {
            let conn = create_hub_db(&paths.hub_db);
            insert_kv(&conn, "hidden_project", "/ws/hidden-by-path", "true");
            insert_kv(&conn, "hidden_project", "hidden-base", "true");

            insert_kv(
                &conn,
                "session_label_def",
                "lbl-b",
                r#"{"id":"lbl-b","name":"Zeta","color":"blue"}"#,
            );
            insert_kv(
                &conn,
                "session_label_def",
                "lbl-a",
                r#"{"id":"lbl-a","name":"alpha","color":"green"}"#,
            );
            insert_kv(
                &conn,
                "session_group_def",
                "grp-2",
                r#"{"id":"grp-2","projectId":"inferred:my-repo","name":"Zeta Group"}"#,
            );
            insert_kv(
                &conn,
                "session_group_def",
                "grp-1",
                r#"{"id":"grp-1","projectId":"inferred:my-repo","name":"alpha group"}"#,
            );

            // Real Antigravity fallback session with empty projectName (derived from workspacePath).
            insert_kv(
                &conn,
                "session",
                "s-real",
                r#"{"id":"s-real","agentType":"antigravity","workspacePath":"/ws/my-repo/","projectName":"","title":"Deploy Fix","status":"idle","updatedAt":1796815800}"#,
            );
            insert_kv(&conn, "session_group", "s-real", r#"{"groupId":"grp-1"}"#);
            // agy-* placeholder matching s-real's (project_name, title) case-insensitively -> must be removed.
            insert_kv(
                &conn,
                "session",
                "agy-dup",
                r#"{"id":"agy-dup","agentType":"antigravity","workspacePath":"/ws/my-repo","projectName":"MY-REPO","title":"  deploy fix  ","status":"running","updatedAt":1796815800}"#,
            );
            // agy-* placeholder with distinct title -> must survive.
            insert_kv(
                &conn,
                "session",
                "agy-keep",
                r#"{"id":"agy-keep","agentType":"antigravity","workspacePath":"/ws/my-repo","projectName":"my-repo","title":"Separate Draft","status":"running","updatedAt":1796815800}"#,
            );
            // UTF-8 ID with empty title -> safe 8-char fallback, plus tie-break sorting and group/parent overlays.
            insert_kv(
                &conn,
                "session",
                "phở-1234567890",
                r#"{"id":"phở-1234567890","agentType":"opencode","workspacePath":"/ws/old","projectName":"Old","title":"   ","status":"idle","updatedAt":1796815800}"#,
            );
            insert_kv(
                &conn,
                "session_project",
                "phở-1234567890",
                r#"{"workspacePath":"/ws/Relocated/","projectName":""}"#,
            );
            insert_kv(
                &conn,
                "session_group",
                "phở-1234567890",
                r#"{"groupId":"grp-1"}"#,
            );
            insert_kv(
                &conn,
                "session_parent",
                "phở-1234567890",
                r#"{"parentSessionId":"s-real"}"#,
            );

            // Deleted parent and self-parent must not be applied.
            insert_kv(
                &conn,
                "session",
                "s-self-parent",
                r#"{"id":"s-self-parent","agentType":"codex","workspacePath":"/ws/my-repo","projectName":"my-repo","title":"Self","parentSessionId":"s-self-parent","updatedAt":1796815700}"#,
            );
            insert_kv(
                &conn,
                "session",
                "s-del-parent",
                r#"{"id":"s-del-parent","agentType":"codex","workspacePath":"/ws/my-repo","projectName":"my-repo","title":"DelParent","updatedAt":1796815600}"#,
            );
            insert_kv(
                &conn,
                "session_parent",
                "s-del-parent",
                r#"{"parentSessionId":"s-gone"}"#,
            );
            insert_kv(
                &conn,
                "deleted_session",
                "s-gone",
                r#"{"deletedAt":1796815500}"#,
            );

            // Hidden by full path and by workspace basename.
            insert_kv(
                &conn,
                "session",
                "s-hide-path",
                r#"{"id":"s-hide-path","agentType":"opencode","workspacePath":"/ws/Hidden-By-Path","projectName":"Friendly","updatedAt":1796815900}"#,
            );
            insert_kv(
                &conn,
                "session",
                "s-hide-base",
                r#"{"id":"s-hide-base","agentType":"opencode","workspacePath":"/tmp/hidden-base/","projectName":"Friendly","updatedAt":1796815900}"#,
            );
        }

        let snapshot = load_workspace_snapshot(&paths, now_ms).unwrap();
        // Missing conversation_summaries.db yields 1 non-fatal warning while keeping hub.db fallback.
        assert_eq!(snapshot.warnings.len(), 1);

        let ids: Vec<&str> = snapshot.sessions.iter().map(|s| s.id.as_str()).collect();
        // Equal updated_at_ms (1_796_815_800_000) tie-breaks ascending by id: "agy-keep" < "phở-1234567890" < "s-real".
        assert_eq!(
            ids,
            vec![
                "agy-keep",
                "phở-1234567890",
                "s-real",
                "s-self-parent",
                "s-del-parent",
            ]
        );

        let utf8_sess = &snapshot.sessions[1];
        assert_eq!(utf8_sess.title, "Session #phở-1234");
        assert_eq!(utf8_sess.workspace_path, "/ws/Relocated");
        assert_eq!(utf8_sess.project_name, "Relocated");
        assert!(utf8_sess.group_id.is_empty());
        assert_eq!(utf8_sess.parent_session_id, "s-real");

        assert_eq!(snapshot.sessions[2].project_name, "my-repo");
        assert_eq!(snapshot.sessions[2].group_id, "grp-1");
        assert!(snapshot.sessions[3].parent_session_id.is_empty());
        assert!(snapshot.sessions[4].parent_session_id.is_empty());

        let label_names: Vec<&str> = snapshot.labels.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(label_names, vec!["alpha", "Zeta"]);

        let group_names: Vec<&str> = snapshot.groups.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(group_names, vec!["alpha group", "Zeta Group"]);

        let proj_names: Vec<&str> = snapshot.projects.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(proj_names, vec!["my-repo", "Relocated"]);
    }

    #[test]
    fn handles_corrupt_summaries_backfills_multi_agent_and_skips_excluded_summary_rows() {
        let now_ms: i64 = 1_796_816_200_000;

        // Corrupt conversation_summaries.db must warn and fall back to hub.db without aborting.
        let corrupt_home = TempHome::new("corrupt-summaries");
        let corrupt_paths = WorkspacePaths::from_home(corrupt_home.path());
        {
            let conn = create_hub_db(&corrupt_paths.hub_db);
            insert_kv(
                &conn,
                "session",
                "s-agy-fb",
                r#"{"id":"s-agy-fb","agentType":"antigravity","workspacePath":"/ws/app","projectName":"app","title":"Fallback Agy","status":"idle","updatedAt":1796815800}"#,
            );
        }
        std::fs::create_dir_all(corrupt_paths.antigravity_summaries_db.parent().unwrap()).unwrap();
        std::fs::write(&corrupt_paths.antigravity_summaries_db, b"not a sqlite db").unwrap();

        let corrupt_snap = load_workspace_snapshot(&corrupt_paths, now_ms).unwrap();
        assert_eq!(corrupt_snap.warnings.len(), 1);
        assert_eq!(corrupt_snap.sessions.len(), 1);
        assert_eq!(corrupt_snap.sessions[0].id, "s-agy-fb");

        // Valid summaries with deleted/peer exclusions and multi-agent backfill.
        let merge_home = TempHome::new("summary-exclusions-and-backfill");
        let merge_paths = WorkspacePaths::from_home(merge_home.path());
        {
            let conn = create_hub_db(&merge_paths.hub_db);
            insert_kv(
                &conn,
                "session",
                "s-multi-sparse",
                r#"{"id":"s-multi-sparse","agentType":"antigravity","status":"running","updatedAt":0}"#,
            );
            insert_kv(
                &conn,
                "session_agent_meta",
                "s-multi-sparse",
                r#"{"peerSessions":["s-peer-sum"]}"#,
            );
            insert_kv(
                &conn,
                "deleted_session",
                "s-del-sum",
                r#"{"deletedAt":1796815000}"#,
            );
            insert_kv(
                &conn,
                "message",
                "s-cursor:0",
                r#"{"id":"m1","sessionId":"s-cursor","stepIndex":0,"role":"user","content":"from hub only"}"#,
            );
        }
        {
            let conn = create_summaries_db(&merge_paths.antigravity_summaries_db);
            for (id, title, uri, status, ts) in [
                (
                    "s-multi-sparse",
                    "Backfilled Multi Title",
                    r#"["file:///ws/backfilled"]"#,
                    "CASCADE_RUN_STATUS_IDLE",
                    1_796_815_900_000_i64,
                ),
                (
                    "s-del-sum",
                    "Deleted In Summary",
                    r#"["file:///ws/backfilled"]"#,
                    "CASCADE_RUN_STATUS_IDLE",
                    1_796_815_950_000_i64,
                ),
                (
                    "s-peer-sum",
                    "Peer In Summary",
                    r#"["file:///ws/backfilled"]"#,
                    "CASCADE_RUN_STATUS_IDLE",
                    1_796_815_960_000_i64,
                ),
            ] {
                conn.execute(
                    "INSERT INTO conversation_summaries VALUES (?1, ?2, ?3, ?4, 'p1', '', 0, 0, 0, ?5)",
                    (id, title, uri, status, ts),
                )
                .unwrap();
            }
        }

        let snap = load_workspace_snapshot(&merge_paths, now_ms).unwrap();
        assert!(snap.warnings.is_empty());
        assert_eq!(snap.sessions.len(), 1);
        let multi = &snap.sessions[0];
        assert_eq!(multi.id, "s-multi-sparse");
        assert_eq!(multi.status, SessionStatus::Running);
        assert_eq!(multi.title, "Backfilled Multi Title");
        assert_eq!(multi.workspace_path, "/ws/backfilled");
        assert_eq!(multi.project_name, "backfilled");
        assert_eq!(multi.updated_at_ms, 1_796_815_900_000);

        // Decoy transcript for a Cursor session must be ignored in favor of hub.db.
        let decoy_dir = merge_paths
            .antigravity_brain_dir
            .join("s-cursor")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&decoy_dir).unwrap();
        std::fs::write(
            decoy_dir.join("transcript.jsonl"),
            r#"{"step_index":1,"type":"USER_INPUT","content":"decoy transcript"}"#,
        )
        .unwrap();

        let cursor_msgs = load_session_messages(
            &merge_paths,
            &Session {
                id: "s-cursor".to_string(),
                agent_type: AgentType::Cursor,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(cursor_msgs.len(), 1);
        assert_eq!(cursor_msgs[0].content, "from hub only");

        let blank_msgs = load_session_messages(
            &merge_paths,
            &Session {
                id: "   ".to_string(),
                agent_type: AgentType::Antigravity,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(blank_msgs.is_empty());

        // Path-traversal session ID must not probe transcript files outside antigravity_brain_dir.
        let escaped_logs = merge_paths
            .antigravity_brain_dir
            .parent()
            .unwrap()
            .join("escaped")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&escaped_logs).unwrap();
        std::fs::write(
            escaped_logs.join("transcript.jsonl"),
            r#"{"step_index":1,"type":"USER_INPUT","content":"escaped secret"}"#,
        )
        .unwrap();
        let traversal_msgs = load_session_messages(
            &merge_paths,
            &Session {
                id: "../escaped".to_string(),
                agent_type: AgentType::Antigravity,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(traversal_msgs.is_empty());
    }

    #[test]
    fn load_session_messages_prepends_branch_snapshots_to_antigravity_transcript() {
        let home = TempHome::new("branched-agy-transcript");
        let paths = WorkspacePaths::from_home(home.path());

        {
            let conn = create_hub_db(&paths.hub_db);
            insert_kv(
                &conn,
                "session_branch",
                "s-branched-agy",
                r#"{"snapshotMessages":[{"id":"b2","sessionId":"s-branched-agy","stepIndex":0,"role":"assistant","content":"parent answer","isBranchContext":false,"createdAt":"2026-12-09T11:29:00Z"},{"id":"b1","sessionId":"s-branched-agy","stepIndex":-1,"role":"user","content":"parent prompt","isBranchContext":false,"createdAt":"2026-12-09T11:28:00Z"}]}"#,
            );
            insert_kv(
                &conn,
                "message",
                "s-branched-agy:0",
                r#"{"id":"m-stale","sessionId":"s-branched-agy","stepIndex":0,"role":"user","content":"stale hub live message"}"#,
            );
        }

        let tx_dir = paths
            .antigravity_brain_dir
            .join("s-branched-agy")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&tx_dir).unwrap();
        std::fs::write(
            tx_dir.join("transcript.jsonl"),
            concat!(
                r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>child follow up</USER_REQUEST>"}"#,
                "\n",
                r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","content":"child reply"}"#,
                "\n"
            ),
        )
        .unwrap();

        let sess = Session {
            id: "s-branched-agy".to_string(),
            agent_type: AgentType::Antigravity,
            ..Default::default()
        };
        let msgs = load_session_messages(&paths, &sess).unwrap();
        assert_eq!(msgs.len(), 4);
        assert_eq!(msgs[0].content, "parent prompt");
        assert!(msgs[0].is_branch_context);
        assert_eq!(msgs[1].content, "parent answer");
        assert!(msgs[1].is_branch_context);
        assert_eq!(msgs[2].content, "child follow up");
        assert!(!msgs[2].is_branch_context);
        assert_eq!(msgs[3].content, "child reply");
        assert!(!msgs[3].is_branch_context);

        // Missing hub.db must be ignored gracefully when transcript.jsonl exists.
        let no_hub_home = TempHome::new("branched-agy-no-hub");
        let no_hub_paths = WorkspacePaths::from_home(no_hub_home.path());
        let no_hub_tx_dir = no_hub_paths
            .antigravity_brain_dir
            .join("s-branched-agy")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&no_hub_tx_dir).unwrap();
        std::fs::write(
            no_hub_tx_dir.join("transcript.jsonl"),
            r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>only transcript</USER_REQUEST>"}"#,
        )
        .unwrap();
        let no_hub_msgs = load_session_messages(&no_hub_paths, &sess).unwrap();
        assert_eq!(no_hub_msgs.len(), 1);
        assert_eq!(no_hub_msgs[0].content, "only transcript");
        assert!(!no_hub_msgs[0].is_branch_context);
    }

    #[test]
    fn multi_agent_session_hydrates_meta_and_routes_messages_to_hub_db() {
        let home = TempHome::new("multi-agent-meta-routing");
        let paths = WorkspacePaths::from_home(home.path());
        let now_ms: i64 = 1_796_816_200_000;

        {
            let conn = create_hub_db(&paths.hub_db);
            insert_kv(
                &conn,
                "session",
                "s-multi-lead",
                r#"{"id":"s-multi-lead","agentType":"antigravity","workspacePath":"/ws/app","projectName":"app","title":"Multi Lead","status":"running","model":"old-model","updatedAt":1796815900}"#,
            );
            insert_kv(
                &conn,
                "session_agent_meta",
                "s-multi-lead",
                r#"{"activeAgent":"opencode","model":"fallback-model","modelByAgent":{"antigravity":"gemini-2.5-pro","opencode":"claude-sonnet-4"},"peerSessions":{"opencode":"s-peer-oc"}}"#,
            );
            insert_kv(
                &conn,
                "session",
                "s-fallback-model",
                r#"{"id":"s-fallback-model","agentType":"antigravity","workspacePath":"/ws/app","projectName":"app","title":"Fallback Model","status":"idle","updatedAt":1796815800}"#,
            );
            insert_kv(
                &conn,
                "session_agent_meta",
                "s-fallback-model",
                r#"{"activeAgent":"codex","model":"gpt-5-codex","modelByAgent":{"antigravity":"gemini-pro"},"peerSessions":{"codex":"s-peer-cx"}}"#,
            );
            insert_kv(
                &conn,
                "session_branch",
                "s-multi-lead",
                r#"{"snapshotMessages":[{"id":"b0","sessionId":"s-multi-lead","stepIndex":-1,"role":"user","content":"branch context","createdAt":"2026-12-09T11:28:00Z"}]}"#,
            );
            insert_kv(
                &conn,
                "message",
                "s-multi-lead:0",
                r#"{"id":"m0","sessionId":"s-multi-lead","stepIndex":0,"role":"user","content":"agy turn from hub","agentType":"antigravity"}"#,
            );
            insert_kv(
                &conn,
                "message",
                "s-multi-lead:1",
                r#"{"id":"m1","sessionId":"s-multi-lead","stepIndex":1,"role":"assistant","content":"opencode peer turn from hub","agentType":"opencode"}"#,
            );
        }

        // Write a decoy transcript.jsonl on disk; multi-agent session must ignore it and use hub.db.
        let decoy_tx_dir = paths
            .antigravity_brain_dir
            .join("s-multi-lead")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&decoy_tx_dir).unwrap();
        std::fs::write(
            decoy_tx_dir.join("transcript.jsonl"),
            r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>decoy transcript</USER_REQUEST>"}"#,
        )
        .unwrap();

        let snapshot = load_workspace_snapshot(&paths, now_ms).unwrap();
        assert_eq!(snapshot.sessions.len(), 2);

        let lead = snapshot
            .sessions
            .iter()
            .find(|s| s.id == "s-multi-lead")
            .unwrap();
        assert!(lead.is_multi_agent);
        assert_eq!(lead.agent_type, AgentType::OpenCode);
        assert_eq!(lead.model, "claude-sonnet-4");

        let fallback = snapshot
            .sessions
            .iter()
            .find(|s| s.id == "s-fallback-model")
            .unwrap();
        assert!(fallback.is_multi_agent);
        assert_eq!(fallback.agent_type, AgentType::Codex);
        assert_eq!(fallback.model, "gpt-5-codex");

        let msgs = load_session_messages(&paths, lead).unwrap();
        let contents: Vec<&str> = msgs.iter().map(|m| m.content.as_str()).collect();
        assert_eq!(
            contents,
            vec![
                "branch context",
                "agy turn from hub",
                "opencode peer turn from hub",
            ]
        );
        assert!(msgs[0].is_branch_context);

        // Even if a multi-agent session still has activeAgent == antigravity, is_multi_agent keeps it on hub.db.
        let mut agy_multi = lead.clone();
        agy_multi.agent_type = AgentType::Antigravity;
        let agy_multi_msgs = load_session_messages(&paths, &agy_multi).unwrap();
        assert_eq!(agy_multi_msgs.len(), 3);
    }

    #[test]
    fn corrupt_state_db_rows_emit_warnings_without_failing_snapshot() {
        let home = TempHome::new("corrupt-state-db");
        let paths = WorkspacePaths::from_home(home.path());
        let now_ms: i64 = 1_796_816_200_000;

        {
            let conn = create_hub_db(&paths.hub_db);
            insert_kv(
                &conn,
                "session",
                "s-ok",
                r#"{"id":"s-ok","agentType":"opencode","workspacePath":"/ws/app","projectName":"app","title":"Original Title","status":"idle","updatedAt":1796815800}"#,
            );
            insert_kv(
                &conn,
                "session_label_def",
                "lbl-valid",
                r#"{"id":"lbl-valid","name":"Valid","color":"blue"}"#,
            );
        }

        let store = crate::settings_store::SettingsStore::open(
            home.path().join(".agent-desk").join("state.db"),
        )
        .unwrap();
        store
            .set_kv("session_title", "s-ok", "{corrupt-title-json")
            .unwrap();
        store
            .set_kv("session_label_def", "lbl-bad", "{corrupt-label-json")
            .unwrap();

        let snapshot = load_workspace_snapshot_with_store(&paths, Some(&store), now_ms).unwrap();
        assert_eq!(snapshot.sessions.len(), 1);
        assert_eq!(snapshot.sessions[0].title, "Original Title");
        assert_eq!(snapshot.labels.len(), 1);
        assert_eq!(snapshot.labels[0].id, "lbl-valid");
        assert!(
            snapshot
                .warnings
                .iter()
                .any(|w| w.contains("session_title") && w.contains("s-ok")),
            "expected warning for corrupt session_title row, got: {:?}",
            snapshot.warnings
        );
        assert!(
            snapshot
                .warnings
                .iter()
                .any(|w| w.contains("session_label_def") && w.contains("lbl-bad")),
            "expected warning for corrupt session_label_def row, got: {:?}",
            snapshot.warnings
        );
    }

    #[test]
    fn workspace_snapshot_remaps_inferred_groups_normalizes_hierarchy_and_reads_branch_origins() {
        let home = TempHome::new("remap-groups-hierarchy-branch");
        let paths = WorkspacePaths::from_home(home.path());
        let now_ms: i64 = 1_796_816_200_000;

        {
            let conn = create_hub_db(&paths.hub_db);
            // Managed project "Alpha" replaces "inferred:alpha".
            insert_kv(
                &conn,
                "project",
                "p-alpha",
                r#"{"id":"p-alpha","name":"Alpha","path":"/ws/alpha","nodeId":"n1","source":"local"}"#,
            );
            insert_kv(
                &conn,
                "session",
                "s-root",
                r#"{"id":"s-root","agentType":"opencode","workspacePath":"/ws/alpha","projectName":"Alpha","title":"Root","updatedAt":1796815900}"#,
            );
            insert_kv(
                &conn,
                "session",
                "s-mid",
                r#"{"id":"s-mid","agentType":"opencode","workspacePath":"/ws/alpha","projectName":"Alpha","title":"Mid","updatedAt":1796815850}"#,
            );
            insert_kv(
                &conn,
                "session",
                "s-grandchild",
                r#"{"id":"s-grandchild","agentType":"opencode","workspacePath":"/ws/alpha","projectName":"Alpha","title":"Grandchild","updatedAt":1796815800}"#,
            );
            insert_kv(
                &conn,
                "session",
                "s-cycle-a",
                r#"{"id":"s-cycle-a","agentType":"opencode","workspacePath":"/ws/alpha","projectName":"Alpha","title":"Cycle A","updatedAt":1796815700}"#,
            );
            insert_kv(
                &conn,
                "session",
                "s-cycle-b",
                r#"{"id":"s-cycle-b","agentType":"opencode","workspacePath":"/ws/alpha","projectName":"Alpha","title":"Cycle B","updatedAt":1796815650}"#,
            );
            insert_kv(
                &conn,
                "session",
                "s-hub-branch",
                r#"{"id":"s-hub-branch","agentType":"antigravity","workspacePath":"/ws/alpha","projectName":"Alpha","title":"Hub Branch","updatedAt":1796815600}"#,
            );
            insert_kv(
                &conn,
                "session",
                "s-state-branch",
                r#"{"id":"s-state-branch","agentType":"antigravity","workspacePath":"/ws/alpha","projectName":"Alpha","title":"State Branch","updatedAt":1796815550}"#,
            );

            // Legacy 2-level hierarchy: s-grandchild -> s-mid -> s-root, plus cycle A <-> B.
            insert_kv(
                &conn,
                "session_parent",
                "s-mid",
                r#"{"parentSessionId":"s-root"}"#,
            );
            insert_kv(
                &conn,
                "session_parent",
                "s-grandchild",
                r#"{"parentSessionId":"s-mid"}"#,
            );
            insert_kv(
                &conn,
                "session_parent",
                "s-cycle-a",
                r#"{"parentSessionId":"s-cycle-b"}"#,
            );
            insert_kv(
                &conn,
                "session_parent",
                "s-cycle-b",
                r#"{"parentSessionId":"s-cycle-a"}"#,
            );

            // hub.db branch origin for s-hub-branch.
            insert_kv(
                &conn,
                "session_branch",
                "s-hub-branch",
                r#"{"origin":{"sourceSessionId":"s-root","sourceSessionTitle":"Root","sourceStepIndex":3,"snapshotCount":2,"createdAt":"2026-12-09T11:30:00Z"},"snapshotMessages":[{"id":"b0","sessionId":"s-hub-branch","stepIndex":-1,"role":"user","content":"hub snap"}]}"#,
            );
        }

        let store = SettingsStore::open(home.path().join(".agent-desk").join("state.db")).unwrap();

        // State group with projectId="inferred:alpha" must remap at read time to "p-alpha" without mutating state.db.
        store
            .set_kv(
                "session_group_def",
                "grp_inferred_alpha",
                r#"{"id":"grp_inferred_alpha","projectId":"inferred:alpha","name":"alpha group","createdAt":1000,"updatedAt":1000}"#,
            )
            .unwrap();
        // Another group on managed p-alpha for deterministic sorting check.
        store
            .set_kv(
                "session_group_def",
                "grp_zeta_alpha",
                r#"{"id":"grp_zeta_alpha","projectId":"p-alpha","name":"Zeta Group","createdAt":1001,"updatedAt":1001}"#,
            )
            .unwrap();
        // Group whose project has no sessions right now: must be hidden from snapshot.groups but preserved in state.db.
        store
            .set_kv(
                "session_group_def",
                "grp_orphan_proj",
                r#"{"id":"grp_orphan_proj","projectId":"inferred:ghost","name":"Ghost Group","createdAt":1002,"updatedAt":1002}"#,
            )
            .unwrap();
        store
            .set_kv(
                "session_group",
                "s-root",
                r#"{"groupId":"grp_inferred_alpha"}"#,
            )
            .unwrap();
        // Child session having a groupId must have groupId stripped by normalization.
        store
            .set_kv("session_group", "s-mid", r#"{"groupId":"grp_zeta_alpha"}"#)
            .unwrap();
        // State branch record with deliberately non-ChatMessage snapshotMessages proves read_state_overrides only parses origin!
        store
            .set_kv(
                "session_branch",
                "s-state-branch",
                r#"{"origin":{"sourceSessionId":"s-root","sourceSessionTitle":"Root","sourceStepIndex":5,"snapshotCount":4,"createdAt":1796815500000},"snapshotMessages":"not-parsed-on-snapshot-load"}"#,
            )
            .unwrap();

        let snapshot = load_workspace_snapshot_with_store(&paths, Some(&store), now_ms).unwrap();
        assert_eq!(snapshot.groups.len(), 2);
        assert_eq!(snapshot.groups[0].id, "grp_inferred_alpha");
        assert_eq!(snapshot.groups[0].project_id, "p-alpha");
        assert_eq!(snapshot.groups[0].name, "alpha group");
        assert_eq!(snapshot.groups[1].id, "grp_zeta_alpha");
        assert_eq!(snapshot.groups[1].project_id, "p-alpha");

        // Underlying state.db rows remained intact (not deleted or rewritten).
        let raw_inferred = store
            .get_kv("session_group_def", "grp_inferred_alpha")
            .unwrap()
            .unwrap();
        assert!(raw_inferred.contains("inferred:alpha"));
        assert!(
            store
                .get_kv("session_group_def", "grp_orphan_proj")
                .unwrap()
                .is_some()
        );

        let by_id: HashMap<&str, &Session> = snapshot
            .sessions
            .iter()
            .map(|s| (s.id.as_str(), s))
            .collect();
        assert_eq!(by_id["s-root"].group_id, "grp_inferred_alpha");
        assert_eq!(by_id["s-mid"].parent_session_id, "s-root");
        assert!(by_id["s-mid"].group_id.is_empty());
        assert_eq!(by_id["s-grandchild"].parent_session_id, "s-root");
        assert!(by_id["s-cycle-a"].parent_session_id.is_empty());
        assert!(by_id["s-cycle-b"].parent_session_id.is_empty());

        let hub_origin = by_id["s-hub-branch"]
            .branch_origin
            .as_ref()
            .expect("hub branch_origin hydrated");
        assert_eq!(hub_origin.source_session_id, "s-root");
        assert_eq!(hub_origin.source_step_index, 3);
        assert_eq!(hub_origin.snapshot_count, 2);

        let state_origin = by_id["s-state-branch"]
            .branch_origin
            .as_ref()
            .expect("state branch_origin hydrated");
        assert_eq!(state_origin.source_session_id, "s-root");
        assert_eq!(state_origin.source_step_index, 5);
        assert_eq!(state_origin.snapshot_count, 4);

        // Verify re-exported normalize_session_hierarchy_and_groups clears group on project mismatch too.
        let mut manual_sessions = vec![Session {
            id: "s-mismatch".to_string(),
            workspace_path: "/ws/other".to_string(),
            project_name: "Other".to_string(),
            group_id: "grp_inferred_alpha".to_string(),
            ..Session::default()
        }];
        normalize_session_hierarchy_and_groups(
            &mut manual_sessions,
            &snapshot.groups,
            &snapshot.projects,
        );
        assert!(manual_sessions[0].group_id.is_empty());
    }

    #[test]
    fn load_session_messages_with_store_returns_state_branch_snapshots_before_and_after_transcript()
    {
        let home = TempHome::new("state-branch-messages");
        let paths = WorkspacePaths::from_home(home.path());
        let store = SettingsStore::open(home.path().join(".agent-desk").join("state.db")).unwrap();

        {
            let conn = create_hub_db(&paths.hub_db);
            insert_kv(
                &conn,
                "session_branch",
                "s-hub-only-branch",
                r#"{"origin":{"sourceSessionId":"s-src","sourceSessionTitle":"Src","sourceStepIndex":0,"snapshotCount":1,"createdAt":1796815000000},"snapshotMessages":[{"id":"hb0","sessionId":"s-hub-only-branch","stepIndex":-1,"role":"user","content":"from hub snapshot"}]}"#,
            );
        }

        let origin = crate::models::SessionBranchOrigin {
            source_session_id: "s-src".to_string(),
            source_session_title: "Source".to_string(),
            source_step_index: 1,
            snapshot_count: 0,
            created_at_ms: 1_796_816_000_000,
        };
        let snaps = vec![
            ChatMessage {
                id: "orig-0".to_string(),
                session_id: "s-src".to_string(),
                step_index: 0,
                role: "user".to_string(),
                content: "prior prompt".to_string(),
                ..Default::default()
            },
            ChatMessage {
                id: "orig-1".to_string(),
                session_id: "s-src".to_string(),
                step_index: 1,
                role: "assistant".to_string(),
                content: "prior reply".to_string(),
                ..Default::default()
            },
        ];
        crate::metadata::save_session_branch_and_parent(
            &store,
            "s-state-branch",
            "s-src",
            origin,
            &snaps,
            1_796_816_000_000,
        )
        .unwrap();

        let state_sess = Session {
            id: "s-state-branch".to_string(),
            agent_type: AgentType::Antigravity,
            ..Default::default()
        };

        // 1. Before transcript.jsonl exists on disk: still returns snapshotMessages immediately.
        let before_tx =
            load_session_messages_with_store(&paths, &state_sess, Some(&store)).unwrap();
        assert_eq!(before_tx.len(), 2);
        assert!(
            before_tx
                .iter()
                .all(|m| m.is_branch_context && m.step_index < 0)
        );
        assert_eq!(before_tx[0].content, "prior prompt");
        assert_eq!(before_tx[1].content, "prior reply");

        // 2. Empty transcript.jsonl (no user/model turns yet): still returns snapshotMessages.
        let tx_dir = paths
            .antigravity_brain_dir
            .join("s-state-branch")
            .join(".system_generated")
            .join("logs");
        std::fs::create_dir_all(&tx_dir).unwrap();
        std::fs::write(
            tx_dir.join("transcript.jsonl"),
            r#"{"step_index":1,"type":"GENERIC","content":"ignored"}"#,
        )
        .unwrap();
        let empty_tx = load_session_messages_with_store(&paths, &state_sess, Some(&store)).unwrap();
        assert_eq!(empty_tx.len(), 2);
        assert!(empty_tx.iter().all(|m| m.is_branch_context));

        // 3. After transcript.jsonl has live turns: returns [snapshotMessages..., tx_msgs...].
        std::fs::write(
            tx_dir.join("transcript.jsonl"),
            concat!(
                r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>branch prompt</USER_REQUEST>"}"#,
                "\n",
                r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","content":"branch reply"}"#,
                "\n"
            ),
        )
        .unwrap();
        let after_tx = load_session_messages_with_store(&paths, &state_sess, Some(&store)).unwrap();
        assert_eq!(after_tx.len(), 4);
        assert!(after_tx[0].is_branch_context);
        assert!(after_tx[1].is_branch_context);
        assert_eq!(after_tx[2].content, "branch prompt");
        assert!(!after_tx[2].is_branch_context);
        assert_eq!(after_tx[3].content, "branch reply");
        assert!(!after_tx[3].is_branch_context);

        // 4. Fallback to hub.db when not present in state.db.
        let hub_sess = Session {
            id: "s-hub-only-branch".to_string(),
            agent_type: AgentType::Antigravity,
            ..Default::default()
        };
        let hub_msgs = load_session_messages_with_store(&paths, &hub_sess, Some(&store)).unwrap();
        assert_eq!(hub_msgs.len(), 1);
        assert_eq!(hub_msgs[0].content, "from hub snapshot");
        assert!(hub_msgs[0].is_branch_context);

        // load_session_messages delegates cleanly with store = None.
        let via_legacy = load_session_messages(&paths, &hub_sess).unwrap();
        assert_eq!(via_legacy, hub_msgs);
    }
}
