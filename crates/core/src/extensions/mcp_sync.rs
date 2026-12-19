use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::extensions::jsonc_patch::{
    parse_jsonc_mcp_map, patch_opencode_jsonc_mcp, strip_jsonc_best_effort, strip_jsonc_strict,
};
use crate::extensions::models::{
    ExtensionCLISyncEntry, ExtensionScope, ExtensionSyncState, ExtensionSyncStatus,
    ExtensionSyncTargets, ExtensionsError, ExternalMCPItem, MCPServerRecord, MCPTransport,
    ManagedFileManifest, build_redacted_secret_kv_entries, clean_path_lexical,
    is_likely_secret_key, now_epoch_ms, validate_mcp_server_name,
};
use crate::extensions::skills::{atomic_write_file, has_traversal_segment, resolve_path_secure};
use crate::extensions::store::ExtensionsStore;
use crate::extensions::toml_patch::{
    parse_codex_toml_doc, parse_codex_unmanaged_mcp_servers, partition_env, partition_headers,
    patch_codex_toml_mcp,
};
use crate::models::{AgentType, Project};

const ANTIGRAVITY_PROJECT_UNSUPPORTED_MSG: &str = "Antigravity supports Global MCP only";

fn antigravity_mcp_path(home: &Path) -> PathBuf {
    home.join(".gemini").join("config").join("mcp_config.json")
}

fn opencode_mcp_path(home: &Path, scope: ExtensionScope, ws: &str) -> PathBuf {
    if scope == ExtensionScope::Project {
        let json_p = Path::new(ws).join("opencode.json");
        if json_p.exists() {
            return json_p;
        }
        let jsonc_p = Path::new(ws).join("opencode.jsonc");
        if jsonc_p.exists() {
            return jsonc_p;
        }
        json_p
    } else {
        let jsonc_p = home.join(".config").join("opencode").join("opencode.jsonc");
        if jsonc_p.exists() {
            return jsonc_p;
        }
        let json_p = home.join(".config").join("opencode").join("opencode.json");
        if json_p.exists() {
            return json_p;
        }
        jsonc_p
    }
}

fn codex_mcp_path(home: &Path, scope: ExtensionScope, ws: &str) -> PathBuf {
    if scope == ExtensionScope::Project {
        Path::new(ws).join(".codex").join("config.toml")
    } else {
        home.join(".codex").join("config.toml")
    }
}

fn ensure_mcp_backup(
    target_path: &Path,
    orig_bytes: &[u8],
    manifest: &mut ManagedFileManifest,
) -> Result<(), ExtensionsError> {
    if manifest.backed_up_at.is_some() {
        return Ok(());
    }
    let bak_path = PathBuf::from(format!("{}.bak", target_path.display()));
    let _ = resolve_path_secure(&bak_path.to_string_lossy(), false)?;
    if fs::symlink_metadata(&bak_path).is_err() {
        atomic_write_file(&bak_path, orig_bytes, 0o644)?;
    }
    manifest.backed_up_at = Some(now_epoch_ms());
    Ok(())
}

fn get_manifest(store: &ExtensionsStore, path: &Path) -> ManagedFileManifest {
    let key = clean_path_lexical(&path.to_string_lossy())
        .to_string_lossy()
        .into_owned();
    store
        .get_sync_manifest(&key)
        .ok()
        .flatten()
        .unwrap_or_else(|| ManagedFileManifest {
            target_path: key,
            ..Default::default()
        })
}

fn save_manifest(store: &ExtensionsStore, manifest: ManagedFileManifest) {
    if manifest.managed_keys.is_empty() && manifest.backed_up_at.is_none() {
        let _ = store.delete_sync_manifest(&manifest.target_path);
    } else {
        let _ = store.upsert_sync_manifest(manifest);
    }
}

fn build_antigravity_entry(srv: &MCPServerRecord) -> Value {
    let mut map = Map::new();
    match srv.transport {
        MCPTransport::Stdio => {
            map.insert("command".to_string(), Value::String(srv.command.clone()));
            if !srv.args.is_empty() {
                map.insert(
                    "args".to_string(),
                    Value::Array(srv.args.iter().cloned().map(Value::String).collect()),
                );
            }
            if !srv.env.is_empty() {
                let env_obj: Map<String, Value> = srv
                    .env
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                    .collect();
                map.insert("env".to_string(), Value::Object(env_obj));
            }
        }
        MCPTransport::Http => {
            map.insert("url".to_string(), Value::String(srv.url.clone()));
            if !srv.headers.is_empty() {
                let h_obj: Map<String, Value> = srv
                    .headers
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                    .collect();
                map.insert("headers".to_string(), Value::Object(h_obj));
            }
        }
    }
    Value::Object(map)
}

