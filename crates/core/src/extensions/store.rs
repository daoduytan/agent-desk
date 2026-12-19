use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use rand::RngCore;
use serde::Serialize;

use crate::extensions::models::{
    CustomSubagent, ExtensionScope, ExtensionsError, MCPServerRecord, MCPTransport,
    ManagedFileManifest, ManagedSkillOverlay, clean_path_lexical, now_epoch_ms,
    validate_mcp_server_name, validate_model_binding, validate_skill_slug,
    validate_subagent_handle,
};
use crate::hub_reader::open_sqlite_readonly;
use crate::models::CoreError;
use crate::settings_store::{SettingsStore, SettingsTx};

pub const BUCKET_EXT_SUBAGENTS: &str = "ext_subagents";
pub const BUCKET_EXT_SKILL_OVERLAYS: &str = "ext_skill_overlays";
pub const BUCKET_EXT_MCP_SERVERS: &str = "ext_mcp_servers";
pub const BUCKET_EXT_SYNC_MANIFEST: &str = "ext_sync_manifest";

pub const BUCKET_DELETED_EXT_SUBAGENTS: &str = "deleted_ext_subagents";
pub const BUCKET_DELETED_EXT_SKILL_OVERLAYS: &str = "deleted_ext_skill_overlays";
pub const BUCKET_DELETED_EXT_MCP_SERVERS: &str = "deleted_ext_mcp_servers";
pub const BUCKET_DELETED_EXT_SYNC_MANIFEST: &str = "deleted_ext_sync_manifest";

const HUB_EXTENSIONS_BUCKETS_SQL: &str =
    "SELECT bucket, id, payload FROM kv_records WHERE bucket IN (
    'ext_subagents',
    'ext_skill_overlays',
    'ext_mcp_servers',
    'ext_sync_manifest'
)";

/// Merged read-only `hub.db` + writable `state.db` overlay snapshot for Extensions.
#[derive(Debug, Clone, Default)]
pub struct ExtensionsPersistedSnapshot {
    pub subagents: HashMap<String, CustomSubagent>,
    pub skill_overlays: HashMap<String, ManagedSkillOverlay>,
    pub mcp_servers: HashMap<String, MCPServerRecord>,
    pub sync_manifests: HashMap<String, ManagedFileManifest>,
}

#[derive(Debug, Clone, Default)]
struct RawExtBuckets {
    subagents: HashMap<String, CustomSubagent>,
    skill_overlays: HashMap<String, ManagedSkillOverlay>,
    mcp_servers: HashMap<String, MCPServerRecord>,
    sync_manifests: HashMap<String, ManagedFileManifest>,
    deleted_subagents: HashSet<String>,
    deleted_skill_overlays: HashSet<String>,
    deleted_mcp_servers: HashSet<String>,
    deleted_sync_manifests: HashSet<String>,
}

/// Overlay persistence layer keeping `hub.db` strictly read-only while writing
/// all changes and tombstones into `state.db`.
#[derive(Debug, Clone)]
pub struct ExtensionsStore {
    hub_db_path: PathBuf,
    settings_store: Arc<SettingsStore>,
}

impl ExtensionsStore {
    pub fn new(hub_db_path: PathBuf, settings_store: Arc<SettingsStore>) -> Self {
        Self {
            hub_db_path,
            settings_store,
        }
    }

    /// Loads the effective merged snapshot from `hub.db` (read-only) overlaid with `state.db`.
    pub fn load_snapshot(&self) -> Result<ExtensionsPersistedSnapshot, ExtensionsError> {
        let hub = read_hub_ext_buckets(&self.hub_db_path);
        let state = self
            .settings_store
            .with_transaction(read_state_ext_buckets_tx)
            .map_err(|err| ExtensionsError::StoreUnavailable(err.to_string()))?;
        Ok(merge_ext_buckets(hub, state))
    }

