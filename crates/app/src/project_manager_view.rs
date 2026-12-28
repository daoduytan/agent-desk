use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use agent_desk_core::hub_reader::read_hub_data;
use agent_desk_core::models::{
    PROJECT_SOURCE_LOCAL_IMPORT, PROJECT_SOURCE_LOCAL_NEW, Project, ProjectCloneStatus,
};
use agent_desk_core::projectfs::{CloneStartRequest, ProjectFsService, redact_secret};
use agent_desk_core::projects::{
    clean_idle_projects, hide_project, merge_effective_projects, unhide_project,
    unregister_project, upsert_project,
};
use agent_desk_core::workspace::{load_workspace_snapshot_with_store, read_state_overrides};
use gpui::{Context, Div, FontWeight, SharedString, Stateful, Window, div, prelude::*, px, rgb};

use crate::project_manager_state::{ProjectDeleteTarget, ProjectManagerState, ProjectManagerTab};
use crate::state::ActiveModal;
use crate::view::AgentDeskView;

fn resolve_home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn ensure_within_roots(target: &Path, allowed_roots: Option<&[PathBuf]>) -> Result<(), String> {
    let Some(roots) = allowed_roots else {
        return Ok(());
    };
    let ok = roots.iter().any(|root| {
        std::fs::canonicalize(root)
            .map(|canon| target.starts_with(&canon))
            .unwrap_or(false)
    });
    if ok {
        Ok(())
    } else {
        Err("Path is outside the allowed workspace directory.".to_string())
    }
}

fn validate_safe_rel_path(rel_path: &str) -> Result<String, String> {
    let trimmed = rel_path.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return Err("Invalid file path.".to_string());
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        return Err("Absolute paths are not allowed.".to_string());
    }
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            _ => return Err("File path contains an invalid segment.".to_string()),
        }
    }
    if out.as_os_str().is_empty() {
        return Err("Invalid file path.".to_string());
    }
    Ok(out.to_string_lossy().into_owned())
}

impl AgentDeskView {
    pub(crate) fn clear_project_manager_inputs(&mut self, cx: &mut Context<Self>) {
        self.state.project_manager.clear_sensitive_drafts();
        self.pm_clone_token_input.update(cx, |input, cx| {
            input.restore_text(String::new(), cx);
        });
    }

    pub(crate) fn open_project_manager_modal(
        &mut self,
        tab: ProjectManagerTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.capture_previous_focus(window, cx);
        if let Some(handle) = &self.server_handle {
            self.state.default_workspace_dir = handle.default_workspace_dir();
            self.state.project_clone_jobs = handle.project_clone_jobs();
            self.state.editors = handle.editors_snapshot();
            if let Some(gf) = handle.git_forge() {
                self.state.gitforge.apply_snapshot(gf.state_snapshot());
            }
        } else if self.state.default_workspace_dir.is_empty() {
            self.state.default_workspace_dir = resolve_home_dir().to_string_lossy().into_owned();
        }
        let default_ws = self.state.default_workspace_dir.clone();
        self.state.project_manager.reset_for_open(tab, &default_ws);
        self.sync_project_manager_inputs(cx);
        self.state.open_modal(ActiveModal::ProjectManager);
        if tab == ProjectManagerTab::ImportLocal {
            self.load_project_browser_dir(Some(default_ws), cx);
        }
        cx.notify();
    }

    pub(crate) fn sync_project_manager_inputs(&mut self, cx: &mut Context<Self>) {
        let pm = self.state.project_manager.clone();
        self.pm_create_name_input.update(cx, |input, cx| {
            input.restore_text(pm.create_name_draft, cx);
        });
        self.pm_create_parent_input.update(cx, |input, cx| {
            input.restore_text(pm.create_parent_draft, cx);
        });
        self.pm_clone_url_input.update(cx, |input, cx| {
            input.restore_text(pm.clone_url_draft, cx);
        });
        self.pm_clone_parent_input.update(cx, |input, cx| {
            input.restore_text(pm.clone_parent_draft, cx);
        });
        self.pm_clone_folder_input.update(cx, |input, cx| {
            input.restore_text(pm.clone_folder_draft, cx);
        });
        self.pm_clone_token_input.update(cx, |input, cx| {
            input.restore_text(pm.clone_token_draft, cx);
        });
        self.pm_default_ws_input.update(cx, |input, cx| {
            input.restore_text(pm.default_workspace_dir_draft, cx);
        });
    }

    fn resolve_project_fs(&self) -> ProjectFsService {
        self.server_handle
            .as_ref()
            .map(|h| h.project_fs().as_ref().clone())
            .unwrap_or_else(|| ProjectFsService::new(resolve_home_dir()))
    }

    fn live_allowed_roots(&self) -> Option<Vec<PathBuf>> {
        self.server_handle
            .as_ref()
            .and_then(|h| h.live_settings().allowed_roots)
    }

    pub(crate) fn load_project_browser_dir(
        &mut self,
        path: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let fs = self.resolve_project_fs();
        let paths = self.paths.clone();
        let store = self.settings_store.clone();
        let registered: HashSet<String> = self
            .state
            .snapshot
            .projects
            .iter()
            .map(|p| p.path.trim().to_string())
            .filter(|p| !p.is_empty())
            .collect();
        let target = path
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| {
                if !self.state.default_workspace_dir.is_empty() {
                    self.state.default_workspace_dir.clone()
                } else {
                    fs.home_dir().to_string_lossy().into_owned()
                }
            });

