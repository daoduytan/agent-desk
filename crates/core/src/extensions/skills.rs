use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use rand::RngCore;

use crate::extensions::models::{
    ExtensionCLISyncEntry, ExtensionModelBinding, ExtensionModelMode, ExtensionScope,
    ExtensionSkillOrigin, ExtensionSkillRecord, ExtensionSyncState, ExtensionSyncStatus,
    ExtensionSyncTargets, ExtensionsError, ManagedFileManifest, ManagedSkillOverlay,
    SkillContentResult, SkillCreateInput, SkillDuplicateInput, SkillOverlayInput, SkillUpdateInput,
    clean_path_lexical, now_epoch_ms, skill_overlay_key, validate_model_binding,
    validate_skill_slug,
};
use crate::extensions::store::ExtensionsStore;
use crate::models::Project;

pub const MANAGED_SKILL_MARKER_FILE: &str = ".agent-manager-managed";

/// Writes `data` atomically via a temporary file in `path`'s parent directory.
pub fn atomic_write_file(path: &Path, data: &[u8], mode: u32) -> Result<(), ExtensionsError> {
    let clean = clean_path_lexical(&path.to_string_lossy());
    let dir = clean
        .parent()
        .ok_or_else(|| ExtensionsError::Io("invalid target path".to_string()))?;
    fs::create_dir_all(dir)
        .map_err(|err| ExtensionsError::Io(format!("create parent directory: {err}")))?;

    let mut rand_bytes = [0u8; 6];
    rand::thread_rng().fill_bytes(&mut rand_bytes);
    let suffix: String = rand_bytes.iter().map(|b| format!("{b:02x}")).collect();
    let tmp_path = dir.join(format!(".tmp-{suffix}"));

    let write_res = (|| -> Result<(), ExtensionsError> {
        let mut f = fs::File::create(&tmp_path)
            .map_err(|err| ExtensionsError::Io(format!("create temp file: {err}")))?;
        f.write_all(data)
            .map_err(|err| ExtensionsError::Io(format!("write temp file: {err}")))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            f.set_permissions(fs::Permissions::from_mode(mode))
                .map_err(|err| ExtensionsError::Io(format!("chmod temp file: {err}")))?;
        }
        #[cfg(not(unix))]
        let _ = mode;
        f.sync_all()
            .map_err(|err| ExtensionsError::Io(format!("sync temp file: {err}")))?;
        drop(f);
        fs::rename(&tmp_path, &clean)
            .map_err(|err| ExtensionsError::Io(format!("rename temp file: {err}")))?;
        Ok(())
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    write_res
}

pub fn has_traversal_segment(raw: &str) -> bool {
    raw.split(['/', '\\']).any(|seg| seg == "..")
}

/// Resolves symlinks for `candidate` while rejecting relative paths, traversal segments,
/// NUL bytes, and broken symlinks.
pub fn resolve_path_secure(candidate: &str, must_exist: bool) -> Result<PathBuf, ExtensionsError> {
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return Err(ExtensionsError::InvalidInput(
            "path is required".to_string(),
        ));
    }
    if trimmed.contains('\0') {
        return Err(ExtensionsError::InvalidInput(
            "path contains NUL byte".to_string(),
        ));
    }
    let path = Path::new(trimmed);
    if !path.is_absolute() || has_traversal_segment(trimmed) {
        return Err(ExtensionsError::ForbiddenPath(
            "path must be an absolute path without traversal segments".to_string(),
        ));
    }
    let clean = clean_path_lexical(trimmed);

    if let Ok(resolved) = fs::canonicalize(&clean) {
        return Ok(resolved);
    }
    // Reject broken symlinks explicitly.
    if fs::symlink_metadata(&clean).is_ok() {
        return Err(ExtensionsError::ForbiddenPath(
            "path is a broken symlink".to_string(),
        ));
    }
    if must_exist {
        return Err(ExtensionsError::NotFound(format!(
            "path \"{}\" does not exist",
            clean.display()
        )));
    }

    // Walk up to the deepest existing ancestor.
    let mut cur = clean.as_path();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while let Some(name) = cur.file_name() {
        tail.push(name.to_os_string());
        let Some(parent) = cur.parent() else {
            break;
        };
        if fs::symlink_metadata(parent).is_ok() {
            let resolved_ancestor = fs::canonicalize(parent).map_err(|err| {
                ExtensionsError::ForbiddenPath(format!("resolve ancestor path: {err}"))
            })?;
            let mut out = resolved_ancestor;
            for seg in tail.into_iter().rev() {
                out.push(seg);
            }
            return Ok(out);
        }
        cur = parent;
    }
    Err(ExtensionsError::ForbiddenPath(format!(
        "no existing ancestor for path \"{}\"",
        clean.display()
    )))
}

pub fn is_path_strictly_inside_dir(root_dir: &Path, target_path: &Path) -> bool {
    match target_path.strip_prefix(root_dir) {
        Ok(rel) => !rel.as_os_str().is_empty(),
        Err(_) => false,
    }
}

#[derive(Debug, Clone)]
pub struct SkillRootEntry {
    pub path: PathBuf,
    pub scope: ExtensionScope,
    pub workspace_path: String,
    pub origin: ExtensionSkillOrigin,
    pub source: String,
}

fn is_dir_or_symlink_dir(path: &Path) -> bool {
    fs::metadata(path).map(|m| m.is_dir()).unwrap_or(false)
}