fn build_opencode_entry(srv: &MCPServerRecord, scope: ExtensionScope) -> Value {
    let mut map = Map::new();
    map.insert("enabled".to_string(), Value::Bool(true));
    match srv.transport {
        MCPTransport::Stdio => {
            map.insert("type".to_string(), Value::String("local".to_string()));
            let mut cmd = Vec::with_capacity(1 + srv.args.len());
            cmd.push(Value::String(srv.command.clone()));
            cmd.extend(srv.args.iter().cloned().map(Value::String));
            map.insert("command".to_string(), Value::Array(cmd));

            let mut env_obj = Map::new();
            if scope == ExtensionScope::Project {
                let (secret_vars, plain_env) = partition_env(srv);
                for (k, v) in plain_env {
                    env_obj.insert(k, Value::String(v));
                }
                for k in secret_vars {
                    env_obj.insert(k.clone(), Value::String(format!("{{env:{k}}}")));
                }
            } else {
                for (k, v) in &srv.env {
                    env_obj.insert(k.clone(), Value::String(v.clone()));
                }
            }
            if !env_obj.is_empty() {
                map.insert("environment".to_string(), Value::Object(env_obj));
            }
        }
        MCPTransport::Http => {
            map.insert("type".to_string(), Value::String("remote".to_string()));
            map.insert("url".to_string(), Value::String(srv.url.clone()));

            let mut h_obj = Map::new();
            if scope == ExtensionScope::Project {
                let (bearer_var, env_headers, plain_headers) = partition_headers(srv);
                for (k, v) in plain_headers {
                    h_obj.insert(k, Value::String(v));
                }
                if let Some(bv) = bearer_var {
                    h_obj.insert(
                        "Authorization".to_string(),
                        Value::String(format!("Bearer {{env:{bv}}}")),
                    );
                }
                for (k, ev) in env_headers {
                    h_obj.insert(k, Value::String(format!("{{env:{ev}}}")));
                }
            } else {
                for (k, v) in &srv.headers {
                    h_obj.insert(k.clone(), Value::String(v.clone()));
                }
            }
            if !h_obj.is_empty() {
                map.insert("headers".to_string(), Value::Object(h_obj));
            }
        }
    }
    Value::Object(map)
}

fn is_force_adopt(
    srv: &MCPServerRecord,
    cli: &AgentType,
    force_id: &str,
    force_cli: Option<&AgentType>,
) -> bool {
    !force_id.trim().is_empty() && srv.id == force_id && force_cli.map(|c| c == cli).unwrap_or(true)
}

/// Reconciles all MCP servers belonging to `(scope, workspace_path)` onto Antigravity,
/// OpenCode, and Codex config files with one-time `.bak` backups and conflict detection.
pub fn sync_mcp_servers_for_scope(
    store: &ExtensionsStore,
    home_dir: &Path,
    scope: ExtensionScope,
    workspace_path: &str,
    force_adopt_id: &str,
    force_adopt_cli: Option<&AgentType>,
) -> HashMap<String, ExtensionSyncStatus> {
    let all_servers: Vec<MCPServerRecord> = store
        .list_mcp_servers()
        .unwrap_or_default()
        .into_iter()
        .filter(|s| {
            s.scope == scope
                && (scope == ExtensionScope::Global
                    || clean_path_lexical(&s.workspace_path) == clean_path_lexical(workspace_path))
        })
        .collect();

    let now = now_epoch_ms();
    let mut statuses: HashMap<String, ExtensionSyncStatus> = all_servers
        .iter()
        .map(|s| {
            (
                s.id.clone(),
                ExtensionSyncStatus {
                    updated_at: Some(now),
                    ..Default::default()
                },
            )
        })
        .collect();

    // 1. Antigravity (Global only)
    if scope == ExtensionScope::Project {
        for s in &all_servers {
            if let Some(st) = statuses.get_mut(&s.id) {
                st.antigravity = ExtensionCLISyncEntry {
                    state: ExtensionSyncState::Unsupported,
                    path: String::new(),
                    message: ANTIGRAVITY_PROJECT_UNSUPPORTED_MSG.to_string(),
                };
            }
        }
    } else {
        let ag_path = antigravity_mcp_path(home_dir);
        sync_antigravity_file(
            store,
            &ag_path,
            &all_servers,
            force_adopt_id,
            force_adopt_cli,
            &mut statuses,
        );
    }

    // 2. OpenCode (JSONC preserving comments)
    let oc_path = opencode_mcp_path(home_dir, scope, workspace_path);
    sync_opencode_file(
        store,
        &oc_path,
        scope,
        &all_servers,
        force_adopt_id,
        force_adopt_cli,
        &mut statuses,
    );

    // 3. Codex (TOML managed block)
    let codex_path = codex_mcp_path(home_dir, scope, workspace_path);
    sync_codex_file(
        store,
        &codex_path,
        scope,
        &all_servers,
        force_adopt_id,
        force_adopt_cli,
        &mut statuses,
    );

    statuses
}