    pub fn list_subagents(&self) -> Result<Vec<CustomSubagent>, ExtensionsError> {
        let snap = self.load_snapshot()?;
        let mut out: Vec<CustomSubagent> = snap.subagents.into_values().collect();
        out.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(out)
    }

    pub fn get_subagent(&self, id: &str) -> Result<Option<CustomSubagent>, ExtensionsError> {
        let clean = id.trim();
        if clean.is_empty() {
            return Ok(None);
        }
        Ok(self.load_snapshot()?.subagents.remove(clean))
    }

    pub fn upsert_subagent(
        &self,
        mut rec: CustomSubagent,
    ) -> Result<CustomSubagent, ExtensionsError> {
        rec.handle = validate_subagent_handle(&rec.handle)?;
        let (pid, ws) = normalize_scope(rec.scope, &rec.project_id, &rec.workspace_path)?;
        validate_model_binding(&rec.model_binding)?;

        rec.id = rec.id.trim().to_string();
        rec.name = rec.name.trim().to_string();
        rec.description = rec.description.trim().to_string();
        rec.instructions = rec.instructions.trim().to_string();
        rec.permission_mode = rec.permission_mode.trim().to_string();
        rec.skill_names = normalize_unique_strings(&rec.skill_names, false);
        rec.project_id = pid;
        rec.workspace_path = ws;

        let snap = self.load_snapshot()?;
        let target_key = scope_conflict_key(rec.scope, &rec.project_id, &rec.workspace_path);
        for (id, existing) in &snap.subagents {
            if id == &rec.id {
                continue;
            }
            if existing.scope == rec.scope
                && scope_conflict_key(
                    existing.scope,
                    &existing.project_id,
                    &existing.workspace_path,
                ) == target_key
                && existing.handle == rec.handle
            {
                return Err(ExtensionsError::Conflict(format!(
                    "subagent handle \"{}\" already exists in this scope",
                    rec.handle
                )));
            }
        }

        if rec.id.is_empty() {
            rec.id = generate_ext_id("sub_", |id| snap.subagents.contains_key(id));
        } else if let Some(existing) = snap.subagents.get(&rec.id)
            && rec.created_at <= 0
        {
            rec.created_at = existing.created_at;
        }

        let now = now_epoch_ms();
        if rec.created_at <= 0 {
            rec.created_at = now;
        }
        rec.updated_at = now;

        let payload = to_json(&rec)?;
        let id = rec.id.clone();
        self.settings_store
            .with_transaction(move |tx| {
                tx.set_kv(BUCKET_EXT_SUBAGENTS, &id, &payload)?;
                tx.delete_kv(BUCKET_DELETED_EXT_SUBAGENTS, &id)?;
                Ok(())
            })
            .map_err(|err| ExtensionsError::StoreUnavailable(err.to_string()))?;
        Ok(rec)
    }

    pub fn delete_subagent(&self, id: &str) -> Result<(), ExtensionsError> {
        let clean = id.trim().to_string();
        if clean.is_empty() || !self.load_snapshot()?.subagents.contains_key(&clean) {
            return Err(ExtensionsError::NotFound(format!(
                "subagent \"{clean}\" not found"
            )));
        }
        let tombstone = tombstone_json();
        self.settings_store
            .with_transaction(move |tx| {
                tx.delete_kv(BUCKET_EXT_SUBAGENTS, &clean)?;
                tx.set_kv(BUCKET_DELETED_EXT_SUBAGENTS, &clean, &tombstone)?;
                Ok(())
            })
            .map_err(|err| ExtensionsError::StoreUnavailable(err.to_string()))
    }

    pub fn list_skill_overlays(&self) -> Result<Vec<ManagedSkillOverlay>, ExtensionsError> {
        let snap = self.load_snapshot()?;
        let mut out: Vec<ManagedSkillOverlay> = snap.skill_overlays.into_values().collect();
        out.sort_by(|a, b| a.overlay_key.cmp(&b.overlay_key));
        Ok(out)
    }