pub fn collect_allowed_skill_roots(
    home_dir: &Path,
    workspace_roots: &[PathBuf],
    for_write: bool,
) -> Vec<SkillRootEntry> {
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut roots: Vec<SkillRootEntry> = Vec::new();

    let mut add_root = |dir: PathBuf,
                        scope: ExtensionScope,
                        ws: &str,
                        origin: ExtensionSkillOrigin,
                        source: &str| {
        let clean = clean_path_lexical(&dir.to_string_lossy());
        if seen.insert(clean.clone()) {
            roots.push(SkillRootEntry {
                path: clean,
                scope,
                workspace_path: ws.to_string(),
                origin,
                source: source.to_string(),
            });
        }
    };

    if !home_dir.as_os_str().is_empty() {
        add_root(
            home_dir.join(".agents").join("skills"),
            ExtensionScope::Global,
            "",
            ExtensionSkillOrigin::External,
            "global",
        );
        add_root(
            home_dir.join(".gemini").join("config").join("skills"),
            ExtensionScope::Global,
            "",
            ExtensionSkillOrigin::External,
            "global",
        );
        add_root(
            home_dir.join(".config").join("opencode").join("skills"),
            ExtensionScope::Global,
            "",
            ExtensionSkillOrigin::External,
            "opencode",
        );
        add_root(
            home_dir.join(".codex").join("skills"),
            ExtensionScope::Global,
            "",
            ExtensionSkillOrigin::External,
            "codex",
        );
        add_root(
            home_dir.join(".claude").join("skills"),
            ExtensionScope::Global,
            "",
            ExtensionSkillOrigin::External,
            "global",
        );

        if !for_write {
            let plugins_dir = home_dir.join(".gemini").join("config").join("plugins");
            for entry in sorted_entries(&plugins_dir) {
                let name = entry.file_name().to_string_lossy().into_owned();
                if !name.starts_with('.') && is_dir_or_symlink_dir(&entry.path()) {
                    add_root(
                        entry.path().join("skills"),
                        ExtensionScope::Global,
                        "",
                        ExtensionSkillOrigin::Plugin,
                        &name,
                    );
                }
            }
            add_root(
                home_dir
                    .join(".gemini")
                    .join("antigravity")
                    .join("builtin")
                    .join("skills"),
                ExtensionScope::Global,
                "",
                ExtensionSkillOrigin::Builtin,
                "builtin",
            );

            let oc_dir = home_dir.join(".config").join("opencode");
            if let Ok(resolved_oc) = resolve_path_secure(&oc_dir.to_string_lossy(), false) {
                add_root(
                    oc_dir.join("superpowers").join("skills"),
                    ExtensionScope::Global,
                    "",
                    ExtensionSkillOrigin::Plugin,
                    "superpowers",
                );
                let oc_plugins = oc_dir.join("plugins");
                for entry in sorted_entries(&oc_plugins) {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if !name.starts_with('.') && is_dir_or_symlink_dir(&entry.path()) {
                        add_root(
                            entry.path().join("skills"),
                            ExtensionScope::Global,
                            "",
                            ExtensionSkillOrigin::Plugin,
                            &name,
                        );
                    }
                }
                let oc_skills = oc_dir.join("skills");
                for entry in sorted_entries(&oc_skills) {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if name.starts_with('.') {
                        continue;
                    }
                    let sub_path = entry.path();
                    if !is_dir_or_symlink_dir(&sub_path) || sub_path.join("SKILL.md").is_file() {
                        continue;
                    }
                    if let Ok(resolved_sub) =
                        resolve_path_secure(&sub_path.to_string_lossy(), false)
                        && is_path_strictly_inside_dir(&resolved_oc, &resolved_sub)
                    {
                        add_root(
                            resolved_sub,
                            ExtensionScope::Global,
                            "",
                            ExtensionSkillOrigin::Plugin,
                            &name,
                        );
                    }
                }
            }
        }
    }

    for ws in workspace_roots {
        let raw = ws.to_string_lossy();
        if raw.trim().is_empty() || !ws.is_absolute() || has_traversal_segment(&raw) {
            continue;
        }
        let clean_ws = clean_path_lexical(&raw);
        let ws_str = clean_ws.to_string_lossy().into_owned();
        for sub in [".agents", ".claude", ".opencode"] {
            add_root(
                clean_ws.join(sub).join("skills"),
                ExtensionScope::Project,
                &ws_str,
                ExtensionSkillOrigin::External,
                "workspace",
            );
        }
    }

    roots
}

pub fn validate_skill_file_path(
    home_dir: &Path,
    workspace_roots: &[PathBuf],
    candidate: &str,
    for_write: bool,
) -> Result<(PathBuf, SkillRootEntry), ExtensionsError> {
    let resolved = resolve_path_secure(candidate, false)?;
    let roots = collect_allowed_skill_roots(home_dir, workspace_roots, for_write);
    for mut root in roots {
        let Ok(resolved_root) = resolve_path_secure(&root.path.to_string_lossy(), false) else {
            continue;
        };
        if is_path_strictly_inside_dir(&resolved_root, &resolved) {
            if Path::new(candidate.trim())
                .file_name()
                .and_then(|s| s.to_str())
                != Some("SKILL.md")
                || resolved.file_name().and_then(|s| s.to_str()) != Some("SKILL.md")
            {
                return Err(ExtensionsError::ForbiddenPath(
                    "skill path must reference SKILL.md".to_string(),
                ));
            }
            let Some(skill_dir) = resolved.parent() else {
                return Err(ExtensionsError::ForbiddenPath(
                    "invalid skill directory".to_string(),
                ));
            };
            if skill_dir.parent() != Some(resolved_root.as_path()) {
                return Err(ExtensionsError::ForbiddenPath(
                    "skill file must reside directly inside a skill directory under an allowed root".to_string(),
                ));
            }
            root.path = resolved_root;
            return Ok((resolved, root));
        }
    }
    Err(ExtensionsError::ForbiddenPath(if for_write {
        format!("skill path \"{candidate}\" is outside writable skill roots")
    } else {
        format!("skill path \"{candidate}\" is outside allowed skill roots")
    }))
}

pub fn parse_skill_markdown(raw: &str) -> (String, String) {
    let normalized = raw.replace("\r\n", "\n");
    let trimmed = normalized.trim_start();
    if let Some(rest) = trimmed.strip_prefix("---")
        && let Some(end_idx) = rest.find("\n---")
    {
        let fm = &rest[..end_idx];
        let body_start = end_idx + 4;
        let body = rest[body_start..].trim_start_matches('\n').to_string();

        let mut description = String::new();
        let mut collecting = false;
        let mut lines: Vec<String> = Vec::new();
        for line in fm.split('\n') {
            if collecting {
                if line.starts_with(' ') || line.starts_with('\t') {
                    let part = line.trim();
                    if !part.is_empty() {
                        lines.push(part.to_string());
                    }
                    continue;
                }
                if line.trim().is_empty() {
                    continue;
                }
                collecting = false;
            }
            let l = line.trim();
            if let Some(val) = l.strip_prefix("description:") {
                let v = val.trim().trim_matches(['"', '\'']);
                if matches!(v, "|" | "|-" | "|+" | ">" | ">-" | ">+") {
                    collecting = true;
                    lines.clear();
                } else {
                    description = v.to_string();
                }
            }
        }
        if description.is_empty() && !lines.is_empty() {
            description = lines.join(" ");
        }
        return (description, body);
    }
    (String::new(), normalized)
}