fn sync_antigravity_file(
    store: &ExtensionsStore,
    target_path: &Path,
    servers: &[MCPServerRecord],
    force_id: &str,
    force_cli: Option<&AgentType>,
    statuses: &mut HashMap<String, ExtensionSyncStatus>,
) {
    let path_str = target_path.to_string_lossy().into_owned();
    let orig_bytes = fs::read(target_path).ok();
    let existed = orig_bytes.is_some();
    let mut manifest = get_manifest(store, target_path);
    let prev_managed: HashSet<String> = manifest.managed_keys.iter().cloned().collect();

    let mut root: Map<String, Value> = match &orig_bytes {
        Some(bytes) if !bytes.iter().all(|b| b.is_ascii_whitespace()) => {
            match serde_json::from_slice::<Value>(bytes) {
                Ok(Value::Object(m)) => m,
                _ => {
                    for s in servers {
                        if let Some(st) = statuses.get_mut(&s.id) {
                            st.antigravity = ExtensionCLISyncEntry {
                                state: ExtensionSyncState::Error,
                                path: path_str.clone(),
                                message: "failed to parse existing mcp_config.json".to_string(),
                            };
                        }
                    }
                    return;
                }
            }
        }
        _ => Map::new(),
    };

    let mut mcp_map: Map<String, Value> = match root.get("mcpServers") {
        Some(Value::Object(m)) => m.clone(),
        _ => Map::new(),
    };

    let desired_names: HashSet<String> = servers
        .iter()
        .filter(|s| s.sync_targets.antigravity)
        .map(|s| s.name.clone())
        .collect();
    let mut next_managed: HashSet<String> = HashSet::new();
    let mut dirty = false;

    for prev in &prev_managed {
        if !desired_names.contains(prev) && mcp_map.remove(prev).is_some() {
            dirty = true;
        }
    }

    for srv in servers {
        let Some(st) = statuses.get_mut(&srv.id) else {
            continue;
        };
        if !srv.sync_targets.antigravity {
            st.antigravity = ExtensionCLISyncEntry {
                state: ExtensionSyncState::Disabled,
                path: path_str.clone(),
                message: String::new(),
            };
            continue;
        }
        let exists_unmanaged = mcp_map.contains_key(&srv.name) && !prev_managed.contains(&srv.name);
        if exists_unmanaged && !is_force_adopt(srv, &AgentType::Antigravity, force_id, force_cli) {
            st.antigravity = ExtensionCLISyncEntry {
                state: ExtensionSyncState::Conflict,
                path: path_str.clone(),
                message: format!(
                    "an unmanaged MCP server \"{}\" already exists in mcp_config.json",
                    srv.name
                ),
            };
            continue;
        }
        let entry = build_antigravity_entry(srv);
        if mcp_map.get(&srv.name) != Some(&entry) {
            mcp_map.insert(srv.name.clone(), entry);
            dirty = true;
        }
        next_managed.insert(srv.name.clone());
        st.antigravity = ExtensionCLISyncEntry {
            state: ExtensionSyncState::Synced,
            path: path_str.clone(),
            message: String::new(),
        };
    }

    if dirty || (!existed && !next_managed.is_empty()) {
        if let Some(bytes) = &orig_bytes
            && let Err(err) = ensure_mcp_backup(target_path, bytes, &mut manifest)
        {
            for s in servers {
                if let Some(st) = statuses.get_mut(&s.id)
                    && st.antigravity.state == ExtensionSyncState::Synced
                {
                    st.antigravity.state = ExtensionSyncState::Error;
                    st.antigravity.message = err.to_string();
                }
            }
            return;
        }
        root.insert("mcpServers".to_string(), Value::Object(mcp_map));
        let mut bytes = serde_json::to_vec_pretty(&Value::Object(root)).unwrap_or_default();
        bytes.push(b'\n');
        if let Err(err) = atomic_write_file(target_path, &bytes, 0o644) {
            for s in servers {
                if let Some(st) = statuses.get_mut(&s.id)
                    && st.antigravity.state == ExtensionSyncState::Synced
                {
                    st.antigravity.state = ExtensionSyncState::Error;
                    st.antigravity.message = err.to_string();
                }
            }
            return;
        }
    }

    let mut keys: Vec<String> = next_managed.into_iter().collect();
    keys.sort();
    manifest.managed_keys = keys;
    save_manifest(store, manifest);
}

