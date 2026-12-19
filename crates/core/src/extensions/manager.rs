use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::extensions::mcp_probe::{
    DEFAULT_MCP_PROBE_TIMEOUT, McpHttpTransport, UnavailableMcpHttpTransport, probe_mcp_server,
};
use crate::extensions::mcp_sync::{
    discover_external_mcp_raw, discover_external_mcp_servers, parse_mcp_import_json,
    sync_mcp_servers_for_scope,
};
use crate::extensions::models::{
    CustomSubagent, ExtensionModelBinding, ExtensionModelMode, ExtensionScope,
    ExtensionSkillRecord, ExtensionSyncTargets, ExtensionsError, ExtensionsSnapshot,
    ExtensionsSummary, ImportExternalSubagentInput, MCPImportExternalInput, MCPImportJSONInput,
    MCPImportJSONResult, MCPServerInput, MCPServerPublic, MCPServerRecord, MCPTestDraftInput,
    MCPTestResult, MCPTestSummary, ManagedSkillOverlay, SecretKVInput, SkillContentResult,
    SkillCreateInput, SkillDuplicateInput, SkillOverlayInput, SkillUpdateInput, SubagentInput,
    is_likely_secret_key, sanitize_mcp_server_public, validate_mcp_server_name,
    validate_model_binding, validate_subagent_handle,
};
use crate::extensions::skills::{
    create_skill, delete_skill, discover_extension_skills, duplicate_skill, read_skill_content,
    resolve_project_scope, update_skill, update_skill_overlay,
};
use crate::extensions::store::ExtensionsStore;
use crate::extensions::subagents::{
    cleanup_subagent_sync, discover_external_subagents, sync_subagent,
};
use crate::models::{AgentType, Project};
use crate::skills::SkillInfo;

/// Callback notified whenever persisted extensions change.
pub trait ExtensionsNotifier: Send + Sync {
    fn on_extensions_changed(&self, skills_changed: bool);
}

/// Default no-op notifier used in standalone tests.
pub struct NoopExtensionsNotifier;

impl ExtensionsNotifier for NoopExtensionsNotifier {
    fn on_extensions_changed(&self, _skills_changed: bool) {}
}

pub type ProjectsProvider = Arc<dyn Fn() -> Vec<Project> + Send + Sync>;
pub type WorkspaceRootsProvider = Arc<dyn Fn() -> Vec<PathBuf> + Send + Sync>;

/// Coordinates SQLite overlay persistence, CLI sync adapters, disk discovery, and MCP probing.
pub struct ExtensionsManager {
    mu: Mutex<()>,
    store: ExtensionsStore,
    home_dir: PathBuf,
    projects_provider: ProjectsProvider,
    workspace_roots_provider: WorkspaceRootsProvider,
    http_transport: Arc<dyn McpHttpTransport>,
    notifier: Arc<dyn ExtensionsNotifier>,
}

