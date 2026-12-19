use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use rand::RngCore as _;

use crate::agent_store::delete_agent_session;
use crate::attachments::remove_managed_attachment_dir;
use crate::handoff::delete_multi_agent_session_data;
use crate::hub_reader::{clean_unix_path, path_basename, read_hub_data};
use crate::metadata::{
    BUCKET_DELETED_GROUP, BUCKET_DELETED_PROJECT, BUCKET_HIDDEN_PROJECT, BUCKET_PROJECT,
    BUCKET_SESSION_GROUP, BUCKET_SESSION_GROUP_DEF, DeletedAtRecord, HiddenProjectRecord,
    MetadataError, SessionGroupAssignRecord, StateOverrides, normalize_project_path,
    read_state_overrides_tx, to_json_string, tombstone_sessions_tx, unhide_project_tx,
};
use crate::models::{Project, Session};
use crate::settings_store::SettingsStore;
use crate::workspace::{
    WorkspacePaths, is_project_hidden, load_workspace_snapshot_with_store, workspace_basename,
};

/// Result returned after hiding a project and tombstoning its idle sessions.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HideProjectResult {
    pub hidden_keys: Vec<String>,
    pub deleted_session_ids: Vec<String>,
}

/// Result returned after cleaning idle projects and their idle sessions.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CleanIdleProjectsResult {
    pub cleaned_count: usize,
    pub hidden_projects: Vec<String>,
    pub deleted_session_ids: Vec<String>,
}

/// Computes the effective set of hidden project keys after overlaying `state.db`
/// `hidden_project` booleans on top of read-only `hub.db`.
pub fn effective_hidden_projects(
    hub_hidden: &HashSet<String>,
    overrides: &StateOverrides,
) -> HashSet<String> {
    let mut effective: HashSet<String> = hub_hidden
        .iter()
        .map(|k| k.trim().to_lowercase())
        .filter(|k| !k.is_empty())
        .collect();
    for (key, &is_hidden) in &overrides.hidden_project_overrides {
        let norm = key.trim().to_lowercase();
        if norm.is_empty() {
            continue;
        }
        if is_hidden {
            effective.insert(norm);
        } else {
            effective.remove(&norm);
        }
    }
    effective
}

/// Merges read-only `hub.db` projects with `state.db` `deleted_project` tombstones and
/// writable `project` registrations, preferring `state.db` entries on path collisions.
pub fn merge_effective_projects(
    hub_projects: HashMap<String, Project>,
    overrides: &StateOverrides,
) -> HashMap<String, Project> {
    let mut merged: HashMap<String, Project> = HashMap::new();
    let mut path_to_id: HashMap<String, String> = HashMap::new();

    for (id, proj) in hub_projects {
        let pid = id.trim();
        if pid.is_empty() || overrides.deleted_projects.contains(pid) {
            continue;
        }
        let path_key = normalize_project_path(&proj.path);
        if !path_key.is_empty() {
            path_to_id.insert(path_key, pid.to_string());
        }
        merged.insert(pid.to_string(), proj);
    }

    let mut state_items: Vec<(&String, &Project)> = overrides.projects.iter().collect();
    state_items.sort_by(|a, b| a.0.cmp(b.0));

    for (id, proj) in state_items {
        let pid = id.trim();
        if pid.is_empty() || overrides.deleted_projects.contains(pid) {
            continue;
        }
        let path_key = normalize_project_path(&proj.path);
        if !path_key.is_empty()
            && let Some(prev_id) = path_to_id.insert(path_key, pid.to_string())
            && prev_id != pid
        {
            merged.remove(&prev_id);
        }
        merged.insert(pid.to_string(), proj.clone());
    }

    merged
}