fn sync_opencode_file(
    store: &ExtensionsStore,
    target_path: &Path,
    scope: ExtensionScope,
    servers: &[MCPServerRecord],
    force_id: &str,
    force_cli: Option<&AgentType>,
    statuses: &mut HashMap<String, ExtensionSyncStatus>,
) {
    let path_str = target_path.to_string_lossy().into_owned();
    let orig_bytes = fs::read(target_path).ok();
    let existed = orig_bytes.is_some();
    let mut manifest = get_manifest(store, target_path);
    let prev_managed: HashSet<String> = manifest.managed_keys.iter().cloned().collect();

    let orig_slice = orig_bytes.as_deref().unwrap_or(b"");
    let mut mcp_map = match parse_jsonc_mcp_map(orig_slice) {
        Ok(m) => m,
        Err(err) => {
            for s in servers {
                if let Some(st) = statuses.get_mut(&s.id) {
                    st.opencode = ExtensionCLISyncEntry {
                        state: ExtensionSyncState::Error,
                        path: path_str.clone(),
                        message: format!("failed to parse OpenCode config: {err}"),
                    };
                }
            }
            return;
        }
    };

    let desired_names: HashSet<String> = servers
        .iter()
        .filter(|s| s.sync_targets.opencode)
        .map(|s| s.name.clone())
        .collect();
    let mut next_managed: HashSet<String> = HashSet::new();
    let mut dirty = false;

    for prev in &prev_managed {
        if !desired_names.contains(prev) && mcp_map.remove(prev).is_some() {
            dirty = true;
        }
    }

    for srv in servers {
        let Some(st) = statuses.get_mut(&srv.id) else {
            continue;
        };
        if !srv.sync_targets.opencode {
            st.opencode = ExtensionCLISyncEntry {
                state: ExtensionSyncState::Disabled,
                path: path_str.clone(),
                message: String::new(),
            };
            continue;
        }
        let exists_unmanaged = mcp_map.contains_key(&srv.name) && !prev_managed.contains(&srv.name);
        if exists_unmanaged && !is_force_adopt(srv, &AgentType::OpenCode, force_id, force_cli) {
            st.opencode = ExtensionCLISyncEntry {
                state: ExtensionSyncState::Conflict,
                path: path_str.clone(),
                message: format!(
                    "an unmanaged MCP server \"{}\" already exists in OpenCode config",
                    srv.name
                ),
            };
            continue;
        }
        let entry = build_opencode_entry(srv, scope);
        if mcp_map.get(&srv.name) != Some(&entry) {
            mcp_map.insert(srv.name.clone(), entry);
            dirty = true;
        }
        next_managed.insert(srv.name.clone());
        st.opencode = ExtensionCLISyncEntry {
            state: ExtensionSyncState::Synced,
            path: path_str.clone(),
            message: String::new(),
        };
    }

    if dirty || (!existed && !next_managed.is_empty()) {
        if let Some(bytes) = &orig_bytes
            && let Err(err) = ensure_mcp_backup(target_path, bytes, &mut manifest)
        {
            for s in servers {
                if let Some(st) = statuses.get_mut(&s.id)
                    && st.opencode.state == ExtensionSyncState::Synced
                {
                    st.opencode.state = ExtensionSyncState::Error;
                    st.opencode.message = err.to_string();
                }
            }
            return;
        }
        match patch_opencode_jsonc_mcp(orig_slice, &mcp_map) {
            Ok(bytes) => {
                if let Err(err) = atomic_write_file(target_path, &bytes, 0o644) {
                    for s in servers {
                        if let Some(st) = statuses.get_mut(&s.id)
                            && st.opencode.state == ExtensionSyncState::Synced
                        {
                            st.opencode.state = ExtensionSyncState::Error;
                            st.opencode.message = err.to_string();
                        }
                    }
                    return;
                }
            }
            Err(err) => {
                for s in servers {
                    if let Some(st) = statuses.get_mut(&s.id)
                        && st.opencode.state == ExtensionSyncState::Synced
                    {
                        st.opencode.state = ExtensionSyncState::Error;
                        st.opencode.message = err.clone();
                    }
                }
                return;
            }
        }
    }

    let mut keys: Vec<String> = next_managed.into_iter().collect();
    keys.sort();
    manifest.managed_keys = keys;
    save_manifest(store, manifest);
}