    pub fn get_skill_overlay(
        &self,
        key: &str,
    ) -> Result<Option<ManagedSkillOverlay>, ExtensionsError> {
        let clean = key.trim();
        if clean.is_empty() {
            return Ok(None);
        }
        Ok(self.load_snapshot()?.skill_overlays.remove(clean))
    }

    pub fn upsert_skill_overlay(
        &self,
        mut ov: ManagedSkillOverlay,
    ) -> Result<ManagedSkillOverlay, ExtensionsError> {
        ov.slug = validate_skill_slug(&ov.slug)?;
        let (pid, ws) = normalize_scope(ov.scope, &ov.project_id, &ov.workspace_path)?;
        validate_model_binding(&ov.model_binding)?;

        ov.project_id = pid;
        ov.workspace_path = ws;
        ov.overlay_key = ov.overlay_key.trim().to_string();
        if ov.overlay_key.is_empty() {
            ov.overlay_key = crate::extensions::models::skill_overlay_key(
                ov.scope,
                &ov.workspace_path,
                &ov.slug,
            );
        }
        ov.updated_at = now_epoch_ms();

        let payload = to_json(&ov)?;
        let key = ov.overlay_key.clone();
        self.settings_store
            .with_transaction(move |tx| {
                tx.set_kv(BUCKET_EXT_SKILL_OVERLAYS, &key, &payload)?;
                tx.delete_kv(BUCKET_DELETED_EXT_SKILL_OVERLAYS, &key)?;
                Ok(())
            })
            .map_err(|err| ExtensionsError::StoreUnavailable(err.to_string()))?;
        Ok(ov)
    }

    pub fn delete_skill_overlay(&self, key: &str) -> Result<(), ExtensionsError> {
        let clean = key.trim().to_string();
        if clean.is_empty() || !self.load_snapshot()?.skill_overlays.contains_key(&clean) {
            return Err(ExtensionsError::NotFound(format!(
                "skill overlay \"{clean}\" not found"
            )));
        }
        let tombstone = tombstone_json();
        self.settings_store
            .with_transaction(move |tx| {
                tx.delete_kv(BUCKET_EXT_SKILL_OVERLAYS, &clean)?;
                tx.set_kv(BUCKET_DELETED_EXT_SKILL_OVERLAYS, &clean, &tombstone)?;
                Ok(())
            })
            .map_err(|err| ExtensionsError::StoreUnavailable(err.to_string()))
    }