/// Registers or updates a project in `state.db`, disambiguating duplicate names and
/// unhiding an existing hidden project if the same directory path is re-imported.
pub fn upsert_project(
    store: &SettingsStore,
    paths: &WorkspacePaths,
    mut input: Project,
    now_ms: i64,
) -> Result<Project, MetadataError> {
    let raw_path = input.path.trim();
    if raw_path.is_empty() || raw_path.contains('\0') {
        return Err(MetadataError::InvalidInput {
            code: "invalid_project",
            message: "Project path is required".to_string(),
        });
    }
    let clean_path = clean_unix_path(raw_path);
    if clean_path.is_empty() {
        return Err(MetadataError::InvalidInput {
            code: "invalid_project",
            message: "Project path is invalid".to_string(),
        });
    }
    input.path = clean_path.clone();
    input.id = input.id.trim().to_string();
    input.name = input.name.trim().to_string();
    input.node_id = input.node_id.trim().to_string();
    input.source = input.source.trim().to_string();
    input.git_account_id = input.git_account_id.trim().to_string();
    input.remote_full_name = input.remote_full_name.trim().to_string();

    let norm_path = normalize_project_path(&clean_path);
    let hub_data = read_hub_data(&paths.hub_db)?;

    store.with_transaction(|tx| {
        let parsed = read_state_overrides_tx(tx)?;
        let effective_hidden =
            effective_hidden_projects(&hub_data.hidden_projects, &parsed.overrides);
        let effective_projects =
            merge_effective_projects(hub_data.projects.clone(), &parsed.overrides);

        if let Some((_, existing)) = effective_projects
            .iter()
            .find(|(id, p)| id.as_str() != input.id && normalize_project_path(&p.path) == norm_path)
        {
            if is_project_hidden(&effective_hidden, &existing.name, &existing.path) {
                let mut restored = existing.clone();
                if restored.source.is_empty() && !input.source.is_empty() {
                    restored.source = input.source.clone();
                }
                if restored.git_account_id.is_empty() && !input.git_account_id.is_empty() {
                    restored.git_account_id = input.git_account_id.clone();
                }
                if restored.remote_full_name.is_empty() && !input.remote_full_name.is_empty() {
                    restored.remote_full_name = input.remote_full_name.clone();
                }
                let payload = to_json_string(&restored, BUCKET_PROJECT)?;
                tx.set_kv(BUCKET_PROJECT, &restored.id, &payload)?;
                tx.delete_kv(BUCKET_DELETED_PROJECT, &restored.id)?;
                unhide_project_tx(tx, &restored.name, &restored.path)?;
                return Ok(Ok(restored));
            }
            return Ok(Err(MetadataError::Conflict {
                code: "project_path_exists",
                message: format!("Project path '{clean_path}' is already registered"),
            }));
        }

        if input.id.is_empty() {
            input.id = next_project_id(&effective_projects);
        }
        if input.created_at_ms <= 0 {
            input.created_at_ms = effective_projects
                .get(&input.id)
                .map(|p| p.created_at_ms)
                .filter(|&ts| ts > 0)
                .unwrap_or(now_ms);
        }
        if input.name.is_empty() {
            input.name = path_basename(&clean_path);
        }

        input.name =
            disambiguate_project_name(&effective_projects, &input.id, &input.name, &clean_path);

        let payload = to_json_string(&input, BUCKET_PROJECT)?;
        tx.set_kv(BUCKET_PROJECT, &input.id, &payload)?;
        tx.delete_kv(BUCKET_DELETED_PROJECT, &input.id)?;
        unhide_project_tx(tx, &input.name, &input.path)?;
        Ok(Ok(input))
    })?
}

