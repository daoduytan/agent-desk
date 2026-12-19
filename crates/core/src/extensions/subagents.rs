use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::extensions::models::{
    CustomSubagent, ExtensionCLISyncEntry, ExtensionModelBinding, ExtensionModelMode,
    ExtensionScope, ExtensionSyncState, ExtensionSyncStatus, ExtensionsError, ExternalSubagentItem,
    clean_path_lexical, derive_antigravity_subagent_tier, now_epoch_ms, validate_model_binding,
    validate_subagent_handle,
};
use crate::extensions::skills::{atomic_write_file, has_traversal_segment, resolve_path_secure};
use crate::extensions::store::ExtensionsStore;
use crate::extensions::toml_patch::{format_toml_basic_string, format_toml_multiline_string};
use crate::models::{AgentType, Project};

pub const MANAGED_SUBAGENT_MARKER_PREFIX: &str = "managed-by: agent-manager";
pub const MANAGED_SUBAGENT_MARKER_DESK_PREFIX: &str = "managed-by: agent-desk";
pub const ANTIGRAVITY_SUBAGENTS_CATALOG_DIR: &str = "agent-manager-subagents";

fn subagent_opencode_path(
    home: &Path,
    scope: ExtensionScope,
    workspace_path: &str,
    handle: &str,
) -> PathBuf {
    if scope == ExtensionScope::Project {
        Path::new(workspace_path)
            .join(".opencode")
            .join("agents")
            .join(format!("{handle}.md"))
    } else {
        home.join(".config")
            .join("opencode")
            .join("agents")
            .join(format!("{handle}.md"))
    }
}

fn subagent_codex_path(
    home: &Path,
    scope: ExtensionScope,
    workspace_path: &str,
    handle: &str,
) -> PathBuf {
    if scope == ExtensionScope::Project {
        Path::new(workspace_path)
            .join(".codex")
            .join("agents")
            .join(format!("{handle}.toml"))
    } else {
        home.join(".codex")
            .join("agents")
            .join(format!("{handle}.toml"))
    }
}

fn subagent_antigravity_catalog_path(
    home: &Path,
    scope: ExtensionScope,
    workspace_path: &str,
) -> PathBuf {
    if scope == ExtensionScope::Project {
        Path::new(workspace_path)
            .join(".agents")
            .join("skills")
            .join(ANTIGRAVITY_SUBAGENTS_CATALOG_DIR)
            .join("SKILL.md")
    } else {
        home.join(".gemini")
            .join("config")
            .join("skills")
            .join(ANTIGRAVITY_SUBAGENTS_CATALOG_DIR)
            .join("SKILL.md")
    }
}

fn resolve_subagent_model(b: &ExtensionModelBinding, agent: &AgentType) -> String {
    match b.mode {
        ExtensionModelMode::PerAgent => b
            .models_by_agent
            .get(agent)
            .map(|s| s.trim().to_string())
            .unwrap_or_default(),
        ExtensionModelMode::Pinned => {
            if b.pinned_agent.as_ref() == Some(agent) {
                b.pinned_model.trim().to_string()
            } else {
                String::new()
            }
        }
        ExtensionModelMode::Inherit => String::new(),
    }
}

fn derive_tier(b: &ExtensionModelBinding) -> String {
    let mut model_id = resolve_subagent_model(b, &AgentType::Antigravity);
    if model_id.is_empty() && b.mode == ExtensionModelMode::Pinned {
        model_id = b.pinned_model.trim().to_string();
    }
    derive_antigravity_subagent_tier(&model_id, &b.antigravity_subagent_tier)
}

fn is_read_only(mode: &str) -> bool {
    mode.trim().eq_ignore_ascii_case("read_only")
}

fn format_skill_guidance(skills: &[String]) -> String {
    let cleaned: Vec<String> = skills
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| format!("`{s}`"))
        .collect();
    if cleaned.is_empty() {
        String::new()
    } else {
        format!(
            "## Preferred Skills\n\nUse these skills when relevant: {}.",
            cleaned.join(", ")
        )
    }
}