fn sync_codex_file(
    store: &ExtensionsStore,
    target_path: &Path,
    scope: ExtensionScope,
    servers: &[MCPServerRecord],
    force_id: &str,
    force_cli: Option<&AgentType>,
    statuses: &mut HashMap<String, ExtensionSyncStatus>,
) {
    let path_str = target_path.to_string_lossy().into_owned();
    let orig_bytes = fs::read(target_path).ok();
    let existed = orig_bytes.is_some();
    let orig_str = orig_bytes
        .as_deref()
        .and_then(|b| std::str::from_utf8(b).ok())
        .unwrap_or("");
    let mut manifest = get_manifest(store, target_path);
    let doc = parse_codex_toml_doc(orig_str);

    let mut force_adopt_names = HashSet::new();
    let mut managed_to_write: Vec<MCPServerRecord> = Vec::new();
    let mut next_managed: Vec<String> = Vec::new();

    for srv in servers {
        let Some(st) = statuses.get_mut(&srv.id) else {
            continue;
        };
        if !srv.sync_targets.codex {
            st.codex = ExtensionCLISyncEntry {
                state: ExtensionSyncState::Disabled,
                path: path_str.clone(),
                message: String::new(),
            };
            continue;
        }
        let has_unmanaged = doc.unmanaged_servers.contains_key(&srv.name);
        if has_unmanaged && !is_force_adopt(srv, &AgentType::Codex, force_id, force_cli) {
            st.codex = ExtensionCLISyncEntry {
                state: ExtensionSyncState::Conflict,
                path: path_str.clone(),
                message: format!(
                    "an unmanaged MCP server \"{}\" already exists in Codex config.toml",
                    srv.name
                ),
            };
            continue;
        }
        if has_unmanaged {
            force_adopt_names.insert(srv.name.clone());
        }
        managed_to_write.push(srv.clone());
        next_managed.push(srv.name.clone());
        st.codex = ExtensionCLISyncEntry {
            state: ExtensionSyncState::Synced,
            path: path_str.clone(),
            message: String::new(),
        };
    }

    let should_write = existed || !managed_to_write.is_empty();
    if should_write {
        match patch_codex_toml_mcp(orig_str, &managed_to_write, scope, &force_adopt_names) {
            Ok(patched) if patched != orig_str => {
                if let Some(bytes) = &orig_bytes
                    && let Err(err) = ensure_mcp_backup(target_path, bytes, &mut manifest)
                {
                    for s in servers {
                        if let Some(st) = statuses.get_mut(&s.id)
                            && st.codex.state == ExtensionSyncState::Synced
                        {
                            st.codex.state = ExtensionSyncState::Error;
                            st.codex.message = err.to_string();
                        }
                    }
                    return;
                }
                if let Err(err) = atomic_write_file(target_path, patched.as_bytes(), 0o644) {
                    for s in servers {
                        if let Some(st) = statuses.get_mut(&s.id)
                            && st.codex.state == ExtensionSyncState::Synced
                        {
                            st.codex.state = ExtensionSyncState::Error;
                            st.codex.message = err.to_string();
                        }
                    }
                    return;
                }
            }
            Ok(_) => {}
            Err(err) => {
                for s in servers {
                    if let Some(st) = statuses.get_mut(&s.id)
                        && st.codex.state == ExtensionSyncState::Synced
                    {
                        st.codex.state = ExtensionSyncState::Error;
                        st.codex.message = err.clone();
                    }
                }
                return;
            }
        }
    }

    next_managed.sort();
    manifest.managed_keys = next_managed;
    save_manifest(store, manifest);
}

#[derive(Debug, Deserialize)]
struct RawImportServer {
    #[serde(default, rename = "type")]
    server_type: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    command: Value,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    url: String,
    #[serde(default, rename = "serverUrl")]
    server_url: String,
    #[serde(default)]
    env: HashMap<String, String>,
    #[serde(default)]
    environment: HashMap<String, String>,
    #[serde(default)]
    headers: HashMap<String, String>,
}

fn collect_likely_secrets(kv: &HashMap<String, String>) -> Vec<String> {
    let mut out: Vec<String> = kv
        .keys()
        .filter(|k| is_likely_secret_key(k))
        .cloned()
        .collect();
    out.sort();
    out
}