        self.state.project_manager.browse_loading = true;
        self.state.project_manager.browse_error = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let mut all_reg = registered;
                    if let Ok(snap) =
                        load_workspace_snapshot_with_store(&paths, store.as_deref(), now_epoch_ms())
                    {
                        for p in snap.projects {
                            let clean = p.path.trim();
                            if !clean.is_empty() {
                                all_reg.insert(clean.to_string());
                            }
                        }
                    }
                    let effective_target = if fs.validate_workspace_dir(&target).is_ok()
                        && Path::new(&target).is_dir()
                    {
                        target
                    } else {
                        fs.home_dir().to_string_lossy().into_owned()
                    };
                    fs.list_dirs(&effective_target, &all_reg)
                        .map_err(|e| e.to_string())
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                view.state.project_manager.browse_loading = false;
                match res {
                    Ok(listing) => {
                        view.state.project_manager.browse_path = listing.path.clone();
                        view.state.project_manager.browse_listing = Some(listing);
                    }
                    Err(err) => {
                        view.state.project_manager.browse_error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn handle_import_local_project(&mut self, path: String, cx: &mut Context<Self>) {
        let Some(store) = self.settings_store.clone() else {
            self.state.project_manager.error = Some("Failed to write state.db.".to_string());
            cx.notify();
            return;
        };
        if self.state.project_manager.busy {
            return;
        }
        let fs = self.resolve_project_fs();
        let paths = self.paths.clone();
        let allowed_roots = self.live_allowed_roots();
        let node_id = self
            .server_handle
            .as_ref()
            .map(|h| h.live_settings().node_id)
            .unwrap_or_default();
        let server = self.server_handle.clone();
        let current_browse = self
            .state
            .project_manager
            .browse_listing
            .as_ref()
            .map(|l| l.path.clone());

        self.state.project_manager.busy = true;
        self.state.project_manager.error = None;
        self.state.project_manager.notice = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let resolved = fs.validate_import_dir(&path).map_err(|e| e.to_string())?;
                    ensure_within_roots(&resolved, allowed_roots.as_deref())?;
                    let name = resolved
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("project")
                        .to_string();
                    let created = upsert_project(
                        &store,
                        &paths,
                        Project {
                            name,
                            path: resolved.to_string_lossy().into_owned(),
                            node_id,
                            source: PROJECT_SOURCE_LOCAL_IMPORT.to_string(),
                            ..Project::default()
                        },
                        now_epoch_ms(),
                    )
                    .map_err(|e| e.to_string())?;
                    if let Some(h) = server {
                        h.broadcast_resync();
                    }
                    Ok::<_, String>(created)
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                view.state.project_manager.busy = false;
                match res {
                    Ok(proj) => {
                        view.state.project_manager.notice =
                            Some(format!("Added project \"{}\".", proj.name));
                        view.trigger_background_reload(false, cx);
                        view.load_project_browser_dir(current_browse, cx);
                    }
                    Err(err) => {
                        view.state.project_manager.error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn handle_create_local_project(&mut self, cx: &mut Context<Self>) {
        if !self.state.project_manager.can_submit_create() {
            return;
        }
        let Some(store) = self.settings_store.clone() else {
            self.state.project_manager.error = Some("Failed to write state.db.".to_string());
            cx.notify();
            return;
        };
        let fs = self.resolve_project_fs();
        let paths = self.paths.clone();
        let allowed_roots = self.live_allowed_roots();
        let node_id = self
            .server_handle
            .as_ref()
            .map(|h| h.live_settings().node_id)
            .unwrap_or_default();
        let server = self.server_handle.clone();
        let name = self.state.project_manager.create_name_draft.clone();
        let parent_dir = self.state.project_manager.create_parent_draft.clone();
        let init_git = self.state.project_manager.create_init_git;

        self.state.project_manager.busy = true;
        self.state.project_manager.error = None;
        self.state.project_manager.notice = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let resolved_parent = fs
                        .resolve_safe_dir(&parent_dir, true)
                        .map_err(|e| e.to_string())?;
                    ensure_within_roots(&resolved_parent, allowed_roots.as_deref())?;
                    let target = fs
                        .create_local_project(&resolved_parent.to_string_lossy(), &name, init_git)
                        .map_err(|e| e.to_string())?;
                    let proj_name = target
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("project")
                        .to_string();
                    let created = upsert_project(
                        &store,
                        &paths,
                        Project {
                            name: proj_name,
                            path: target.to_string_lossy().into_owned(),
                            node_id,
                            source: PROJECT_SOURCE_LOCAL_NEW.to_string(),
                            ..Project::default()
                        },
                        now_epoch_ms(),
                    )
                    .map_err(|e| e.to_string())?;
                    if let Some(h) = server {
                        h.broadcast_resync();
                    }
                    Ok::<_, String>(created)
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                view.state.project_manager.busy = false;
                match res {
                    Ok(proj) => {
                        view.state.project_manager.create_name_draft.clear();
                        view.pm_create_name_input.update(cx, |input, cx| {
                            input.restore_text(String::new(), cx);
                        });
                        view.state.project_manager.notice =
                            Some(format!("Created project \"{}\".", proj.name));
                        view.trigger_background_reload(false, cx);
                    }
                    Err(err) => {
                        view.state.project_manager.error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn handle_start_clone_project(&mut self, cx: &mut Context<Self>) {
        if !self.state.project_manager.can_submit_clone() {
            return;
        }
        let Some(server) = self.server_handle.clone() else {
            self.state.project_manager.error =
                Some("Embedded server is not running — unable to clone.".to_string());
            cx.notify();
            return;
        };

        let url = self
            .state
            .project_manager
            .clone_url_draft
            .trim()
            .to_string();
        let parent_dir = self
            .state
            .project_manager
            .clone_parent_draft
            .trim()
            .to_string();
        let folder_name = if self.state.project_manager.clone_folder_custom {
            let trimmed = self.state.project_manager.clone_folder_draft.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_string())
        } else {
            None
        };
        let token_raw = self
            .state
            .project_manager
            .clone_token_draft
            .trim()
            .to_string();
        let token = (!token_raw.is_empty()).then_some(token_raw.clone());
        let git_account_id = self.state.project_manager.clone_account_id.clone();

        // Immediately clear PAT from state and UI input before dispatching.
        self.clear_project_manager_inputs(cx);
        self.state.project_manager.busy = true;
        self.state.project_manager.error = None;
        self.state.project_manager.notice = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    server
                        .start_project_clone(CloneStartRequest {
                            url,
                            parent_dir,
                            folder_name,
                            token,
                            git_account_id,
                            allowed_roots: None,
                        })
                        .map_err(|err| redact_secret(&err.to_string(), &token_raw))
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                view.state.project_manager.busy = false;
                match res {
                    Ok(job) => {
                        view.state.project_manager.clone_url_draft.clear();
                        view.state.project_manager.clone_folder_draft.clear();
                        view.state.project_manager.clone_folder_custom = false;
                        view.pm_clone_url_input.update(cx, |input, cx| {
                            input.restore_text(String::new(), cx);
                        });
                        view.pm_clone_folder_input.update(cx, |input, cx| {
                            input.restore_text(String::new(), cx);
                        });
                        view.state.project_manager.notice =
                            Some(format!("Started cloning {}.", job.remote_full_name));
                        if let Some(h) = &view.server_handle {
                            view.state.project_clone_jobs = h.project_clone_jobs();
                        }
                    }
                    Err(err) => {
                        view.state.project_manager.error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn handle_unregister_project(&mut self, project_id: String, cx: &mut Context<Self>) {
        let Some(store) = self.settings_store.clone() else {
            return;
        };
        let paths = self.paths.clone();
        let server = self.server_handle.clone();
        self.state.project_manager.busy = true;
        self.state.project_manager.error = None;
        self.state.project_manager.notice = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let removed = unregister_project(&store, &paths, &project_id, now_epoch_ms())
                        .map_err(|e| e.to_string())?;
                    if removed && let Some(h) = server {
                        h.broadcast_resync();
                    }
                    Ok::<_, String>(removed)
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                view.state.project_manager.busy = false;
                match res {
                    Ok(true) => {
                        view.state.project_manager.notice =
                            Some("Unregistered project (files on disk were kept).".to_string());
                        view.trigger_background_reload(false, cx);
                    }
                    Ok(false) => {
                        view.state.project_manager.error =
                            Some("This project is not a registered entry.".to_string());
                    }
                    Err(err) => {
                        view.state.project_manager.error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn handle_hide_project(
        &mut self,
        name: String,
        path: String,
        cx: &mut Context<Self>,
    ) {
        let Some(store) = self.settings_store.clone() else {
            return;
        };
        let paths = self.paths.clone();
        let server = self.server_handle.clone();
        let active_sessions: HashSet<String> = self
            .state
            .streaming_turns
            .keys()
            .cloned()
            .chain(
                self.state
                    .pending_permissions
                    .values()
                    .map(|p| p.effective_session_id().to_string()),
            )
            .chain(self.state.queued_prompts.keys().cloned())
            .collect();
        let busy_projects: HashSet<String> = self
            .state
            .workflows
            .runs
            .iter()
            .filter(|r| {
                matches!(
                    r.status,
                    agent_desk_core::workflow::WorkflowRunStatus::Running
                        | agent_desk_core::workflow::WorkflowRunStatus::WaitingCheckpoint
                        | agent_desk_core::workflow::WorkflowRunStatus::Paused
                )
            })
            .flat_map(|r| {
                [
                    r.project_name.trim().to_lowercase(),
                    r.workspace_path.trim().trim_end_matches('/').to_lowercase(),
                ]
            })
            .filter(|s| !s.is_empty())
            .collect();

        self.state.project_manager.busy = true;
        self.state.project_manager.confirm_hide_project = None;
        self.state.project_manager.error = None;
        self.state.project_manager.notice = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let result = hide_project(
                        &store,
                        &paths,
                        &name,
                        &path,
                        &active_sessions,
                        &busy_projects,
                        now_epoch_ms(),
                    )
                    .map_err(|e| e.to_string())?;
                    if let Some(h) = &server {
                        for sid in &result.deleted_session_ids {
                            h.prune_deleted_session(sid);
                        }
                        h.broadcast_resync();
                    }
                    Ok::<_, String>(result)
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                view.state.project_manager.busy = false;
                match res {
                    Ok(_) => {
                        view.state.project_manager.notice =
                            Some("Hidden project from workspace.".to_string());
                        view.trigger_background_reload(false, cx);
                    }
                    Err(err) => {
                        view.state.project_manager.error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn handle_unhide_project(&mut self, key: String, cx: &mut Context<Self>) {
        let Some(store) = self.settings_store.clone() else {
            return;
        };
        let paths = self.paths.clone();
        let server = self.server_handle.clone();
        let key_label = key.clone();
        self.state.project_manager.busy = true;
        self.state.project_manager.error = None;
        self.state.project_manager.notice = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let mut name = key.trim().to_string();
                    let mut ws = String::new();
                    if let (Ok(hub_data), Ok((overrides, _))) =
                        (read_hub_data(&paths.hub_db), read_state_overrides(&store))
                    {
                        let effective = merge_effective_projects(hub_data.projects, &overrides);
                        let needle = name.to_lowercase();
                        for proj in effective.values() {
                            let pn = proj.name.trim().to_lowercase();
                            let pw = proj.path.trim().trim_end_matches('/').to_lowercase();
                            if pn == needle || pw == needle {
                                name = proj.name.clone();
                                ws = proj.path.clone();
                                break;
                            }
                        }
                    }
                    unhide_project(&store, &name, &ws).map_err(|e| e.to_string())?;
                    if let Some(h) = server {
                        h.broadcast_resync();
                    }
                    Ok::<_, String>(())
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                view.state.project_manager.busy = false;
                match res {
                    Ok(()) => {
                        view.state.project_manager.notice =
                            Some(format!("Restored \"{key_label}\"."));
                        view.trigger_background_reload(false, cx);
                    }
                    Err(err) => {
                        view.state.project_manager.error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn handle_clean_idle_projects(&mut self, cx: &mut Context<Self>) {
        let Some(store) = self.settings_store.clone() else {
            return;
        };
        let paths = self.paths.clone();
        let server = self.server_handle.clone();
        let active_sessions: HashSet<String> = self
            .state
            .streaming_turns
            .keys()
            .cloned()
            .chain(
                self.state
                    .pending_permissions
                    .values()
                    .map(|p| p.effective_session_id().to_string()),
            )
            .chain(self.state.queued_prompts.keys().cloned())
            .collect();
        let busy_projects: HashSet<String> = self
            .state
            .workflows
            .runs
            .iter()
            .filter(|r| {
                matches!(
                    r.status,
                    agent_desk_core::workflow::WorkflowRunStatus::Running
                        | agent_desk_core::workflow::WorkflowRunStatus::WaitingCheckpoint
                        | agent_desk_core::workflow::WorkflowRunStatus::Paused
                )
            })
            .flat_map(|r| {
                [
                    r.project_name.trim().to_lowercase(),
                    r.workspace_path.trim().trim_end_matches('/').to_lowercase(),
                ]
            })
            .filter(|s| !s.is_empty())
            .collect();

        self.state.project_manager.busy = true;
        self.state.project_manager.confirm_clean_idle = false;
        self.state.project_manager.error = None;
        self.state.project_manager.notice = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let result = clean_idle_projects(
                        &store,
                        &paths,
                        &active_sessions,
                        &busy_projects,
                        now_epoch_ms(),
                    )
                    .map_err(|e| e.to_string())?;
                    if let Some(h) = &server {
                        for sid in &result.deleted_session_ids {
                            h.prune_deleted_session(sid);
                        }
                        h.broadcast_resync();
                    }
                    Ok::<_, String>(result)
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                view.state.project_manager.busy = false;
                match res {
                    Ok(result) => {
                        let msg = format!("Cleaned up {} idle item(s).", result.cleaned_count);
                        view.state.project_manager.notice = Some(msg.clone());
                        if view.state.active_modal != ActiveModal::ProjectManager {
                            view.state.editor_feedback = Some((true, msg));
                        }
                        view.trigger_background_reload(false, cx);
                    }
                    Err(err) => {
                        if view.state.active_modal != ActiveModal::ProjectManager {
                            view.state.editor_feedback = Some((false, err.clone()));
                        }
                        view.state.project_manager.error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn handle_save_default_workspace_dir(&mut self, cx: &mut Context<Self>) {
        let Some(store) = self.settings_store.clone() else {
            return;
        };
        let raw = self
            .state
            .project_manager
            .default_workspace_dir_draft
            .trim()
            .to_string();
        if raw.is_empty() {
            return;
        }
        let fs = self.resolve_project_fs();
        let allowed_roots = self.live_allowed_roots();
        let server = self.server_handle.clone();

        self.state.project_manager.busy = true;
        self.state.project_manager.error = None;
        self.state.project_manager.notice = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let dir = fs.validate_workspace_dir(&raw).map_err(|e| e.to_string())?;
                    ensure_within_roots(&dir, allowed_roots.as_deref())?;
                    let dir_str = dir.to_string_lossy().into_owned();
                    store
                        .set_default_workspace_dir(&dir_str)
                        .map_err(|e| e.to_string())?;
                    if let Some(h) = server {
                        h.broadcast_resync();
                    }
                    Ok::<_, String>(dir_str)
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                view.state.project_manager.busy = false;
                match res {
                    Ok(dir_str) => {
                        view.state.default_workspace_dir = dir_str.clone();
                        view.state.project_manager.default_workspace_dir_draft = dir_str.clone();
                        view.pm_default_ws_input.update(cx, |input, cx| {
                            input.restore_text(dir_str, cx);
                        });
                        view.state.project_manager.notice =
                            Some("Saved default workspace directory.".to_string());
                    }
                    Err(err) => {
                        view.state.project_manager.error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn handle_refresh_editors(&mut self, cx: &mut Context<Self>) {
        let Some(server) = self.server_handle.clone() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let snap = cx
                .background_executor()
                .spawn(async move { server.refresh_editors() })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.state.editors = snap;
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn handle_set_default_editor(&mut self, editor_id: String, cx: &mut Context<Self>) {
        let Some(server) = self.server_handle.clone() else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { server.set_default_editor(&editor_id) })
                .await;
            let _ = this.update(cx, |view, cx| {
                match res {
                    Ok(snap) => {
                        view.state.editors = snap;
                    }
                    Err(err) => {
                        view.state.project_manager.error = Some(err);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn handle_open_project_in_editor(
        &mut self,
        workspace_path: String,
        editor_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(server) = self.server_handle.clone() else {
            return;
        };
        let requested_id = editor_id.filter(|id| !id.trim().is_empty()).or_else(|| {
            ProjectManagerState::resolve_default_editor(&self.state.editors).map(|e| e.id.clone())
        });
        let Some(editor_id) = requested_id else {
            self.state.editor_feedback = Some((false, "No installed editors found.".to_string()));
            cx.notify();
            return;
        };
        let fs = self.resolve_project_fs();
        let allowed_roots = self.live_allowed_roots();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let dir = fs
                        .validate_import_dir(&workspace_path)
                        .map_err(|e| e.to_string())?;
                    ensure_within_roots(&dir, allowed_roots.as_deref())?;
                    server
                        .editors_manager()
                        .open(&editor_id, &dir, true, None)
                        .map(|info| format!("Opened in {}.", info.name))
                        .map_err(|e| e.to_string())
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                match res {
                    Ok(msg) => view.state.editor_feedback = Some((true, msg)),
                    Err(err) => view.state.editor_feedback = Some((false, err)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn handle_open_file_in_editor(
        &mut self,
        workspace_path: String,
        rel_path: String,
        line: Option<usize>,
        editor_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(server) = self.server_handle.clone() else {
            return;
        };
        let requested_id = editor_id.filter(|id| !id.trim().is_empty()).or_else(|| {
            ProjectManagerState::resolve_default_editor(&self.state.editors).map(|e| e.id.clone())
        });
        let Some(editor_id) = requested_id else {
            self.state.editor_feedback = Some((false, "No installed editors found.".to_string()));
            cx.notify();
            return;
        };
        let fs = self.resolve_project_fs();
        let allowed_roots = self.live_allowed_roots();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let clean_rel = validate_safe_rel_path(&rel_path)?;
                    let ws_dir = fs
                        .validate_import_dir(&workspace_path)
                        .map_err(|e| e.to_string())?;
                    ensure_within_roots(&ws_dir, allowed_roots.as_deref())?;
                    let target = std::fs::canonicalize(ws_dir.join(&clean_rel))
                        .map_err(|e| format!("File not found: {e}"))?;
                    if !target.starts_with(&ws_dir) {
                        return Err("File is outside the workspace directory.".to_string());
                    }
                    if fs.is_sensitive_path(&target) {
                        return Err("Opening sensitive files is not allowed.".to_string());
                    }
                    if !target.is_file() {
                        return Err("Target path is not a regular file.".to_string());
                    }
                    server
                        .editors_manager()
                        .open(&editor_id, &target, false, line)
                        .map(|info| format!("Opened {} in {}.", clean_rel, info.name))
                        .map_err(|e| e.to_string())
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                match res {
                    Ok(msg) => view.state.editor_feedback = Some((true, msg)),
                    Err(err) => view.state.editor_feedback = Some((false, err)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn handle_open_folder(&mut self, workspace_path: String, cx: &mut Context<Self>) {
        let Some(server) = self.server_handle.clone() else {
            return;
        };
        let fs = self.resolve_project_fs();
        let allowed_roots = self.live_allowed_roots();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let dir = fs
                        .validate_import_dir(&workspace_path)
                        .map_err(|e| e.to_string())?;
                    ensure_within_roots(&dir, allowed_roots.as_deref())?;
                    server
                        .editors_manager()
                        .open_folder(&dir)
                        .map(|()| "Opened folder in Finder.".to_string())
                        .map_err(|e| e.to_string())
                })
                .await;

            let _ = this.update(cx, |view, cx| {
                match res {
                    Ok(msg) => view.state.editor_feedback = Some((true, msg)),
                    Err(err) => view.state.editor_feedback = Some((false, err)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn render_project_manager_modal(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let pm = &self.state.project_manager;
        let tabs = [
            (ProjectManagerTab::ImportLocal, "Import Local"),
            (ProjectManagerTab::CreateLocal, "Create New"),
            (ProjectManagerTab::CloneGit, "Clone Git"),
            (ProjectManagerTab::ManageAndEditors, "Manage & Editors"),
        ];

        let mut tab_bar = div().flex().items_center().gap(px(6.0));
        for (tab, label) in tabs {
            let active = pm.active_tab == tab;
            tab_bar = tab_bar.child(
                div()
                    .id(SharedString::from(format!("pm-tab-{tab:?}")))
                    .px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(if active {
                        p.focus_ring
                    } else {
                        p.border_strong
                    })
                    .bg(if active {
                        crate::theme::status_tint_for_hex(0x2563eb, 0.200, p)
                    } else {
                        p.bg_raised
                    })
                    .cursor_pointer()
                    .text_xs()
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if active {
                        crate::theme::status_ink_for_hex(0xdbeafe, p)
                    } else {
                        p.text_secondary
                    })
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.state.project_manager.active_tab = tab;
                        this.state.project_manager.error = None;
                        this.state.project_manager.notice = None;
                        if tab == ProjectManagerTab::ImportLocal
                            && this.state.project_manager.browse_listing.is_none()
                        {
                            let p = this.state.project_manager.browse_path.clone();
                            this.load_project_browser_dir(Some(p), cx);
                        }
                        cx.notify();
                    }))
                    .child(label),
            );
        }

        let mut body = div().w_full().min_w_0().flex().flex_col().gap(px(10.0));

        if let Some(err) = &pm.error {
            body = body.child(
                div()
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.status_negative_border)
                    .bg(crate::theme::status_tint_for_hex(0xdc2626, 0.125, p))
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0xfca5a5, p))
                    .child(err.clone()),
            );
        }
        if let Some(notice) = &pm.notice {
            body = body.child(
                div()
                    .px(px(10.0))
                    .py(px(8.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.status_positive_border)
                    .bg(crate::theme::status_tint_for_hex(0x16a34a, 0.125, p))
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0x86efac, p))
                    .child(notice.clone()),
            );
        }

        match pm.active_tab {
            ProjectManagerTab::ImportLocal => {
                body = body.child(self.render_pm_import_tab(cx));
            }
            ProjectManagerTab::CreateLocal => {
                body = body.child(self.render_pm_create_tab(cx));
            }
            ProjectManagerTab::CloneGit => {
                body = body.child(self.render_pm_clone_tab(cx));
            }
            ProjectManagerTab::ManageAndEditors => {
                body = body.child(self.render_pm_manage_tab(cx));
            }
        }

        let body_scroll = div()
            .id("project-manager-scroll")
            .flex_1()
            .min_h(px(0.0))
            .max_h(px(460.0))
            .overflow_y_scroll()
            .overflow_x_hidden()
            .track_scroll(&self.project_manager_scroll)
            .child(body);

        div()
            .id("project-manager-dialog")
            .w(px(720.0))
            .max_w_full()
            .max_h(px(640.0))
            .p(px(18.0))
            .rounded(px(12.0))
            .border_1()
            .border_color(p.border_hairline)
            .bg(p.bg_card)
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text_primary)
                            .child("Projects & Editors"),
                    )
                    .child(
                        div()
                            .id("pm-close-btn")
                            .px(px(8.0))
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .bg(p.bg_hover)
                            .hover(|s| s.bg(p.bg_hover))
                            .cursor_pointer()
                            .text_xs()
                            .text_color(p.text_secondary)
                            .on_click(cx.listener(|this, _event, window, cx| {
                                this.close_active_modal(window, cx);
                            }))
                            .child("Close"),
                    ),
            )
            .child(tab_bar)
            .child(body_scroll)
    }

    fn render_pm_import_tab(&self, cx: &mut Context<Self>) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let pm = &self.state.project_manager;
        let listing = pm.browse_listing.as_ref();
        let parent = listing.map(|l| l.parent.clone()).unwrap_or_default();
        let has_parent = !parent.is_empty();
        let current = listing.map(|l| l.path.clone()).unwrap_or_default();

        let mut wrap = div().flex().flex_col().gap(px(8.0));
        let mut bar = div().flex().items_center().gap(px(6.0));
        bar = bar
            .child(
                div()
                    .id("pm-browse-up-btn")
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .bg(p.bg_hover)
                    .when(has_parent, |el| {
                        let up_target = parent.clone();
                        el.hover(|s| s.bg(p.bg_hover))
                            .cursor_pointer()
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                this.load_project_browser_dir(Some(up_target.clone()), cx);
                            }))
                    })
                    .text_xs()
                    .text_color(if has_parent {
                        p.text_secondary
                    } else {
                        p.text_muted
                    })
                    .child("↑ Up"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .truncate()
                    .font_family("Menlo")
                    .text_xs()
                    .text_color(p.text_muted)
                    .child(if current.is_empty() {
                        "Loading...".to_string()
                    } else {
                        current.clone()
                    }),
            );
        if listing.is_some_and(|l| !l.parent.is_empty() && !l.path.is_empty()) {
            let import_cur = current.clone();
            bar = bar.child(
                div()
                    .id("pm-import-current-btn")
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .bg(p.btn_primary_bg)
                    .hover(|s| s.bg(p.btn_primary_hover))
                    .cursor_pointer()
                    .text_xs()
                    .text_color(p.btn_primary_ink)
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.handle_import_local_project(import_cur.clone(), cx);
                    }))
                    .child("Import This Folder"),
            );
        }
        wrap = wrap.child(bar);

        if let Some(err) = &pm.browse_error {
            wrap = wrap.child(
                div()
                    .text_xs()
                    .text_color(crate::theme::status_ink_for_hex(0xf87171, p))
                    .child(err.clone()),
            );
        }

        if pm.browse_loading && listing.is_none() {
            return wrap.child(
                div()
                    .text_xs()
                    .text_color(p.text_muted)
                    .child("Browsing directory..."),
            );
        }

        if let Some(listing) = listing {
            if listing.entries.is_empty() {
                wrap = wrap.child(
                    div()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child("No subdirectories."),
                );
            } else {
                for (idx, entry) in listing.entries.iter().enumerate() {
                    let browse_path = entry.path.clone();
                    let import_path = entry.path.clone();
                    let mut row = div()
                        .px(px(10.0))
                        .py(px(7.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(p.border_hairline)
                        .bg(p.bg_raised)
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .id(SharedString::from(format!("pm-dir-open-{idx}")))
                                .flex_1()
                                .min_w(px(0.0))
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .on_click(cx.listener(move |this, _event, _window, cx| {
                                    this.load_project_browser_dir(Some(browse_path.clone()), cx);
                                }))
                                .child(
                                    div()
                                        .truncate()
                                        .text_xs()
                                        .text_color(p.text_primary)
                                        .child(format!("📁 {}", entry.name)),
                                )
                                .when(entry.is_git_repo, |el| {
                                    el.child(
                                        div()
                                            .px(px(5.0))
                                            .py(px(1.0))
                                            .rounded(px(4.0))
                                            .bg(p.bg_hover)
                                            .text_size(px(10.0))
                                            .text_color(crate::theme::status_ink_for_hex(
                                                0x93c5fd, p,
                                            ))
                                            .child("git"),
                                    )
                                }),
                        );
                    row = row.child(
                        div()
                            .id(SharedString::from(format!("pm-dir-import-{idx}")))
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(5.0))
                            .bg(if entry.imported {
                                p.bg_hover
                            } else {
                                p.btn_primary_bg
                            })
                            .when(!entry.imported && !pm.busy, |el| {
                                el.hover(|s| s.bg(p.btn_primary_hover))
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _event, _window, cx| {
                                        this.handle_import_local_project(import_path.clone(), cx);
                                    }))
                            })
                            .text_xs()
                            .text_color(if entry.imported {
                                p.text_muted
                            } else {
                                p.btn_primary_ink
                            })
                            .child(if entry.imported { "Added" } else { "Import" }),
                    );
                    wrap = wrap.child(row);
                }
            }
        }
        wrap
    }

    fn render_pm_create_tab(&self, cx: &mut Context<Self>) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let pm = &self.state.project_manager;
        let can_submit = pm.can_submit_create();
        let preview = pm.create_target_preview();
        let init_git = pm.create_init_git;

        div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .text_xs()
                    .text_color(p.text_muted)
                    .child("Project Name"),
            )
            .child(self.pm_create_name_input.clone())
            .child(
                div()
                    .text_xs()
                    .text_color(p.text_muted)
                    .child("Parent Directory"),
            )
            .child(self.pm_create_parent_input.clone())
            .when(!preview.is_empty(), |el| {
                el.child(
                    div()
                        .font_family("Menlo")
                        .text_xs()
                        .text_color(p.text_muted)
                        .child(format!("Destination: {preview}")),
                )
            })
            .child(
                div()
                    .id("pm-create-init-git-toggle")
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.border_strong)
                    .bg(p.bg_raised)
                    .cursor_pointer()
                    .text_xs()
                    .text_color(p.text_secondary)
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.state.project_manager.create_init_git =
                            !this.state.project_manager.create_init_git;
                        cx.notify();
                    }))
                    .child(if init_git {
                        "☑ Initialize Git repository (git init)"
                    } else {
                        "☐ Initialize Git repository (git init)"
                    }),
            )
            .child(
                div().flex().child(
                    div()
                        .id("pm-create-submit-btn")
                        .px(px(12.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .bg(if can_submit {
                            p.btn_primary_bg
                        } else {
                            p.bg_hover
                        })
                        .when(can_submit, |el| {
                            el.hover(|s| s.bg(p.btn_primary_hover))
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.handle_create_local_project(cx);
                                }))
                        })
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if can_submit {
                            p.btn_primary_ink
                        } else {
                            p.text_muted
                        })
                        .child(if pm.busy {
                            "Creating..."
                        } else {
                            "Create Project"
                        }),
                ),
            )
    }

    fn render_pm_clone_tab(&self, cx: &mut Context<Self>) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let pm = &self.state.project_manager;
        let can_submit = pm.can_submit_clone();
        let preview = pm.clone_target_preview();

        let mut wrap =
            div()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .child(
                    div()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child("Git URL (HTTPS / SSH)"),
                )
                .child(self.pm_clone_url_input.clone())
                .child(
                    div()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child("Parent Directory"),
                )
                .child(self.pm_clone_parent_input.clone())
                .child(
                    div()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child("Folder name (optional — inferred from repo if empty)"),
                )
                .child(self.pm_clone_folder_input.clone())
                .when(!preview.is_empty(), |el| {
                    el.child(
                        div()
                            .font_family("Menlo")
                            .text_xs()
                            .text_color(p.text_muted)
                            .child(format!("Destination: {preview}")),
                    )
                })
                .when(!self.state.gitforge.accounts.is_empty(), |el| {
                    let selected_id = self.state.project_manager.clone_account_id.clone();
                    let mut acc_row = div().flex().flex_wrap().gap(px(6.0)).child(
                        div()
                            .id("pm-clone-acc-none")
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(5.0))
                            .border_1()
                            .border_color(if selected_id.is_none() {
                                p.focus_ring
                            } else {
                                p.border_strong
                            })
                            .bg(if selected_id.is_none() {
                                crate::theme::status_tint_for_hex(0x3b82f6, 0.133, p)
                            } else {
                                p.bg_raised
                            })
                            .text_xs()
                            .text_color(p.text_secondary)
                            .cursor_pointer()
                            .child("None")
                            .on_click(cx.listener(|this, _e, _w, cx| {
                                this.state.project_manager.clone_account_id = None;
                                cx.notify();
                            })),
                    );
                    for acc in &self.state.gitforge.accounts {
                        let aid = acc.id.clone();
                        let active = selected_id.as_deref() == Some(acc.id.as_str());
                        acc_row = acc_row.child(
                            div()
                                .id(SharedString::from(format!("pm-clone-acc-{}", acc.id)))
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(5.0))
                                .border_1()
                                .border_color(if active {
                                    p.focus_ring
                                } else {
                                    p.border_strong
                                })
                                .bg(if active {
                                    crate::theme::status_tint_for_hex(0x3b82f6, 0.133, p)
                                } else {
                                    p.bg_raised
                                })
                                .text_xs()
                                .text_color(p.text_secondary)
                                .cursor_pointer()
                                .child(format!("{} · {}", acc.provider.display_name(), acc.label))
                                .on_click(cx.listener(move |this, _e, _w, cx| {
                                    this.state.project_manager.clone_account_id = Some(aid.clone());
                                    cx.notify();
                                })),
                        );
                    }
                    el.child(
                        div()
                            .text_xs()
                            .text_color(p.text_muted)
                            .child("Saved Git account (uses server-side PAT)"),
                    )
                    .child(acc_row)
                })
                .child(div().text_xs().text_color(p.text_muted).child(
                    "One-time Access Token / PAT (kept in memory only, never written to disk)",
                ))
                .child(self.pm_clone_token_input.clone())
                .child(
                    div().flex().child(
                        div()
                            .id("pm-clone-submit-btn")
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded(px(6.0))
                            .bg(if can_submit {
                                p.btn_primary_bg
                            } else {
                                p.bg_hover
                            })
                            .when(can_submit, |el| {
                                el.hover(|s| s.bg(p.btn_primary_hover))
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _event, _window, cx| {
                                        this.handle_start_clone_project(cx);
                                    }))
                            })
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if can_submit {
                                p.btn_primary_ink
                            } else {
                                p.text_muted
                            })
                            .child(if pm.busy {
                                "Starting..."
                            } else {
                                "Start Clone"
                            }),
                    ),
                );

        if !self.state.project_clone_jobs.is_empty() {
            let mut jobs_box = div().mt(px(6.0)).flex().flex_col().gap(px(5.0)).child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.text_secondary)
                    .child("Clone Status"),
            );
            for job in &self.state.project_clone_jobs {
                let (st_text, st_color) = match job.status {
                    ProjectCloneStatus::Cloning => ("Cloning...", 0x93c5fd),
                    ProjectCloneStatus::Done => ("Done", 0x86efac),
                    ProjectCloneStatus::Failed => ("Error", 0xf87171),
                };
                jobs_box = jobs_box.child(
                    div()
                        .px(px(10.0))
                        .py(px(6.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(p.border_hairline)
                        .bg(p.bg_raised)
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.text_primary)
                                        .child(job.remote_full_name.clone()),
                                )
                                .child(
                                    div()
                                        .truncate()
                                        .font_family("Menlo")
                                        .text_size(px(10.0))
                                        .text_color(p.text_muted)
                                        .child(job.target_path.clone()),
                                )
                                .when(!job.error.is_empty(), |el| {
                                    el.child(
                                        div()
                                            .text_size(px(11.0))
                                            .text_color(crate::theme::status_ink_for_hex(
                                                0xfca5a5, p,
                                            ))
                                            .child(job.error.clone()),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(st_color))
                                .child(st_text),
                        ),
                );
            }
            wrap = wrap.child(jobs_box);
        }

        wrap
    }

    fn render_pm_manage_tab(&self, cx: &mut Context<Self>) -> Div {
        let p = crate::theme::palette(self.state.theme.scheme, self.state.theme.mode);
        let pm = &self.state.project_manager;
        let editors = &self.state.editors;
        let mut wrap = div().flex().flex_col().gap(px(12.0));

        // Default workspace dir
        wrap = wrap.child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child("Default Workspace Directory"),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .child(div().flex_1().child(self.pm_default_ws_input.clone()))
                        .child(
                            div()
                                .id("pm-save-default-ws-btn")
                                .px(px(10.0))
                                .py(px(6.0))
                                .rounded(px(6.0))
                                .bg(p.bg_hover)
                                .hover(|s| s.bg(p.bg_hover))
                                .cursor_pointer()
                                .text_xs()
                                .text_color(p.text_secondary)
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.handle_save_default_workspace_dir(cx);
                                }))
                                .child("Save"),
                        ),
                ),
        );

        // Editors selector + refresh
        let mut ed_row = div().flex().flex_wrap().items_center().gap(px(6.0));
        for ed in &editors.editors {
            let is_def = editors.default_editor == ed.id;
            let ed_id = ed.id.clone();
            ed_row = ed_row.child(
                div()
                    .id(SharedString::from(format!("pm-ed-{}", ed.id)))
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(if is_def {
                        p.focus_ring
                    } else {
                        p.border_strong
                    })
                    .bg(if is_def {
                        crate::theme::status_tint_for_hex(0x2563eb, 0.200, p)
                    } else {
                        p.bg_raised
                    })
                    .cursor_pointer()
                    .text_xs()
                    .text_color(if is_def {
                        crate::theme::status_ink_for_hex(0xdbeafe, p)
                    } else {
                        p.text_secondary
                    })
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.handle_set_default_editor(ed_id.clone(), cx);
                    }))
                    .child(if is_def {
                        format!("{} (default)", ed.name)
                    } else {
                        ed.name.clone()
                    }),
            );
        }
        wrap = wrap.child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .text_color(p.text_muted)
                                .child(format!("Installed Editors ({})", editors.editors.len())),
                        )
                        .child(
                            div()
                                .id("pm-refresh-editors-btn")
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(5.0))
                                .bg(p.bg_hover)
                                .hover(|s| s.bg(p.bg_hover))
                                .cursor_pointer()
                                .text_xs()
                                .text_color(p.text_secondary)
                                .on_click(cx.listener(|this, _event, _window, cx| {
                                    this.handle_refresh_editors(cx);
                                }))
                                .child("↻ Rescan"),
                        ),
                )
                .child(if editors.editors.is_empty() {
                    div()
                        .text_xs()
                        .text_color(p.text_muted)
                        .child("No supported editors detected.")
                } else {
                    ed_row
                }),
        );

        // Registered / inferred projects + Clean idle
        let mut header = div().flex().items_center().justify_between().child(
            div()
                .text_xs()
                .text_color(p.text_muted)
                .child(format!("Projects ({})", self.state.snapshot.projects.len())),
        );
        if pm.confirm_clean_idle {
            header = header.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .id("pm-clean-idle-confirm-btn")
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(5.0))
                            .bg(p.status_negative)
                            .cursor_pointer()
                            .text_xs()
                            .text_color(p.btn_primary_ink)
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.handle_clean_idle_projects(cx);
                            }))
                            .child("Confirm Cleanup"),
                    )
                    .child(
                        div()
                            .id("pm-clean-idle-cancel-btn")
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(5.0))
                            .bg(p.bg_hover)
                            .cursor_pointer()
                            .text_xs()
                            .text_color(p.text_secondary)
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.state.project_manager.confirm_clean_idle = false;
                                cx.notify();
                            }))
                            .child("Cancel"),
                    ),
            );
        } else {
            header = header.child(
                div()
                    .id("pm-clean-idle-btn")
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(5.0))
                    .bg(p.bg_hover)
                    .hover(|s| s.bg(p.bg_hover))
                    .cursor_pointer()
                    .text_xs()
                    .text_color(p.text_secondary)
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.state.project_manager.confirm_clean_idle = true;
                        cx.notify();
                    }))
                    .child("Clean Up Idle"),
            );
        }

        let mut list = div().flex().flex_col().gap(px(5.0));
        for (idx, proj) in self.state.snapshot.projects.iter().enumerate() {
            let is_registered = !proj.id.starts_with("inferred:") && !proj.id.is_empty();
            let proj_path = proj.path.clone();
            let proj_name = proj.name.clone();
            let proj_id = proj.id.clone();
            let is_confirming = pm
                .confirm_hide_project
                .as_ref()
                .is_some_and(|t| t.name == proj.name && t.path == proj.path);

            let mut actions = div().flex().items_center().gap(px(5.0)).flex_shrink_0();
            if !proj.path.is_empty() && !editors.editors.is_empty() {
                let p_ed = proj_path.clone();
                actions = actions.child(
                    div()
                        .id(SharedString::from(format!("pm-proj-editor-{idx}")))
                        .px(px(7.0))
                        .py(px(3.0))
                        .rounded(px(5.0))
                        .bg(p.bg_hover)
                        .hover(|s| s.bg(p.bg_hover))
                        .cursor_pointer()
                        .text_size(px(11.0))
                        .text_color(p.text_secondary)
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.handle_open_project_in_editor(p_ed.clone(), None, cx);
                        }))
                        .child("Editor"),
                );
            }
            if !proj.path.is_empty() {
                let p_fd = proj_path.clone();
                actions = actions.child(
                    div()
                        .id(SharedString::from(format!("pm-proj-finder-{idx}")))
                        .px(px(7.0))
                        .py(px(3.0))
                        .rounded(px(5.0))
                        .bg(p.bg_hover)
                        .hover(|s| s.bg(p.bg_hover))
                        .cursor_pointer()
                        .text_size(px(11.0))
                        .text_color(p.text_secondary)
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.handle_open_folder(p_fd.clone(), cx);
                        }))
                        .child("Finder"),
                );
            }
            if is_registered {
                let pid = proj_id.clone();
                actions = actions.child(
                    div()
                        .id(SharedString::from(format!("pm-proj-unreg-{idx}")))
                        .px(px(7.0))
                        .py(px(3.0))
                        .rounded(px(5.0))
                        .bg(p.bg_hover)
                        .hover(|s| s.bg(p.bg_hover))
                        .cursor_pointer()
                        .text_size(px(11.0))
                        .text_color(crate::theme::status_ink_for_hex(0xfcd34d, p))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.handle_unregister_project(pid.clone(), cx);
                        }))
                        .child("Unregister"),
                );
            }
            if is_confirming {
                let hn = proj_name.clone();
                let hp = proj_path.clone();
                actions = actions
                    .child(
                        div()
                            .id(SharedString::from(format!("pm-proj-hide-confirm-{idx}")))
                            .px(px(7.0))
                            .py(px(3.0))
                            .rounded(px(5.0))
                            .bg(p.status_negative)
                            .cursor_pointer()
                            .text_size(px(11.0))
                            .text_color(p.btn_primary_ink)
                            .on_click(cx.listener(move |this, _event, _window, cx| {
                                this.handle_hide_project(hn.clone(), hp.clone(), cx);
                            }))
                            .child("Confirm Hide"),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("pm-proj-hide-cancel-{idx}")))
                            .px(px(7.0))
                            .py(px(3.0))
                            .rounded(px(5.0))
                            .bg(p.bg_hover)
                            .cursor_pointer()
                            .text_size(px(11.0))
                            .text_color(p.text_secondary)
                            .on_click(cx.listener(|this, _event, _window, cx| {
                                this.state.project_manager.confirm_hide_project = None;
                                cx.notify();
                            }))
                            .child("Cancel"),
                    );
            } else {
                let target = ProjectDeleteTarget {
                    name: proj_name,
                    path: proj_path,
                    project_id: is_registered.then_some(proj_id),
                };
                actions = actions.child(
                    div()
                        .id(SharedString::from(format!("pm-proj-hide-{idx}")))
                        .px(px(7.0))
                        .py(px(3.0))
                        .rounded(px(5.0))
                        .bg(p.bg_hover)
                        .hover(|s| s.bg(p.bg_hover))
                        .cursor_pointer()
                        .text_size(px(11.0))
                        .text_color(crate::theme::status_ink_for_hex(0xf87171, p))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            this.state.project_manager.confirm_hide_project = Some(target.clone());
                            cx.notify();
                        }))
                        .child("Hide"),
                );
            }

            list = list.child(
                div()
                    .px(px(10.0))
                    .py(px(7.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(p.border_hairline)
                    .bg(p.bg_raised)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .truncate()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(p.text_primary)
                                    .child(proj.name.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .font_family("Menlo")
                                    .text_size(px(10.0))
                                    .text_color(p.text_muted)
                                    .child(proj.path.clone()),
                            ),
                    )
                    .child(actions),
            );
        }
        wrap = wrap.child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .child(header)
                .child(list),
        );

        // Hidden projects restore
        if !self.state.hidden_projects.is_empty() {
            let mut hidden_box = div().flex().flex_col().gap(px(5.0)).child(
                div().text_xs().text_color(p.text_muted).child(format!(
                    "Hidden Projects ({})",
                    self.state.hidden_projects.len()
                )),
            );
            for (idx, key) in self.state.hidden_projects.iter().enumerate() {
                let restore_key = key.clone();
                hidden_box = hidden_box.child(
                    div()
                        .px(px(10.0))
                        .py(px(5.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(p.border_hairline)
                        .bg(p.bg_raised)
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .truncate()
                                .font_family("Menlo")
                                .text_xs()
                                .text_color(p.text_muted)
                                .child(key.clone()),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("pm-unhide-{idx}")))
                                .px(px(8.0))
                                .py(px(3.0))
                                .rounded(px(5.0))
                                .bg(p.bg_hover)
                                .hover(|s| s.bg(p.bg_hover))
                                .cursor_pointer()
                                .text_xs()
                                .text_color(crate::theme::status_ink_for_hex(0x93c5fd, p))
                                .on_click(cx.listener(move |this, _event, _window, cx| {
                                    this.handle_unhide_project(restore_key.clone(), cx);
                                }))
                                .child("Restore"),
                        ),
                );
            }
            wrap = wrap.child(hidden_box);
        }

        wrap
    }
}

fn now_epoch_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}