pub fn render_opencode_subagent_markdown(sub: &CustomSubagent) -> String {
    let desc = serde_json::to_string(sub.description.trim()).unwrap_or_else(|_| "\"\"".to_string());
    let mut out = String::new();
    out.push_str(&format!("---\ndescription: {desc}\nmode: subagent\n"));
    let model = resolve_subagent_model(&sub.model_binding, &AgentType::OpenCode);
    if !model.is_empty() {
        let qm = serde_json::to_string(&model).unwrap_or_else(|_| model.clone());
        out.push_str(&format!("model: {qm}\n"));
    }
    if is_read_only(&sub.permission_mode) {
        out.push_str("tools:\n  write: false\n  edit: false\n  bash: false\n");
    }
    out.push_str("---\n\n");
    if sub.id.trim().is_empty() {
        out.push_str(&format!("<!-- {MANAGED_SUBAGENT_MARKER_PREFIX} -->\n\n"));
    } else {
        out.push_str(&format!(
            "<!-- {MANAGED_SUBAGENT_MARKER_PREFIX} id={} -->\n\n",
            sub.id.trim()
        ));
    }
    let instr = sub.instructions.trim().replace("\r\n", "\n");
    if !instr.is_empty() {
        out.push_str(&instr);
        out.push('\n');
    }
    let guidance = format_skill_guidance(&sub.skill_names);
    if !guidance.is_empty() {
        if !instr.is_empty() {
            out.push('\n');
        }
        out.push_str(&guidance);
        out.push('\n');
    }
    out
}

pub fn render_codex_subagent_toml(sub: &CustomSubagent) -> String {
    let mut out = String::new();
    if sub.id.trim().is_empty() {
        out.push_str(&format!("# {MANAGED_SUBAGENT_MARKER_PREFIX}\n"));
    } else {
        out.push_str(&format!(
            "# {MANAGED_SUBAGENT_MARKER_PREFIX} id={}\n",
            sub.id.trim()
        ));
    }
    out.push_str(&format!(
        "name = {}\n",
        format_toml_basic_string(&sub.handle)
    ));
    out.push_str(&format!(
        "description = {}\n",
        format_toml_basic_string(&sub.description)
    ));
    let model = resolve_subagent_model(&sub.model_binding, &AgentType::Codex);
    if !model.is_empty() {
        out.push_str(&format!("model = {}\n", format_toml_basic_string(&model)));
    }
    if is_read_only(&sub.permission_mode) {
        out.push_str("sandbox_mode = \"read-only\"\n");
    }
    let mut instr = sub.instructions.trim().replace("\r\n", "\n");
    let guidance = format_skill_guidance(&sub.skill_names);
    if !guidance.is_empty() {
        if !instr.is_empty() {
            instr.push_str("\n\n");
        }
        instr.push_str(&guidance);
    }
    out.push_str(&format!(
        "developer_instructions = {}\n",
        format_toml_multiline_string(&instr)
    ));
    out
}

pub fn render_antigravity_catalog_markdown(subs: &[CustomSubagent]) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "---\nname: {ANTIGRAVITY_SUBAGENTS_CATALOG_DIR}\ndescription: Custom subagents managed by Agent Manager. Invoke with @<handle> or invoke_subagent.\n---\n\n<!-- {MANAGED_SUBAGENT_MARKER_PREFIX} -->\n\n# Agent Manager Subagents\n\nUse `invoke_subagent` with the specified `EnableWriteTools`, `Model` tier, and `SystemPrompt` for the matching subagent handle.\n"
    ));
    for sub in subs {
        out.push_str(&format!("\n## @{}", sub.handle));
        let name = sub.name.trim();
        if !name.is_empty() && name != sub.handle {
            out.push_str(&format!(" ({name})"));
        }
        out.push_str("\n\n");
        if !sub.description.trim().is_empty() {
            out.push_str(&format!(
                "- Description: {}\n",
                sub.description.trim().replace('\n', " ")
            ));
        }
        out.push_str(if is_read_only(&sub.permission_mode) {
            "- EnableWriteTools: false\n"
        } else {
            "- EnableWriteTools: true\n"
        });
        out.push_str(&format!("- Model: {}\n", derive_tier(&sub.model_binding)));
        if !sub.skill_names.is_empty() {
            out.push_str(&format!(
                "- Preferred Skills: {}\n",
                sub.skill_names.join(", ")
            ));
        }
        out.push_str("\n### SystemPrompt\n\n");
        let instr = sub.instructions.trim().replace("\r\n", "\n");
        if !instr.is_empty() {
            out.push_str(&instr);
            out.push('\n');
        }
    }
    out
}