/// Parses `{"mcpServers": {...}}`, `{"mcp": {...}}`, or direct `{ "name": { ... } }` JSON/JSONC snippets.
pub fn parse_mcp_import_json(raw: &str) -> Result<Vec<MCPServerRecord>, ExtensionsError> {
    let cleaned = strip_jsonc_strict(raw.as_bytes())
        .map_err(|err| ExtensionsError::InvalidInput(format!("invalid JSON syntax: {err}")))?;
    let trimmed = std::str::from_utf8(&cleaned)
        .map_err(|_| ExtensionsError::InvalidInput("invalid UTF-8 in JSON".to_string()))?
        .trim();
    if trimmed.is_empty() {
        return Err(ExtensionsError::InvalidInput(
            "MCP JSON input is empty".to_string(),
        ));
    }
    let root: Value = serde_json::from_str(trimmed)
        .map_err(|err| ExtensionsError::InvalidInput(format!("invalid MCP JSON: {err}")))?;
    let top = root.as_object().ok_or_else(|| {
        ExtensionsError::InvalidInput("MCP JSON input must be an object".to_string())
    })?;

    let server_map = if let Some(Value::Object(m)) = top.get("mcpServers") {
        m
    } else if let Some(Value::Object(m)) = top.get("mcp") {
        m
    } else {
        top
    };
    if server_map.is_empty() {
        return Err(ExtensionsError::InvalidInput(
            "no MCP servers found in JSON".to_string(),
        ));
    }

    let mut names: Vec<&String> = server_map.keys().collect();
    names.sort();
    let mut out = Vec::with_capacity(names.len());
    for raw_name in names {
        let name = validate_mcp_server_name(raw_name)?;
        let spec: RawImportServer =
            serde_json::from_value(server_map[raw_name].clone()).map_err(|err| {
                ExtensionsError::InvalidInput(format!(
                    "invalid definition for MCP server \"{name}\": {err}"
                ))
            })?;

        let (mut cmd, mut args) = match &spec.command {
            Value::Null => (String::new(), spec.args.clone()),
            Value::String(s) => (s.trim().to_string(), spec.args.clone()),
            Value::Array(arr) if !arr.is_empty() => {
                let mut strings = Vec::with_capacity(arr.len());
                for item in arr {
                    let s = item.as_str().ok_or_else(|| {
                        ExtensionsError::InvalidInput(format!(
                            "MCP server \"{name}\": command array must contain strings"
                        ))
                    })?;
                    strings.push(s.to_string());
                }
                let first = strings.remove(0).trim().to_string();
                strings.extend(spec.args.clone());
                (first, strings)
            }
            _ => {
                return Err(ExtensionsError::InvalidInput(format!(
                    "MCP server \"{name}\": command must be a string or non-empty string array"
                )));
            }
        };

        let mut url = if !spec.url.trim().is_empty() {
            spec.url.trim().to_string()
        } else {
            spec.server_url.trim().to_string()
        };

        let mut env = spec.environment;
        for (k, v) in spec.env {
            env.insert(k, v);
        }
        let headers = spec.headers;

        let transport = if !spec.server_type.trim().is_empty() {
            MCPTransport::parse(&spec.server_type).ok_or_else(|| {
                ExtensionsError::InvalidInput(format!(
                    "MCP server \"{name}\" has unsupported transport type \"{}\"",
                    spec.server_type
                ))
            })?
        } else if !cmd.is_empty() {
            MCPTransport::Stdio
        } else if !url.is_empty() {
            MCPTransport::Http
        } else {
            return Err(ExtensionsError::InvalidInput(format!(
                "MCP server \"{name}\" requires command or url"
            )));
        };

        match transport {
            MCPTransport::Stdio => {
                if cmd.is_empty() {
                    return Err(ExtensionsError::InvalidInput(format!(
                        "MCP server \"{name}\" requires command for stdio transport"
                    )));
                }
                url.clear();
            }
            MCPTransport::Http => {
                if url.is_empty() {
                    return Err(ExtensionsError::InvalidInput(format!(
                        "MCP server \"{name}\" requires url for http transport"
                    )));
                }
                cmd.clear();
                args.clear();
            }
        }

        let secret_env_keys = collect_likely_secrets(&env);
        let secret_header_keys = collect_likely_secrets(&headers);
        out.push(MCPServerRecord {
            name,
            description: spec.description.trim().to_string(),
            transport,
            command: cmd,
            args,
            env,
            secret_env_keys,
            url,
            headers,
            secret_header_keys,
            scope: ExtensionScope::Global,
            sync_targets: ExtensionSyncTargets::all_enabled(),
            ..Default::default()
        });
    }
    Ok(out)
}

/// Internal discovered MCP server record including raw secrets for import only.
#[derive(Debug, Clone)]
pub struct RawExternalMCPItem {
    pub public: ExternalMCPItem,
    pub env: HashMap<String, String>,
    pub secret_env_keys: Vec<String>,
    pub headers: HashMap<String, String>,
    pub secret_header_keys: Vec<String>,
}

fn external_mcp_id(cli: &AgentType, path: &Path, name: &str) -> String {
    let hex = crate::extensions::models::stable_short_hex_id(&format!(
        "{}:{}:{}",
        cli.as_str(),
        path.display(),
        name
    ));
    format!("extmcp_{hex}")
}