impl ExtensionsManager {
    pub fn new(
        store: ExtensionsStore,
        home_dir: PathBuf,
        projects_provider: ProjectsProvider,
        workspace_roots_provider: WorkspaceRootsProvider,
        http_transport: Option<Arc<dyn McpHttpTransport>>,
        notifier: Option<Arc<dyn ExtensionsNotifier>>,
    ) -> Self {
        Self {
            mu: Mutex::new(()),
            store,
            home_dir,
            projects_provider,
            workspace_roots_provider,
            http_transport: http_transport.unwrap_or_else(|| Arc::new(UnavailableMcpHttpTransport)),
            notifier: notifier.unwrap_or_else(|| Arc::new(NoopExtensionsNotifier)),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ()> {
        match self.mu.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn projects(&self) -> Vec<Project> {
        (self.projects_provider)()
    }

    fn workspace_roots(&self) -> Vec<PathBuf> {
        (self.workspace_roots_provider)()
    }

    fn notify(&self, skills_changed: bool) {
        self.notifier.on_extensions_changed(skills_changed);
    }

    fn build_snapshot_locked(&self) -> ExtensionsSnapshot {
        let projects = self.projects();
        let roots = self.workspace_roots();
        let subagents = self.store.list_subagents().unwrap_or_default();
        let skills = discover_extension_skills(&self.store, &self.home_dir, &projects, &roots);
        let mcp_servers = self
            .store
            .list_mcp_servers()
            .unwrap_or_default()
            .iter()
            .map(sanitize_mcp_server_public)
            .collect();
        let external_subagents =
            discover_external_subagents(&self.store, &self.home_dir, &projects);
        let external_mcp_servers =
            discover_external_mcp_servers(&self.store, &self.home_dir, &projects);
        ExtensionsSnapshot {
            subagents,
            skills,
            mcp_servers,
            external_subagents,
            external_mcp_servers,
        }
    }

    pub fn snapshot(&self) -> ExtensionsSnapshot {
        let _g = self.lock();
        self.build_snapshot_locked()
    }

    pub fn summary(&self) -> ExtensionsSummary {
        let _g = self.lock();
        let projects = self.projects();
        let subagents = self.store.list_subagents().unwrap_or_default();
        let skill_overlays = self.store.list_skill_overlays().unwrap_or_default();
        let mcp_count = self.store.list_mcp_servers().unwrap_or_default().len();
        let external_sub =
            discover_external_subagents(&self.store, &self.home_dir, &projects).len();
        let external_mcp =
            discover_external_mcp_servers(&self.store, &self.home_dir, &projects).len();
        ExtensionsSummary {
            subagents,
            skill_overlays,
            mcp_count,
            external_count: external_sub.saturating_add(external_mcp),
        }
    }

    pub fn rescan(&self) -> ExtensionsSnapshot {
        let snap = {
            let _g = self.lock();
            self.build_snapshot_locked()
        };
        self.notify(true);
        snap
    }

    /// Attaches resolved [`ExtensionModelBinding`] overlays onto discovered [`SkillInfo`] entries.
    pub fn attach_skill_model_bindings(&self, skills: &mut [SkillInfo]) {
        let overlays = self.store.list_skill_overlays().unwrap_or_default();
        if overlays.is_empty() {
            return;
        }
        for skill in skills.iter_mut() {
            if let Some(ov) = find_skill_overlay(&overlays, skill)
                && ov.model_binding.mode != ExtensionModelMode::Inherit
            {
                skill.model_binding = Some(ov.model_binding.clone());
            } else {
                skill.model_binding = None;
            }
        }
    }

    // --- Subagents ---

    pub fn create_subagent(&self, input: SubagentInput) -> Result<CustomSubagent, ExtensionsError> {
        let res = {
            let _g = self.lock();
            self.create_subagent_locked(input)?
        };
        self.notify(false);
        Ok(res)
    }

    fn create_subagent_locked(
        &self,
        input: SubagentInput,
    ) -> Result<CustomSubagent, ExtensionsError> {
        let handle = validate_subagent_handle(&input.handle)?;
        let projects = self.projects();
        let (project_id, workspace_path) = resolve_project_scope(
            &projects,
            input.scope,
            &input.project_id,
            &input.workspace_path,
        )?;
        let perm = normalize_permission_mode(&input.permission_mode)?;
        validate_model_binding(&input.model_binding)?;
        let targets = input
            .sync_targets
            .unwrap_or_else(|| ExtensionSyncTargets::for_scope(input.scope, false));
        let name = if input.name.trim().is_empty() {
            handle.clone()
        } else {
            input.name.trim().to_string()
        };

        let created = self.store.upsert_subagent(CustomSubagent {
            handle,
            name,
            description: input.description,
            instructions: input.instructions,
            permission_mode: perm,
            skill_names: input.skill_names,
            model_binding: input.model_binding,
            scope: input.scope,
            project_id,
            workspace_path,
            sync_targets: targets,
            ..Default::default()
        })?;
        let status = sync_subagent(
            &self.store,
            &self.home_dir,
            &created,
            None,
            input.force_adopt,
        )?;
        let mut updated = created;
        updated.sync_status = status;
        self.store.upsert_subagent(updated)
    }

    pub fn update_subagent(
        &self,
        id: &str,
        input: SubagentInput,
    ) -> Result<CustomSubagent, ExtensionsError> {
        let res = {
            let _g = self.lock();
            let prev = self
                .store
                .get_subagent(id)?
                .ok_or_else(|| ExtensionsError::NotFound(format!("subagent \"{id}\" not found")))?;
            let handle = validate_subagent_handle(&input.handle)?;
            let projects = self.projects();
            let (project_id, workspace_path) = resolve_project_scope(
                &projects,
                input.scope,
                &input.project_id,
                &input.workspace_path,
            )?;
            let perm = normalize_permission_mode(&input.permission_mode)?;
            validate_model_binding(&input.model_binding)?;
            let targets = input.sync_targets.unwrap_or(prev.sync_targets);
            let name = if input.name.trim().is_empty() {
                handle.clone()
            } else {
                input.name.trim().to_string()
            };

            let mut next = prev.clone();
            next.handle = handle;
            next.name = name;
            next.description = input.description;
            next.instructions = input.instructions;
            next.permission_mode = perm;
            next.skill_names = input.skill_names;
            next.model_binding = input.model_binding;
            next.scope = input.scope;
            next.project_id = project_id;
            next.workspace_path = workspace_path;
            next.sync_targets = targets;

            let saved = self.store.upsert_subagent(next)?;
            let status = sync_subagent(
                &self.store,
                &self.home_dir,
                &saved,
                Some(&prev),
                input.force_adopt,
            )?;
            let mut final_rec = saved;
            final_rec.sync_status = status;
            self.store.upsert_subagent(final_rec)?
        };
        self.notify(false);
        Ok(res)
    }

    pub fn delete_subagent(&self, id: &str) -> Result<(), ExtensionsError> {
        {
            let _g = self.lock();
            let prev = self
                .store
                .get_subagent(id)?
                .ok_or_else(|| ExtensionsError::NotFound(format!("subagent \"{id}\" not found")))?;
            cleanup_subagent_sync(&self.store, &self.home_dir, &prev);
            self.store.delete_subagent(id)?;
        }
        self.notify(false);
        Ok(())
    }

    pub fn sync_subagent_by_id(
        &self,
        id: &str,
        force_adopt: bool,
    ) -> Result<CustomSubagent, ExtensionsError> {
        let res = {
            let _g = self.lock();
            let mut sub = self
                .store
                .get_subagent(id)?
                .ok_or_else(|| ExtensionsError::NotFound(format!("subagent \"{id}\" not found")))?;
            let status = sync_subagent(&self.store, &self.home_dir, &sub, None, force_adopt)?;
            sub.sync_status = status;
            self.store.upsert_subagent(sub)?
        };
        self.notify(false);
        Ok(res)
    }

    pub fn import_external_subagent(
        &self,
        input: ImportExternalSubagentInput,
    ) -> Result<CustomSubagent, ExtensionsError> {
        let res = {
            let _g = self.lock();
            let projects = self.projects();
            let external = discover_external_subagents(&self.store, &self.home_dir, &projects);
            let want_id = if !input.id.trim().is_empty() {
                input.id.trim()
            } else {
                input.external_id.trim()
            };
            let matched = external
                .into_iter()
                .find(|item| {
                    (!want_id.is_empty() && item.id == want_id)
                        || (!input.source_path.trim().is_empty()
                            && item.source_path == input.source_path.trim())
                })
                .ok_or_else(|| {
                    ExtensionsError::NotFound("external subagent not found".to_string())
                })?;

            let handle = if input.handle.trim().is_empty() {
                matched.handle.clone()
            } else {
                input.handle.clone()
            };
            let name = if input.name.trim().is_empty() {
                matched.name.clone()
            } else {
                input.name.clone()
            };
            let perm = if input.permission_mode.trim().is_empty() {
                matched.permission_mode.clone()
            } else {
                input.permission_mode.clone()
            };
            let model_binding = input.model_binding.unwrap_or_else(|| {
                if !matched.model.trim().is_empty()
                    && crate::extensions::models::is_supported_extension_agent(&matched.source_cli)
                {
                    let mut m = HashMap::new();
                    m.insert(matched.source_cli.clone(), matched.model.clone());
                    ExtensionModelBinding {
                        mode: ExtensionModelMode::PerAgent,
                        models_by_agent: m,
                        ..Default::default()
                    }
                } else {
                    ExtensionModelBinding::default()
                }
            });

            self.create_subagent_locked(SubagentInput {
                handle,
                name,
                description: matched.description,
                instructions: matched.instructions,
                permission_mode: perm,
                skill_names: matched.skill_names,
                model_binding,
                scope: matched.scope,
                project_id: matched.project_id,
                workspace_path: matched.workspace_path,
                sync_targets: input.sync_targets,
                force_adopt: input.force_adopt.unwrap_or(true),
            })?
        };
        self.notify(false);
        Ok(res)
    }

    // --- Skills ---

    pub fn read_skill_content(
        &self,
        skill_path: &str,
    ) -> Result<SkillContentResult, ExtensionsError> {
        let _g = self.lock();
        let projects = self.projects();
        let roots = self.workspace_roots();
        let (_, all_roots) = crate::extensions::skills::collect_workspace_roots(&projects, &roots);
        read_skill_content(&self.home_dir, &all_roots, skill_path)
    }

    pub fn create_skill(
        &self,
        input: SkillCreateInput,
    ) -> Result<ExtensionSkillRecord, ExtensionsError> {
        let res = {
            let _g = self.lock();
            let projects = self.projects();
            create_skill(&self.store, &self.home_dir, &projects, &input)?
        };
        self.notify(true);
        Ok(res)
    }

    pub fn update_skill(
        &self,
        input: SkillUpdateInput,
    ) -> Result<ExtensionSkillRecord, ExtensionsError> {
        let res = {
            let _g = self.lock();
            let projects = self.projects();
            let roots = self.workspace_roots();
            update_skill(&self.store, &self.home_dir, &projects, &roots, &input)?
        };
        self.notify(true);
        Ok(res)
    }

    pub fn update_skill_overlay(
        &self,
        input: SkillOverlayInput,
    ) -> Result<ManagedSkillOverlay, ExtensionsError> {
        let res = {
            let _g = self.lock();
            let projects = self.projects();
            update_skill_overlay(&self.store, &self.home_dir, &projects, &input)?
        };
        self.notify(true);
        Ok(res)
    }

    pub fn delete_skill(&self, skill_path: &str) -> Result<(), ExtensionsError> {
        {
            let _g = self.lock();
            let projects = self.projects();
            let roots = self.workspace_roots();
            delete_skill(&self.store, &self.home_dir, &projects, &roots, skill_path)?;
        }
        self.notify(true);
        Ok(())
    }

    pub fn duplicate_skill(
        &self,
        input: SkillDuplicateInput,
    ) -> Result<ExtensionSkillRecord, ExtensionsError> {
        let res = {
            let _g = self.lock();
            let projects = self.projects();
            let roots = self.workspace_roots();
            duplicate_skill(&self.store, &self.home_dir, &projects, &roots, &input)?
        };
        self.notify(true);
        Ok(res)
    }

    // --- MCP Servers ---

    pub fn create_mcp_server(
        &self,
        input: MCPServerInput,
    ) -> Result<MCPServerPublic, ExtensionsError> {
        let res = {
            let _g = self.lock();
            let rec = self.build_mcp_record_locked(None, &input)?;
            let created = self.store.upsert_mcp_server(rec)?;
            self.reconcile_mcp_scope_locked(
                created.scope,
                &created.workspace_path,
                if input.force_adopt { &created.id } else { "" },
                input.force_adopt_cli.as_ref(),
            );
            let final_rec = self.store.get_mcp_server(&created.id)?.unwrap_or(created);
            sanitize_mcp_server_public(&final_rec)
        };
        self.notify(false);
        Ok(res)
    }

    pub fn update_mcp_server(
        &self,
        id: &str,
        input: MCPServerInput,
    ) -> Result<MCPServerPublic, ExtensionsError> {
        let res = {
            let _g = self.lock();
            let prev = self.store.get_mcp_server(id)?.ok_or_else(|| {
                ExtensionsError::NotFound(format!("MCP server \"{id}\" not found"))
            })?;
            let mut next = self.build_mcp_record_locked(Some(&prev), &input)?;
            next.id = prev.id.clone();
            next.created_at = prev.created_at;
            next.last_test = prev.last_test.clone();
            let saved = self.store.upsert_mcp_server(next)?;
            if prev.scope != saved.scope || prev.workspace_path != saved.workspace_path {
                self.reconcile_mcp_scope_locked(prev.scope, &prev.workspace_path, "", None);
            }
            self.reconcile_mcp_scope_locked(
                saved.scope,
                &saved.workspace_path,
                if input.force_adopt { &saved.id } else { "" },
                input.force_adopt_cli.as_ref(),
            );
            let final_rec = self.store.get_mcp_server(&saved.id)?.unwrap_or(saved);
            sanitize_mcp_server_public(&final_rec)
        };
        self.notify(false);
        Ok(res)
    }

    pub fn delete_mcp_server(&self, id: &str) -> Result<(), ExtensionsError> {
        {
            let _g = self.lock();
            let prev = self.store.get_mcp_server(id)?.ok_or_else(|| {
                ExtensionsError::NotFound(format!("MCP server \"{id}\" not found"))
            })?;
            self.store.delete_mcp_server(id)?;
            self.reconcile_mcp_scope_locked(prev.scope, &prev.workspace_path, "", None);
        }
        self.notify(false);
        Ok(())
    }

    pub fn sync_mcp_by_id(
        &self,
        id: &str,
        force_adopt: bool,
        force_adopt_cli: Option<AgentType>,
    ) -> Result<MCPServerPublic, ExtensionsError> {
        let res = {
            let _g = self.lock();
            let srv = self.store.get_mcp_server(id)?.ok_or_else(|| {
                ExtensionsError::NotFound(format!("MCP server \"{id}\" not found"))
            })?;
            self.reconcile_mcp_scope_locked(
                srv.scope,
                &srv.workspace_path,
                if force_adopt { &srv.id } else { "" },
                force_adopt_cli.as_ref(),
            );
            let final_rec = self.store.get_mcp_server(&srv.id)?.unwrap_or(srv);
            sanitize_mcp_server_public(&final_rec)
        };
        self.notify(false);
        Ok(res)
    }

    pub fn import_mcp_json(
        &self,
        input: MCPImportJSONInput,
    ) -> Result<MCPImportJSONResult, ExtensionsError> {
        let snippet = if !input.raw.trim().is_empty() {
            &input.raw
        } else {
            &input.json
        };
        let parsed = parse_mcp_import_json(snippet)?;
        let dry_run = input.dry_run || input.preview;
        if dry_run {
            let preview = parsed.iter().map(sanitize_mcp_server_public).collect();
            return Ok(MCPImportJSONResult {
                preview,
                created: Vec::new(),
                mcp_servers: Vec::new(),
            });
        }

        let res = {
            let _g = self.lock();
            let projects = self.projects();
            let (project_id, workspace_path) = resolve_project_scope(
                &projects,
                input.scope,
                &input.project_id,
                &input.workspace_path,
            )?;
            let targets = input
                .sync_targets
                .unwrap_or_else(|| ExtensionSyncTargets::for_scope(input.scope, true));

            let mut created_ids = Vec::new();
            for mut rec in parsed {
                rec.scope = input.scope;
                rec.project_id = project_id.clone();
                rec.workspace_path = workspace_path.clone();
                rec.sync_targets = targets;
                let saved = self.store.upsert_mcp_server(rec)?;
                created_ids.push(saved.id);
            }
            for cid in &created_ids {
                self.reconcile_mcp_scope_locked(
                    input.scope,
                    &workspace_path,
                    if input.force_adopt { cid } else { "" },
                    None,
                );
            }
            let created: Vec<MCPServerPublic> = created_ids
                .iter()
                .filter_map(|id| self.store.get_mcp_server(id).ok().flatten())
                .map(|r| sanitize_mcp_server_public(&r))
                .collect();
            MCPImportJSONResult {
                preview: created.clone(),
                created: created.clone(),
                mcp_servers: created,
            }
        };
        self.notify(false);
        Ok(res)
    }

    pub fn import_external_mcp(
        &self,
        input: MCPImportExternalInput,
    ) -> Result<MCPServerPublic, ExtensionsError> {
        let res = {
            let _g = self.lock();
            let projects = self.projects();
            let raw_items = discover_external_mcp_raw(&self.store, &self.home_dir, &projects);
            let want_id = if !input.id.trim().is_empty() {
                input.id.trim()
            } else {
                input.external_id.trim()
            };
            let matched = raw_items
                .into_iter()
                .find(|item| {
                    (!want_id.is_empty() && item.public.id == want_id)
                        || (!input.source_path.trim().is_empty()
                            && item.public.source_path == input.source_path.trim()
                            && (input.name.trim().is_empty()
                                || item.public.name == input.name.trim()))
                })
                .ok_or_else(|| {
                    ExtensionsError::NotFound("external MCP server not found".to_string())
                })?;

            let name = if input.name.trim().is_empty() {
                matched.public.name.clone()
            } else {
                validate_mcp_server_name(&input.name)?
            };
            let targets = input
                .sync_targets
                .unwrap_or_else(|| ExtensionSyncTargets::for_scope(matched.public.scope, true));

            let (env, secret_env_keys) = if !input.env_entries.is_empty() {
                merge_secret_kv_inputs(&input.env_entries, &matched.env)
            } else {
                (matched.env, matched.secret_env_keys)
            };
            let (headers, secret_header_keys) = if !input.header_entries.is_empty() {
                merge_secret_kv_inputs(&input.header_entries, &matched.headers)
            } else {
                (matched.headers, matched.secret_header_keys)
            };

            let saved = self.store.upsert_mcp_server(MCPServerRecord {
                name,
                transport: matched.public.transport,
                command: matched.public.command,
                args: matched.public.args,
                env,
                secret_env_keys,
                url: matched.public.url,
                headers,
                secret_header_keys,
                scope: matched.public.scope,
                project_id: matched.public.project_id,
                workspace_path: matched.public.workspace_path,
                sync_targets: targets,
                ..Default::default()
            })?;
            self.reconcile_mcp_scope_locked(saved.scope, &saved.workspace_path, &saved.id, None);
            let final_rec = self.store.get_mcp_server(&saved.id)?.unwrap_or(saved);
            sanitize_mcp_server_public(&final_rec)
        };
        self.notify(false);
        Ok(res)
    }

    pub fn test_mcp(&self, id: &str) -> Result<(MCPTestResult, MCPServerPublic), ExtensionsError> {
        let srv = {
            let _g = self.lock();
            self.store.get_mcp_server(id)?.ok_or_else(|| {
                ExtensionsError::NotFound(format!("MCP server \"{id}\" not found"))
            })?
        };
        // Probe outside mutex so UI reads/mutations stay responsive.
        let result = probe_mcp_server(
            &srv,
            self.http_transport.as_ref(),
            DEFAULT_MCP_PROBE_TIMEOUT,
        );

        let updated_pub = {
            let _g = self.lock();
            let mut latest = self.store.get_mcp_server(id)?.unwrap_or(srv);
            latest.last_test = Some(MCPTestSummary {
                ok: result.ok,
                duration_ms: result.duration_ms,
                tool_count: result.tools.len(),
                server_name: result.server_name.clone(),
                server_version: result.server_version.clone(),
                error: result.error.clone(),
                tested_at: result.tested_at,
            });
            let saved = self.store.upsert_mcp_server(latest)?;
            sanitize_mcp_server_public(&saved)
        };
        self.notify(false);
        Ok((result, updated_pub))
    }

    pub fn test_mcp_draft(
        &self,
        input: MCPTestDraftInput,
    ) -> Result<MCPTestResult, ExtensionsError> {
        let draft = {
            let _g = self.lock();
            let base = if !input.source_server_id.trim().is_empty() {
                self.store.get_mcp_server(input.source_server_id.trim())?
            } else {
                None
            };
            let prev_env = base.as_ref().map(|b| &b.env).cloned().unwrap_or_default();
            let prev_hdrs = base
                .as_ref()
                .map(|b| &b.headers)
                .cloned()
                .unwrap_or_default();
            let (env, secret_env_keys) = merge_secret_kv_inputs(&input.env_entries, &prev_env);
            let (headers, secret_header_keys) =
                merge_secret_kv_inputs(&input.header_entries, &prev_hdrs);

            MCPServerRecord {
                name: if input.name.trim().is_empty() {
                    "draft".to_string()
                } else {
                    input.name.trim().to_string()
                },
                transport: input.transport,
                command: input.command.trim().to_string(),
                args: input.args,
                env,
                secret_env_keys,
                url: input.url.trim().to_string(),
                headers,
                secret_header_keys,
                ..Default::default()
            }
        };
        Ok(probe_mcp_server(
            &draft,
            self.http_transport.as_ref(),
            DEFAULT_MCP_PROBE_TIMEOUT,
        ))
    }

    fn build_mcp_record_locked(
        &self,
        prev: Option<&MCPServerRecord>,
        input: &MCPServerInput,
    ) -> Result<MCPServerRecord, ExtensionsError> {
        let name = validate_mcp_server_name(&input.name)?;
        let projects = self.projects();
        let (project_id, workspace_path) = resolve_project_scope(
            &projects,
            input.scope,
            &input.project_id,
            &input.workspace_path,
        )?;
        let targets = input
            .sync_targets
            .or_else(|| prev.map(|p| p.sync_targets))
            .unwrap_or_else(|| ExtensionSyncTargets::for_scope(input.scope, true));

        let prev_env = prev.map(|p| &p.env).cloned().unwrap_or_default();
        let prev_hdrs = prev.map(|p| &p.headers).cloned().unwrap_or_default();

        let (env, secret_env_keys) = if !input.env_entries.is_empty() {
            merge_secret_kv_inputs(&input.env_entries, &prev_env)
        } else if !input.env.is_empty() {
            let mut secrets = input.secret_env_keys.clone();
            for k in input.env.keys() {
                if is_likely_secret_key(k) && !secrets.contains(k) {
                    secrets.push(k.clone());
                }
            }
            secrets.sort();
            (input.env.clone(), secrets)
        } else {
            (HashMap::new(), Vec::new())
        };

        let (headers, secret_header_keys) = if !input.header_entries.is_empty() {
            merge_secret_kv_inputs(&input.header_entries, &prev_hdrs)
        } else if !input.headers.is_empty() {
            let mut secrets = input.secret_header_keys.clone();
            for k in input.headers.keys() {
                if is_likely_secret_key(k) && !secrets.contains(k) {
                    secrets.push(k.clone());
                }
            }
            secrets.sort();
            (input.headers.clone(), secrets)
        } else {
            (HashMap::new(), Vec::new())
        };

        Ok(MCPServerRecord {
            name,
            description: input.description.trim().to_string(),
            transport: input.transport,
            command: input.command.trim().to_string(),
            args: input.args.clone(),
            env,
            secret_env_keys,
            url: input.url.trim().to_string(),
            headers,
            secret_header_keys,
            scope: input.scope,
            project_id,
            workspace_path,
            sync_targets: targets,
            ..Default::default()
        })
    }

    fn reconcile_mcp_scope_locked(
        &self,
        scope: ExtensionScope,
        workspace_path: &str,
        force_adopt_id: &str,
        force_adopt_cli: Option<&AgentType>,
    ) {
        let statuses = sync_mcp_servers_for_scope(
            &self.store,
            &self.home_dir,
            scope,
            workspace_path,
            force_adopt_id,
            force_adopt_cli,
        );
        for (id, status) in statuses {
            if let Ok(Some(mut rec)) = self.store.get_mcp_server(&id) {
                rec.sync_status = status;
                let _ = self.store.upsert_mcp_server(rec);
            }
        }
    }
}

fn normalize_permission_mode(raw: &str) -> Result<String, ExtensionsError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "default" => Ok("default".to_string()),
        "read_only" | "readonly" => Ok("read_only".to_string()),
        other => Err(ExtensionsError::InvalidInput(format!(
            "unsupported permissionMode \"{other}\""
        ))),
    }
}

fn merge_secret_kv_inputs(
    entries: &[SecretKVInput],
    existing: &HashMap<String, String>,
) -> (HashMap<String, String>, Vec<String>) {
    let mut map = HashMap::new();
    let mut secret_set = HashSet::new();
    for entry in entries {
        let key = entry.key.trim();
        if key.is_empty() {
            continue;
        }
        let val = if entry.preserve_existing {
            existing.get(key).cloned().unwrap_or_default()
        } else {
            entry.value.clone()
        };
        map.insert(key.to_string(), val);
        if entry.is_secret {
            secret_set.insert(key.to_string());
        }
    }
    let mut secret_keys: Vec<String> = secret_set.into_iter().collect();
    secret_keys.sort();
    (map, secret_keys)
}

fn find_skill_overlay<'a>(
    overlays: &'a [ManagedSkillOverlay],
    skill: &SkillInfo,
) -> Option<&'a ManagedSkillOverlay> {
    let name_slug = skill.name.trim().to_ascii_lowercase();
    let dir_slug = extract_skill_dir_slug(&skill.path);
    let skill_path = skill.path.trim().trim_end_matches('/');

    if !skill_path.is_empty() {
        for ov in overlays {
            if ov.scope != ExtensionScope::Project || ov.workspace_path.trim().is_empty() {
                continue;
            }
            let ov_slug = ov.slug.trim().to_ascii_lowercase();
            let slug_matches = (!dir_slug.is_empty() && ov_slug == dir_slug)
                || (!name_slug.is_empty() && ov_slug == name_slug);
            let norm_ws = ov.workspace_path.trim().trim_end_matches('/');
            let within = !norm_ws.is_empty()
                && (skill_path == norm_ws || skill_path.starts_with(&format!("{norm_ws}/")));
            if slug_matches && within {
                return Some(ov);
            }
        }
    }

    for slug in [dir_slug.as_str(), name_slug.as_str()] {
        if slug.is_empty() {
            continue;
        }
        if let Some(ov) = overlays
            .iter()
            .find(|o| o.scope == ExtensionScope::Global && o.slug.eq_ignore_ascii_case(slug))
        {
            return Some(ov);
        }
    }
    None
}