fn contains_managed_marker(content: &str) -> bool {
    content.contains(MANAGED_SUBAGENT_MARKER_PREFIX)
        || content.contains(MANAGED_SUBAGENT_MARKER_DESK_PREFIX)
}

fn inspect_file_state(path: &Path) -> (bool, bool) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return (false, false);
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return (false, true);
    }
    let content = fs::read_to_string(path).unwrap_or_default();
    (contains_managed_marker(&content), true)
}

fn same_scope(a: &CustomSubagent, b: &CustomSubagent) -> bool {
    if a.scope != b.scope {
        return false;
    }
    if a.scope == ExtensionScope::Global {
        return true;
    }
    if !a.workspace_path.is_empty() && !b.workspace_path.is_empty() {
        return clean_path_lexical(&a.workspace_path) == clean_path_lexical(&b.workspace_path);
    }
    !a.project_id.is_empty() && a.project_id == b.project_id
}

fn validate_parent_containment(target: &Path) -> Result<(), ExtensionsError> {
    let dir = target
        .parent()
        .ok_or_else(|| ExtensionsError::ForbiddenPath("invalid target path".to_string()))?;
    let resolved_dir = resolve_path_secure(&dir.to_string_lossy(), false)?;
    let resolved_target = resolve_path_secure(&target.to_string_lossy(), false)?;
    if resolved_target.parent() != Some(resolved_dir.as_path()) {
        return Err(ExtensionsError::ForbiddenPath(format!(
            "target path \"{}\" escapes directory \"{}\"",
            target.display(),
            dir.display()
        )));
    }
    Ok(())
}

fn write_managed_file(target: &Path, content: &[u8], force_adopt: bool) -> ExtensionCLISyncEntry {
    let path_str = target.to_string_lossy().into_owned();
    if let Err(err) = validate_parent_containment(target) {
        return ExtensionCLISyncEntry {
            state: ExtensionSyncState::Error,
            path: path_str,
            message: err.to_string(),
        };
    }
    let (managed, exists) = inspect_file_state(target);
    if exists && !managed && !force_adopt {
        return ExtensionCLISyncEntry {
            state: ExtensionSyncState::Conflict,
            path: path_str,
            message: "an unmanaged agent file already exists at this path".to_string(),
        };
    }
    match atomic_write_file(target, content, 0o644) {
        Ok(()) => ExtensionCLISyncEntry {
            state: ExtensionSyncState::Synced,
            path: path_str,
            message: String::new(),
        },
        Err(err) => ExtensionCLISyncEntry {
            state: ExtensionSyncState::Error,
            path: path_str,
            message: err.to_string(),
        },
    }
}

fn remove_managed_file(target: &Path) -> ExtensionCLISyncEntry {
    let path_str = target.to_string_lossy().into_owned();
    let (managed, exists) = inspect_file_state(target);
    if exists && managed {
        let _ = fs::remove_file(target);
    }
    ExtensionCLISyncEntry {
        state: ExtensionSyncState::Disabled,
        path: path_str,
        message: String::new(),
    }
}

fn sync_antigravity_catalog_for_scope(
    store: &ExtensionsStore,
    home: &Path,
    target: &CustomSubagent,
    remove_only: bool,
    force_adopt: bool,
) -> ExtensionCLISyncEntry {
    let catalog_path =
        subagent_antigravity_catalog_path(home, target.scope, &target.workspace_path);
    let path_str = catalog_path.to_string_lossy().into_owned();

    let mut matched: Vec<CustomSubagent> = store
        .list_subagents()
        .unwrap_or_default()
        .into_iter()
        .filter(|s| {
            same_scope(s, target)
                && s.id != target.id
                && s.handle != target.handle
                && s.sync_targets.antigravity
        })
        .collect();
    if !remove_only && target.sync_targets.antigravity {
        matched.push(target.clone());
    }
    matched.sort_by(|a, b| a.handle.cmp(&b.handle));

    if matched.is_empty() {
        let (managed, exists) = inspect_file_state(&catalog_path);
        if exists && managed {
            let _ = fs::remove_file(&catalog_path);
            if let Some(dir) = catalog_path.parent() {
                let _ = fs::remove_dir(dir);
            }
        }
        return ExtensionCLISyncEntry {
            state: ExtensionSyncState::Disabled,
            path: path_str,
            message: String::new(),
        };
    }

    let rendered = render_antigravity_catalog_markdown(&matched);
    let entry = write_managed_file(&catalog_path, rendered.as_bytes(), force_adopt);
    if !remove_only && !target.sync_targets.antigravity {
        ExtensionCLISyncEntry {
            state: ExtensionSyncState::Disabled,
            path: path_str,
            message: String::new(),
        }
    } else {
        entry
    }
}