/// Discovers unmanaged MCP server definitions across Antigravity, OpenCode, and Codex configs.
pub fn discover_external_mcp_raw(
    store: &ExtensionsStore,
    home_dir: &Path,
    projects: &[Project],
) -> Vec<RawExternalMCPItem> {
    let managed_names: HashSet<(String, String)> = store
        .list_mcp_servers()
        .unwrap_or_default()
        .into_iter()
        .map(|s| {
            let ws = if s.scope == ExtensionScope::Project {
                clean_path_lexical(&s.workspace_path)
                    .to_string_lossy()
                    .into_owned()
            } else {
                String::new()
            };
            (ws, s.name)
        })
        .collect();

    let mut out = Vec::new();

    // Global Antigravity
    let ag_path = antigravity_mcp_path(home_dir);
    if let Ok(bytes) = fs::read(&ag_path)
        && let Ok(Value::Object(root)) = serde_json::from_slice::<Value>(&bytes)
        && let Some(Value::Object(srvs)) = root.get("mcpServers")
    {
        let manifest_keys: HashSet<String> = get_manifest(store, &ag_path)
            .managed_keys
            .into_iter()
            .collect();
        for (name, val) in srvs {
            if manifest_keys.contains(name)
                || managed_names.contains(&(String::new(), name.clone()))
            {
                continue;
            }
            if let Ok(mut parsed) =
                parse_mcp_import_json(&serde_json::json!({ name: val }).to_string())
                && let Some(rec) = parsed.pop()
            {
                out.push(raw_from_record(
                    AgentType::Antigravity,
                    &ag_path,
                    ExtensionScope::Global,
                    "",
                    "",
                    rec,
                    Vec::new(),
                    Vec::new(),
                ));
            }
        }
    }

    let mut targets: Vec<(ExtensionScope, String, String)> =
        vec![(ExtensionScope::Global, String::new(), String::new())];
    for p in projects {
        let raw = p.path.trim();
        if raw.is_empty() || !Path::new(raw).is_absolute() || has_traversal_segment(raw) {
            continue;
        }
        let ws = clean_path_lexical(raw).to_string_lossy().into_owned();
        targets.push((ExtensionScope::Project, p.id.clone(), ws));
    }

    for (scope, pid, ws) in targets {
        // OpenCode
        let oc_path = opencode_mcp_path(home_dir, scope, &ws);
        if let Ok(bytes) = fs::read(&oc_path) {
            let cleaned = strip_jsonc_best_effort(&bytes);
            if let Ok(Value::Object(root)) = serde_json::from_slice::<Value>(&cleaned)
                && let Some(Value::Object(srvs)) = root.get("mcp")
            {
                let manifest_keys: HashSet<String> = get_manifest(store, &oc_path)
                    .managed_keys
                    .into_iter()
                    .collect();
                for (name, val) in srvs {
                    if manifest_keys.contains(name)
                        || managed_names.contains(&(ws.clone(), name.clone()))
                    {
                        continue;
                    }
                    if let Ok(mut parsed) =
                        parse_mcp_import_json(&serde_json::json!({ name: val }).to_string())
                        && let Some(rec) = parsed.pop()
                    {
                        out.push(raw_from_record(
                            AgentType::OpenCode,
                            &oc_path,
                            scope,
                            &pid,
                            &ws,
                            rec,
                            Vec::new(),
                            Vec::new(),
                        ));
                    }
                }
            }
        }

        // Codex
        let codex_path = codex_mcp_path(home_dir, scope, &ws);
        if let Ok(raw) = fs::read_to_string(&codex_path) {
            for parsed in parse_codex_unmanaged_mcp_servers(&raw) {
                if managed_names.contains(&(ws.clone(), parsed.name.clone())) {
                    continue;
                }
                let transport = if !parsed.url.is_empty() {
                    MCPTransport::Http
                } else {
                    MCPTransport::Stdio
                };
                let mut forced_env = parsed.env_vars.clone();
                forced_env.sort();
                let mut forced_hdrs: Vec<String> =
                    parsed.env_http_headers.keys().cloned().collect();
                if !parsed.bearer_token_env_var.is_empty() {
                    forced_hdrs.push("Authorization".to_string());
                }
                forced_hdrs.sort();
                let rec = MCPServerRecord {
                    name: parsed.name,
                    transport,
                    command: parsed.command,
                    args: parsed.args,
                    env: parsed.env,
                    url: parsed.url,
                    headers: parsed.headers,
                    ..Default::default()
                };
                out.push(raw_from_record(
                    AgentType::Codex,
                    &codex_path,
                    scope,
                    &pid,
                    &ws,
                    rec,
                    forced_env,
                    forced_hdrs,
                ));
            }
        }
    }

    out.sort_by(|a, b| {
        a.public
            .name
            .cmp(&b.public.name)
            .then_with(|| a.public.id.cmp(&b.public.id))
    });
    out
}

#[allow(clippy::too_many_arguments)]
fn raw_from_record(
    cli: AgentType,
    path: &Path,
    scope: ExtensionScope,
    project_id: &str,
    workspace_path: &str,
    rec: MCPServerRecord,
    forced_env: Vec<String>,
    forced_hdrs: Vec<String>,
) -> RawExternalMCPItem {
    let mut secret_env_keys = collect_likely_secrets(&rec.env);
    for k in &forced_env {
        if !secret_env_keys.contains(k) {
            secret_env_keys.push(k.clone());
        }
    }
    secret_env_keys.sort();

    let mut secret_header_keys = collect_likely_secrets(&rec.headers);
    for k in &forced_hdrs {
        if !secret_header_keys.contains(k) {
            secret_header_keys.push(k.clone());
        }
    }
    secret_header_keys.sort();

    let public = ExternalMCPItem {
        id: external_mcp_id(&cli, path, &rec.name),
        source_cli: cli,
        source_path: path.to_string_lossy().into_owned(),
        scope,
        project_id: project_id.to_string(),
        workspace_path: workspace_path.to_string(),
        name: rec.name,
        transport: rec.transport,
        command: rec.command,
        args: rec.args,
        env_entries: build_redacted_secret_kv_entries(&rec.env, &forced_env),
        url: rec.url,
        header_entries: build_redacted_secret_kv_entries(&rec.headers, &forced_hdrs),
    };
    RawExternalMCPItem {
        public,
        env: rec.env,
        secret_env_keys,
        headers: rec.headers,
        secret_header_keys,
    }
}