pub fn render_skill_markdown(slug: &str, description: &str, body: &str) -> String {
    let clean_desc = description.trim().replace("\r\n", "\n").replace('\n', " ");
    let quoted_desc = serde_json::to_string(&clean_desc).unwrap_or_else(|_| "\"\"".to_string());
    let clean_body = body.replace("\r\n", "\n");
    if clean_body.is_empty() {
        format!("---\nname: {slug}\ndescription: {quoted_desc}\n---\n")
    } else {
        format!(
            "---\nname: {slug}\ndescription: {quoted_desc}\n---\n\n{}",
            if clean_body.ends_with('\n') {
                clean_body
            } else {
                format!("{clean_body}\n")
            }
        )
    }
}

pub fn collect_workspace_roots(
    projects: &[Project],
    extra_roots: &[PathBuf],
) -> (HashMap<String, Project>, Vec<PathBuf>) {
    let mut by_path = HashMap::new();
    let mut seen = HashSet::new();
    let mut roots = Vec::new();
    let mut add = |p: &Path| {
        let s = p.to_string_lossy();
        if s.trim().is_empty() || !p.is_absolute() || has_traversal_segment(&s) {
            return;
        }
        let clean = clean_path_lexical(&s);
        if seen.insert(clean.clone()) {
            roots.push(clean);
        }
    };
    for proj in projects {
        if proj.path.trim().is_empty() {
            continue;
        }
        let clean = clean_path_lexical(proj.path.trim());
        by_path.insert(clean.to_string_lossy().into_owned(), proj.clone());
        add(&clean);
    }
    for root in extra_roots {
        add(root);
    }
    (by_path, roots)
}

pub fn resolve_project_scope(
    projects: &[Project],
    scope: ExtensionScope,
    project_id: &str,
    workspace_path: &str,
) -> Result<(String, String), ExtensionsError> {
    if scope == ExtensionScope::Global {
        return Ok((String::new(), String::new()));
    }
    let mut pid = project_id.trim().to_string();
    let mut ws = workspace_path.trim().to_string();
    if !ws.is_empty() {
        if !Path::new(&ws).is_absolute() || has_traversal_segment(&ws) {
            return Err(ExtensionsError::ForbiddenPath(
                "workspacePath must be an absolute path without traversal segments".to_string(),
            ));
        }
        ws = clean_path_lexical(&ws).to_string_lossy().into_owned();
    }
    for p in projects {
        let cp = clean_path_lexical(p.path.trim())
            .to_string_lossy()
            .into_owned();
        if ws.is_empty() && !pid.is_empty() && p.id == pid && !cp.is_empty() && cp != "." {
            ws = cp;
            break;
        }
        if !ws.is_empty() && pid.is_empty() && cp == ws {
            pid = p.id.clone();
            break;
        }
    }
    if ws.is_empty() {
        return Err(ExtensionsError::InvalidInput(
            "project scope requires a valid workspacePath".to_string(),
        ));
    }
    Ok((pid, ws))
}

fn canonical_skill_dir(
    home_dir: &Path,
    scope: ExtensionScope,
    workspace_path: &str,
    slug: &str,
) -> PathBuf {
    if scope == ExtensionScope::Project {
        Path::new(workspace_path)
            .join(".agents")
            .join("skills")
            .join(slug)
    } else {
        home_dir.join(".agents").join("skills").join(slug)
    }
}

fn antigravity_global_skills_root(home_dir: &Path) -> PathBuf {
    home_dir.join(".gemini").join("config").join("skills")
}

fn opencode_global_skills_root(home_dir: &Path) -> PathBuf {
    home_dir.join(".config").join("opencode").join("skills")
}

fn is_managed_copy_dir(dir: &Path) -> bool {
    let marker = dir.join(MANAGED_SKILL_MARKER_FILE);
    fs::symlink_metadata(&marker)
        .map(|m| m.is_file())
        .unwrap_or(false)
}

fn has_supporting_files(dir: &Path) -> bool {
    sorted_entries(dir).into_iter().any(|e| {
        let name = e.file_name().to_string_lossy().into_owned();
        name != "SKILL.md" && name != MANAGED_SKILL_MARKER_FILE
    })
}

fn symlink_points_to_canonical(link_path: &Path, canonical_dir: &Path) -> bool {
    let Ok(resolved_link) = fs::canonicalize(link_path) else {
        return false;
    };
    let resolved_canon = fs::canonicalize(canonical_dir)
        .unwrap_or_else(|_| clean_path_lexical(&canonical_dir.to_string_lossy()));
    resolved_link == resolved_canon
}

fn is_path_in_manifest(store: &ExtensionsStore, root_dir: &Path, target_path: &Path) -> bool {
    let Ok(Some(m)) = store.get_sync_manifest(&root_dir.to_string_lossy()) else {
        return false;
    };
    let clean_target = clean_path_lexical(&target_path.to_string_lossy())
        .to_string_lossy()
        .into_owned();
    m.managed_paths
        .iter()
        .any(|p| clean_path_lexical(p).to_string_lossy() == clean_target)
}

fn update_manifest_path(store: &ExtensionsStore, root_dir: &Path, target_path: &Path, add: bool) {
    let clean_root = clean_path_lexical(&root_dir.to_string_lossy())
        .to_string_lossy()
        .into_owned();
    let clean_target = clean_path_lexical(&target_path.to_string_lossy())
        .to_string_lossy()
        .into_owned();
    let mut manifest = store
        .get_sync_manifest(&clean_root)
        .ok()
        .flatten()
        .unwrap_or_else(|| ManagedFileManifest {
            target_path: clean_root.clone(),
            ..Default::default()
        });
    let mut next: Vec<String> = manifest
        .managed_paths
        .into_iter()
        .filter(|p| clean_path_lexical(p).to_string_lossy() != clean_target)
        .collect();
    if add {
        next.push(clean_target);
    }
    manifest.managed_paths = next;
    if manifest.managed_paths.is_empty() && manifest.managed_keys.is_empty() {
        let _ = store.delete_sync_manifest(&clean_root);
    } else {
        let _ = store.upsert_sync_manifest(manifest);
    }
}