/// Syncs `sub` to OpenCode, Codex, and Antigravity catalog, cleaning up `prev` targets if moved/renamed.
pub fn sync_subagent(
    store: &ExtensionsStore,
    home_dir: &Path,
    sub: &CustomSubagent,
    prev: Option<&CustomSubagent>,
    force_adopt: bool,
) -> Result<ExtensionSyncStatus, ExtensionsError> {
    validate_model_binding(&sub.model_binding)?;
    if let Some(p) = prev
        && (!same_scope(p, sub) || p.handle != sub.handle)
    {
        let _ = remove_managed_file(&subagent_opencode_path(
            home_dir,
            p.scope,
            &p.workspace_path,
            &p.handle,
        ));
        let _ = remove_managed_file(&subagent_codex_path(
            home_dir,
            p.scope,
            &p.workspace_path,
            &p.handle,
        ));
        if !same_scope(p, sub) {
            let _ = sync_antigravity_catalog_for_scope(store, home_dir, p, true, false);
        }
    }

    let oc_path = subagent_opencode_path(home_dir, sub.scope, &sub.workspace_path, &sub.handle);
    let oc_entry = if sub.sync_targets.opencode {
        write_managed_file(
            &oc_path,
            render_opencode_subagent_markdown(sub).as_bytes(),
            force_adopt,
        )
    } else {
        remove_managed_file(&oc_path)
    };

    let codex_path = subagent_codex_path(home_dir, sub.scope, &sub.workspace_path, &sub.handle);
    let codex_entry = if sub.sync_targets.codex {
        write_managed_file(
            &codex_path,
            render_codex_subagent_toml(sub).as_bytes(),
            force_adopt,
        )
    } else {
        remove_managed_file(&codex_path)
    };

    let ag_entry = sync_antigravity_catalog_for_scope(store, home_dir, sub, false, force_adopt);

    Ok(ExtensionSyncStatus {
        antigravity: ag_entry,
        opencode: oc_entry,
        codex: codex_entry,
        updated_at: Some(now_epoch_ms()),
    })
}

/// Removes managed target files belonging to `sub` and refreshes the Antigravity catalog.
pub fn cleanup_subagent_sync(store: &ExtensionsStore, home_dir: &Path, sub: &CustomSubagent) {
    let _ = remove_managed_file(&subagent_opencode_path(
        home_dir,
        sub.scope,
        &sub.workspace_path,
        &sub.handle,
    ));
    let _ = remove_managed_file(&subagent_codex_path(
        home_dir,
        sub.scope,
        &sub.workspace_path,
        &sub.handle,
    ));
    let _ = sync_antigravity_catalog_for_scope(store, home_dir, sub, true, false);
}

fn external_subagent_id(cli: &AgentType, path: &Path, handle: &str) -> String {
    let hex = crate::extensions::models::stable_short_hex_id(&format!(
        "{}:{}:{}",
        cli.as_str(),
        path.display(),
        handle
    ));
    format!("extsub_{hex}")
}

fn parse_markdown_agent_file(
    content: &str,
    fallback_handle: &str,
) -> (String, String, String, String, String) {
    let norm = content.replace("\r\n", "\n");
    let mut name = fallback_handle.to_string();
    let mut desc = String::new();
    let mut model = String::new();
    let mut perm = "default".to_string();
    let mut body = norm.clone();

    if let Some(rest) = norm.trim_start().strip_prefix("---")
        && let Some(end_idx) = rest.find("\n---")
    {
        let fm = &rest[..end_idx];
        body = rest[end_idx + 4..].trim().to_string();
        let lower_fm = fm.to_ascii_lowercase();
        if lower_fm.contains("write: false") && lower_fm.contains("edit: false") {
            perm = "read_only".to_string();
        }
        for line in fm.split('\n') {
            let l = line.trim();
            if let Some(v) = l.strip_prefix("name:") {
                let c = v.trim().trim_matches(['"', '\'']);
                if !c.is_empty() {
                    name = c.to_string();
                }
            } else if let Some(v) = l.strip_prefix("description:") {
                desc = v.trim().trim_matches(['"', '\'']).to_string();
            } else if let Some(v) = l.strip_prefix("model:") {
                model = v.trim().trim_matches(['"', '\'']).to_string();
            }
        }
    }
    (name, desc, model, perm, body)
}