/// Unregisters a registered project record without deleting any files on disk.
/// Also cascades deletion of session groups scoped to `project_id` and clears assignments.
pub fn unregister_project(
    store: &SettingsStore,
    paths: &WorkspacePaths,
    project_id: &str,
    now_ms: i64,
) -> Result<bool, MetadataError> {
    let pid = project_id.trim();
    if pid.is_empty() || pid.starts_with("inferred:") {
        return Ok(false);
    }
    let hub_data = read_hub_data(&paths.hub_db)?;

    store.with_transaction(|tx| {
        let parsed = read_state_overrides_tx(tx)?;
        let effective_projects =
            merge_effective_projects(hub_data.projects.clone(), &parsed.overrides);
        if !effective_projects.contains_key(pid) {
            return Ok(Ok(false));
        }

        tx.delete_kv(BUCKET_PROJECT, pid)?;
        let proj_tombstone = to_json_string(
            &DeletedAtRecord { deleted_at: now_ms },
            BUCKET_DELETED_PROJECT,
        )?;
        tx.set_kv(BUCKET_DELETED_PROJECT, pid, &proj_tombstone)?;

        let mut deleted_group_ids = HashSet::new();
        for (gid, grp) in &hub_data.groups {
            if !parsed.overrides.deleted_groups.contains(gid) && grp.project_id.trim() == pid {
                deleted_group_ids.insert(gid.clone());
            }
        }
        for (gid, grp) in &parsed.overrides.groups {
            if !parsed.overrides.deleted_groups.contains(gid) && grp.project_id.trim() == pid {
                deleted_group_ids.insert(gid.clone());
            }
        }

        if !deleted_group_ids.is_empty() {
            let grp_tombstone = to_json_string(
                &DeletedAtRecord { deleted_at: now_ms },
                BUCKET_DELETED_GROUP,
            )?;
            for gid in &deleted_group_ids {
                tx.delete_kv(BUCKET_SESSION_GROUP_DEF, gid)?;
                tx.set_kv(BUCKET_DELETED_GROUP, gid, &grp_tombstone)?;
            }

            let mut affected_sessions = BTreeSet::new();
            for (sid, gid) in &hub_data.session_groups {
                if deleted_group_ids.contains(gid.trim()) {
                    affected_sessions.insert(sid.clone());
                }
            }
            for (sid, gid_opt) in &parsed.overrides.session_groups {
                if gid_opt
                    .as_deref()
                    .is_some_and(|gid| deleted_group_ids.contains(gid.trim()))
                {
                    affected_sessions.insert(sid.clone());
                }
            }

            let clear_payload = to_json_string(
                &SessionGroupAssignRecord { group_id: None },
                BUCKET_SESSION_GROUP,
            )?;
            for sid in affected_sessions {
                tx.set_kv(BUCKET_SESSION_GROUP, &sid, &clear_payload)?;
            }
        }

        Ok(Ok(true))
    })?
}

/// Hides a project via `state.db`'s `hidden_project` overlay and tombstones its matching
/// idle sessions. Rejects if any matching session or workflow run is currently active.
pub fn hide_project(
    store: &SettingsStore,
    paths: &WorkspacePaths,
    project_name: &str,
    workspace_path: &str,
    active_session_ids: &HashSet<String>,
    busy_project_keys: &HashSet<String>,
    now_ms: i64,
) -> Result<HideProjectResult, MetadataError> {
    let name_trimmed = project_name.trim();
    let ws_trimmed = workspace_path.trim();
    if name_trimmed.is_empty() && ws_trimmed.is_empty() {
        return Err(MetadataError::InvalidInput {
            code: "invalid_project",
            message: "projectName or workspacePath is required".to_string(),
        });
    }

    let mut name_key = name_trimmed.to_lowercase();
    let ws_clean = if ws_trimmed.is_empty() {
        String::new()
    } else {
        clean_unix_path(ws_trimmed)
    };
    let ws_key = normalize_project_path(&ws_clean);
    let base_key = if ws_clean.is_empty() {
        String::new()
    } else {
        workspace_basename(&ws_clean).to_lowercase()
    };
    if name_key.is_empty() && !base_key.is_empty() {
        name_key = base_key.clone();
    }

    if is_any_key_in_set(&[&name_key, &ws_key, &base_key], busy_project_keys) {
        return Err(MetadataError::Conflict {
            code: "project_active",
            message: "Cannot hide project while it has active sessions, queues, or workflows"
                .to_string(),
        });
    }

    let snapshot = load_workspace_snapshot_with_store(paths, Some(store), now_ms)?;
    let mut matching_session_ids = Vec::new();
    for sess in &snapshot.sessions {
        if session_matches_target(sess, &name_key, &ws_key) {
            if sess.is_status_or_subagent_active() || active_session_ids.contains(&sess.id) {
                return Err(MetadataError::Conflict {
                    code: "project_active",
                    message: "Cannot hide project while one of its sessions is active".to_string(),
                });
            }
            matching_session_ids.push(sess.id.clone());
        }
    }

    let mut hidden_keys_set = BTreeSet::new();
    if !name_key.is_empty() {
        hidden_keys_set.insert(name_key);
    }
    if !ws_key.is_empty() {
        hidden_keys_set.insert(ws_key);
    }
    let hidden_keys: Vec<String> = hidden_keys_set.into_iter().collect();

    let hide_payload =
        to_json_string(&HiddenProjectRecord { hidden: true }, BUCKET_HIDDEN_PROJECT)?;
    let removed_attachment_ids = store.with_transaction(|tx| {
        for key in &hidden_keys {
            tx.set_kv(BUCKET_HIDDEN_PROJECT, key, &hide_payload)?;
        }
        tombstone_sessions_tx(tx, &matching_session_ids, now_ms)
    })?;

    cleanup_deleted_sessions_side_effects(
        store,
        &matching_session_ids,
        &removed_attachment_ids,
        now_ms,
    );

    Ok(HideProjectResult {
        hidden_keys,
        deleted_session_ids: matching_session_ids,
    })
}