fn copy_dir_managed(src: &Path, dst: &Path) -> Result<(), ExtensionsError> {
    if dst.exists() {
        fs::remove_dir_all(dst).map_err(|err| ExtensionsError::Io(err.to_string()))?;
    }
    fs::create_dir_all(dst).map_err(|err| ExtensionsError::Io(err.to_string()))?;
    copy_dir_recursive_no_symlinks(src, dst)?;
    atomic_write_file(
        &dst.join(MANAGED_SKILL_MARKER_FILE),
        b"managed-by: agent-manager\n",
        0o644,
    )
}

fn copy_dir_recursive_no_symlinks(src: &Path, dst: &Path) -> Result<(), ExtensionsError> {
    for entry in sorted_entries(src) {
        let path = entry.path();
        let meta =
            fs::symlink_metadata(&path).map_err(|err| ExtensionsError::Io(err.to_string()))?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let target = dst.join(entry.file_name());
        if meta.is_dir() {
            fs::create_dir_all(&target).map_err(|err| ExtensionsError::Io(err.to_string()))?;
            copy_dir_recursive_no_symlinks(&path, &target)?;
        } else if meta.is_file() {
            let bytes = fs::read(&path).map_err(|err| ExtensionsError::Io(err.to_string()))?;
            atomic_write_file(&target, &bytes, 0o644)?;
        }
    }
    Ok(())
}

fn sync_single_global_target(
    store: &ExtensionsStore,
    target_root: &Path,
    slug: &str,
    canonical_dir: &Path,
    enabled: bool,
) -> ExtensionCLISyncEntry {
    let target_path = target_root.join(slug);
    let target_str = target_path.to_string_lossy().into_owned();
    let lmeta = fs::symlink_metadata(&target_path);

    if !enabled {
        if let Ok(meta) = lmeta {
            let is_symlink = meta.file_type().is_symlink();
            let managed = (is_symlink
                && (symlink_points_to_canonical(&target_path, canonical_dir)
                    || is_path_in_manifest(store, target_root, &target_path)))
                || (!is_symlink && meta.is_dir() && is_managed_copy_dir(&target_path));
            if managed {
                let _ = if is_symlink {
                    fs::remove_file(&target_path)
                } else {
                    fs::remove_dir_all(&target_path)
                };
                update_manifest_path(store, target_root, &target_path, false);
            }
        } else {
            update_manifest_path(store, target_root, &target_path, false);
        }
        return ExtensionCLISyncEntry {
            state: ExtensionSyncState::Disabled,
            path: target_str,
            message: String::new(),
        };
    }

    if let Ok(meta) = lmeta {
        let is_symlink = meta.file_type().is_symlink();
        if is_symlink && symlink_points_to_canonical(&target_path, canonical_dir) {
            update_manifest_path(store, target_root, &target_path, true);
            return ExtensionCLISyncEntry {
                state: ExtensionSyncState::Synced,
                path: target_str,
                message: String::new(),
            };
        }
        if !is_symlink && meta.is_dir() && is_managed_copy_dir(&target_path) {
            return match copy_dir_managed(canonical_dir, &target_path) {
                Ok(()) => {
                    update_manifest_path(store, target_root, &target_path, true);
                    ExtensionCLISyncEntry {
                        state: ExtensionSyncState::Synced,
                        path: target_str,
                        message: String::new(),
                    }
                }
                Err(err) => ExtensionCLISyncEntry {
                    state: ExtensionSyncState::Error,
                    path: target_str,
                    message: err.to_string(),
                },
            };
        }
        return ExtensionCLISyncEntry {
            state: ExtensionSyncState::Conflict,
            path: target_str,
            message: "an unmanaged skill already exists at this target path".to_string(),
        };
    }

    if let Err(err) = fs::create_dir_all(target_root) {
        return ExtensionCLISyncEntry {
            state: ExtensionSyncState::Error,
            path: target_str,
            message: format!("create target skills dir: {err}"),
        };
    }

    #[cfg(unix)]
    let sym_res = std::os::unix::fs::symlink(canonical_dir, &target_path);
    #[cfg(not(unix))]
    let sym_res: std::io::Result<()> = Err(std::io::Error::other("symlinks unsupported"));

    match sym_res {
        Ok(()) => {
            update_manifest_path(store, target_root, &target_path, true);
            ExtensionCLISyncEntry {
                state: ExtensionSyncState::Synced,
                path: target_str,
                message: String::new(),
            }
        }
        Err(_) => match copy_dir_managed(canonical_dir, &target_path) {
            Ok(()) => {
                update_manifest_path(store, target_root, &target_path, true);
                ExtensionCLISyncEntry {
                    state: ExtensionSyncState::Synced,
                    path: target_str,
                    message: "copied (symlink unavailable)".to_string(),
                }
            }
            Err(err) => ExtensionCLISyncEntry {
                state: ExtensionSyncState::Error,
                path: target_str,
                message: err.to_string(),
            },
        },
    }
}

pub fn sync_global_skill_targets(
    store: &ExtensionsStore,
    home_dir: &Path,
    slug: &str,
    canonical_dir: &Path,
    targets: ExtensionSyncTargets,
) -> ExtensionSyncStatus {
    ExtensionSyncStatus {
        antigravity: sync_single_global_target(
            store,
            &antigravity_global_skills_root(home_dir),
            slug,
            canonical_dir,
            targets.antigravity,
        ),
        opencode: sync_single_global_target(
            store,
            &opencode_global_skills_root(home_dir),
            slug,
            canonical_dir,
            targets.opencode,
        ),
        codex: ExtensionCLISyncEntry {
            state: ExtensionSyncState::AutoLoaded,
            path: canonical_dir.to_string_lossy().into_owned(),
            message: "Auto-loaded from ~/.agents/skills".to_string(),
        },
        updated_at: Some(now_epoch_ms()),
    }
}

