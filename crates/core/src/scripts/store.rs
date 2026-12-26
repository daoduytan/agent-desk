use crate::settings_store::SettingsStore;

use super::models::{
    SCRIPT_DEFINITIONS_BUCKET, ScriptDefinition, ScriptError, next_script_id, now_rfc3339,
};

/// Lists all persisted script definitions sorted with global scripts first, then by name.
pub fn list_scripts(store: &SettingsStore) -> Result<Vec<ScriptDefinition>, ScriptError> {
    let entries = store.list_bucket(SCRIPT_DEFINITIONS_BUCKET)?;
    let mut scripts = Vec::with_capacity(entries.len());
    for (_, payload) in entries {
        let def: ScriptDefinition = serde_json::from_str(&payload)?;
        scripts.push(def);
    }
    scripts.sort_by(|a, b| {
        b.is_global()
            .cmp(&a.is_global())
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(scripts)
}

/// Lists global scripts together with scripts scoped to `workspace_path`.
pub fn list_scripts_for_workspace(
    store: &SettingsStore,
    workspace_path: &str,
) -> Result<Vec<ScriptDefinition>, ScriptError> {
    Ok(list_scripts(store)?
        .into_iter()
        .filter(|s| s.matches_workspace(workspace_path))
        .collect())
}

/// Fetches a single script definition by ID.
pub fn get_script(
    store: &SettingsStore,
    id: &str,
) -> Result<Option<ScriptDefinition>, ScriptError> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let Some(payload) = store.get_kv(SCRIPT_DEFINITIONS_BUCKET, trimmed)? else {
        return Ok(None);
    };
    let def: ScriptDefinition = serde_json::from_str(&payload)?;
    Ok(Some(def))
}

/// Validates and persists a script definition, generating an ID and timestamps when missing.
pub fn upsert_script(
    store: &SettingsStore,
    def: &ScriptDefinition,
) -> Result<ScriptDefinition, ScriptError> {
    let mut normalized = def.normalize()?;
    let now = now_rfc3339();
    if normalized.id.is_empty() {
        normalized.id = next_script_id();
    }
    if normalized.created_at.is_empty() {
        normalized.created_at = get_script(store, &normalized.id)?
            .map(|existing| existing.created_at)
            .filter(|ts| !ts.is_empty())
            .unwrap_or_else(|| now.clone());
    }
    normalized.updated_at = now;

    let payload = serde_json::to_string(&normalized)?;
    store.set_kv(SCRIPT_DEFINITIONS_BUCKET, &normalized.id, &payload)?;
    Ok(normalized)
}

/// Deletes a script definition by ID (no-op if not present).
pub fn delete_script(store: &SettingsStore, id: &str) -> Result<(), ScriptError> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    store.delete_kv(SCRIPT_DEFINITIONS_BUCKET, trimmed)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_store(label: &str) -> (SettingsStore, PathBuf) {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("agent-desk-scripts-{label}-{nanos}"));
        std::fs::create_dir_all(&dir).unwrap();
        let store = SettingsStore::open(dir.join("state.db")).unwrap();
        (store, dir)
    }

    #[test]
    fn crud_and_workspace_filtering_work() {
        let (store, dir) = temp_store("crud");

        let global = upsert_script(
            &store,
            &ScriptDefinition {
                name: "Check & Push".to_string(),
                command: "git status && git push".to_string(),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!global.id.is_empty());
        assert!(!global.created_at.is_empty());
        assert!(!global.updated_at.is_empty());

        let repo_a = upsert_script(
            &store,
            &ScriptDefinition {
                name: "Build A".to_string(),
                command: "cargo build".to_string(),
                workspace_path: "/repos/a".to_string(),
                ..Default::default()
            },
        )
        .unwrap();

        let repo_b = upsert_script(
            &store,
            &ScriptDefinition {
                name: "Test B".to_string(),
                command: "npm test".to_string(),
                workspace_path: "/repos/b".to_string(),
                ..Default::default()
            },
        )
        .unwrap();

        let all = list_scripts(&store).unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].id, global.id);

        let fetched = get_script(&store, &repo_a.id).unwrap().unwrap();
        assert_eq!(fetched.name, "Build A");

        let for_a = list_scripts_for_workspace(&store, "/repos/a/").unwrap();
        assert_eq!(for_a.len(), 2);
        assert!(for_a.iter().any(|s| s.id == global.id));
        assert!(for_a.iter().any(|s| s.id == repo_a.id));
        assert!(!for_a.iter().any(|s| s.id == repo_b.id));

        delete_script(&store, &repo_a.id).unwrap();
        assert!(get_script(&store, &repo_a.id).unwrap().is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