/// Unhides a project by writing `{"hidden": false}` into `state.db`'s `hidden_project` bucket.
pub fn unhide_project(
    store: &SettingsStore,
    project_name: &str,
    workspace_path: &str,
) -> Result<(), MetadataError> {
    store.with_transaction(|tx| unhide_project_tx(tx, project_name, workspace_path))?;
    Ok(())
}

/// Hides idle projects and tombstones their idle sessions while protecting every project
/// that has active/waiting sessions, queued prompts, or active workflow runs.
pub fn clean_idle_projects(
    store: &SettingsStore,
    paths: &WorkspacePaths,
    active_session_ids: &HashSet<String>,
    busy_project_keys: &HashSet<String>,
    now_ms: i64,
) -> Result<CleanIdleProjectsResult, MetadataError> {
    let snapshot = load_workspace_snapshot_with_store(paths, Some(store), now_ms)?;
    let mut protected_keys: HashSet<String> = busy_project_keys
        .iter()
        .map(|k| k.trim().to_lowercase())
        .filter(|k| !k.is_empty())
        .collect();

    for sess in &snapshot.sessions {
        if sess.is_status_or_subagent_active() || active_session_ids.contains(&sess.id) {
            let pname = sess.project_name.trim().to_lowercase();
            if !pname.is_empty() {
                protected_keys.insert(pname);
            }
            let ws_key = normalize_project_path(&sess.workspace_path);
            if !ws_key.is_empty() {
                protected_keys.insert(ws_key);
            }
            let base = workspace_basename(&sess.workspace_path).to_lowercase();
            if !base.is_empty() {
                protected_keys.insert(base);
            }
        }
    }

    let mut hide_keys = BTreeSet::new();
    let mut deleted_session_ids = Vec::new();
    for sess in &snapshot.sessions {
        let pname = sess.project_name.trim().to_lowercase();
        let ws_key = normalize_project_path(&sess.workspace_path);
        let base = workspace_basename(&sess.workspace_path).to_lowercase();
        if is_any_key_in_set(&[&pname, &ws_key, &base], &protected_keys) {
            continue;
        }
        if !pname.is_empty() {
            hide_keys.insert(pname);
        }
        if !ws_key.is_empty() {
            hide_keys.insert(ws_key);
        }
        deleted_session_ids.push(sess.id.clone());
    }

    for proj in &snapshot.projects {
        let pname = proj.name.trim().to_lowercase();
        let ws_key = normalize_project_path(&proj.path);
        let base = workspace_basename(&proj.path).to_lowercase();
        if is_any_key_in_set(&[&pname, &ws_key, &base], &protected_keys) {
            continue;
        }
        let has_protected_session = snapshot.sessions.iter().any(|sess| {
            (sess.is_status_or_subagent_active() || active_session_ids.contains(&sess.id))
                && session_matches_target(sess, &pname, &ws_key)
        });
        if has_protected_session {
            continue;
        }
        if !pname.is_empty() {
            hide_keys.insert(pname);
        }
        if !ws_key.is_empty() {
            hide_keys.insert(ws_key);
        }
    }

    if hide_keys.is_empty() && deleted_session_ids.is_empty() {
        return Ok(CleanIdleProjectsResult::default());
    }

    let hide_payload =
        to_json_string(&HiddenProjectRecord { hidden: true }, BUCKET_HIDDEN_PROJECT)?;
    let removed_attachment_ids = store.with_transaction(|tx| {
        for key in &hide_keys {
            tx.set_kv(BUCKET_HIDDEN_PROJECT, key, &hide_payload)?;
        }
        tombstone_sessions_tx(tx, &deleted_session_ids, now_ms)
    })?;

    cleanup_deleted_sessions_side_effects(
        store,
        &deleted_session_ids,
        &removed_attachment_ids,
        now_ms,
    );

    let hidden_projects: Vec<String> = hide_keys.into_iter().collect();
    let cleaned_count = deleted_session_ids.len().max(hidden_projects.len());
    Ok(CleanIdleProjectsResult {
        cleaned_count,
        hidden_projects,
        deleted_session_ids,
    })
}