fn inspect_global_skill_target(
    target_root: &Path,
    slug: &str,
    canonical_dir: &Path,
    enabled: bool,
) -> ExtensionCLISyncEntry {
    let target_path = target_root.join(slug);
    let target_str = target_path.to_string_lossy().into_owned();
    let Ok(meta) = fs::symlink_metadata(&target_path) else {
        return ExtensionCLISyncEntry {
            state: ExtensionSyncState::Disabled,
            path: target_str,
            message: String::new(),
        };
    };
    let is_symlink = meta.file_type().is_symlink();
    if (is_symlink && symlink_points_to_canonical(&target_path, canonical_dir))
        || (!is_symlink && meta.is_dir() && is_managed_copy_dir(&target_path))
    {
        return ExtensionCLISyncEntry {
            state: ExtensionSyncState::Synced,
            path: target_str,
            message: String::new(),
        };
    }
    if enabled {
        ExtensionCLISyncEntry {
            state: ExtensionSyncState::Conflict,
            path: target_str,
            message: "an unmanaged skill exists at target path".to_string(),
        }
    } else {
        ExtensionCLISyncEntry {
            state: ExtensionSyncState::Disabled,
            path: target_str,
            message: String::new(),
        }
    }
}

fn sorted_entries(dir: &Path) -> Vec<fs::DirEntry> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<fs::DirEntry> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    entries
}

/// Discovers skills across allowed global/project/plugin/builtin roots and joins overlays.
pub fn discover_extension_skills(
    store: &ExtensionsStore,
    home_dir: &Path,
    projects: &[Project],
    workspace_roots: &[PathBuf],
) -> Vec<ExtensionSkillRecord> {
    let (proj_by_path, roots) = collect_workspace_roots(projects, workspace_roots);
    let allowed = collect_allowed_skill_roots(home_dir, &roots, false);
    let overlays = store.list_skill_overlays().unwrap_or_default();
    let overlay_by_key: HashMap<String, ManagedSkillOverlay> = overlays
        .into_iter()
        .map(|o| (o.overlay_key.clone(), o))
        .collect();

    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut out: Vec<ExtensionSkillRecord> = Vec::new();

    for root in allowed {
        for entry in sorted_entries(&root.path) {
            let dir_name = entry.file_name().to_string_lossy().into_owned();
            if dir_name.starts_with('.') {
                continue;
            }
            let skill_dir = entry.path();
            if !is_dir_or_symlink_dir(&skill_dir) {
                continue;
            }
            let skill_file = skill_dir.join("SKILL.md");
            if !skill_file.is_file() {
                continue;
            }
            let slug = dir_name.to_ascii_lowercase();
            let dedup_key = (root.workspace_path.clone(), slug.clone());
            if !seen.insert(dedup_key) {
                continue;
            }

            let raw = fs::read_to_string(&skill_file).unwrap_or_default();
            let (desc, _) = parse_skill_markdown(&raw);
            let name = parse_frontmatter_name(&raw).unwrap_or_else(|| dir_name.clone());

            let overlay_key = skill_overlay_key(root.scope, &root.workspace_path, &slug);
            let overlay = overlay_by_key.get(&overlay_key);
            let is_managed_marker = is_managed_copy_dir(&skill_dir);
            let origin = if matches!(
                root.origin,
                ExtensionSkillOrigin::Plugin | ExtensionSkillOrigin::Builtin
            ) {
                root.origin
            } else if is_managed_marker || overlay.map(|o| o.managed).unwrap_or(false) {
                ExtensionSkillOrigin::Custom
            } else {
                ExtensionSkillOrigin::External
            };
            let editable = matches!(
                origin,
                ExtensionSkillOrigin::Custom | ExtensionSkillOrigin::External
            );
            let project_id = if root.scope == ExtensionScope::Project {
                proj_by_path
                    .get(&root.workspace_path)
                    .map(|p| p.id.clone())
                    .or_else(|| overlay.map(|o| o.project_id.clone()))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let model_binding = overlay.map(|o| o.model_binding.clone()).unwrap_or_default();
            let sync_targets = overlay
                .map(|o| o.sync_targets)
                .unwrap_or_else(ExtensionSyncTargets::all_enabled);
            let canon_dir = canonical_skill_dir(home_dir, root.scope, &root.workspace_path, &slug);
            let sync_status = if root.scope == ExtensionScope::Global && editable {
                ExtensionSyncStatus {
                    antigravity: inspect_global_skill_target(
                        &antigravity_global_skills_root(home_dir),
                        &slug,
                        &skill_dir,
                        sync_targets.antigravity,
                    ),
                    opencode: inspect_global_skill_target(
                        &opencode_global_skills_root(home_dir),
                        &slug,
                        &skill_dir,
                        sync_targets.opencode,
                    ),
                    codex: ExtensionCLISyncEntry {
                        state: ExtensionSyncState::AutoLoaded,
                        path: canon_dir.to_string_lossy().into_owned(),
                        message: "Auto-loaded from ~/.agents/skills".to_string(),
                    },
                    updated_at: overlay.map(|o| o.updated_at),
                }
            } else {
                ExtensionSyncStatus {
                    antigravity: ExtensionCLISyncEntry {
                        state: ExtensionSyncState::AutoLoaded,
                        path: skill_file.to_string_lossy().into_owned(),
                        message: String::new(),
                    },
                    opencode: ExtensionCLISyncEntry {
                        state: ExtensionSyncState::AutoLoaded,
                        path: skill_file.to_string_lossy().into_owned(),
                        message: String::new(),
                    },
                    codex: ExtensionCLISyncEntry {
                        state: ExtensionSyncState::AutoLoaded,
                        path: skill_file.to_string_lossy().into_owned(),
                        message: String::new(),
                    },
                    updated_at: overlay.map(|o| o.updated_at),
                }
            };

            out.push(ExtensionSkillRecord {
                overlay_key,
                slug,
                name,
                description: desc,
                scope: root.scope,
                project_id,
                workspace_path: root.workspace_path.clone(),
                path: skill_file.to_string_lossy().into_owned(),
                source: root.source.clone(),
                origin,
                editable,
                has_supporting_files: has_supporting_files(&skill_dir),
                model_binding,
                sync_targets,
                sync_status,
                updated_at: overlay.map(|o| o.updated_at),
            });
        }
    }

    out.sort_by(|a, b| {
        a.slug
            .cmp(&b.slug)
            .then_with(|| a.workspace_path.cmp(&b.workspace_path))
    });
    out
}

fn parse_frontmatter_name(raw: &str) -> Option<String> {
    let normalized = raw.replace("\r\n", "\n");
    let rest = normalized.trim_start().strip_prefix("---")?;
    let end_idx = rest.find("\n---")?;
    for line in rest[..end_idx].split('\n') {
        if let Some(val) = line.trim().strip_prefix("name:") {
            let clean = val.trim().trim_matches(['"', '\'']);
            if !clean.is_empty() {
                return Some(clean.to_string());
            }
        }
    }
    None
}

pub fn read_skill_content(
    home_dir: &Path,
    workspace_roots: &[PathBuf],
    skill_path: &str,
) -> Result<SkillContentResult, ExtensionsError> {
    let (resolved, _) = validate_skill_file_path(home_dir, workspace_roots, skill_path, false)?;
    let raw = fs::read_to_string(&resolved).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            ExtensionsError::NotFound("skill file not found".to_string())
        } else {
            ExtensionsError::Io(err.to_string())
        }
    })?;
    let (description, body) = parse_skill_markdown(&raw);
    Ok(SkillContentResult {
        path: skill_path.trim().to_string(),
        description,
        body,
        raw,
    })
}