fn extract_skill_dir_slug(skill_path: &str) -> String {
    let norm = skill_path.trim().trim_end_matches('/');
    if norm.is_empty() {
        return String::new();
    }
    let stripped = norm
        .strip_suffix("/SKILL.md")
        .or_else(|| norm.strip_suffix("/skill.md"))
        .unwrap_or(norm);
    stripped
        .rsplit('/')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extensions::mcp_probe::{McpHttpRequest, McpHttpResponse};
    use crate::extensions::models::{MCPTransport, now_epoch_ms};
    use crate::settings_store::SettingsStore;
    use std::fs;

    struct EchoHttpProbe;

    impl McpHttpTransport for EchoHttpProbe {
        fn send(&self, request: McpHttpRequest) -> Result<McpHttpResponse, String> {
            let body = String::from_utf8_lossy(request.body.as_deref().unwrap_or(b""));
            if body.contains("\"initialize\"") {
                return Ok(McpHttpResponse {
                    status: 200,
                    headers: HashMap::from([(
                        "content-type".to_string(),
                        "application/json".to_string(),
                    )]),
                    body: br#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26","serverInfo":{"name":"mgr-http","version":"2.0"}}}"#.to_vec(),
                });
            }
            if body.contains("notifications/initialized") {
                return Ok(McpHttpResponse {
                    status: 202,
                    headers: HashMap::new(),
                    body: Vec::new(),
                });
            }
            Ok(McpHttpResponse {
                status: 200,
                headers: HashMap::from([(
                    "content-type".to_string(),
                    "application/json".to_string(),
                )]),
                body: br#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"echo"}]}}"#.to_vec(),
            })
        }
    }

    #[test]
    fn manager_preserves_secrets_on_update_and_attaches_skill_model_bindings() {
        let dir = std::env::temp_dir().join(format!(
            "agent-desk-ext-mgr-{}-{}",
            std::process::id(),
            now_epoch_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        let home = dir.join("home");
        fs::create_dir_all(&home).unwrap();
        let settings = Arc::new(SettingsStore::open(dir.join("state.db")).unwrap());
        let store = ExtensionsStore::new(dir.join("hub.db"), settings);

        let mgr = ExtensionsManager::new(
            store,
            home,
            Arc::new(Vec::new),
            Arc::new(Vec::new),
            Some(Arc::new(EchoHttpProbe)),
            None,
        );

        let created = mgr
            .create_mcp_server(MCPServerInput {
                name: "echo-srv".to_string(),
                transport: MCPTransport::Http,
                url: "https://echo.example/mcp".to_string(),
                header_entries: vec![SecretKVInput {
                    key: "Authorization".to_string(),
                    value: "Bearer top-secret-token".to_string(),
                    is_secret: true,
                    preserve_existing: false,
                }],
                scope: ExtensionScope::Global,
                ..Default::default()
            })
            .unwrap();
        assert!(
            !serde_json::to_string(&created)
                .unwrap()
                .contains("top-secret-token")
        );

        // Update preserving existing secret value
        let updated = mgr
            .update_mcp_server(
                &created.id,
                MCPServerInput {
                    name: "echo-srv".to_string(),
                    description: "Updated".to_string(),
                    transport: MCPTransport::Http,
                    url: "https://echo.example/mcp".to_string(),
                    header_entries: vec![SecretKVInput {
                        key: "Authorization".to_string(),
                        value: String::new(),
                        is_secret: true,
                        preserve_existing: true,
                    }],
                    scope: ExtensionScope::Global,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(updated.description, "Updated");
        assert!(updated.header_entries[0].has_value);
        assert!(updated.header_entries[0].value.is_empty());

        let (probe, probed_srv) = mgr.test_mcp(&created.id).unwrap();
        assert!(probe.ok);
        assert_eq!(probe.tools.len(), 1);
        assert_eq!(probed_srv.last_test.unwrap().tool_count, 1);

        // Attach skill model binding overlay onto SkillInfo list
        mgr.create_skill(SkillCreateInput {
            slug: "fast-fix".to_string(),
            description: "Quick fix".to_string(),
            body: "Fix fast".to_string(),
            scope: ExtensionScope::Global,
            model_binding: ExtensionModelBinding {
                mode: ExtensionModelMode::Pinned,
                pinned_agent: Some(AgentType::Codex),
                pinned_model: "gpt-5.3-codex".to_string(),
                ..Default::default()
            },
            ..Default::default()
        })
        .unwrap();

        let mut list = vec![SkillInfo {
            name: "fast-fix".to_string(),
            description: "Quick fix".to_string(),
            source: "global".to_string(),
            path: "/tmp/.agents/skills/fast-fix/SKILL.md".to_string(),
            workspace_path: String::new(),
            model_binding: None,
        }];
        mgr.attach_skill_model_bindings(&mut list);
        assert_eq!(
            list[0].model_binding.as_ref().unwrap().pinned_model,
            "gpt-5.3-codex"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