/// Resolves the default workspace parent directory using persisted setting, configured
/// `allowed_roots`, `$HOME/Documents/my-project`, `$HOME/Documents`, or `$HOME`.
pub fn resolve_default_workspace_dir(
    store: Option<&SettingsStore>,
    allowed_roots: Option<&[PathBuf]>,
    home_dir: &Path,
) -> PathBuf {
    if let Some(store) = store
        && let Ok(Some(saved)) = store.get_default_workspace_dir()
    {
        let p = PathBuf::from(saved.trim());
        if !p.as_os_str().is_empty() {
            return p;
        }
    }
    if let Some(roots) = allowed_roots
        && let Some(first) = roots.iter().find(|p| !p.as_os_str().is_empty())
    {
        return first.clone();
    }
    let my_project = home_dir.join("Documents").join("my-project");
    if my_project.is_dir() {
        return my_project;
    }
    let documents = home_dir.join("Documents");
    if documents.is_dir() {
        return documents;
    }
    home_dir.to_path_buf()
}

fn cleanup_deleted_sessions_side_effects(
    store: &SettingsStore,
    deleted_session_ids: &[String],
    removed_attachment_ids: &[String],
    now_ms: i64,
) {
    let attachments_dir = store.attachments_dir();
    for att_id in removed_attachment_ids {
        let _ = remove_managed_attachment_dir(&attachments_dir, att_id);
    }
    for sid in deleted_session_ids {
        let _ = delete_agent_session(store, sid);
        let _ = delete_multi_agent_session_data(store, sid, now_ms);
    }
}

fn session_matches_target(sess: &Session, name_key: &str, ws_key: &str) -> bool {
    if !name_key.is_empty() && sess.project_name.trim().eq_ignore_ascii_case(name_key) {
        return true;
    }
    if !ws_key.is_empty() && normalize_project_path(&sess.workspace_path) == ws_key {
        return true;
    }
    false
}

fn is_any_key_in_set(keys: &[&str], set: &HashSet<String>) -> bool {
    keys.iter().any(|k| !k.is_empty() && set.contains(*k))
}

fn disambiguate_project_name(
    existing: &HashMap<String, Project>,
    self_id: &str,
    base_name: &str,
    clean_path: &str,
) -> String {
    let is_taken = |candidate: &str| {
        existing
            .iter()
            .any(|(id, p)| id != self_id && p.name.trim().eq_ignore_ascii_case(candidate))
    };

    if !is_taken(base_name) {
        return base_name.to_string();
    }

    if let Some(parent_base) = Path::new(clean_path)
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != ".")
    {
        let cand = format!("{base_name} ({parent_base})");
        if !is_taken(&cand) {
            return cand;
        }
    }

    for idx in 2usize.. {
        let cand = format!("{base_name} ({idx})");
        if !is_taken(&cand) {
            return cand;
        }
    }
    base_name.to_string()
}