pub fn create_skill(
    store: &ExtensionsStore,
    home_dir: &Path,
    projects: &[Project],
    input: &SkillCreateInput,
) -> Result<ExtensionSkillRecord, ExtensionsError> {
    let slug = validate_skill_slug(&input.slug)?;
    let (project_id, workspace_path) = resolve_project_scope(
        projects,
        input.scope,
        &input.project_id,
        &input.workspace_path,
    )?;
    validate_model_binding(&input.model_binding)?;
    let targets = input
        .sync_targets
        .unwrap_or_else(ExtensionSyncTargets::all_enabled);

    let canon_dir = canonical_skill_dir(home_dir, input.scope, &workspace_path, &slug);
    let skill_file = canon_dir.join("SKILL.md");
    if skill_file.exists() {
        return Err(ExtensionsError::Conflict(format!(
            "skill \"{slug}\" already exists in this scope"
        )));
    }
    fs::create_dir_all(&canon_dir).map_err(|err| ExtensionsError::Io(err.to_string()))?;
    let content = render_skill_markdown(&slug, &input.description, &input.body);
    atomic_write_file(&skill_file, content.as_bytes(), 0o644)?;
    atomic_write_file(
        &canon_dir.join(MANAGED_SKILL_MARKER_FILE),
        b"managed-by: agent-manager\n",
        0o644,
    )?;

    let overlay = store.upsert_skill_overlay(ManagedSkillOverlay {
        overlay_key: skill_overlay_key(input.scope, &workspace_path, &slug),
        scope: input.scope,
        project_id: project_id.clone(),
        workspace_path: workspace_path.clone(),
        slug: slug.clone(),
        model_binding: input.model_binding.clone(),
        sync_targets: targets,
        managed: true,
        updated_at: now_epoch_ms(),
    })?;

    let sync_status = if input.scope == ExtensionScope::Global {
        sync_global_skill_targets(store, home_dir, &slug, &canon_dir, targets)
    } else {
        ExtensionSyncStatus {
            antigravity: ExtensionCLISyncEntry {
                state: ExtensionSyncState::AutoLoaded,
                path: skill_file.to_string_lossy().into_owned(),
                message: String::new(),
            },
            opencode: ExtensionCLISyncEntry {
                state: ExtensionSyncState::AutoLoaded,
                path: skill_file.to_string_lossy().into_owned(),
                message: String::new(),
            },
            codex: ExtensionCLISyncEntry {
                state: ExtensionSyncState::AutoLoaded,
                path: skill_file.to_string_lossy().into_owned(),
                message: String::new(),
            },
            updated_at: Some(overlay.updated_at),
        }
    };

    Ok(ExtensionSkillRecord {
        overlay_key: overlay.overlay_key,
        slug: slug.clone(),
        name: slug,
        description: input.description.trim().to_string(),
        scope: input.scope,
        project_id,
        workspace_path,
        path: skill_file.to_string_lossy().into_owned(),
        source: if input.scope == ExtensionScope::Global {
            "global".to_string()
        } else {
            "workspace".to_string()
        },
        origin: ExtensionSkillOrigin::Custom,
        editable: true,
        has_supporting_files: false,
        model_binding: overlay.model_binding,
        sync_targets: overlay.sync_targets,
        sync_status,
        updated_at: Some(overlay.updated_at),
    })
}

pub fn update_skill(
    store: &ExtensionsStore,
    home_dir: &Path,
    projects: &[Project],
    workspace_roots: &[PathBuf],
    input: &SkillUpdateInput,
) -> Result<ExtensionSkillRecord, ExtensionsError> {
    let (_, roots) = collect_workspace_roots(projects, workspace_roots);
    let (resolved, root_entry) = validate_skill_file_path(home_dir, &roots, &input.path, true)?;
    if !resolved.is_file() {
        return Err(ExtensionsError::NotFound(
            "skill file not found".to_string(),
        ));
    }
    validate_model_binding(&input.model_binding)?;

    let skill_dir = resolved
        .parent()
        .ok_or_else(|| ExtensionsError::ForbiddenPath("invalid skill dir".to_string()))?;
    let slug = skill_dir
        .file_name()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .ok_or_else(|| ExtensionsError::InvalidInput("invalid skill directory".to_string()))?;

    let content = render_skill_markdown(&slug, &input.description, &input.body);
    atomic_write_file(&resolved, content.as_bytes(), 0o644)?;

    let overlay_key = skill_overlay_key(root_entry.scope, &root_entry.workspace_path, &slug);
    let existing_ov = store.get_skill_overlay(&overlay_key).ok().flatten();
    let targets = input
        .sync_targets
        .or_else(|| existing_ov.as_ref().map(|o| o.sync_targets))
        .unwrap_or_else(ExtensionSyncTargets::all_enabled);
    let project_id = if root_entry.scope == ExtensionScope::Project {
        projects
            .iter()
            .find(|p| clean_path_lexical(p.path.trim()) == Path::new(&root_entry.workspace_path))
            .map(|p| p.id.clone())
            .or_else(|| existing_ov.as_ref().map(|o| o.project_id.clone()))
            .unwrap_or_default()
    } else {
        String::new()
    };
    let managed = is_managed_copy_dir(skill_dir) || existing_ov.map(|o| o.managed).unwrap_or(false);

    let overlay = store.upsert_skill_overlay(ManagedSkillOverlay {
        overlay_key: overlay_key.clone(),
        scope: root_entry.scope,
        project_id: project_id.clone(),
        workspace_path: root_entry.workspace_path.clone(),
        slug: slug.clone(),
        model_binding: input.model_binding.clone(),
        sync_targets: targets,
        managed,
        updated_at: now_epoch_ms(),
    })?;

    let sync_status = if root_entry.scope == ExtensionScope::Global {
        sync_global_skill_targets(store, home_dir, &slug, skill_dir, targets)
    } else {
        ExtensionSyncStatus {
            antigravity: ExtensionCLISyncEntry {
                state: ExtensionSyncState::AutoLoaded,
                path: resolved.to_string_lossy().into_owned(),
                message: String::new(),
            },
            opencode: ExtensionCLISyncEntry {
                state: ExtensionSyncState::AutoLoaded,
                path: resolved.to_string_lossy().into_owned(),
                message: String::new(),
            },
            codex: ExtensionCLISyncEntry {
                state: ExtensionSyncState::AutoLoaded,
                path: resolved.to_string_lossy().into_owned(),
                message: String::new(),
            },
            updated_at: Some(overlay.updated_at),
        }
    };

    Ok(ExtensionSkillRecord {
        overlay_key,
        slug: slug.clone(),
        name: slug,
        description: input.description.trim().to_string(),
        scope: root_entry.scope,
        project_id,
        workspace_path: root_entry.workspace_path,
        path: resolved.to_string_lossy().into_owned(),
        source: root_entry.source,
        origin: if managed {
            ExtensionSkillOrigin::Custom
        } else {
            ExtensionSkillOrigin::External
        },
        editable: true,
        has_supporting_files: has_supporting_files(skill_dir),
        model_binding: overlay.model_binding,
        sync_targets: overlay.sync_targets,
        sync_status,
        updated_at: Some(overlay.updated_at),
    })
}