    pub fn list_mcp_servers(&self) -> Result<Vec<MCPServerRecord>, ExtensionsError> {
        let snap = self.load_snapshot()?;
        let mut out: Vec<MCPServerRecord> = snap.mcp_servers.into_values().collect();
        out.sort_by(|a, b| {
            a.created_at
                .cmp(&b.created_at)
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(out)
    }

    pub fn get_mcp_server(&self, id: &str) -> Result<Option<MCPServerRecord>, ExtensionsError> {
        let clean = id.trim();
        if clean.is_empty() {
            return Ok(None);
        }
        Ok(self.load_snapshot()?.mcp_servers.remove(clean))
    }

    pub fn upsert_mcp_server(
        &self,
        mut rec: MCPServerRecord,
    ) -> Result<MCPServerRecord, ExtensionsError> {
        rec.name = validate_mcp_server_name(&rec.name)?;
        let (pid, ws) = normalize_scope(rec.scope, &rec.project_id, &rec.workspace_path)?;
        rec.command = rec.command.trim().to_string();
        rec.url = rec.url.trim().to_string();
        match rec.transport {
            MCPTransport::Stdio => {
                if rec.command.is_empty() {
                    return Err(ExtensionsError::InvalidInput(
                        "stdio MCP server requires command".to_string(),
                    ));
                }
                rec.url.clear();
                rec.headers.clear();
                rec.secret_header_keys.clear();
            }
            MCPTransport::Http => {
                if rec.url.is_empty() {
                    return Err(ExtensionsError::InvalidInput(
                        "http MCP server requires url".to_string(),
                    ));
                }
                rec.command.clear();
                rec.args.clear();
                rec.env.clear();
                rec.secret_env_keys.clear();
            }
        }

        rec.id = rec.id.trim().to_string();
        rec.description = rec.description.trim().to_string();
        rec.project_id = pid;
        rec.workspace_path = ws;
        rec.secret_env_keys = normalize_unique_strings(&rec.secret_env_keys, false);
        rec.secret_header_keys = normalize_unique_strings(&rec.secret_header_keys, false);

        let snap = self.load_snapshot()?;
        let target_key = scope_conflict_key(rec.scope, &rec.project_id, &rec.workspace_path);
        for (id, existing) in &snap.mcp_servers {
            if id == &rec.id {
                continue;
            }
            if existing.scope == rec.scope
                && scope_conflict_key(
                    existing.scope,
                    &existing.project_id,
                    &existing.workspace_path,
                ) == target_key
                && existing.name == rec.name
            {
                return Err(ExtensionsError::Conflict(format!(
                    "MCP server \"{}\" already exists in this scope",
                    rec.name
                )));
            }
        }

        if rec.id.is_empty() {
            rec.id = generate_ext_id("mcp_", |id| snap.mcp_servers.contains_key(id));
        } else if let Some(existing) = snap.mcp_servers.get(&rec.id)
            && rec.created_at <= 0
        {
            rec.created_at = existing.created_at;
        }

        let now = now_epoch_ms();
        if rec.created_at <= 0 {
            rec.created_at = now;
        }
        rec.updated_at = now;

        let payload = to_json(&rec)?;
        let id = rec.id.clone();
        self.settings_store
            .with_transaction(move |tx| {
                tx.set_kv(BUCKET_EXT_MCP_SERVERS, &id, &payload)?;
                tx.delete_kv(BUCKET_DELETED_EXT_MCP_SERVERS, &id)?;
                Ok(())
            })
            .map_err(|err| ExtensionsError::StoreUnavailable(err.to_string()))?;
        Ok(rec)
    }

    pub fn delete_mcp_server(&self, id: &str) -> Result<(), ExtensionsError> {
        let clean = id.trim().to_string();
        if clean.is_empty() || !self.load_snapshot()?.mcp_servers.contains_key(&clean) {
            return Err(ExtensionsError::NotFound(format!(
                "MCP server \"{clean}\" not found"
            )));
        }
        let tombstone = tombstone_json();
        self.settings_store
            .with_transaction(move |tx| {
                tx.delete_kv(BUCKET_EXT_MCP_SERVERS, &clean)?;
                tx.set_kv(BUCKET_DELETED_EXT_MCP_SERVERS, &clean, &tombstone)?;
                Ok(())
            })
            .map_err(|err| ExtensionsError::StoreUnavailable(err.to_string()))
    }

    pub fn list_sync_manifests(&self) -> Result<Vec<ManagedFileManifest>, ExtensionsError> {
        let snap = self.load_snapshot()?;
        let mut out: Vec<ManagedFileManifest> = snap.sync_manifests.into_values().collect();
        out.sort_by(|a, b| a.target_path.cmp(&b.target_path));
        Ok(out)
    }

    pub fn get_sync_manifest(
        &self,
        target_path: &str,
    ) -> Result<Option<ManagedFileManifest>, ExtensionsError> {
        let clean = clean_path_lexical(target_path.trim())
            .to_string_lossy()
            .into_owned();
        if clean.is_empty() || clean == "." {
            return Ok(None);
        }
        Ok(self.load_snapshot()?.sync_manifests.remove(&clean))
    }

    pub fn upsert_sync_manifest(
        &self,
        mut manifest: ManagedFileManifest,
    ) -> Result<ManagedFileManifest, ExtensionsError> {
        let trimmed = manifest.target_path.trim();
        if trimmed.is_empty() {
            return Err(ExtensionsError::InvalidInput(
                "manifest targetPath is required".to_string(),
            ));
        }
        let clean = clean_path_lexical(trimmed).to_string_lossy().into_owned();
        manifest.target_path = clean.clone();
        manifest.managed_keys = normalize_unique_strings(&manifest.managed_keys, false);
        manifest.managed_paths = normalize_unique_strings(&manifest.managed_paths, true);
        manifest.updated_at = now_epoch_ms();

        let payload = to_json(&manifest)?;
        self.settings_store
            .with_transaction(move |tx| {
                tx.set_kv(BUCKET_EXT_SYNC_MANIFEST, &clean, &payload)?;
                tx.delete_kv(BUCKET_DELETED_EXT_SYNC_MANIFEST, &clean)?;
                Ok(())
            })
            .map_err(|err| ExtensionsError::StoreUnavailable(err.to_string()))?;
        Ok(manifest)
    }

    pub fn delete_sync_manifest(&self, target_path: &str) -> Result<(), ExtensionsError> {
        let clean = clean_path_lexical(target_path.trim())
            .to_string_lossy()
            .into_owned();
        if clean.is_empty() || clean == "." {
            return Ok(());
        }
        if !self.load_snapshot()?.sync_manifests.contains_key(&clean) {
            return Ok(());
        }
        let tombstone = tombstone_json();
        self.settings_store
            .with_transaction(move |tx| {
                tx.delete_kv(BUCKET_EXT_SYNC_MANIFEST, &clean)?;
                tx.set_kv(BUCKET_DELETED_EXT_SYNC_MANIFEST, &clean, &tombstone)?;
                Ok(())
            })
            .map_err(|err| ExtensionsError::StoreUnavailable(err.to_string()))
    }
}

fn normalize_scope(
    scope: ExtensionScope,
    project_id: &str,
    workspace_path: &str,
) -> Result<(String, String), ExtensionsError> {
    if scope == ExtensionScope::Global {
        return Ok((String::new(), String::new()));
    }
    let pid = project_id.trim().to_string();
    let ws = if workspace_path.trim().is_empty() {
        String::new()
    } else {
        clean_path_lexical(workspace_path.trim())
            .to_string_lossy()
            .into_owned()
    };
    if pid.is_empty() && ws.is_empty() {
        return Err(ExtensionsError::InvalidInput(
            "project scope requires projectId or workspacePath".to_string(),
        ));
    }
    Ok((pid, ws))
}

fn scope_conflict_key(scope: ExtensionScope, project_id: &str, workspace_path: &str) -> String {
    if scope != ExtensionScope::Project {
        return String::new();
    }
    if !project_id.is_empty() {
        project_id.to_string()
    } else {
        workspace_path.to_string()
    }
}

fn normalize_unique_strings(items: &[String], clean_path: bool) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in items {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let val = if clean_path {
            clean_path_lexical(trimmed).to_string_lossy().into_owned()
        } else {
            trimmed.to_string()
        };
        if seen.insert(val.clone()) {
            out.push(val);
        }
    }
    out
}

fn generate_ext_id(prefix: &str, exists: impl Fn(&str) -> bool) -> String {
    let mut buf = [0u8; 6];
    for _ in 0..16 {
        rand::thread_rng().fill_bytes(&mut buf);
        let hex: String = buf.iter().map(|b| format!("{b:02x}")).collect();
        let candidate = format!("{prefix}{hex}");
        if !exists(&candidate) {
            return candidate;
        }
    }
    format!("{prefix}{}", now_epoch_ms())
}

fn to_json<T: Serialize>(value: &T) -> Result<String, ExtensionsError> {
    serde_json::to_string(value).map_err(|err| ExtensionsError::StoreUnavailable(err.to_string()))
}

fn tombstone_json() -> String {
    serde_json::json!({ "deletedAt": now_epoch_ms() }).to_string()
}

fn read_hub_ext_buckets(hub_db_path: &Path) -> RawExtBuckets {
    let mut out = RawExtBuckets::default();
    if !hub_db_path.is_file() {
        return out;
    }
    let Ok(conn) = open_sqlite_readonly(hub_db_path) else {
        return out;
    };
    let Ok(mut stmt) = conn.prepare(HUB_EXTENSIONS_BUCKETS_SQL) else {
        return out;
    };
    let Ok(rows) = stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    }) else {
        return out;
    };
    for row in rows.flatten() {
        insert_raw_bucket(&mut out, &row.0, row.1, &row.2);
    }
    out
}