pub fn discover_external_mcp_servers(
    store: &ExtensionsStore,
    home_dir: &Path,
    projects: &[Project],
) -> Vec<ExternalMCPItem> {
    discover_external_mcp_raw(store, home_dir, projects)
        .into_iter()
        .map(|item| item.public)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings_store::SettingsStore;
    use std::sync::Arc;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agent-desk-ext-mcp-{tag}-{}-{}",
            std::process::id(),
            now_epoch_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parses_all_mcp_import_json_shapes_including_jsonc() {
        let snippet = r#"{
            // comment
            "mcpServers": {
                "fs": { "command": "npx", "args": ["-y", "fs"], "env": { "API_TOKEN": "abc" } },
                "remote-docs": { "type": "remote", "serverUrl": "https://docs.dev/mcp", "headers": { "Authorization": "Bearer xyz" } },
            }
        }"#;
        let items = parse_mcp_import_json(snippet).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].name, "fs");
        assert_eq!(items[0].secret_env_keys, vec!["API_TOKEN"]);
        assert_eq!(items[1].transport, MCPTransport::Http);
        assert_eq!(items[1].url, "https://docs.dev/mcp");
        assert_eq!(items[1].secret_header_keys, vec!["Authorization"]);
    }

    #[test]
    fn syncs_project_mcp_without_leaking_plaintext_secrets_and_creates_bak_once() {
        let dir = temp_dir("project");
        let home = dir.join("home");
        let ws = dir.join("repo");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(ws.join(".codex")).unwrap();
        fs::write(ws.join("opencode.json"), "{\n  \"theme\": \"dark\"\n}\n").unwrap();
        fs::write(ws.join(".codex/config.toml"), "model = \"gpt-5\"\n").unwrap();

        let settings = Arc::new(SettingsStore::open(dir.join("state.db")).unwrap());
        let store = ExtensionsStore::new(dir.join("hub.db"), settings);

        store
            .upsert_mcp_server(MCPServerRecord {
                name: "sentry".to_string(),
                transport: MCPTransport::Http,
                url: "https://sentry.example/mcp".to_string(),
                headers: HashMap::from([
                    (
                        "Authorization".to_string(),
                        "Bearer super-secret-pat".to_string(),
                    ),
                    ("X-Org".to_string(), "acme".to_string()),
                ]),
                secret_header_keys: vec!["Authorization".to_string()],
                scope: ExtensionScope::Project,
                workspace_path: ws.to_string_lossy().into_owned(),
                sync_targets: ExtensionSyncTargets::all_enabled(),
                ..Default::default()
            })
            .unwrap();

        let statuses = sync_mcp_servers_for_scope(
            &store,
            &home,
            ExtensionScope::Project,
            &ws.to_string_lossy(),
            "",
            None,
        );
        let st = statuses.values().next().unwrap();
        assert_eq!(st.antigravity.state, ExtensionSyncState::Unsupported);
        assert_eq!(st.opencode.state, ExtensionSyncState::Synced);
        assert_eq!(st.codex.state, ExtensionSyncState::Synced);

        let oc_text = fs::read_to_string(ws.join("opencode.json")).unwrap();
        assert!(!oc_text.contains("super-secret-pat"));
        assert!(oc_text.contains("{env:MCP_SENTRY_AUTHORIZATION}"));
        assert!(ws.join("opencode.json.bak").is_file());

        let codex_text = fs::read_to_string(ws.join(".codex/config.toml")).unwrap();
        assert!(!codex_text.contains("super-secret-pat"));
        assert!(codex_text.contains("bearer_token_env_var = \"MCP_SENTRY_AUTHORIZATION\""));
        assert!(ws.join(".codex/config.toml.bak").is_file());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn external_mcp_discovery_redacts_secrets() {
        let dir = temp_dir("ext");
        let home = dir.join("home");
        fs::create_dir_all(home.join(".gemini/config")).unwrap();
        fs::write(
            home.join(".gemini/config/mcp_config.json"),
            r#"{"mcpServers":{"gh":{"command":"gh-mcp","env":{"GITHUB_TOKEN":"ghp_secret_123","MODE":"ro"}}}}"#,
        )
        .unwrap();
        let settings = Arc::new(SettingsStore::open(dir.join("state.db")).unwrap());
        let store = ExtensionsStore::new(dir.join("hub.db"), settings);
        let items = discover_external_mcp_servers(&store, &home, &[]);
        assert_eq!(items.len(), 1);
        let serialized = serde_json::to_string(&items).unwrap();
        assert!(!serialized.contains("ghp_secret_123"));
        let tok = items[0]
            .env_entries
            .iter()
            .find(|e| e.key == "GITHUB_TOKEN")
            .unwrap();
        assert!(tok.is_secret && tok.has_value && tok.value.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}