pub fn update_skill_overlay(
    store: &ExtensionsStore,
    home_dir: &Path,
    projects: &[Project],
    input: &SkillOverlayInput,
) -> Result<ManagedSkillOverlay, ExtensionsError> {
    let slug = validate_skill_slug(&input.slug)?;
    let (project_id, workspace_path) = resolve_project_scope(
        projects,
        input.scope,
        &input.project_id,
        &input.workspace_path,
    )?;
    validate_model_binding(&input.model_binding)?;

    let key = if input.overlay_key.trim().is_empty() {
        skill_overlay_key(input.scope, &workspace_path, &slug)
    } else {
        input.overlay_key.trim().to_string()
    };
    let existing = store.get_skill_overlay(&key).ok().flatten();
    let targets = input
        .sync_targets
        .or_else(|| existing.as_ref().map(|o| o.sync_targets))
        .unwrap_or_else(ExtensionSyncTargets::all_enabled);
    let managed = existing.map(|o| o.managed).unwrap_or(false);

    let ov = store.upsert_skill_overlay(ManagedSkillOverlay {
        overlay_key: key,
        scope: input.scope,
        project_id,
        workspace_path,
        slug: slug.clone(),
        model_binding: input.model_binding.clone(),
        sync_targets: targets,
        managed,
        updated_at: now_epoch_ms(),
    })?;

    if input.scope == ExtensionScope::Global {
        let canon_dir = canonical_skill_dir(home_dir, ExtensionScope::Global, "", &slug);
        if canon_dir.join("SKILL.md").is_file() {
            let _ = sync_global_skill_targets(store, home_dir, &slug, &canon_dir, targets);
        }
    }
    Ok(ov)
}

pub fn delete_skill(
    store: &ExtensionsStore,
    home_dir: &Path,
    projects: &[Project],
    workspace_roots: &[PathBuf],
    skill_path: &str,
) -> Result<(), ExtensionsError> {
    let (_, roots) = collect_workspace_roots(projects, workspace_roots);
    // Validate write root strictly so plugin/builtin skills can NEVER be deleted.
    let (resolved, root_entry) = validate_skill_file_path(home_dir, &roots, skill_path, true)?;
    let skill_dir = resolved
        .parent()
        .ok_or_else(|| ExtensionsError::ForbiddenPath("invalid skill dir".to_string()))?;
    let slug = skill_dir
        .file_name()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if root_entry.scope == ExtensionScope::Global {
        let disabled = ExtensionSyncTargets {
            antigravity: false,
            opencode: false,
            codex: false,
        };
        let _ = sync_global_skill_targets(store, home_dir, &slug, skill_dir, disabled);
    }

    if skill_dir.exists() {
        fs::remove_dir_all(skill_dir).map_err(|err| ExtensionsError::Io(err.to_string()))?;
    }
    let key = skill_overlay_key(root_entry.scope, &root_entry.workspace_path, &slug);
    let _ = store.delete_skill_overlay(&key);
    Ok(())
}