fn next_project_id(existing: &HashMap<String, Project>) -> String {
    for _ in 0..16 {
        let mut bytes = [0u8; 8];
        rand::thread_rng().fill_bytes(&mut bytes);
        let mut hex = String::with_capacity(16);
        for b in bytes {
            hex.push_str(&format!("{b:02x}"));
        }
        let candidate = format!("proj-{hex}");
        if !existing.contains_key(&candidate) {
            return candidate;
        }
    }
    format!("proj-{}", existing.len().saturating_add(1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metadata::create_group;
    use crate::models::{PROJECT_SOURCE_LOCAL_IMPORT, SessionStatus};
    use crate::workspace::effective_hidden_projects_list;
    use rusqlite::Connection;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn make_env(tag: &str) -> (PathBuf, WorkspacePaths, SettingsStore) {
        static SEQ: AtomicUsize = AtomicUsize::new(1);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "agent-desk-projects-{tag}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let hub_db = root.join("hub.db");
        let conn = Connection::open(&hub_db).unwrap();
        conn.execute_batch(
            "CREATE TABLE kv_records (bucket TEXT NOT NULL, id TEXT NOT NULL, payload TEXT NOT NULL, updated_at TEXT NOT NULL, PRIMARY KEY (bucket, id));",
        )
        .unwrap();
        drop(conn);
        let paths = WorkspacePaths {
            hub_db,
            antigravity_summaries_db: root.join("missing-summaries.db"),
            antigravity_brain_dir: root.join("brain"),
        };
        let store = SettingsStore::open(root.join("state.db")).unwrap();
        (root, paths, store)
    }

    fn seed_hub_kv(hub_db: &Path, bucket: &str, id: &str, payload: &str) {
        let conn = Connection::open(hub_db).unwrap();
        conn.execute(
            "INSERT INTO kv_records (bucket, id, payload, updated_at) VALUES (?1, ?2, ?3, '1000')",
            rusqlite::params![bucket, id, payload],
        )
        .unwrap();
    }

    #[test]
    fn upsert_disambiguates_name_rejects_dup_path_and_unhides_hidden() {
        let (root, paths, store) = make_env("upsert");
        let p1 = root.join("org-a/web");
        let p2 = root.join("org-b/web");
        fs::create_dir_all(&p1).unwrap();
        fs::create_dir_all(&p2).unwrap();

        let created1 = upsert_project(
            &store,
            &paths,
            Project {
                name: "web".into(),
                path: p1.to_string_lossy().into_owned(),
                source: PROJECT_SOURCE_LOCAL_IMPORT.into(),
                ..Project::default()
            },
            1000,
        )
        .unwrap();
        assert_eq!(created1.name, "web");

        let dup = upsert_project(
            &store,
            &paths,
            Project {
                name: "other".into(),
                path: p1.to_string_lossy().into_owned(),
                ..Project::default()
            },
            1001,
        );
        assert!(matches!(
            dup,
            Err(MetadataError::Conflict {
                code: "project_path_exists",
                ..
            })
        ));

        let created2 = upsert_project(
            &store,
            &paths,
            Project {
                name: "web".into(),
                path: p2.to_string_lossy().into_owned(),
                ..Project::default()
            },
            1002,
        )
        .unwrap();
        assert_eq!(created2.name, "web (org-b)");

        hide_project(
            &store,
            &paths,
            &created1.name,
            &created1.path,
            &HashSet::new(),
            &HashSet::new(),
            1003,
        )
        .unwrap();
        let hidden = effective_hidden_projects_list(&paths, Some(&store)).unwrap();
        assert!(hidden.contains(&"web".to_string()));

        let restored = upsert_project(
            &store,
            &paths,
            Project {
                name: "web".into(),
                path: created1.path.clone(),
                ..Project::default()
            },
            1004,
        )
        .unwrap();
        assert_eq!(restored.id, created1.id);
        let hidden_after = effective_hidden_projects_list(&paths, Some(&store)).unwrap();
        assert!(!hidden_after.contains(&"web".to_string()));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn unregister_tombstones_hub_project_and_cascades_groups_without_mutating_hub_db() {
        let (root, paths, store) = make_env("unregister");
        let dir = root.join("alpha");
        fs::create_dir_all(&dir).unwrap();
        seed_hub_kv(
            &paths.hub_db,
            "project",
            "proj-hub",
            &serde_json::json!({
                "id": "proj-hub",
                "name": "Alpha",
                "path": dir.to_string_lossy()
            })
            .to_string(),
        );
        let snap = load_workspace_snapshot_with_store(&paths, Some(&store), 1000).unwrap();
        let grp = create_group(&store, &snap, "proj-hub", "Sprint 1", &[], 1001).unwrap();
        assert!(!grp.id.is_empty());

        assert!(!unregister_project(&store, &paths, "inferred:foo", 1002).unwrap());
        assert!(unregister_project(&store, &paths, "proj-hub", 1003).unwrap());
        let after = load_workspace_snapshot_with_store(&paths, Some(&store), 1004).unwrap();
        assert!(!after.projects.iter().any(|p| p.id == "proj-hub"));
        assert!(!after.groups.iter().any(|g| g.id == grp.id));
        assert!(dir.is_dir(), "must never delete files on disk");

        // hub.db still intact (read-only)
        let hub_only = read_hub_data(&paths.hub_db).unwrap();
        assert!(hub_only.projects.contains_key("proj-hub"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn hide_unhide_and_clean_idle_protect_active_sessions_and_override_hub_hidden() {
        let (root, paths, store) = make_env("hide-clean");
        let active_dir = root.join("active-app");
        let idle_dir = root.join("idle-app");
        let hub_hidden_dir = root.join("hub-hidden");
        fs::create_dir_all(&active_dir).unwrap();
        fs::create_dir_all(&idle_dir).unwrap();
        fs::create_dir_all(&hub_hidden_dir).unwrap();

        seed_hub_kv(&paths.hub_db, "hidden_project", "hubhidden", "true");
        seed_hub_kv(
            &paths.hub_db,
            "session",
            "sess-hub-hidden",
            &serde_json::json!({
                "id": "sess-hub-hidden",
                "projectName": "HubHidden",
                "workspacePath": hub_hidden_dir.to_string_lossy(),
                "status": "idle"
            })
            .to_string(),
        );
        seed_hub_kv(
            &paths.hub_db,
            "session",
            "sess-active",
            &serde_json::json!({
                "id": "sess-active",
                "projectName": "ActiveApp",
                "workspacePath": active_dir.to_string_lossy(),
                "status": SessionStatus::Running.as_str()
            })
            .to_string(),
        );
        seed_hub_kv(
            &paths.hub_db,
            "session",
            "sess-idle",
            &serde_json::json!({
                "id": "sess-idle",
                "projectName": "IdleApp",
                "workspacePath": idle_dir.to_string_lossy(),
                "status": "idle"
            })
            .to_string(),
        );

        let before = load_workspace_snapshot_with_store(&paths, Some(&store), 1000).unwrap();
        assert!(!before.sessions.iter().any(|s| s.id == "sess-hub-hidden"));

        unhide_project(&store, "HubHidden", &hub_hidden_dir.to_string_lossy()).unwrap();
        let after_unhide = load_workspace_snapshot_with_store(&paths, Some(&store), 1001).unwrap();
        assert!(
            after_unhide
                .sessions
                .iter()
                .any(|s| s.id == "sess-hub-hidden")
        );

        let err = hide_project(
            &store,
            &paths,
            "ActiveApp",
            &active_dir.to_string_lossy(),
            &HashSet::new(),
            &HashSet::new(),
            1002,
        );
        assert!(matches!(
            err,
            Err(MetadataError::Conflict {
                code: "project_active",
                ..
            })
        ));

        let mut busy = HashSet::new();
        busy.insert("hubhidden".to_string());
        let cleaned = clean_idle_projects(&store, &paths, &HashSet::new(), &busy, 1003).unwrap();
        assert!(
            cleaned
                .deleted_session_ids
                .contains(&"sess-idle".to_string())
        );
        assert!(
            !cleaned
                .deleted_session_ids
                .contains(&"sess-active".to_string())
        );
        assert!(
            !cleaned
                .deleted_session_ids
                .contains(&"sess-hub-hidden".to_string())
        );

        let after_clean = load_workspace_snapshot_with_store(&paths, Some(&store), 1004).unwrap();
        assert!(after_clean.sessions.iter().any(|s| s.id == "sess-active"));
        assert!(
            after_clean
                .sessions
                .iter()
                .any(|s| s.id == "sess-hub-hidden")
        );
        assert!(!after_clean.sessions.iter().any(|s| s.id == "sess-idle"));

        let _ = fs::remove_dir_all(&root);
    }
}