fn read_state_ext_buckets_tx(tx: &SettingsTx<'_>) -> Result<RawExtBuckets, CoreError> {
    let mut out = RawExtBuckets::default();
    for bucket in [
        BUCKET_EXT_SUBAGENTS,
        BUCKET_EXT_SKILL_OVERLAYS,
        BUCKET_EXT_MCP_SERVERS,
        BUCKET_EXT_SYNC_MANIFEST,
        BUCKET_DELETED_EXT_SUBAGENTS,
        BUCKET_DELETED_EXT_SKILL_OVERLAYS,
        BUCKET_DELETED_EXT_MCP_SERVERS,
        BUCKET_DELETED_EXT_SYNC_MANIFEST,
    ] {
        for (id, payload) in tx.list_bucket(bucket)? {
            insert_raw_bucket(&mut out, bucket, id, &payload);
        }
    }
    Ok(out)
}

fn insert_raw_bucket(out: &mut RawExtBuckets, bucket: &str, id: String, payload: &str) {
    match bucket {
        BUCKET_EXT_SUBAGENTS => {
            if let Ok(mut rec) = serde_json::from_str::<CustomSubagent>(payload) {
                if rec.id.is_empty() {
                    rec.id = id.clone();
                }
                out.subagents.insert(id, rec);
            }
        }
        BUCKET_EXT_SKILL_OVERLAYS => {
            if let Ok(mut rec) = serde_json::from_str::<ManagedSkillOverlay>(payload) {
                if rec.overlay_key.is_empty() {
                    rec.overlay_key = id.clone();
                }
                out.skill_overlays.insert(id, rec);
            }
        }
        BUCKET_EXT_MCP_SERVERS => {
            if let Ok(mut rec) = serde_json::from_str::<MCPServerRecord>(payload) {
                if rec.id.is_empty() {
                    rec.id = id.clone();
                }
                out.mcp_servers.insert(id, rec);
            }
        }
        BUCKET_EXT_SYNC_MANIFEST => {
            if let Ok(mut rec) = serde_json::from_str::<ManagedFileManifest>(payload) {
                if rec.target_path.is_empty() {
                    rec.target_path = id.clone();
                }
                out.sync_manifests.insert(id, rec);
            }
        }
        BUCKET_DELETED_EXT_SUBAGENTS => {
            out.deleted_subagents.insert(id);
        }
        BUCKET_DELETED_EXT_SKILL_OVERLAYS => {
            out.deleted_skill_overlays.insert(id);
        }
        BUCKET_DELETED_EXT_MCP_SERVERS => {
            out.deleted_mcp_servers.insert(id);
        }
        BUCKET_DELETED_EXT_SYNC_MANIFEST => {
            out.deleted_sync_manifests.insert(id);
        }
        _ => {}
    }
}