fn parse_toml_agent_file(
    content: &str,
    fallback_handle: &str,
) -> (String, String, String, String, String) {
    let mut name = fallback_handle.to_string();
    let mut desc = String::new();
    let mut model = String::new();
    let mut perm = "default".to_string();
    let mut instr = String::new();
    let mut in_ml = false;
    let mut ml_lines: Vec<String> = Vec::new();

    for line in content.replace("\r\n", "\n").split('\n') {
        if in_ml {
            if let Some(end_pos) = line.find("\"\"\"") {
                ml_lines.push(line[..end_pos].to_string());
                instr = ml_lines.join("\n").trim().to_string();
                in_ml = false;
            } else {
                ml_lines.push(line.to_string());
            }
            continue;
        }
        let l = line.trim();
        if let Some(v) = l.strip_prefix("name =") {
            let c = v.trim().trim_matches(['"', '\'']);
            if !c.is_empty() {
                name = c.to_string();
            }
        } else if let Some(v) = l.strip_prefix("description =") {
            desc = v.trim().trim_matches(['"', '\'']).to_string();
        } else if let Some(v) = l.strip_prefix("model =") {
            model = v.trim().trim_matches(['"', '\'']).to_string();
        } else if let Some(v) = l.strip_prefix("sandbox_mode =") {
            if v.to_ascii_lowercase().contains("read-only") {
                perm = "read_only".to_string();
            }
        } else if let Some(v) = l.strip_prefix("developer_instructions =") {
            let val = v.trim();
            if let Some(after) = val.strip_prefix("\"\"\"") {
                if let Some(end_pos) = after.find("\"\"\"") {
                    instr = after[..end_pos].trim().to_string();
                } else {
                    in_ml = true;
                    ml_lines.clear();
                    if !after.is_empty() {
                        ml_lines.push(after.to_string());
                    }
                }
            } else {
                instr = val.trim_matches(['"', '\'']).to_string();
            }
        }
    }
    (name, desc, model, perm, instr)
}