pub fn duplicate_skill(
    store: &ExtensionsStore,
    home_dir: &Path,
    projects: &[Project],
    workspace_roots: &[PathBuf],
    input: &SkillDuplicateInput,
) -> Result<ExtensionSkillRecord, ExtensionsError> {
    let (_, roots) = collect_workspace_roots(projects, workspace_roots);
    let (resolved_src, _) = validate_skill_file_path(home_dir, &roots, &input.source_path, false)?;
    let src_dir = resolved_src
        .parent()
        .ok_or_else(|| ExtensionsError::InvalidInput("invalid source skill path".to_string()))?;
    let target_slug = validate_skill_slug(&input.target_slug)?;
    let (project_id, workspace_path) = resolve_project_scope(
        projects,
        input.target_scope,
        &input.target_project_id,
        &input.target_workspace_path,
    )?;

    let dst_dir = canonical_skill_dir(home_dir, input.target_scope, &workspace_path, &target_slug);
    if dst_dir.join("SKILL.md").exists() {
        return Err(ExtensionsError::Conflict(format!(
            "skill \"{target_slug}\" already exists in target scope"
        )));
    }
    copy_dir_managed(src_dir, &dst_dir)?;

    let raw = fs::read_to_string(dst_dir.join("SKILL.md")).unwrap_or_default();
    let (desc, _) = parse_skill_markdown(&raw);
    let targets = ExtensionSyncTargets::all_enabled();
    let overlay = store.upsert_skill_overlay(ManagedSkillOverlay {
        overlay_key: skill_overlay_key(input.target_scope, &workspace_path, &target_slug),
        scope: input.target_scope,
        project_id: project_id.clone(),
        workspace_path: workspace_path.clone(),
        slug: target_slug.clone(),
        model_binding: ExtensionModelBinding {
            mode: ExtensionModelMode::Inherit,
            ..Default::default()
        },
        sync_targets: targets,
        managed: true,
        updated_at: now_epoch_ms(),
    })?;

    let sync_status = if input.target_scope == ExtensionScope::Global {
        sync_global_skill_targets(store, home_dir, &target_slug, &dst_dir, targets)
    } else {
        ExtensionSyncStatus {
            antigravity: ExtensionCLISyncEntry {
                state: ExtensionSyncState::AutoLoaded,
                path: dst_dir.join("SKILL.md").to_string_lossy().into_owned(),
                message: String::new(),
            },
            opencode: ExtensionCLISyncEntry {
                state: ExtensionSyncState::AutoLoaded,
                path: dst_dir.join("SKILL.md").to_string_lossy().into_owned(),
                message: String::new(),
            },
            codex: ExtensionCLISyncEntry {
                state: ExtensionSyncState::AutoLoaded,
                path: dst_dir.join("SKILL.md").to_string_lossy().into_owned(),
                message: String::new(),
            },
            updated_at: Some(overlay.updated_at),
        }
    };

    Ok(ExtensionSkillRecord {
        overlay_key: overlay.overlay_key,
        slug: target_slug.clone(),
        name: target_slug,
        description: desc,
        scope: input.target_scope,
        project_id,
        workspace_path,
        path: dst_dir.join("SKILL.md").to_string_lossy().into_owned(),
        source: if input.target_scope == ExtensionScope::Global {
            "global".to_string()
        } else {
            "workspace".to_string()
        },
        origin: ExtensionSkillOrigin::Custom,
        editable: true,
        has_supporting_files: has_supporting_files(&dst_dir),
        model_binding: overlay.model_binding,
        sync_targets: overlay.sync_targets,
        sync_status,
        updated_at: Some(overlay.updated_at),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::AgentType;
    use crate::settings_store::SettingsStore;
    use std::sync::Arc;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "agent-desk-ext-skills-{tag}-{}-{}",
            std::process::id(),
            now_epoch_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn skill_lifecycle_symlinks_overlay_and_path_safety() {
        let dir = temp_dir("lifecycle");
        let home = dir.join("home");
        let ws = dir.join("ws");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&ws).unwrap();
        let settings = Arc::new(SettingsStore::open(dir.join("state.db")).unwrap());
        let store = ExtensionsStore::new(dir.join("hub.db"), settings);

        // Traversal rejected
        assert!(matches!(
            validate_skill_file_path(&home, &[], "/etc/../etc/passwd", false),
            Err(ExtensionsError::ForbiddenPath(_))
        ));

        // Create global skill with model binding
        let created = create_skill(
            &store,
            &home,
            &[],
            &SkillCreateInput {
                slug: "review-rust".to_string(),
                description: "Review Rust code".to_string(),
                body: "# Checklist\n- Check ownership".to_string(),
                scope: ExtensionScope::Global,
                model_binding: ExtensionModelBinding {
                    mode: ExtensionModelMode::Pinned,
                    pinned_agent: Some(AgentType::Codex),
                    pinned_model: "gpt-5.3-codex".to_string(),
                    ..Default::default()
                },
                sync_targets: Some(ExtensionSyncTargets {
                    antigravity: true,
                    opencode: true,
                    codex: true,
                }),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            created.sync_status.antigravity.state,
            ExtensionSyncState::Synced
        );
        assert_eq!(
            created.sync_status.opencode.state,
            ExtensionSyncState::Synced
        );
        assert_eq!(
            created.sync_status.codex.state,
            ExtensionSyncState::AutoLoaded
        );

        let content = read_skill_content(&home, &[], &created.path).unwrap();
        assert_eq!(content.description, "Review Rust code");
        assert!(content.body.contains("Check ownership"));

        // Disable opencode symlink cleanly
        let updated = update_skill(
            &store,
            &home,
            &[],
            &[],
            &SkillUpdateInput {
                path: created.path.clone(),
                description: "Updated".to_string(),
                body: "Body 2".to_string(),
                model_binding: created.model_binding.clone(),
                sync_targets: Some(ExtensionSyncTargets {
                    antigravity: true,
                    opencode: false,
                    codex: true,
                }),
            },
        )
        .unwrap();
        assert_eq!(
            updated.sync_status.opencode.state,
            ExtensionSyncState::Disabled
        );
        assert!(!home.join(".config/opencode/skills/review-rust").exists());

        // Builtin skill cannot be deleted, but CAN receive overlay model binding
        let builtin_file = home.join(".gemini/antigravity/builtin/skills/built-in/SKILL.md");
        fs::create_dir_all(builtin_file.parent().unwrap()).unwrap();
        fs::write(
            &builtin_file,
            "---\nname: built-in\ndescription: Builtin\n---\nBody\n",
        )
        .unwrap();
        assert!(matches!(
            delete_skill(&store, &home, &[], &[], &builtin_file.to_string_lossy()),
            Err(ExtensionsError::ForbiddenPath(_))
        ));
        let ov = update_skill_overlay(
            &store,
            &home,
            &[],
            &SkillOverlayInput {
                scope: ExtensionScope::Global,
                slug: "built-in".to_string(),
                model_binding: ExtensionModelBinding {
                    mode: ExtensionModelMode::Pinned,
                    pinned_agent: Some(AgentType::OpenCode),
                    pinned_model: "opencode/sonnet".to_string(),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(ov.model_binding.pinned_model, "opencode/sonnet");

        // Duplicate builtin to custom
        let dup = duplicate_skill(
            &store,
            &home,
            &[],
            &[],
            &SkillDuplicateInput {
                source_path: builtin_file.to_string_lossy().into_owned(),
                target_slug: "my-built-in".to_string(),
                target_scope: ExtensionScope::Global,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(dup.origin, ExtensionSkillOrigin::Custom);
        assert!(Path::new(&dup.path).is_file());

        // Delete custom skill cleans symlink and directory
        delete_skill(&store, &home, &[], &[], &created.path).unwrap();
        assert!(!Path::new(&created.path).exists());
        assert!(!home.join(".gemini/config/skills/review-rust").exists());

        let _ = fs::remove_dir_all(&dir);
    }
}