fn merge_ext_buckets(hub: RawExtBuckets, state: RawExtBuckets) -> ExtensionsPersistedSnapshot {
    let mut subagents = hub.subagents;
    for (k, v) in state.subagents {
        subagents.insert(k, v);
    }
    for k in &state.deleted_subagents {
        subagents.remove(k);
    }

    let mut skill_overlays = hub.skill_overlays;
    for (k, v) in state.skill_overlays {
        skill_overlays.insert(k, v);
    }
    for k in &state.deleted_skill_overlays {
        skill_overlays.remove(k);
    }

    let mut mcp_servers = hub.mcp_servers;
    for (k, v) in state.mcp_servers {
        mcp_servers.insert(k, v);
    }
    for k in &state.deleted_mcp_servers {
        mcp_servers.remove(k);
    }

    let mut sync_manifests = hub.sync_manifests;
    for (k, v) in state.sync_manifests {
        sync_manifests.insert(k, v);
    }
    for k in &state.deleted_sync_manifests {
        sync_manifests.remove(k);
    }

    ExtensionsPersistedSnapshot {
        subagents,
        skill_overlays,
        mcp_servers,
        sync_manifests,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extensions::models::ExtensionSyncTargets;
    use rusqlite::Connection;
    use std::fs;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agent-desk-ext-store-{tag}-{}-{}",
            std::process::id(),
            now_epoch_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn seed_hub_db(path: &Path) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE kv_records (bucket TEXT NOT NULL, id TEXT NOT NULL, payload TEXT NOT NULL, PRIMARY KEY (bucket, id));",
        )
        .unwrap();
        let sub = serde_json::json!({
            "id": "sub_legacy",
            "handle": "legacy",
            "name": "Legacy Subagent",
            "instructions": "Be helpful",
            "scope": "global",
            "syncTargets": {"antigravity": true, "opencode": true, "codex": true},
            "createdAt": "2026-12-01T00:00:00Z",
            "updatedAt": "2026-12-01T00:00:00Z"
        })
        .to_string();
        conn.execute(
            "INSERT INTO kv_records (bucket, id, payload) VALUES (?1, ?2, ?3)",
            [BUCKET_EXT_SUBAGENTS, "sub_legacy", &sub],
        )
        .unwrap();
    }

    #[test]
    fn overlay_reads_hub_readonly_and_tombstones_deletes_in_state_db() {
        let dir = temp_dir("overlay");
        let hub_path = dir.join("hub.db");
        let state_path = dir.join("state.db");
        seed_hub_db(&hub_path);
        let settings = Arc::new(SettingsStore::open(state_path).unwrap());
        let store = ExtensionsStore::new(hub_path.clone(), settings);

        let subs = store.list_subagents().unwrap();
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0].id, "sub_legacy");

        // Conflict check on duplicate handle in global scope
        let dup = CustomSubagent {
            handle: "legacy".to_string(),
            name: "Dup".to_string(),
            scope: ExtensionScope::Global,
            ..Default::default()
        };
        assert!(matches!(
            store.upsert_subagent(dup),
            Err(ExtensionsError::Conflict(_))
        ));

        // Delete creates tombstone in state.db without touching hub.db
        store.delete_subagent("sub_legacy").unwrap();
        assert!(store.list_subagents().unwrap().is_empty());

        let hub_conn = open_sqlite_readonly(&hub_path).unwrap();
        let count: i64 = hub_conn
            .query_row(
                "SELECT COUNT(*) FROM kv_records WHERE bucket = 'ext_subagents' AND id = 'sub_legacy'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 1);

        // Create MCP server with conflict protection
        let created = store
            .upsert_mcp_server(MCPServerRecord {
                name: "docs".to_string(),
                transport: MCPTransport::Stdio,
                command: "npx".to_string(),
                args: vec!["-y".to_string(), "docs-mcp".to_string()],
                scope: ExtensionScope::Global,
                sync_targets: ExtensionSyncTargets::all_enabled(),
                ..Default::default()
            })
            .unwrap();
        assert!(created.id.starts_with("mcp_"));
        assert!(matches!(
            store.upsert_mcp_server(MCPServerRecord {
                name: "docs".to_string(),
                transport: MCPTransport::Http,
                url: "https://example.com".to_string(),
                scope: ExtensionScope::Global,
                ..Default::default()
            }),
            Err(ExtensionsError::Conflict(_))
        ));

        let _ = fs::remove_dir_all(&dir);
    }
}