/// Discovers unmanaged custom subagent definitions in OpenCode, Codex, and Claude directories.
pub fn discover_external_subagents(
    store: &ExtensionsStore,
    home_dir: &Path,
    projects: &[Project],
) -> Vec<ExternalSubagentItem> {
    let managed_handles: HashSet<(String, String)> = store
        .list_subagents()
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
            (ws, s.handle.to_ascii_lowercase())
        })
        .collect();

    let mut scan_dirs: Vec<(PathBuf, AgentType, ExtensionScope, String, String, &str)> = vec![
        (
            home_dir.join(".config").join("opencode").join("agents"),
            AgentType::OpenCode,
            ExtensionScope::Global,
            String::new(),
            String::new(),
            "md",
        ),
        (
            home_dir.join(".codex").join("agents"),
            AgentType::Codex,
            ExtensionScope::Global,
            String::new(),
            String::new(),
            "toml",
        ),
        (
            home_dir.join(".claude").join("agents"),
            AgentType::Other("claude".to_string()),
            ExtensionScope::Global,
            String::new(),
            String::new(),
            "md",
        ),
    ];

    for p in projects {
        let raw = p.path.trim();
        if raw.is_empty() || !Path::new(raw).is_absolute() || has_traversal_segment(raw) {
            continue;
        }
        let clean = clean_path_lexical(raw);
        let ws = clean.to_string_lossy().into_owned();
        scan_dirs.push((
            clean.join(".opencode").join("agents"),
            AgentType::OpenCode,
            ExtensionScope::Project,
            p.id.clone(),
            ws.clone(),
            "md",
        ));
        scan_dirs.push((
            clean.join(".codex").join("agents"),
            AgentType::Codex,
            ExtensionScope::Project,
            p.id.clone(),
            ws.clone(),
            "toml",
        ));
        scan_dirs.push((
            clean.join(".claude").join("agents"),
            AgentType::Other("claude".to_string()),
            ExtensionScope::Project,
            p.id.clone(),
            ws,
            "md",
        ));
    }

    let mut items = Vec::new();
    for (dir, cli, scope, project_id, workspace_path, ext) in scan_dirs {
        let Ok(rd) = fs::read_dir(&dir) else {
            continue;
        };
        let mut entries: Vec<fs::DirEntry> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some(ext) || !path.is_file() {
                continue;
            }
            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };
            if contains_managed_marker(&content) {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let Ok(handle) = validate_subagent_handle(stem) else {
                continue;
            };
            if managed_handles.contains(&(workspace_path.clone(), handle.clone())) {
                continue;
            }
            let (name, description, model, permission_mode, instructions) = if ext == "toml" {
                parse_toml_agent_file(&content, &handle)
            } else {
                parse_markdown_agent_file(&content, &handle)
            };
            items.push(ExternalSubagentItem {
                id: external_subagent_id(&cli, &path, &handle),
                source_cli: cli.clone(),
                source_path: path.to_string_lossy().into_owned(),
                scope,
                project_id: project_id.clone(),
                workspace_path: workspace_path.clone(),
                handle,
                name,
                description,
                instructions,
                permission_mode,
                model,
                skill_names: Vec::new(),
            });
        }
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extensions::models::ExtensionSyncTargets;
    use crate::settings_store::SettingsStore;
    use std::sync::Arc;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agent-desk-ext-sub-{tag}-{}-{}",
            std::process::id(),
            now_epoch_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn syncs_detects_conflict_force_adopts_and_cleans_up_subagents() {
        let dir = temp_dir("sync");
        let home = dir.join("home");
        fs::create_dir_all(home.join(".config/opencode/agents")).unwrap();
        let settings = Arc::new(SettingsStore::open(dir.join("state.db")).unwrap());
        let store = ExtensionsStore::new(dir.join("hub.db"), settings);

        // Pre-populate an unmanaged OpenCode agent file -> Conflict expected
        let oc_file = home.join(".config/opencode/agents/reviewer.md");
        fs::write(&oc_file, "---\ndescription: Custom unmanaged\n---\nHello\n").unwrap();

        let sub = store
            .upsert_subagent(CustomSubagent {
                handle: "reviewer".to_string(),
                name: "Code Reviewer".to_string(),
                description: "Reviews PRs".to_string(),
                instructions: "Find bugs".to_string(),
                permission_mode: "read_only".to_string(),
                skill_names: vec!["tdd".to_string()],
                scope: ExtensionScope::Global,
                sync_targets: ExtensionSyncTargets::all_enabled(),
                ..Default::default()
            })
            .unwrap();

        let status = sync_subagent(&store, &home, &sub, None, false).unwrap();
        assert_eq!(status.opencode.state, ExtensionSyncState::Conflict);
        assert_eq!(status.codex.state, ExtensionSyncState::Synced);
        assert_eq!(status.antigravity.state, ExtensionSyncState::Synced);

        // External discovery sees the unmanaged file under a different handle
        let ext_file = home.join(".config/opencode/agents/planner.md");
        fs::write(
            &ext_file,
            "---\ndescription: Plans work\n---\nPlan carefully\n",
        )
        .unwrap();
        let ext = discover_external_subagents(&store, &home, &[]);
        assert_eq!(ext.len(), 1);
        assert_eq!(ext[0].handle, "planner");

        // Force adopt overwrites unmanaged file
        let adopted = sync_subagent(&store, &home, &sub, None, true).unwrap();
        assert_eq!(adopted.opencode.state, ExtensionSyncState::Synced);
        let oc_text = fs::read_to_string(&oc_file).unwrap();
        assert!(oc_text.contains("write: false"));
        assert!(oc_text.contains(MANAGED_SUBAGENT_MARKER_PREFIX));

        // Cleanup removes managed files and empty Antigravity catalog
        cleanup_subagent_sync(&store, &home, &sub);
        assert!(!oc_file.exists());
        assert!(!home.join(".codex/agents/reviewer.toml").exists());
        assert!(
            !home
                .join(".gemini/config/skills/agent-manager-subagents/SKILL.md")
                .exists()
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
