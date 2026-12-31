use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::hub_reader::{clean_unix_path, path_basename};
use crate::metadata::{MAX_GROUP_NAME_CHARS, create_group};
use crate::models::{AgentType, deserialize_null_default, deserialize_opt_agent_type};
use crate::settings_store::SettingsStore;
use crate::workflow::{
    CancelRunInput, CheckpointDecisionAction, CheckpointDecisionInput, ExecutionPolicy,
    MAX_PREV_OUTPUT_CHARS, MAX_WORKFLOW_NAME_CHARS, StartRunInput, WorkflowEngine, WorkflowError,
    WorkflowRun, WorkflowRunStatus, WorkflowSessionMode, WorkflowStepKind, WorkflowStepSpec,
    WorkflowTaskHook, WorkflowTemplate, tail_chars, truncate_chars, upsert_workflow_template,
    validate_dag,
};
use crate::workspace::load_workspace_snapshot_with_store;
use crate::worktree::{
    MergeOutcome, current_branch_and_dirty, diff_feature_against_base, merge_feature_into_base,
};

use super::FeatureError;
use super::compiler::{
    build_task_prompt, compile_feature_run, compile_single_task_run, export_feature_as_template,
};
use super::models::{
    Feature, FeatureAdvanceMode, FeatureStartMode, FeatureTask, FeatureTaskStatus, FeatureView,
    MAX_FEATURE_TITLE_CHARS, MAX_TASK_TITLE_CHARS, new_feature_id, new_task_id,
    normalize_task_orders,
};
use super::planner::{
    AgentAvailability, PlannedTaskDraft, allocate_agents_for_tasks,
    build_brainstorm_kickoff_prompt, build_planning_prompt_from_spec_with_context,
    build_planning_prompt_with_context, build_spec_draft_prompt, extract_spec_markdown,
    parse_planned_tasks,
};
use super::store::{
    delete_feature as store_delete_feature, get_feature, list_features, upsert_feature,
};

const MAX_TERMINAL_RUN_MEMORY: usize = 256;
const ERR_INTERRUPTED_ON_RESTART: &str = "Interrupted on app restart";

/// Request payload for creating a new [`Feature`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CreateFeatureInput {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub workspace_path: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub project_name: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub title: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub requirement: String,
    #[serde(default, deserialize_with = "deserialize_opt_agent_type")]
    pub default_agent: Option<AgentType>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub default_model: String,
    #[serde(default)]
    pub advance_mode: Option<FeatureAdvanceMode>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub auto_approve: bool,
    #[serde(default)]
    pub auto_plan: Option<bool>,
    #[serde(default)]
    pub start_mode: Option<FeatureStartMode>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub template_id: String,
    #[serde(default)]
    pub execution_policy: Option<ExecutionPolicy>,
}

/// Launcher used by [`FeatureManager`] to open a normal interactive chat session
/// for brainstorming before any task plan is generated.
pub trait FeatureBrainstormLauncher: Send + Sync {
    #[allow(clippy::too_many_arguments)]
    fn start_brainstorm_session(
        &self,
        workspace_path: &str,
        title: &str,
        group_id: &str,
        agent_type: AgentType,
        model: &str,
        auto_approve: bool,
        prompt: &str,
        now_ms: i64,
    ) -> Result<String, String>;
}

/// Request payload for updating an existing [`Feature`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateFeatureInput {
    pub title: Option<String>,
    pub requirement: Option<String>,
    pub advance_mode: Option<FeatureAdvanceMode>,
    #[serde(default, deserialize_with = "deserialize_opt_agent_type")]
    pub default_agent: Option<AgentType>,
    pub default_model: Option<String>,
    pub auto_approve: Option<bool>,
}

/// Request payload for adding a task to a [`Feature`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CreateTaskInput {
    #[serde(deserialize_with = "deserialize_null_default")]
    pub title: String,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub description: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub acceptance_criteria: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_opt_agent_type")]
    pub agent_type: Option<AgentType>,
    #[serde(deserialize_with = "deserialize_null_default")]
    pub model: String,
}

/// Request payload for updating a task inside a [`Feature`].
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct UpdateTaskInput {
    pub title: Option<String>,
    pub description: Option<String>,
    pub acceptance_criteria: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_double_opt_agent_type")]
    pub agent_type: Option<Option<AgentType>>,
    pub model: Option<String>,
    pub status: Option<FeatureTaskStatus>,
}

fn deserialize_double_opt_agent_type<'de, D>(
    deserializer: D,
) -> Result<Option<Option<AgentType>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let opt = Option::<serde_json::Value>::deserialize(deserializer)?;
    match opt {
        None | Some(serde_json::Value::Null) => Ok(Some(None)),
        Some(serde_json::Value::String(s)) if s.trim().is_empty() => Ok(Some(None)),
        Some(val) => {
            let agent: AgentType = serde_json::from_value(val).map_err(serde::de::Error::custom)?;
            Ok(Some(Some(agent)))
        }
    }
}

#[derive(Default)]
struct TerminalRunRing {
    set: HashSet<String>,
    order: VecDeque<String>,
}

impl TerminalRunRing {
    fn insert(&mut self, run_id: &str) {
        if run_id.is_empty() || !self.set.insert(run_id.to_string()) {
            return;
        }
        self.order.push_back(run_id.to_string());
        while self.order.len() > MAX_TERMINAL_RUN_MEMORY {
            if let Some(evicted) = self.order.pop_front() {
                self.set.remove(&evicted);
            }
        }
    }

    fn contains(&self, run_id: &str) -> bool {
        self.set.contains(run_id)
    }
}

#[derive(Default)]
struct ManagerState {
    starting_features: HashSet<String>,
    terminal_runs: TerminalRunRing,
}

struct StartingGuard<'a> {
    mu: &'a Mutex<ManagerState>,
    feature_id: String,
}

impl Drop for StartingGuard<'_> {
    fn drop(&mut self) {
        let mut guard = self.mu.lock().unwrap_or_else(|p| p.into_inner());
        guard.starting_features.remove(&self.feature_id);
    }
}

enum ExecutionTarget<'a> {
    Feature { start_from_task_id: Option<&'a str> },
    SingleTask { task_id: &'a str },
}

enum PlanningReconcileAction {
    Keep,
    ClearOnly,
    CancelAndSetError { run_id: String, error: String },
    SetError { error: String },
}

type AgentAvailabilityProvider = Arc<dyn Fn() -> Vec<AgentAvailability> + Send + Sync>;

/// Coordinates Feature/Task persistence in `state.db`, AI planning, run compilation,
/// [`WorkflowTaskHook`] sync, and startup reconciliation.
///
/// Lock discipline: `mu` is held strictly for short `state.db` read-modify-write transactions
/// and in-memory guard checks. It is never held while calling `workflow_engine`, loading
/// workspace snapshots, creating session groups, or invoking `on_change`.
pub struct FeatureManager {
    settings_store: Arc<SettingsStore>,
    workflow_engine: Arc<WorkflowEngine>,
    brainstorm_launcher: RwLock<Option<Arc<dyn FeatureBrainstormLauncher>>>,
    agent_availability_provider: RwLock<Option<AgentAvailabilityProvider>>,
    on_change: Option<Arc<dyn Fn() + Send + Sync>>,
    mu: Mutex<ManagerState>,
}

/// Aggregate unified git diff comparing a feature's `base_branch` against `feature_branch`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FeatureAggregateDiff {
    pub base_branch: String,
    pub feature_branch: String,
    pub diff: String,
    pub file_count: usize,
    pub additions: usize,
    pub deletions: usize,
}

fn count_unified_diff_stats(diff: &str) -> (usize, usize, usize) {
    let mut files = 0usize;
    let mut additions = 0usize;
    let mut deletions = 0usize;
    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            files = files.saturating_add(1);
        } else if line.starts_with('+') && !line.starts_with("+++ ") {
            additions = additions.saturating_add(1);
        } else if line.starts_with('-') && !line.starts_with("--- ") {
            deletions = deletions.saturating_add(1);
        }
    }
    (files, additions, deletions)
}

/// One uncommitted file reported by `git status --porcelain` in a feature's primary workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirtyFileEntry {
    pub status: String,
    pub path: String,
}

fn parse_porcelain_dirty_files(raw: &[u8]) -> Vec<DirtyFileEntry> {
    let mut files = Vec::new();
    for line in String::from_utf8_lossy(raw).lines() {
        if line.len() < 4 || crate::worktree::is_ignored_worktrees_status_line(line) {
            continue;
        }
        let status = line[..2].trim().to_string();
        let rest = line[3..].trim();
        let path_part = rest.split(" -> ").last().unwrap_or(rest).trim();
        let path = path_part
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .unwrap_or(path_part)
            .to_string();
        if path.is_empty() || path == ".worktrees" || path.starts_with(".worktrees/") {
            continue;
        }
        files.push(DirtyFileEntry {
            status: if status.is_empty() {
                "M".to_string()
            } else {
                status
            },
            path,
        });
    }
    files
}

impl FeatureManager {
    /// Constructs a [`FeatureManager`] and registers it as the [`WorkflowTaskHook`] on
    /// `workflow_engine`.
    pub fn new(
        settings_store: Arc<SettingsStore>,
        workflow_engine: Arc<WorkflowEngine>,
        on_change: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Arc<Self> {
        let manager = Arc::new(Self {
            settings_store,
            workflow_engine: Arc::clone(&workflow_engine),
            brainstorm_launcher: RwLock::new(None),
            agent_availability_provider: RwLock::new(None),
            on_change,
            mu: Mutex::new(ManagerState::default()),
        });
        workflow_engine.set_task_hook(manager.clone());
        manager
    }

    /// Installs the launcher used to open interactive brainstorm chat sessions.
    pub fn set_brainstorm_launcher(&self, launcher: Arc<dyn FeatureBrainstormLauncher>) {
        let mut slot = self
            .brainstorm_launcher
            .write()
            .unwrap_or_else(|p| p.into_inner());
        *slot = Some(launcher);
    }

    /// Installs an optional provider supplying enabled coding agents and live quota availability
    /// for DAG task planning and allocation. When unset, falls back to enabled agents from
    /// [`SettingsStore::get_coding_agent_settings`] with unknown quota treated as usable.
    pub fn set_agent_availability_provider(
        &self,
        provider: Arc<dyn Fn() -> Vec<AgentAvailability> + Send + Sync>,
    ) {
        let mut slot = self
            .agent_availability_provider
            .write()
            .unwrap_or_else(|p| p.into_inner());
        *slot = Some(provider);
    }

    fn resolve_agent_availability(&self) -> Vec<AgentAvailability> {
        let provider = self
            .agent_availability_provider
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(p) = provider {
            return p();
        }
        let settings = self
            .settings_store
            .get_coding_agent_settings()
            .unwrap_or_default();
        crate::coding_agents::INTEGRATED_CODING_AGENTS
            .iter()
            .filter(|agent| settings.is_enabled(agent))
            .map(|agent| AgentAvailability::from_quota(agent.clone(), None))
            .collect()
    }

    fn brainstorm_launcher(&self) -> Option<Arc<dyn FeatureBrainstormLauncher>> {
        self.brainstorm_launcher
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn lock_mu(&self) -> MutexGuard<'_, ManagerState> {
        self.mu.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn notify_changed(&self) {
        if let Some(ref cb) = self.on_change {
            cb();
        }
    }

    fn resolve_run_status(&self, feature: &Feature) -> Option<WorkflowRunStatus> {
        let plan_id = feature.planning_run_id.trim();
        if !plan_id.is_empty() {
            return self.workflow_engine.get_run(plan_id).ok().map(|r| r.status);
        }
        let spec_id = feature.spec_draft_run_id.trim();
        if !spec_id.is_empty() {
            return self.workflow_engine.get_run(spec_id).ok().map(|r| r.status);
        }
        let active_id = feature.active_run_id.trim();
        if !active_id.is_empty() {
            return self
                .workflow_engine
                .get_run(active_id)
                .ok()
                .map(|r| r.status);
        }
        None
    }

    fn is_run_active(&self, run_id: &str) -> bool {
        let rid = run_id.trim();
        !rid.is_empty()
            && self
                .workflow_engine
                .get_run(rid)
                .is_ok_and(|run| run.status.is_active())
    }

    fn build_view(&self, feature: Feature) -> FeatureView {
        let status = self.resolve_run_status(&feature);
        feature.into_view(status)
    }

    fn load_feature_or_err(&self, id: &str) -> Result<Feature, FeatureError> {
        let fid = id.trim();
        if fid.is_empty() {
            return Err(FeatureError::NotFound {
                code: "feature_not_found",
                message: "Feature not found".to_string(),
            });
        }
        get_feature(&self.settings_store, fid)?.ok_or_else(|| FeatureError::NotFound {
            code: "feature_not_found",
            message: format!("Feature '{fid}' not found"),
        })
    }

    fn ensure_not_busy_and_reserve(
        &self,
        id: &str,
    ) -> Result<(Feature, StartingGuard<'_>), FeatureError> {
        let fid = id.trim().to_string();
        let (plan_id, spec_id, active_id) = {
            let guard = self.lock_mu();
            if guard.starting_features.contains(&fid) {
                return Err(feature_busy_error());
            }
            let feature = self.load_feature_or_err(&fid)?;
            (
                feature.planning_run_id.trim().to_string(),
                feature.spec_draft_run_id.trim().to_string(),
                feature.active_run_id.trim().to_string(),
            )
        };

        if self.is_run_active(&plan_id)
            || self.is_run_active(&spec_id)
            || self.is_run_active(&active_id)
        {
            return Err(feature_busy_error());
        }

        let mut guard = self.lock_mu();
        if guard.starting_features.contains(&fid) {
            return Err(feature_busy_error());
        }
        let feature = self.load_feature_or_err(&fid)?;
        if feature.planning_run_id.trim() != plan_id
            || feature.spec_draft_run_id.trim() != spec_id
            || feature.active_run_id.trim() != active_id
        {
            return Err(feature_busy_error());
        }
        guard.starting_features.insert(fid.clone());
        Ok((
            feature,
            StartingGuard {
                mu: &self.mu,
                feature_id: fid,
            },
        ))
    }

    fn ensure_feature_group(&self, feature: &Feature, now_ms: i64) -> Option<String> {
        if !feature.group_id.trim().is_empty() {
            return Some(feature.group_id.trim().to_string());
        }
        let group_name = truncate_chars(feature.title.trim(), MAX_GROUP_NAME_CHARS)
            .trim_end()
            .to_string();
        if group_name.is_empty() {
            return None;
        }
        let paths = self.workflow_engine.inner.paths.clone();
        let snapshot =
            load_workspace_snapshot_with_store(&paths, Some(&self.settings_store), now_ms).ok()?;
        let clean_ws = clean_unix_path(feature.workspace_path.trim());
        let project = snapshot
            .projects
            .iter()
            .find(|p| !clean_ws.is_empty() && clean_unix_path(p.path.trim()) == clean_ws)
            .or_else(|| {
                let target_name = feature.project_name.trim();
                if target_name.is_empty() {
                    None
                } else {
                    snapshot
                        .projects
                        .iter()
                        .find(|p| p.name.trim().eq_ignore_ascii_case(target_name))
                }
            })?;
        create_group(
            &self.settings_store,
            &snapshot,
            &project.id,
            &group_name,
            &[],
            now_ms,
        )
        .ok()
        .map(|group| group.id)
    }

    /// Lists all features with live workflow run status attached, optionally filtered by
    /// project name or workspace path.
    pub fn list_views(
        &self,
        project_filter: Option<&str>,
    ) -> Result<Vec<FeatureView>, FeatureError> {
        let features = {
            let _guard = self.lock_mu();
            list_features(&self.settings_store)?
        };

        let filter = project_filter.map(str::trim).filter(|s| !s.is_empty());
        let mut views = Vec::new();
        for feature in features {
            if let Some(target) = filter
                && !matches_project_filter(&feature, target)
            {
                continue;
            }
            views.push(self.build_view(feature));
        }

        views.sort_by(|a, b| {
            is_view_active_for_sort(b)
                .cmp(&is_view_active_for_sort(a))
                .then_with(|| b.feature.updated_at_ms.cmp(&a.feature.updated_at_ms))
                .then_with(|| a.feature.id.cmp(&b.feature.id))
        });
        Ok(views)
    }

    /// Returns a single feature view with live workflow run status attached.
    pub fn get_view(&self, id: &str) -> Result<FeatureView, FeatureError> {
        let feature = {
            let _guard = self.lock_mu();
            self.load_feature_or_err(id)?
        };
        Ok(self.build_view(feature))
    }

    /// Creates a new unconfirmed feature record in `state.db`.
    ///
    /// When `input.title` is blank, a placeholder title is derived from the first non-empty line
    /// of `input.requirement` so a subsequent AI plan can replace it with a concise title while
    /// preserving any user-supplied title. When `input.auto_plan` is `None` or `Some(true)`,
    /// planning starts immediately; if starting planning fails, the error is captured in
    /// `plan_error` and the persisted feature view is still returned.
    pub fn create_feature(
        &self,
        input: CreateFeatureInput,
        now_ms: i64,
    ) -> Result<FeatureView, FeatureError> {
        if contains_nul(&[
            &input.workspace_path,
            &input.project_name,
            &input.title,
            &input.requirement,
            &input.default_model,
        ]) {
            return Err(FeatureError::InvalidInput {
                code: "invalid_input",
                message: "Feature fields cannot contain NUL bytes".to_string(),
            });
        }

        let clean_ws = clean_unix_path(input.workspace_path.trim());
        if clean_ws.is_empty() {
            return Err(FeatureError::InvalidInput {
                code: "invalid_workspace",
                message: "Workspace path is required".to_string(),
            });
        }

        let requirement = input.requirement.trim().to_string();
        if requirement.is_empty() {
            return Err(FeatureError::InvalidInput {
                code: "invalid_requirement",
                message: "Feature requirement is required".to_string(),
            });
        }

        let title = if input.title.trim().is_empty() {
            placeholder_title(&requirement)
        } else {
            validate_title(
                &input.title,
                MAX_FEATURE_TITLE_CHARS,
                "invalid_feature_title",
                "Feature title",
            )?
        };

        let project_name = {
            let trimmed = input.project_name.trim();
            if trimmed.is_empty() {
                path_basename(&clean_ws)
            } else {
                trimmed.to_string()
            }
        };

        if input.template_id.contains('\0') {
            return Err(invalid_input_nul("Template ID"));
        }
        let execution_policy = match input.execution_policy {
            Some(ref policy) => {
                if policy.evaluate_commands.iter().any(|c| c.contains('\0')) {
                    return Err(invalid_input_nul("Evaluate command"));
                }
                let mut normalized = policy.normalized();
                normalized.fallback_agents = dedupe_agents(normalized.fallback_agents);
                normalized.evaluate_commands = normalized
                    .evaluate_commands
                    .into_iter()
                    .map(|cmd| cmd.trim().to_string())
                    .filter(|cmd| !cmd.is_empty())
                    .collect();
                normalized
            }
            None => ExecutionPolicy::default(),
        };
        let feature = Feature {
            id: new_feature_id(),
            project_name,
            workspace_path: clean_ws,
            title,
            requirement,
            confirmed: false,
            advance_mode: input.advance_mode.unwrap_or_default(),
            default_agent: input.default_agent.unwrap_or(AgentType::Antigravity),
            default_model: input.default_model.trim().to_string(),
            auto_approve: input.auto_approve,
            template_id: input.template_id.trim().to_string(),
            execution_policy,
            created_at_ms: now_ms,
            updated_at_ms: now_ms,
            ..Default::default()
        };

        let fid = feature.id.clone();
        {
            let _guard = self.lock_mu();
            upsert_feature(&self.settings_store, &feature)?;
        }
        self.notify_changed();

        let start_mode = resolve_start_mode(input.start_mode, input.auto_plan);
        match start_mode {
            FeatureStartMode::Brainstorm => match self.start_brainstorm(&fid, now_ms) {
                Ok(view) => return Ok(view),
                Err(err) => {
                    let err_msg = err.to_string();
                    let updated = {
                        let _guard = self.lock_mu();
                        let mut current = self.load_feature_or_err(&fid)?;
                        current.spec_error = err_msg;
                        current.updated_at_ms = now_ms;
                        upsert_feature(&self.settings_store, &current)?;
                        current
                    };
                    self.notify_changed();
                    return Ok(self.build_view(updated));
                }
            },
            FeatureStartMode::QuickPlan => match self.trigger_plan(&fid, None, now_ms) {
                Ok(view) => return Ok(view),
                Err(err) => {
                    let err_msg = err.to_string();
                    let updated = {
                        let _guard = self.lock_mu();
                        let mut current = self.load_feature_or_err(&fid)?;
                        current.plan_error = err_msg;
                        current.updated_at_ms = now_ms;
                        upsert_feature(&self.settings_store, &current)?;
                        current
                    };
                    self.notify_changed();
                    return Ok(self.build_view(updated));
                }
            },
            FeatureStartMode::Manual => {}
        }

        Ok(self.build_view(feature))
    }

    /// Updates editable metadata on a [`Feature`].
    pub fn update_feature(
        &self,
        id: &str,
        input: UpdateFeatureInput,
        now_ms: i64,
    ) -> Result<FeatureView, FeatureError> {
        if let Some(ref title) = input.title
            && title.contains('\0')
        {
            return Err(invalid_input_nul("Feature title"));
        }
        if let Some(ref req) = input.requirement
            && req.contains('\0')
        {
            return Err(invalid_input_nul("Feature requirement"));
        }
        if let Some(ref model) = input.default_model
            && model.contains('\0')
        {
            return Err(invalid_input_nul("Default model"));
        }

        let validated_title = match input.title {
            Some(ref raw) => Some(validate_title(
                raw,
                MAX_FEATURE_TITLE_CHARS,
                "invalid_feature_title",
                "Feature title",
            )?),
            None => None,
        };
        let validated_req = match input.requirement {
            Some(ref raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return Err(FeatureError::InvalidInput {
                        code: "invalid_requirement",
                        message: "Feature requirement cannot be empty".to_string(),
                    });
                }
                Some(trimmed.to_string())
            }
            None => None,
        };

        let feature = {
            let _guard = self.lock_mu();
            let mut feature = self.load_feature_or_err(id)?;
            if let Some(title) = validated_title {
                feature.title = title;
            }
            if let Some(req) = validated_req {
                feature.requirement = req;
            }
            if let Some(mode) = input.advance_mode {
                feature.advance_mode = mode;
            }
            if let Some(agent) = input.default_agent {
                feature.default_agent = agent;
            }
            if let Some(model) = input.default_model {
                feature.default_model = model.trim().to_string();
            }
            if let Some(auto_approve) = input.auto_approve {
                feature.auto_approve = auto_approve;
            }
            feature.updated_at_ms = now_ms;
            upsert_feature(&self.settings_store, &feature)?;
            feature
        };

        if let Some(auto_approve) = input.auto_approve
            && let Ok(active_runs) = self.workflow_engine.list_runs(Some("active"), None, None)
        {
            for run in active_runs {
                if run.feature_id == feature.id && run.auto_approve != auto_approve {
                    let _ =
                        self.workflow_engine
                            .set_run_auto_approve(&run.id, auto_approve, now_ms);
                }
            }
        }

        self.notify_changed();
        Ok(self.build_view(feature))
    }

    /// Updates and normalizes the [`ExecutionPolicy`] for `id`.
    pub fn update_feature_policy(
        &self,
        id: &str,
        policy: ExecutionPolicy,
    ) -> Result<Feature, FeatureError> {
        if policy
            .evaluate_commands
            .iter()
            .any(|cmd| cmd.contains('\0'))
        {
            return Err(invalid_input_nul("Evaluate command"));
        }
        let normalized = policy.normalized();
        let now_ms = current_epoch_ms();
        let feature = {
            let _guard = self.lock_mu();
            let mut feature = self.load_feature_or_err(id)?;
            feature.execution_policy = normalized;
            feature.updated_at_ms = now_ms;
            upsert_feature(&self.settings_store, &feature)?;
            feature
        };
        self.notify_changed();
        Ok(feature)
    }

    /// Updates a task's DAG dependencies and fallback agents after validating the full task graph
    /// with [`validate_dag`].
    pub fn update_feature_task_dag(
        &self,
        feature_id: &str,
        task_id: &str,
        depends_on: Vec<String>,
        fallback_agents: Vec<AgentType>,
    ) -> Result<Feature, FeatureError> {
        if depends_on.iter().any(|dep| dep.contains('\0')) {
            return Err(invalid_input_nul("Task dependency"));
        }
        let clean_deps = clean_dag_dependencies(depends_on);
        let clean_fallbacks = dedupe_agents(fallback_agents);
        let tid = task_id.trim();
        let now_ms = current_epoch_ms();

        let feature = {
            let _guard = self.lock_mu();
            let mut feature = self.load_feature_or_err(feature_id)?;
            let task_idx = feature
                .tasks
                .iter()
                .position(|t| t.id.trim() == tid)
                .ok_or_else(|| FeatureError::NotFound {
                    code: "task_not_found",
                    message: format!("Task '{tid}' not found"),
                })?;

            if feature.tasks[task_idx].status == FeatureTaskStatus::Doing {
                return Err(FeatureError::Conflict {
                    code: "task_running",
                    message: "Cannot modify a task while it is running".to_string(),
                });
            }

            let specs: Vec<WorkflowStepSpec> = feature
                .tasks
                .iter()
                .enumerate()
                .map(|(idx, task)| WorkflowStepSpec {
                    id: task.id.clone(),
                    title: task.title.clone(),
                    kind: WorkflowStepKind::AgentPrompt,
                    depends_on: if idx == task_idx {
                        clean_deps.clone()
                    } else {
                        task.depends_on.clone()
                    },
                    ..Default::default()
                })
                .collect();
            validate_dag(&specs).map_err(|err| match err {
                WorkflowError::InvalidInput { code, message } => {
                    FeatureError::InvalidInput { code, message }
                }
                other => FeatureError::InvalidInput {
                    code: other.code().unwrap_or("invalid_dag"),
                    message: other.to_string(),
                },
            })?;

            feature.tasks[task_idx].depends_on = clean_deps;
            feature.tasks[task_idx].fallback_agents = clean_fallbacks;
            feature.tasks[task_idx].updated_at_ms = now_ms;
            feature.updated_at_ms = now_ms;
            upsert_feature(&self.settings_store, &feature)?;
            feature
        };

        self.notify_changed();
        Ok(feature)
    }

    /// Updates a task's optional visual node layout coordinates in `state.db`.
    ///
    /// Allowed even while a task or feature is running because layout only affects display.
    pub fn update_feature_task_layout(
        &self,
        feature_id: &str,
        task_id: &str,
        layout: Option<crate::workflow::WorkflowNodeLayout>,
    ) -> Result<Feature, FeatureError> {
        let tid = task_id.trim();
        let now_ms = current_epoch_ms();

        let feature = {
            let _guard = self.lock_mu();
            let mut feature = self.load_feature_or_err(feature_id)?;
            let task = feature
                .tasks
                .iter_mut()
                .find(|t| t.id.trim() == tid)
                .ok_or_else(|| FeatureError::NotFound {
                    code: "task_not_found",
                    message: format!("Task '{tid}' not found"),
                })?;

            task.layout = layout;
            task.updated_at_ms = now_ms;
            feature.updated_at_ms = now_ms;
            upsert_feature(&self.settings_store, &feature)?;
            feature
        };

        self.notify_changed();
        Ok(feature)
    }

    /// Clears saved visual node layout coordinates on all tasks of `feature_id` so auto-layout
    /// can recompute clean wave positions.
    pub fn reset_feature_task_layouts(&self, feature_id: &str) -> Result<Feature, FeatureError> {
        let now_ms = current_epoch_ms();

        let feature = {
            let _guard = self.lock_mu();
            let mut feature = self.load_feature_or_err(feature_id)?;
            let mut changed = false;
            for task in &mut feature.tasks {
                if task.layout.take().is_some() {
                    task.updated_at_ms = now_ms;
                    changed = true;
                }
            }
            if changed {
                feature.updated_at_ms = now_ms;
                upsert_feature(&self.settings_store, &feature)?;
            }
            feature
        };

        self.notify_changed();
        Ok(feature)
    }

    /// Exports `feature_id` as a reusable [`WorkflowTemplate`] and persists it in `state.db`.
    pub fn export_feature_template(
        &self,
        feature_id: &str,
        name: &str,
    ) -> Result<WorkflowTemplate, FeatureError> {
        if name.contains('\0') {
            return Err(invalid_input_nul("Template name"));
        }
        let feature = {
            let _guard = self.lock_mu();
            self.load_feature_or_err(feature_id)?
        };
        let template = export_feature_as_template(&feature, name)?;
        {
            let _guard = self.lock_mu();
            upsert_workflow_template(&self.settings_store, &template)?;
        }
        self.notify_changed();
        Ok(template)
    }

    /// Returns the unified aggregate git diff comparing `feature.base_branch` against
    /// `feature.feature_branch`, releasing `mu` before running git subprocesses.
    pub fn feature_aggregate_diff(
        &self,
        feature_id: &str,
    ) -> Result<FeatureAggregateDiff, FeatureError> {
        let (workspace_path, base_branch, feature_branch) = {
            let _guard = self.lock_mu();
            let feature = self.load_feature_or_err(feature_id)?;
            (
                feature.workspace_path,
                feature.base_branch,
                feature.feature_branch,
            )
        };
        let ws = workspace_path.trim();
        let base = base_branch.trim();
        let feat = feature_branch.trim();
        if ws.is_empty() || !Path::new(ws).is_dir() {
            return Err(FeatureError::InvalidInput {
                code: "invalid_workspace",
                message: "Feature workspace directory does not exist".to_string(),
            });
        }
        if base.is_empty() || feat.is_empty() {
            return Err(FeatureError::Conflict {
                code: "no_feature_branch",
                message: "Feature does not have an active feature branch to diff".to_string(),
            });
        }
        let diff = diff_feature_against_base(Path::new(ws), base, feat).map_err(|err| {
            FeatureError::InvalidInput {
                code: "git_diff_failed",
                message: err.to_string(),
            }
        })?;
        let (file_count, additions, deletions) = count_unified_diff_stats(&diff);
        Ok(FeatureAggregateDiff {
            base_branch: base.to_string(),
            feature_branch: feat.to_string(),
            diff,
            file_count,
            additions,
            deletions,
        })
    }

    /// Returns a human-readable warning when the feature's git workspace has uncommitted changes.
    ///
    /// Releases `mu` before invoking git subprocesses. Returns `Ok(None)` when the workspace is
    /// clean or is not a git repository.
    pub fn workspace_dirty_warning(
        &self,
        feature_id: &str,
    ) -> Result<Option<String>, FeatureError> {
        let workspace_path = {
            let _guard = self.lock_mu();
            self.load_feature_or_err(feature_id)?.workspace_path
        };
        let trimmed = workspace_path.trim();
        let ws_path = Path::new(trimmed);
        if trimmed.is_empty() || !ws_path.is_dir() {
            return Ok(None);
        }
        let Ok((branch, dirty)) = current_branch_and_dirty(ws_path) else {
            return Ok(None);
        };
        if dirty {
            Ok(Some(format!(
                "Workspace on branch '{branch}' has uncommitted changes. Commit or stash changes before merging."
            )))
        } else {
            Ok(None)
        }
    }

    /// Lists uncommitted files in the feature's primary git workspace.
    ///
    /// Never holds `mu` across git subprocess calls. Returns `Ok(Vec::new())` when the workspace
    /// is clean or is not a git repository.
    pub fn workspace_dirty_files(
        &self,
        feature_id: &str,
    ) -> Result<Vec<DirtyFileEntry>, FeatureError> {
        let workspace_path = {
            let _guard = self.lock_mu();
            self.load_feature_or_err(feature_id)?.workspace_path
        };
        let trimmed = workspace_path.trim();
        let ws_path = Path::new(trimmed);
        if trimmed.is_empty() || !ws_path.is_dir() {
            return Ok(Vec::new());
        }
        let Ok(out) = crate::gitops::exec::run_git(ws_path, &["status", "--porcelain", "-uall"])
        else {
            return Ok(Vec::new());
        };
        Ok(parse_porcelain_dirty_files(&out))
    }

    /// Stashes uncommitted changes for a single repository-relative file path.
    ///
    /// Returns `Ok(Some(stash_ref))` when a stash entry was created, or `Ok(None)` when there
    /// were no local changes for that path. Never holds `mu` across git subprocess calls.
    pub fn stash_workspace_file(
        &self,
        feature_id: &str,
        rel_path: &str,
    ) -> Result<Option<String>, FeatureError> {
        let fid = feature_id.trim().to_string();
        let (feature, guard) = self.ensure_not_busy_and_reserve(&fid)?;
        let ws = feature.workspace_path.trim().to_string();
        let ws_path = Path::new(&ws);
        if ws.is_empty() || !ws_path.is_dir() {
            drop(guard);
            return Err(FeatureError::InvalidInput {
                code: "invalid_workspace",
                message: "Workspace directory does not exist".to_string(),
            });
        }
        let result = (|| {
            let (clean_rel, _) = crate::gitops::exec::validate_repo_path(ws_path, rel_path)?;
            let message = format!("agent-desk: stash {clean_rel}");
            let out = crate::gitops::exec::run_git_timeout(
                ws_path,
                &["stash", "push", "-u", "-m", &message, "--", &clean_rel],
                std::time::Duration::from_secs(30),
            )?;
            if String::from_utf8_lossy(&out).contains("No local changes to save") {
                return Ok(None);
            }
            let stashes = crate::gitops::stash::list_stashes(ws_path, None)?;
            Ok(stashes.into_iter().next().map(|entry| entry.reference))
        })()
        .map_err(|err: crate::gitops::GitOpsError| FeatureError::Conflict {
            code: "stash_failed",
            message: err.to_string(),
        });
        drop(guard);
        result
    }

    /// Discards working-tree changes for a single repository-relative file path (or deletes an
    /// untracked file). Never holds `mu` across git subprocess calls.
    pub fn discard_workspace_file(
        &self,
        feature_id: &str,
        rel_path: &str,
    ) -> Result<(), FeatureError> {
        let fid = feature_id.trim().to_string();
        let (feature, guard) = self.ensure_not_busy_and_reserve(&fid)?;
        let ws = feature.workspace_path.trim().to_string();
        let ws_path = Path::new(&ws);
        if ws.is_empty() || !ws_path.is_dir() {
            drop(guard);
            return Err(FeatureError::InvalidInput {
                code: "invalid_workspace",
                message: "Workspace directory does not exist".to_string(),
            });
        }
        let result = crate::gitops::staging::discard_file(ws_path, rel_path).map_err(|err| {
            FeatureError::Conflict {
                code: "discard_failed",
                message: err.to_string(),
            }
        });
        drop(guard);
        result
    }

    /// Stashes uncommitted changes (including untracked files) in the feature's primary git
    /// workspace so a blocked merge into `base_branch` can proceed safely.
    ///
    /// Returns `Ok(Some(stash_ref))` when a stash entry was created, or `Ok(None)` when the
    /// workspace was already clean. Never holds `mu` across git subprocess calls.
    pub fn stash_workspace_changes(
        &self,
        feature_id: &str,
    ) -> Result<Option<String>, FeatureError> {
        let fid = feature_id.trim().to_string();
        let (feature, guard) = self.ensure_not_busy_and_reserve(&fid)?;
        let ws = feature.workspace_path.trim().to_string();
        let ws_path = Path::new(&ws);
        if ws.is_empty() || !ws_path.is_dir() {
            drop(guard);
            return Err(FeatureError::InvalidInput {
                code: "invalid_workspace",
                message: "Workspace directory does not exist".to_string(),
            });
        }
        let message = format!("agent-desk: stash before merging {fid}");
        let result = crate::gitops::stash::push_stash(ws_path, None, Some(&message), true)
            .map(|opt| opt.map(|entry| entry.reference))
            .map_err(|err: crate::gitops::GitOpsError| FeatureError::Conflict {
                code: "stash_failed",
                message: err.to_string(),
            });
        drop(guard);
        result
    }

    /// Merges the feature's `feature_branch` into `base_branch` after verifying a clean primary
    /// workspace. On [`MergeOutcome::Merged`], cleans up inactive DAG worktrees and deletes the
    /// merged `feature_branch`.
    ///
    /// Never holds `mu` across git subprocess calls.
    pub fn merge_feature_branch_into_base(
        &self,
        feature_id: &str,
    ) -> Result<MergeOutcome, FeatureError> {
        let fid = feature_id.trim().to_string();
        let (feature, guard) = self.ensure_not_busy_and_reserve(&fid)?;
        let ws = feature.workspace_path.trim().to_string();
        let ws_path = Path::new(&ws);
        if ws.is_empty() || !ws_path.is_dir() {
            drop(guard);
            return Err(FeatureError::InvalidInput {
                code: "invalid_workspace",
                message: "Workspace directory does not exist".to_string(),
            });
        }
        let base_branch = feature.base_branch.trim().to_string();
        let feature_branch = feature.feature_branch.trim().to_string();
        if base_branch.is_empty() || feature_branch.is_empty() {
            drop(guard);
            return Err(FeatureError::InvalidTransition {
                code: "missing_branch_info",
                message: "Feature has no recorded base or feature branch to merge".to_string(),
            });
        }
        if base_branch == feature_branch {
            drop(guard);
            return Err(FeatureError::InvalidInput {
                code: "same_branch",
                message: "Feature branch and base branch must be different".to_string(),
            });
        }

        let (_current_branch, dirty) =
            current_branch_and_dirty(ws_path).map_err(|err| FeatureError::Conflict {
                code: "git_error",
                message: err.to_string(),
            })?;
        if dirty {
            drop(guard);
            return Err(FeatureError::Conflict {
                code: "dirty_workspace",
                message:
                    "Workspace has uncommitted changes; commit or stash changes before merging"
                        .to_string(),
            });
        }

        let outcome =
            merge_feature_into_base(ws_path, &base_branch, &feature_branch).map_err(|err| {
                FeatureError::Conflict {
                    code: "merge_failed",
                    message: err.to_string(),
                }
            })?;

        if matches!(outcome, MergeOutcome::Merged) {
            let _ = self.workflow_engine.cleanup_inactive_dag_worktrees(ws_path);
            let branch_deleted = delete_merged_branch(ws_path, &feature_branch);
            let now_ms = current_epoch_ms();
            let changed = {
                let _mu = self.lock_mu();
                if let Ok(mut current) = self.load_feature_or_err(&fid) {
                    let mut row_changed = false;
                    if current.merged_branch != feature_branch {
                        current.merged_branch = feature_branch.clone();
                        row_changed = true;
                    }
                    if current.merged_at_ms.is_none() {
                        current.merged_at_ms = Some(now_ms);
                        row_changed = true;
                    }
                    if branch_deleted && current.feature_branch.trim() == feature_branch {
                        current.feature_branch.clear();
                        row_changed = true;
                    }
                    if row_changed {
                        current.updated_at_ms = now_ms;
                        upsert_feature(&self.settings_store, &current).is_ok()
                    } else {
                        false
                    }
                } else {
                    false
                }
            };
            if changed {
                self.notify_changed();
            }
        }

        drop(guard);
        Ok(outcome)
    }

    /// Launches a new interactive agent session attached to this feature's workspace and group
    /// to resolve merge conflicts by merging `base_branch` into `feature_branch`.
    ///
    /// Leaves `brainstorm_session_id` and `spec_approved` untouched.
    pub fn start_merge_conflict_resolution(
        &self,
        id: &str,
        conflict_files: &[String],
        has_binary: bool,
        has_delete_modify: bool,
        now_ms: i64,
    ) -> Result<String, FeatureError> {
        let fid = id.trim().to_string();
        let (feature, guard) = self.ensure_not_busy_and_reserve(&fid)?;
        let ws = feature.workspace_path.trim().to_string();
        let ws_path = Path::new(&ws);
        if ws.is_empty() || !ws_path.is_dir() {
            drop(guard);
            return Err(FeatureError::InvalidInput {
                code: "invalid_workspace",
                message: "Workspace directory does not exist".to_string(),
            });
        }
        let base_branch = feature.base_branch.trim().to_string();
        let feature_branch = feature.feature_branch.trim().to_string();
        if base_branch.is_empty() || feature_branch.is_empty() {
            drop(guard);
            return Err(FeatureError::InvalidTransition {
                code: "missing_branch_info",
                message: "Feature has no recorded base or feature branch to resolve".to_string(),
            });
        }
        if base_branch == feature_branch {
            drop(guard);
            return Err(FeatureError::InvalidInput {
                code: "same_branch",
                message: "Feature branch and base branch must be different".to_string(),
            });
        }

        let Some(launcher) = self.brainstorm_launcher() else {
            drop(guard);
            return Err(FeatureError::Conflict {
                code: "resolver_unavailable",
                message: "Conflict resolution session launcher is not configured".to_string(),
            });
        };

        let group_id = self
            .ensure_feature_group(&feature, now_ms)
            .unwrap_or_else(|| feature.group_id.clone());
        let prompt = build_merge_conflict_prompt(
            &feature.title,
            &base_branch,
            &feature_branch,
            conflict_files,
            has_binary,
            has_delete_modify,
        );
        let session_title = truncate_chars(
            &format!("Resolve Conflict: {}", feature.title.trim()),
            MAX_WORKFLOW_NAME_CHARS,
        )
        .trim_end()
        .to_string();

        let session_id = match launcher.start_brainstorm_session(
            &feature.workspace_path,
            &session_title,
            &group_id,
            feature.default_agent.clone(),
            &feature.default_model,
            feature.auto_approve,
            &prompt,
            now_ms,
        ) {
            Ok(sid) if !sid.trim().is_empty() => sid.trim().to_string(),
            Ok(_) => {
                drop(guard);
                return Err(FeatureError::Conflict {
                    code: "resolver_failed",
                    message: "Conflict resolution launcher returned an empty session ID"
                        .to_string(),
                });
            }
            Err(err) => {
                drop(guard);
                return Err(FeatureError::Conflict {
                    code: "resolver_failed",
                    message: err,
                });
            }
        };

        drop(guard);
        self.notify_changed();
        Ok(session_id)
    }

    /// Launches an interactive agent session in the feature's workspace pre-filled
    /// with the failing Evaluate Result details so the user can fix them directly.
    pub fn start_evaluate_fix_session(
        &self,
        id: &str,
        evaluation_report: &str,
        now_ms: i64,
    ) -> Result<String, FeatureError> {
        let fid = id.trim().to_string();
        let (feature, guard) = self.ensure_not_busy_and_reserve(&fid)?;
        let ws = feature.workspace_path.trim().to_string();
        let ws_path = Path::new(&ws);
        if ws.is_empty() || !ws_path.is_dir() {
            drop(guard);
            return Err(FeatureError::InvalidInput {
                code: "invalid_workspace",
                message: "Workspace directory does not exist".to_string(),
            });
        }

        let Some(launcher) = self.brainstorm_launcher() else {
            drop(guard);
            return Err(FeatureError::Conflict {
                code: "resolver_unavailable",
                message: "Agent session launcher is not configured".to_string(),
            });
        };

        let group_id = self
            .ensure_feature_group(&feature, now_ms)
            .unwrap_or_else(|| feature.group_id.clone());
        let report = if evaluation_report.trim().is_empty() {
            feature.evaluation_report.as_str()
        } else {
            evaluation_report
        };
        let prompt = build_evaluate_fix_prompt(
            &feature.title,
            &feature.feature_branch,
            &feature.base_branch,
            report,
        );
        let session_title = truncate_chars(
            &format!("Fix Evaluation: {}", feature.title.trim()),
            MAX_WORKFLOW_NAME_CHARS,
        )
        .trim_end()
        .to_string();

        let session_id = match launcher.start_brainstorm_session(
            &feature.workspace_path,
            &session_title,
            &group_id,
            feature.default_agent.clone(),
            &feature.default_model,
            feature.auto_approve,
            &prompt,
            now_ms,
        ) {
            Ok(sid) if !sid.trim().is_empty() => sid.trim().to_string(),
            Ok(_) => {
                drop(guard);
                return Err(FeatureError::Conflict {
                    code: "resolver_failed",
                    message: "Fix session launcher returned an empty session ID".to_string(),
                });
            }
            Err(err) => {
                drop(guard);
                return Err(FeatureError::Conflict {
                    code: "resolver_failed",
                    message: err,
                });
            }
        };

        drop(guard);
        self.notify_changed();
        Ok(session_id)
    }

    /// Re-runs the feature's evaluate commands against its integration worktree (when
    /// present) or workspace directory, persists the updated `evaluation_report`, and
    /// returns the structured outcome.
    pub fn re_evaluate_feature(
        &self,
        id: &str,
        now_ms: i64,
    ) -> Result<ReEvaluateOutcome, FeatureError> {
        let fid = id.trim().to_string();
        let (mut feature, guard) = self.ensure_not_busy_and_reserve(&fid)?;
        let ws = feature.workspace_path.trim().to_string();
        let ws_path = Path::new(&ws);
        if ws.is_empty() || !ws_path.is_dir() {
            drop(guard);
            return Err(FeatureError::InvalidInput {
                code: "invalid_workspace",
                message: "Workspace directory does not exist".to_string(),
            });
        }

        let mut commands: Vec<String> = feature
            .execution_policy
            .evaluate_commands
            .iter()
            .map(|c| c.trim().to_string())
            .filter(|c| !c.is_empty())
            .collect();
        if commands.is_empty() {
            commands = extract_evaluate_commands_from_report(&feature.evaluation_report);
        }
        if commands.is_empty() {
            drop(guard);
            return Err(FeatureError::InvalidInput {
                code: "no_evaluate_commands",
                message: "No evaluate commands configured for this feature".to_string(),
            });
        }

        let run_id = feature.active_run_id.trim();
        let eval_cwd = if !run_id.is_empty() {
            crate::workflow::engine::integration_worktree_path(&ws, run_id)
                .ok()
                .filter(|p| p.exists())
                .unwrap_or_else(|| PathBuf::from(&ws))
        } else {
            PathBuf::from(&ws)
        };

        let (passed, report) = run_feature_evaluate_commands(&eval_cwd, &commands);
        feature.evaluation_report = report.clone();
        feature.updated_at_ms = now_ms;
        if let Err(err) = upsert_feature(&self.settings_store, &feature) {
            drop(guard);
            return Err(err);
        }

        drop(guard);
        self.notify_changed();
        Ok(ReEvaluateOutcome {
            passed,
            report,
            commands,
        })
    }

    /// Deletes an idle [`Feature`] record from `state.db` while leaving all linked sessions
    /// and transcripts intact. Rejects with `Conflict("feature_busy")` while a planning or
    /// execution run is active.
    pub fn delete_feature(&self, id: &str, _now_ms: i64) -> Result<(), FeatureError> {
        let fid = id.trim().to_string();
        let (plan_id, active_id) = {
            let guard = self.lock_mu();
            if guard.starting_features.contains(&fid) {
                return Err(feature_busy_error());
            }
            let feature = self.load_feature_or_err(&fid)?;
            (
                feature.planning_run_id.trim().to_string(),
                feature.active_run_id.trim().to_string(),
            )
        };

        if self.is_run_active(&plan_id) || self.is_run_active(&active_id) {
            return Err(feature_busy_error());
        }

        {
            let guard = self.lock_mu();
            if guard.starting_features.contains(&fid) {
                return Err(feature_busy_error());
            }
            let current = self.load_feature_or_err(&fid)?;
            if current.planning_run_id.trim() != plan_id
                || current.active_run_id.trim() != active_id
            {
                return Err(feature_busy_error());
            }
            store_delete_feature(&self.settings_store, &fid)?;
        }

        self.notify_changed();
        Ok(())
    }

    /// Starts a read-only AI planning run for an unconfirmed feature.
    ///
    /// On valid JSON output the existing `Draft` tasks are replaced and `plan_error` is cleared;
    /// on parse failure or step error existing `Draft` tasks are preserved and `plan_error` is
    /// recorded. The feature title is only updated from the plan draft when blank or still equal
    /// to the auto-derived requirement placeholder.
    /// Opens a normal interactive chat session for brainstorming this feature.
    ///
    /// Preserves any existing `spec_markdown` draft while resetting `spec_approved` to `false`.
    pub fn start_brainstorm(&self, id: &str, now_ms: i64) -> Result<FeatureView, FeatureError> {
        let fid = id.trim().to_string();
        let (mut feature, guard) = self.ensure_not_busy_and_reserve(&fid)?;
        if feature.confirmed {
            drop(guard);
            return Err(FeatureError::InvalidTransition {
                code: "feature_already_confirmed",
                message: "Cannot start brainstorming for a confirmed feature".to_string(),
            });
        }

        let Some(launcher) = self.brainstorm_launcher() else {
            drop(guard);
            return Err(FeatureError::Conflict {
                code: "brainstorm_unavailable",
                message: "Brainstorm launcher is not configured".to_string(),
            });
        };

        let group_id = self
            .ensure_feature_group(&feature, now_ms)
            .unwrap_or_else(|| feature.group_id.clone());
        let prompt = build_brainstorm_kickoff_prompt(&feature.requirement, &feature.title);
        let session_title = truncate_chars(
            &format!("Brainstorm: {}", feature.title.trim()),
            MAX_WORKFLOW_NAME_CHARS,
        )
        .trim_end()
        .to_string();

        let session_id = match launcher.start_brainstorm_session(
            &feature.workspace_path,
            &session_title,
            &group_id,
            feature.default_agent.clone(),
            &feature.default_model,
            feature.auto_approve,
            &prompt,
            now_ms,
        ) {
            Ok(sid) if !sid.trim().is_empty() => sid.trim().to_string(),
            Ok(_) => {
                drop(guard);
                return Err(FeatureError::Conflict {
                    code: "brainstorm_failed",
                    message: "Brainstorm launcher returned an empty session ID".to_string(),
                });
            }
            Err(err) => {
                drop(guard);
                return Err(FeatureError::Conflict {
                    code: "brainstorm_failed",
                    message: err,
                });
            }
        };

        {
            let _mu = self.lock_mu();
            feature = self.load_feature_or_err(&fid)?;
            feature.brainstorm_session_id = session_id;
            if !group_id.trim().is_empty() {
                feature.group_id = group_id;
            }
            feature.spec_approved = false;
            feature.spec_approved_at_ms = None;
            feature.spec_error.clear();
            feature.updated_at_ms = now_ms;
            upsert_feature(&self.settings_store, &feature)?;
        }
        drop(guard);

        self.notify_changed();
        self.get_view(&fid)
    }

    /// Triggers a single-step workflow run that continues `brainstorm_session_id` to
    /// summarize the discussion into `spec_markdown`.
    pub fn draft_spec(
        &self,
        id: &str,
        note: Option<&str>,
        now_ms: i64,
    ) -> Result<FeatureView, FeatureError> {
        let note_str = note.unwrap_or("");
        if note_str.contains('\0') {
            return Err(invalid_input_nul("Spec draft note"));
        }

        let fid = id.trim().to_string();
        let (mut feature, guard) = self.ensure_not_busy_and_reserve(&fid)?;
        if feature.confirmed {
            drop(guard);
            return Err(FeatureError::InvalidTransition {
                code: "feature_already_confirmed",
                message: "Cannot draft spec for a confirmed feature".to_string(),
            });
        }

        let brainstorm_sid = feature.brainstorm_session_id.trim().to_string();
        if brainstorm_sid.is_empty() {
            drop(guard);
            return Err(FeatureError::InvalidTransition {
                code: "missing_brainstorm_session",
                message: "Start a brainstorm chat session before drafting a spec".to_string(),
            });
        }

        let prev_spec_error = feature.spec_error.clone();
        let prev_spec_run_id = feature.spec_draft_run_id.clone();
        {
            let _mu = self.lock_mu();
            feature.spec_error.clear();
            feature.spec_draft_run_id.clear();
            feature.updated_at_ms = now_ms;
            upsert_feature(&self.settings_store, &feature)?;
        }

        let prompt = build_spec_draft_prompt(&feature.requirement, &feature.title, note_str);
        let run_name = truncate_chars(
            &format!("Spec: {}", feature.title.trim()),
            MAX_WORKFLOW_NAME_CHARS,
        )
        .trim_end()
        .to_string();

        let start_input = StartRunInput {
            name: run_name,
            workspace_path: feature.workspace_path.clone(),
            project_name: feature.project_name.clone(),
            feature_id: feature.id.clone(),
            is_feature_spec_draft: true,
            default_agent: Some(feature.default_agent.clone()),
            auto_approve: Some(feature.auto_approve),
            input_title: feature.title.clone(),
            input_description: feature.requirement.clone(),
            steps: vec![WorkflowStepSpec {
                title: "Draft design spec".to_string(),
                kind: WorkflowStepKind::AgentPrompt,
                prompt,
                session_mode: Some(WorkflowSessionMode::Existing),
                target_session_id: brainstorm_sid,
                agent_type: Some(feature.default_agent.clone()),
                model: feature.default_model.clone(),
                ..Default::default()
            }],
            ..Default::default()
        };

        let run = match self.workflow_engine.start_run(start_input, now_ms) {
            Ok(run) => run,
            Err(err) => {
                {
                    let _mu = self.lock_mu();
                    if let Ok(mut current) = self.load_feature_or_err(&fid) {
                        current.spec_error = prev_spec_error;
                        current.spec_draft_run_id = prev_spec_run_id;
                        let _ = upsert_feature(&self.settings_store, &current);
                    }
                }
                drop(guard);
                return Err(err.into());
            }
        };

        {
            let mu = self.lock_mu();
            if run.status.is_active()
                && !mu.terminal_runs.contains(&run.id)
                && let Ok(mut current) = self.load_feature_or_err(&fid)
            {
                current.spec_draft_run_id = run.id.clone();
                current.updated_at_ms = now_ms;
                upsert_feature(&self.settings_store, &current)?;
            }
        }
        drop(guard);

        self.notify_changed();
        self.get_view(&fid)
    }

    /// Saves manual edits to `spec_markdown`. Editing after approval resets `spec_approved`.
    pub fn update_spec(
        &self,
        id: &str,
        spec_markdown: &str,
        now_ms: i64,
    ) -> Result<FeatureView, FeatureError> {
        if spec_markdown.contains('\0') {
            return Err(invalid_input_nul("Spec markdown"));
        }

        let fid = id.trim();
        let updated = {
            let _guard = self.lock_mu();
            let mut feature = self.load_feature_or_err(fid)?;
            if feature.confirmed {
                return Err(FeatureError::InvalidTransition {
                    code: "feature_already_confirmed",
                    message: "Cannot edit spec for a confirmed feature".to_string(),
                });
            }
            let next = spec_markdown.trim().to_string();
            if next != feature.spec_markdown.trim() {
                feature.spec_markdown = next;
                feature.spec_approved = false;
                feature.spec_approved_at_ms = None;
                feature.spec_error.clear();
                feature.updated_at_ms = now_ms;
                upsert_feature(&self.settings_store, &feature)?;
            }
            feature
        };

        self.notify_changed();
        Ok(self.build_view(updated))
    }

    /// Approves the current non-empty `spec_markdown`, unlocking spec-driven task generation.
    pub fn approve_spec(&self, id: &str, now_ms: i64) -> Result<FeatureView, FeatureError> {
        let fid = id.trim().to_string();
        let (mut feature, guard) = self.ensure_not_busy_and_reserve(&fid)?;
        if feature.confirmed {
            drop(guard);
            return Err(FeatureError::InvalidTransition {
                code: "feature_already_confirmed",
                message: "Cannot approve spec for a confirmed feature".to_string(),
            });
        }
        if feature.spec_markdown.trim().is_empty() {
            drop(guard);
            return Err(FeatureError::InvalidInput {
                code: "empty_spec",
                message: "Draft a design spec before approving".to_string(),
            });
        }

        {
            let _mu = self.lock_mu();
            feature.spec_approved = true;
            feature.spec_approved_at_ms = Some(now_ms);
            feature.spec_error.clear();
            feature.updated_at_ms = now_ms;
            upsert_feature(&self.settings_store, &feature)?;
        }
        drop(guard);

        self.notify_changed();
        self.get_view(&fid)
    }

    /// Writes `spec_markdown` to `<workspace>/docs/superpowers/specs/YYYY-MM-DD-<slug>-design.md`
    /// and returns `(updated_view, relative_exported_path)`.
    pub fn export_spec_to_repo(
        &self,
        id: &str,
        now_ms: i64,
    ) -> Result<(FeatureView, String), FeatureError> {
        let fid = id.trim();
        let feature = {
            let _guard = self.lock_mu();
            self.load_feature_or_err(fid)?
        };
        if feature.spec_markdown.trim().is_empty() {
            return Err(FeatureError::InvalidInput {
                code: "empty_spec",
                message: "Cannot export an empty spec".to_string(),
            });
        }

        let workspace_dir = PathBuf::from(feature.workspace_path.trim());
        if feature.workspace_path.trim().is_empty() || !workspace_dir.is_dir() {
            return Err(FeatureError::InvalidInput {
                code: "invalid_workspace",
                message: "Workspace directory does not exist".to_string(),
            });
        }

        let specs_dir = workspace_dir.join("docs").join("superpowers").join("specs");
        std::fs::create_dir_all(&specs_dir).map_err(|err| FeatureError::InvalidInput {
            code: "export_failed",
            message: format!("Failed to create specs directory: {err}"),
        })?;
        let canonical_specs_dir =
            std::fs::canonicalize(&specs_dir).map_err(|err| FeatureError::InvalidInput {
                code: "export_failed",
                message: format!("Failed to resolve specs directory: {err}"),
            })?;

        let rel_path = resolve_export_rel_path(
            &canonical_specs_dir,
            &feature.title,
            &feature.spec_exported_path,
            now_ms,
        )?;
        let target_file = workspace_dir.join(&rel_path);
        let file_name = target_file
            .file_name()
            .ok_or_else(|| FeatureError::InvalidInput {
                code: "invalid_export_path",
                message: "Export path must have a valid filename".to_string(),
            })?;
        let safe_target = canonical_specs_dir.join(file_name);
        if !safe_target.starts_with(&canonical_specs_dir) {
            return Err(FeatureError::InvalidInput {
                code: "invalid_export_path",
                message: "Export path escapes docs/superpowers/specs/".to_string(),
            });
        }
        if let Ok(meta) = std::fs::symlink_metadata(&safe_target)
            && meta.file_type().is_symlink()
        {
            return Err(FeatureError::InvalidInput {
                code: "invalid_export_path",
                message: "Export path cannot overwrite a symlink".to_string(),
            });
        }

        let mut content = feature.spec_markdown.trim().to_string();
        content.push('\n');
        std::fs::write(&safe_target, content).map_err(|err| FeatureError::InvalidInput {
            code: "export_failed",
            message: format!("Failed to write spec file: {err}"),
        })?;

        let updated = {
            let _guard = self.lock_mu();
            let mut current = self.load_feature_or_err(fid)?;
            current.spec_exported_path = rel_path.clone();
            current.updated_at_ms = now_ms;
            upsert_feature(&self.settings_store, &current)?;
            current
        };
        self.notify_changed();
        Ok((self.build_view(updated), rel_path))
    }

    pub fn trigger_plan(
        &self,
        id: &str,
        note: Option<&str>,
        now_ms: i64,
    ) -> Result<FeatureView, FeatureError> {
        self.trigger_plan_with_options(id, note, false, now_ms)
    }

    /// Triggers AI task breakdown for an unconfirmed feature.
    ///
    /// When the feature has a `brainstorm_session_id` and `!spec_approved`, this returns
    /// `InvalidTransition("spec_not_approved")` unless `skip_spec_check` is `true`.
    pub fn trigger_plan_with_options(
        &self,
        id: &str,
        note: Option<&str>,
        skip_spec_check: bool,
        now_ms: i64,
    ) -> Result<FeatureView, FeatureError> {
        let note_str = note.unwrap_or("");
        if note_str.contains('\0') {
            return Err(invalid_input_nul("Planning note"));
        }

        let fid = id.trim().to_string();
        let (mut feature, guard) = self.ensure_not_busy_and_reserve(&fid)?;
        if feature.confirmed {
            drop(guard);
            return Err(FeatureError::InvalidTransition {
                code: "feature_already_confirmed",
                message: "Cannot re-analyze a confirmed feature".to_string(),
            });
        }
        if !skip_spec_check
            && !feature.brainstorm_session_id.trim().is_empty()
            && !feature.spec_approved
        {
            drop(guard);
            return Err(FeatureError::InvalidTransition {
                code: "spec_not_approved",
                message: "Approve the design spec before generating tasks, or skip to Quick Plan"
                    .to_string(),
            });
        }

        let prev_plan_error = feature.plan_error.clone();
        let prev_planning_run_id = feature.planning_run_id.clone();
        {
            let _mu = self.lock_mu();
            feature.plan_error.clear();
            feature.planning_run_id.clear();
            feature.updated_at_ms = now_ms;
            upsert_feature(&self.settings_store, &feature)?;
        }

        let availability = self.resolve_agent_availability();
        let healthy_agents: Vec<AgentType> = availability
            .iter()
            .filter(|a| !a.exhausted)
            .map(|a| a.agent_type.clone())
            .collect();
        let prompt = if !skip_spec_check
            && feature.spec_approved
            && !feature.spec_markdown.trim().is_empty()
        {
            build_planning_prompt_from_spec_with_context(
                &feature.requirement,
                &feature.title,
                &feature.spec_markdown,
                note_str,
                &healthy_agents,
                None,
            )
        } else {
            build_planning_prompt_with_context(
                &feature.requirement,
                &feature.title,
                note_str,
                &healthy_agents,
                None,
            )
        };
        let plan_name = truncate_chars(
            &format!("Plan: {}", feature.title.trim()),
            MAX_WORKFLOW_NAME_CHARS,
        )
        .trim_end()
        .to_string();

        let start_input = StartRunInput {
            name: plan_name,
            workspace_path: feature.workspace_path.clone(),
            project_name: feature.project_name.clone(),
            feature_id: feature.id.clone(),
            is_feature_planning: true,
            default_agent: Some(feature.default_agent.clone()),
            auto_approve: Some(feature.auto_approve),
            input_title: feature.title.clone(),
            input_description: feature.requirement.clone(),
            steps: vec![WorkflowStepSpec {
                title: "Analyze & plan tasks".to_string(),
                kind: WorkflowStepKind::AgentPrompt,
                prompt,
                session_mode: Some(WorkflowSessionMode::New),
                agent_type: Some(feature.default_agent.clone()),
                model: feature.default_model.clone(),
                ..Default::default()
            }],
            ..Default::default()
        };

        let run = match self.workflow_engine.start_run(start_input, now_ms) {
            Ok(run) => run,
            Err(err) => {
                {
                    let _mu = self.lock_mu();
                    if let Ok(mut current) = self.load_feature_or_err(&fid) {
                        current.plan_error = prev_plan_error;
                        current.planning_run_id = prev_planning_run_id;
                        let _ = upsert_feature(&self.settings_store, &current);
                    }
                }
                drop(guard);
                return Err(err.into());
            }
        };

        {
            let mu = self.lock_mu();
            if run.status.is_active()
                && !mu.terminal_runs.contains(&run.id)
                && let Ok(mut current) = self.load_feature_or_err(&fid)
            {
                current.planning_run_id = run.id.clone();
                current.updated_at_ms = now_ms;
                upsert_feature(&self.settings_store, &current)?;
            }
        }
        drop(guard);

        self.notify_changed();
        self.get_view(&fid)
    }

    /// Confirms an unconfirmed feature plan, converting all `Draft` tasks to `Todo`.
    pub fn confirm_feature(&self, id: &str, now_ms: i64) -> Result<FeatureView, FeatureError> {
        let fid = id.trim().to_string();
        let (plan_id, _) = {
            let guard = self.lock_mu();
            if guard.starting_features.contains(&fid) {
                return Err(feature_busy_error());
            }
            let feature = self.load_feature_or_err(&fid)?;
            (
                feature.planning_run_id.trim().to_string(),
                feature.active_run_id.trim().to_string(),
            )
        };

        if self.is_run_active(&plan_id) {
            return Err(feature_busy_error());
        }

        let feature = {
            let guard = self.lock_mu();
            if guard.starting_features.contains(&fid) {
                return Err(feature_busy_error());
            }
            let mut feature = self.load_feature_or_err(&fid)?;
            if feature.planning_run_id.trim() != plan_id {
                return Err(feature_busy_error());
            }
            if feature.tasks.is_empty() {
                return Err(FeatureError::InvalidInput {
                    code: "empty_tasks",
                    message: "Add at least one task before confirming the feature".to_string(),
                });
            }
            feature.confirmed = true;
            feature.planning_run_id.clear();
            feature.plan_error.clear();
            for task in &mut feature.tasks {
                if task.status == FeatureTaskStatus::Draft {
                    task.status = FeatureTaskStatus::Todo;
                    task.updated_at_ms = now_ms;
                }
            }
            normalize_task_orders(&mut feature.tasks);
            feature.updated_at_ms = now_ms;
            refresh_feature_finished_at(&mut feature, now_ms);
            upsert_feature(&self.settings_store, &feature)?;
            feature
        };

        self.notify_changed();
        Ok(self.build_view(feature))
    }

    /// Appends a task to `feature_id` (`Draft` before confirm, `Todo` after confirm).
    pub fn add_task(
        &self,
        feature_id: &str,
        input: CreateTaskInput,
        now_ms: i64,
    ) -> Result<FeatureView, FeatureError> {
        if contains_nul(&[&input.title, &input.description, &input.model])
            || input.acceptance_criteria.iter().any(|c| c.contains('\0'))
        {
            return Err(FeatureError::InvalidInput {
                code: "invalid_input",
                message: "Task fields cannot contain NUL bytes".to_string(),
            });
        }

        let title = validate_title(
            &input.title,
            MAX_TASK_TITLE_CHARS,
            "invalid_task_title",
            "Task title",
        )?;
        let acceptance_criteria = clean_acceptance_criteria(input.acceptance_criteria);

        let feature = {
            let _guard = self.lock_mu();
            let mut feature = self.load_feature_or_err(feature_id)?;
            let status = if feature.confirmed {
                FeatureTaskStatus::Todo
            } else {
                FeatureTaskStatus::Draft
            };
            let order = feature.tasks.len();
            feature.tasks.push(FeatureTask {
                id: new_task_id(),
                title,
                description: input.description.trim().to_string(),
                acceptance_criteria,
                status,
                order,
                agent_type: input.agent_type,
                model: input.model.trim().to_string(),
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
                ..Default::default()
            });
            normalize_task_orders(&mut feature.tasks);
            feature.updated_at_ms = now_ms;
            feature.finished_at_ms = None;
            upsert_feature(&self.settings_store, &feature)?;
            feature
        };

        self.notify_changed();
        Ok(self.build_view(feature))
    }

    /// Updates a non-running task inside `feature_id`.
    pub fn update_task(
        &self,
        feature_id: &str,
        task_id: &str,
        input: UpdateTaskInput,
        now_ms: i64,
    ) -> Result<FeatureView, FeatureError> {
        if let Some(ref title) = input.title
            && title.contains('\0')
        {
            return Err(invalid_input_nul("Task title"));
        }
        if let Some(ref desc) = input.description
            && desc.contains('\0')
        {
            return Err(invalid_input_nul("Task description"));
        }
        if let Some(ref model) = input.model
            && model.contains('\0')
        {
            return Err(invalid_input_nul("Task model"));
        }
        if let Some(ref criteria) = input.acceptance_criteria
            && criteria.iter().any(|c| c.contains('\0'))
        {
            return Err(invalid_input_nul("Acceptance criteria"));
        }

        let validated_title = match input.title {
            Some(ref raw) => Some(validate_title(
                raw,
                MAX_TASK_TITLE_CHARS,
                "invalid_task_title",
                "Task title",
            )?),
            None => None,
        };

        let tid = task_id.trim();
        let active_run_id_hint = {
            let _guard = self.lock_mu();
            self.load_feature_or_err(feature_id)?
                .active_run_id
                .trim()
                .to_string()
        };
        let has_active_run =
            !active_run_id_hint.is_empty() && self.is_run_active(&active_run_id_hint);

        let (feature, updated_task_opt) = {
            let _guard = self.lock_mu();
            let mut feature = self.load_feature_or_err(feature_id)?;
            let confirmed = feature.confirmed;
            let default_agent = feature.default_agent.clone();
            let task = feature
                .tasks
                .iter_mut()
                .find(|t| t.id.trim() == tid)
                .ok_or_else(|| FeatureError::NotFound {
                    code: "task_not_found",
                    message: format!("Task '{tid}' not found"),
                })?;

            if task.status == FeatureTaskStatus::Doing && has_active_run {
                return Err(FeatureError::Conflict {
                    code: "task_running",
                    message: "Cannot modify a task while it is running".to_string(),
                });
            }

            let prev_effective_agent = task
                .agent_type
                .clone()
                .unwrap_or_else(|| default_agent.clone());

            if let Some(title) = validated_title {
                task.title = title;
            }
            if let Some(desc) = input.description {
                task.description = desc.trim().to_string();
            }
            if let Some(criteria) = input.acceptance_criteria {
                task.acceptance_criteria = clean_acceptance_criteria(criteria);
            }
            if let Some(agent_opt) = input.agent_type {
                let next_effective_agent =
                    agent_opt.clone().unwrap_or_else(|| default_agent.clone());
                if next_effective_agent != prev_effective_agent {
                    task.latest_session_id.clear();
                }
                task.agent_type = agent_opt;
            }
            if let Some(model) = input.model {
                task.model = model.trim().to_string();
            }
            if let Some(target_status) = input.status {
                if target_status == FeatureTaskStatus::Doing {
                    return Err(FeatureError::InvalidTransition {
                        code: "invalid_task_status",
                        message: "Cannot manually set task status to doing".to_string(),
                    });
                }
                if !confirmed && target_status != FeatureTaskStatus::Draft {
                    return Err(FeatureError::InvalidTransition {
                        code: "feature_not_confirmed",
                        message: "Confirm the feature before moving tasks out of draft".to_string(),
                    });
                }
                if confirmed && target_status == FeatureTaskStatus::Draft {
                    return Err(FeatureError::InvalidTransition {
                        code: "invalid_task_status",
                        message: "Cannot move a task back to draft after confirmation".to_string(),
                    });
                }
                task.status = target_status;
                match target_status {
                    FeatureTaskStatus::Done => {
                        task.finished_at_ms = Some(now_ms);
                        task.last_error.clear();
                    }
                    FeatureTaskStatus::Todo | FeatureTaskStatus::Reopen => {
                        task.finished_at_ms = None;
                        task.last_error.clear();
                    }
                    FeatureTaskStatus::Review
                    | FeatureTaskStatus::Failed
                    | FeatureTaskStatus::Draft
                    | FeatureTaskStatus::Doing => {}
                }
            }

            task.updated_at_ms = now_ms;
            let updated_task = task.clone();
            feature.updated_at_ms = now_ms;
            refresh_feature_finished_at(&mut feature, now_ms);
            upsert_feature(&self.settings_store, &feature)?;
            (feature, Some(updated_task))
        };

        if let Some(updated_task) = updated_task_opt
            && !feature.active_run_id.trim().is_empty()
        {
            let prompt = build_task_prompt(&feature, &updated_task, false);
            let _ = self.workflow_engine.sync_feature_task_to_paused_run(
                &feature.active_run_id,
                &updated_task.id,
                &updated_task.title,
                updated_task.agent_type.clone(),
                &updated_task.model,
                &prompt,
                now_ms,
            );
        }

        self.notify_changed();
        Ok(self.build_view(feature))
    }

    /// Removes a non-running task from `feature_id` and normalizes remaining order indices.
    pub fn delete_task(
        &self,
        feature_id: &str,
        task_id: &str,
        now_ms: i64,
    ) -> Result<FeatureView, FeatureError> {
        let tid = task_id.trim();
        let feature = {
            let _guard = self.lock_mu();
            let mut feature = self.load_feature_or_err(feature_id)?;
            let pos = feature
                .tasks
                .iter()
                .position(|t| t.id.trim() == tid)
                .ok_or_else(|| FeatureError::NotFound {
                    code: "task_not_found",
                    message: format!("Task '{tid}' not found"),
                })?;

            if feature.tasks[pos].status == FeatureTaskStatus::Doing {
                return Err(FeatureError::Conflict {
                    code: "task_running",
                    message: "Cannot delete a task while it is running".to_string(),
                });
            }

            feature.tasks.remove(pos);
            normalize_task_orders(&mut feature.tasks);
            feature.updated_at_ms = now_ms;
            refresh_feature_finished_at(&mut feature, now_ms);
            upsert_feature(&self.settings_store, &feature)?;
            feature
        };

        self.notify_changed();
        Ok(self.build_view(feature))
    }

    /// Reorders tasks in `feature_id` according to `task_ids` (must be an exact permutation).
    pub fn reorder_tasks(
        &self,
        feature_id: &str,
        task_ids: &[String],
        now_ms: i64,
    ) -> Result<FeatureView, FeatureError> {
        let feature = {
            let _guard = self.lock_mu();
            let mut feature = self.load_feature_or_err(feature_id)?;
            if feature
                .tasks
                .iter()
                .any(|t| t.status == FeatureTaskStatus::Doing)
            {
                return Err(FeatureError::Conflict {
                    code: "task_running",
                    message: "Cannot reorder tasks while a task is running".to_string(),
                });
            }

            if task_ids.len() != feature.tasks.len() {
                return Err(FeatureError::InvalidInput {
                    code: "invalid_task_order",
                    message: "Reorder list must include every task exactly once".to_string(),
                });
            }

            let mut seen = HashSet::with_capacity(task_ids.len());
            let mut reordered = Vec::with_capacity(task_ids.len());
            for raw in task_ids {
                let tid = raw.trim();
                if tid.is_empty() || !seen.insert(tid.to_string()) {
                    return Err(FeatureError::InvalidInput {
                        code: "invalid_task_order",
                        message: "Reorder list contains empty or duplicate task ids".to_string(),
                    });
                }
                let Some(pos) = feature.tasks.iter().position(|t| t.id.trim() == tid) else {
                    return Err(FeatureError::InvalidInput {
                        code: "invalid_task_order",
                        message: format!("Unknown task id '{tid}' in reorder list"),
                    });
                };
                reordered.push(feature.tasks.swap_remove(pos));
            }

            normalize_task_orders(&mut reordered);
            feature.tasks = reordered;
            feature.updated_at_ms = now_ms;
            upsert_feature(&self.settings_store, &feature)?;
            feature
        };

        self.notify_changed();
        Ok(self.build_view(feature))
    }

    /// Compiles and launches a sequential execution run for pending tasks in `feature_id`.
    pub fn run_feature(
        &self,
        feature_id: &str,
        advance_mode_override: Option<FeatureAdvanceMode>,
        start_from_task_id: Option<&str>,
        now_ms: i64,
    ) -> Result<FeatureView, FeatureError> {
        self.start_execution_run(
            feature_id,
            advance_mode_override,
            ExecutionTarget::Feature { start_from_task_id },
            "",
            now_ms,
        )
    }

    /// Compiles and launches an execution run for a single task inside `feature_id`.
    pub fn run_task(
        &self,
        feature_id: &str,
        task_id: &str,
        advance_mode_override: Option<FeatureAdvanceMode>,
        now_ms: i64,
    ) -> Result<FeatureView, FeatureError> {
        self.start_execution_run(
            feature_id,
            advance_mode_override,
            ExecutionTarget::SingleTask { task_id },
            "",
            now_ms,
        )
    }

    /// Decides a workflow checkpoint and, when continuing past the final checkpoint of a
    /// completed feature execution run (such as a single-task run), automatically launches
    /// the next runnable task(s) in the feature after the just-completed task.
    pub fn decide_checkpoint(
        &self,
        run_id: &str,
        input: CheckpointDecisionInput,
        now_ms: i64,
    ) -> Result<WorkflowRun, WorkflowError> {
        let action = input.action;
        let reviewer_note = input.note.trim().to_string();
        let run = self
            .workflow_engine
            .decide_checkpoint(run_id, input, now_ms)?;

        if action == CheckpointDecisionAction::Continue
            && run.status == WorkflowRunStatus::Completed
            && !run.is_feature_planning
            && !run.feature_id.trim().is_empty()
        {
            self.try_continue_next_feature_task(&run, &reviewer_note, now_ms);
        }

        Ok(run)
    }

    fn try_continue_next_feature_task(
        &self,
        completed_run: &WorkflowRun,
        reviewer_note: &str,
        now_ms: i64,
    ) {
        let fid = completed_run.feature_id.trim();
        if fid.is_empty() {
            return;
        }
        let completed_task_id = if !completed_run.task_id.trim().is_empty() {
            completed_run.task_id.trim().to_string()
        } else {
            completed_run
                .steps
                .iter()
                .rev()
                .find(|st| !st.spec.task_id.trim().is_empty())
                .map(|st| st.spec.task_id.trim().to_string())
                .unwrap_or_default()
        };
        if completed_task_id.is_empty() {
            return;
        }

        let next_task_id = {
            let _guard = self.lock_mu();
            let Ok(Some(feature)) = get_feature(&self.settings_store, fid) else {
                return;
            };
            if !feature.confirmed
                || !feature.active_run_id.trim().is_empty()
                || !feature.planning_run_id.trim().is_empty()
            {
                return;
            }
            let mut indexed: Vec<(usize, &FeatureTask)> =
                feature.tasks.iter().enumerate().collect();
            indexed.sort_by_key(|(idx, task)| (task.order, *idx));
            let Some(pos) = indexed
                .iter()
                .position(|(_, task)| task.id.trim() == completed_task_id)
            else {
                return;
            };
            indexed[pos.saturating_add(1)..]
                .iter()
                .find(|(_, task)| {
                    matches!(
                        task.status,
                        FeatureTaskStatus::Todo
                            | FeatureTaskStatus::Reopen
                            | FeatureTaskStatus::Failed
                    )
                })
                .map(|(_, task)| task.id.clone())
        };

        if let Some(next_tid) = next_task_id {
            let _ = self.start_execution_run(
                fid,
                None,
                ExecutionTarget::Feature {
                    start_from_task_id: Some(&next_tid),
                },
                reviewer_note,
                now_ms,
            );
        }
    }

    fn start_execution_run(
        &self,
        feature_id: &str,
        advance_mode_override: Option<FeatureAdvanceMode>,
        target: ExecutionTarget<'_>,
        initial_reviewer_note: &str,
        now_ms: i64,
    ) -> Result<FeatureView, FeatureError> {
        let fid = feature_id.trim().to_string();
        let (mut feature, guard) = self.ensure_not_busy_and_reserve(&fid)?;

        let mode = advance_mode_override.unwrap_or(feature.advance_mode);
        let mut start_input = match target {
            ExecutionTarget::Feature { start_from_task_id } => {
                compile_feature_run(&feature, mode, start_from_task_id)?
            }
            ExecutionTarget::SingleTask { task_id } => {
                compile_single_task_run(&feature, task_id, mode)?
            }
        };

        // Fallback to a new session when the task's previous session was deleted
        // or belongs to a different coding agent than the task now requests.
        if let Some(ref runner) = self.workflow_engine.inner.runner {
            let mut agent_step_pos = 0usize;
            for step in &mut start_input.steps {
                if step.kind != WorkflowStepKind::AgentPrompt {
                    continue;
                }
                let include_prev_output = agent_step_pos > 0;
                agent_step_pos = agent_step_pos.saturating_add(1);
                if step.session_mode != Some(WorkflowSessionMode::Existing) {
                    continue;
                }
                let target_sid = step.target_session_id.trim();
                let effective_agent = step
                    .agent_type
                    .clone()
                    .unwrap_or_else(|| feature.default_agent.clone());
                let can_reuse = !target_sid.is_empty()
                    && runner
                        .get_session(target_sid)
                        .is_some_and(|sess| sess.agent_type == effective_agent);
                if !can_reuse {
                    step.session_mode = Some(WorkflowSessionMode::New);
                    step.target_session_id.clear();
                    if let Some(task) = feature.tasks.iter().find(|t| t.id == step.task_id) {
                        step.prompt = build_task_prompt(&feature, task, include_prev_output);
                    }
                }
            }
        }

        let trimmed_reviewer_note = initial_reviewer_note.trim();
        if !trimmed_reviewer_note.is_empty()
            && let Some(first_agent_step) = start_input
                .steps
                .iter_mut()
                .find(|step| step.kind == WorkflowStepKind::AgentPrompt)
        {
            first_agent_step
                .prompt
                .push_str("\n\nAdditional instructions from reviewer:\n");
            first_agent_step.prompt.push_str(trimmed_reviewer_note);
        }

        if start_input.group_id.trim().is_empty()
            && let Some(group_id) = self.ensure_feature_group(&feature, now_ms)
        {
            start_input.group_id = group_id.clone();
            feature.group_id = group_id;
            let _mu = self.lock_mu();
            if let Ok(mut current) = self.load_feature_or_err(&fid)
                && current.group_id.trim().is_empty()
            {
                current.group_id = feature.group_id.clone();
                current.updated_at_ms = now_ms;
                let _ = upsert_feature(&self.settings_store, &current);
            }
        }

        let prev_active_run_id = feature.active_run_id.clone();
        if !prev_active_run_id.trim().is_empty() {
            let _mu = self.lock_mu();
            if let Ok(mut current) = self.load_feature_or_err(&fid) {
                current.active_run_id.clear();
                current.updated_at_ms = now_ms;
                upsert_feature(&self.settings_store, &current)?;
            }
        }

        let run = match self.workflow_engine.start_run(start_input, now_ms) {
            Ok(run) => run,
            Err(err) => {
                if !prev_active_run_id.trim().is_empty() {
                    let _mu = self.lock_mu();
                    if let Ok(mut current) = self.load_feature_or_err(&fid) {
                        current.active_run_id = prev_active_run_id;
                        let _ = upsert_feature(&self.settings_store, &current);
                    }
                }
                drop(guard);
                return Err(err.into());
            }
        };

        let run_sync = (
            run.feature_branch.trim().to_string(),
            run.base_branch.trim().to_string(),
            run.evaluation_report.clone(),
        );
        {
            let mu = self.lock_mu();
            if let Ok(mut current) = self.load_feature_or_err(&fid) {
                let mut row_changed = apply_run_sync_fields(&mut current, Some(&run_sync));
                if run.status.is_active() && !mu.terminal_runs.contains(&run.id) {
                    current.active_run_id = run.id.clone();
                    row_changed = true;
                }
                if row_changed {
                    current.updated_at_ms = now_ms;
                    upsert_feature(&self.settings_store, &current)?;
                }
            }
        }
        drop(guard);

        self.notify_changed();
        self.get_view(&fid)
    }

    /// Reconciles persisted feature run pointers against [`WorkflowEngine`] after app startup.
    ///
    /// - Paused/running/waiting execution runs remain attached so users can resume them.
    /// - Terminal or missing execution runs clear `active_run_id` and mark any `Doing` task
    ///   as `Failed("Interrupted on app restart")`.
    /// - Interrupted (`Paused`, `Failed`, `Cancelled`, or missing) planning runs clear
    ///   `planning_run_id` and record `plan_error` (paused planning runs are also cancelled).
    pub fn reconcile_on_startup(&self, now_ms: i64) {
        let features = {
            let _guard = self.lock_mu();
            match list_features(&self.settings_store) {
                Ok(list) => list,
                Err(_) => return,
            }
        };

        let mut plan_actions: Vec<(String, String, PlanningReconcileAction)> = Vec::new();
        let mut spec_actions: Vec<(String, String, PlanningReconcileAction)> = Vec::new();
        let mut exec_clears: Vec<(String, String)> = Vec::new();

        for feature in features {
            let plan_id = feature.planning_run_id.trim().to_string();
            if !plan_id.is_empty() {
                let action = match self.workflow_engine.get_run(&plan_id) {
                    Ok(run) => match run.status {
                        WorkflowRunStatus::Running | WorkflowRunStatus::WaitingCheckpoint => {
                            PlanningReconcileAction::Keep
                        }
                        WorkflowRunStatus::Paused => PlanningReconcileAction::CancelAndSetError {
                            run_id: plan_id.clone(),
                            error: ERR_INTERRUPTED_ON_RESTART.to_string(),
                        },
                        WorkflowRunStatus::Completed => PlanningReconcileAction::ClearOnly,
                        WorkflowRunStatus::Failed | WorkflowRunStatus::Cancelled => {
                            let err = if !run.error_message.trim().is_empty() {
                                run.error_message.trim().to_string()
                            } else {
                                ERR_INTERRUPTED_ON_RESTART.to_string()
                            };
                            PlanningReconcileAction::SetError { error: err }
                        }
                    },
                    Err(_) => PlanningReconcileAction::SetError {
                        error: ERR_INTERRUPTED_ON_RESTART.to_string(),
                    },
                };
                if !matches!(action, PlanningReconcileAction::Keep) {
                    plan_actions.push((feature.id.clone(), plan_id, action));
                }
            }

            let spec_id = feature.spec_draft_run_id.trim().to_string();
            if !spec_id.is_empty() {
                let action = match self.workflow_engine.get_run(&spec_id) {
                    Ok(run) => match run.status {
                        WorkflowRunStatus::Running | WorkflowRunStatus::WaitingCheckpoint => {
                            PlanningReconcileAction::Keep
                        }
                        WorkflowRunStatus::Paused => PlanningReconcileAction::CancelAndSetError {
                            run_id: spec_id.clone(),
                            error: ERR_INTERRUPTED_ON_RESTART.to_string(),
                        },
                        WorkflowRunStatus::Completed => PlanningReconcileAction::ClearOnly,
                        WorkflowRunStatus::Failed | WorkflowRunStatus::Cancelled => {
                            let err = if !run.error_message.trim().is_empty() {
                                run.error_message.trim().to_string()
                            } else {
                                ERR_INTERRUPTED_ON_RESTART.to_string()
                            };
                            PlanningReconcileAction::SetError { error: err }
                        }
                    },
                    Err(_) => PlanningReconcileAction::SetError {
                        error: ERR_INTERRUPTED_ON_RESTART.to_string(),
                    },
                };
                if !matches!(action, PlanningReconcileAction::Keep) {
                    spec_actions.push((feature.id.clone(), spec_id, action));
                }
            }

            let active_id = feature.active_run_id.trim().to_string();
            if !active_id.is_empty() {
                let still_active = self
                    .workflow_engine
                    .get_run(&active_id)
                    .is_ok_and(|run| run.status.is_active());
                if !still_active {
                    exec_clears.push((feature.id.clone(), active_id));
                }
            } else if feature
                .tasks
                .iter()
                .any(|task| task.status == FeatureTaskStatus::Doing)
            {
                exec_clears.push((feature.id.clone(), String::new()));
            }
        }

        // Cancel paused planning/spec-draft runs outside `self.mu`.
        for (_, _, action) in plan_actions.iter().chain(spec_actions.iter()) {
            if let PlanningReconcileAction::CancelAndSetError { run_id, .. } = action {
                let _ = self.workflow_engine.cancel_run(
                    run_id,
                    CancelRunInput {
                        stop_active_session: false,
                    },
                    now_ms,
                );
            }
        }

        let mut changed = false;
        {
            let _guard = self.lock_mu();
            for (fid, expected_plan_id, action) in plan_actions {
                let Ok(Some(mut feature)) = get_feature(&self.settings_store, &fid) else {
                    continue;
                };
                let mut row_changed = false;
                if feature.planning_run_id.trim() == expected_plan_id {
                    feature.planning_run_id.clear();
                    row_changed = true;
                }
                match action {
                    PlanningReconcileAction::Keep | PlanningReconcileAction::ClearOnly => {}
                    PlanningReconcileAction::CancelAndSetError { error, .. }
                    | PlanningReconcileAction::SetError { error } => {
                        if feature.plan_error.trim().is_empty() {
                            feature.plan_error = error;
                            row_changed = true;
                        }
                    }
                }
                if row_changed {
                    feature.updated_at_ms = now_ms;
                    if upsert_feature(&self.settings_store, &feature).is_ok() {
                        changed = true;
                    }
                }
            }

            for (fid, expected_spec_id, action) in spec_actions {
                let Ok(Some(mut feature)) = get_feature(&self.settings_store, &fid) else {
                    continue;
                };
                let mut row_changed = false;
                if feature.spec_draft_run_id.trim() == expected_spec_id {
                    feature.spec_draft_run_id.clear();
                    row_changed = true;
                }
                match action {
                    PlanningReconcileAction::Keep | PlanningReconcileAction::ClearOnly => {}
                    PlanningReconcileAction::CancelAndSetError { error, .. }
                    | PlanningReconcileAction::SetError { error } => {
                        if feature.spec_error.trim().is_empty() {
                            feature.spec_error = error;
                            row_changed = true;
                        }
                    }
                }
                if row_changed {
                    feature.updated_at_ms = now_ms;
                    if upsert_feature(&self.settings_store, &feature).is_ok() {
                        changed = true;
                    }
                }
            }

            for (fid, expected_active_id) in exec_clears {
                let Ok(Some(mut feature)) = get_feature(&self.settings_store, &fid) else {
                    continue;
                };
                if feature.active_run_id.trim() != expected_active_id {
                    continue;
                }
                feature.active_run_id.clear();
                for task in &mut feature.tasks {
                    if task.status == FeatureTaskStatus::Doing {
                        task.status = FeatureTaskStatus::Failed;
                        task.last_error = ERR_INTERRUPTED_ON_RESTART.to_string();
                        task.finished_at_ms = Some(now_ms);
                        task.updated_at_ms = now_ms;
                    }
                }
                feature.updated_at_ms = now_ms;
                refresh_feature_finished_at(&mut feature, now_ms);
                if upsert_feature(&self.settings_store, &feature).is_ok() {
                    changed = true;
                }
            }
        }

        if changed {
            self.notify_changed();
        }
    }

    fn fetch_run_sync_fields(&self, run_id: &str) -> Option<(String, String, String)> {
        let rid = run_id.trim();
        if rid.is_empty() {
            return None;
        }
        self.workflow_engine.get_run(rid).ok().map(|run| {
            (
                run.feature_branch.trim().to_string(),
                run.base_branch.trim().to_string(),
                run.evaluation_report,
            )
        })
    }
}

impl WorkflowTaskHook for FeatureManager {
    fn on_update_task_status(
        &self,
        feature_id: &str,
        task_id: &str,
        target_status: &str,
        run_id: &str,
        now_ms: i64,
    ) -> Result<bool, WorkflowError> {
        let fid = feature_id.trim();
        let tid = task_id.trim();
        let rid = run_id.trim();
        if fid.is_empty() || tid.is_empty() {
            return Ok(false);
        }
        let Some(target) = parse_task_status(target_status) else {
            return Ok(false);
        };

        let updated = {
            let _guard = self.lock_mu();
            let Some(mut feature) =
                get_feature(&self.settings_store, fid).map_err(feature_err_to_workflow)?
            else {
                return Ok(false);
            };
            if is_stale_run(&feature.active_run_id, rid) {
                return Ok(false);
            }
            let Some(task) = feature.tasks.iter_mut().find(|t| t.id.trim() == tid) else {
                return Ok(false);
            };
            task.status = target;
            match target {
                FeatureTaskStatus::Doing => {
                    task.started_at_ms = Some(now_ms);
                    task.finished_at_ms = None;
                    task.last_error.clear();
                }
                FeatureTaskStatus::Review => {
                    task.last_error.clear();
                }
                FeatureTaskStatus::Done => {
                    task.finished_at_ms = Some(now_ms);
                    task.last_error.clear();
                }
                FeatureTaskStatus::Failed => {
                    task.finished_at_ms = Some(now_ms);
                }
                FeatureTaskStatus::Todo | FeatureTaskStatus::Reopen | FeatureTaskStatus::Draft => {
                    task.finished_at_ms = None;
                    task.last_error.clear();
                }
            }
            task.updated_at_ms = now_ms;
            feature.updated_at_ms = now_ms;
            refresh_feature_finished_at(&mut feature, now_ms);
            upsert_feature(&self.settings_store, &feature).map_err(feature_err_to_workflow)?;
            true
        };

        if updated {
            self.notify_changed();
        }
        Ok(updated)
    }

    fn on_step_started(&self, feature_id: &str, task_id: &str, run_id: &str, now_ms: i64) {
        let fid = feature_id.trim();
        let tid = task_id.trim();
        let rid = run_id.trim();
        if fid.is_empty() {
            return;
        }

        let run_sync = self.fetch_run_sync_fields(rid);
        let changed = {
            let _guard = self.lock_mu();
            let Ok(Some(mut feature)) = get_feature(&self.settings_store, fid) else {
                return;
            };
            if is_stale_run(&feature.active_run_id, rid) {
                return;
            }
            let mut row_changed = apply_run_sync_fields(&mut feature, run_sync.as_ref());
            if !tid.is_empty()
                && let Some(task) = feature.tasks.iter_mut().find(|t| t.id.trim() == tid)
            {
                task.status = FeatureTaskStatus::Doing;
                task.started_at_ms = Some(now_ms);
                task.finished_at_ms = None;
                task.last_error.clear();
                task.updated_at_ms = now_ms;
                feature.finished_at_ms = None;
                row_changed = true;
            }
            if !row_changed {
                return;
            }
            feature.updated_at_ms = now_ms;
            upsert_feature(&self.settings_store, &feature).is_ok()
        };

        if changed {
            self.notify_changed();
        }
    }

    fn on_step_session_linked(
        &self,
        feature_id: &str,
        task_id: &str,
        run_id: &str,
        is_planning: bool,
        session_id: &str,
        now_ms: i64,
    ) {
        let fid = feature_id.trim();
        let tid = task_id.trim();
        let rid = run_id.trim();
        let sid = session_id.trim();
        if fid.is_empty() || sid.is_empty() {
            return;
        }

        let changed = {
            let _guard = self.lock_mu();
            let Ok(Some(mut feature)) = get_feature(&self.settings_store, fid) else {
                return;
            };
            if is_planning {
                if feature.confirmed || is_stale_run(&feature.planning_run_id, rid) {
                    return;
                }
                feature.planning_session_id = sid.to_string();
            } else {
                if is_stale_run(&feature.active_run_id, rid) || tid.is_empty() {
                    return;
                }
                let Some(task) = feature.tasks.iter_mut().find(|t| t.id.trim() == tid) else {
                    return;
                };
                if !task.session_ids.iter().any(|existing| existing == sid) {
                    task.session_ids.push(sid.to_string());
                }
                task.latest_session_id = sid.to_string();
                task.updated_at_ms = now_ms;
            }
            feature.updated_at_ms = now_ms;
            upsert_feature(&self.settings_store, &feature).is_ok()
        };

        if changed {
            self.notify_changed();
        }
    }

    fn on_step_completed(
        &self,
        feature_id: &str,
        task_id: &str,
        run_id: &str,
        is_planning: bool,
        output_summary: &str,
        now_ms: i64,
    ) {
        let fid = feature_id.trim();
        let tid = task_id.trim();
        let rid = run_id.trim();
        if fid.is_empty() {
            return;
        }

        let run_sync = if !is_planning {
            self.fetch_run_sync_fields(rid)
        } else {
            None
        };
        let changed = {
            let _guard = self.lock_mu();
            let Ok(Some(mut feature)) = get_feature(&self.settings_store, fid) else {
                return;
            };
            if is_planning {
                if feature.confirmed || is_stale_run(&feature.planning_run_id, rid) {
                    return;
                }
                match parse_planned_tasks(output_summary) {
                    Ok(draft) => {
                        let placeholder = placeholder_title(&feature.requirement);
                        if let Some(new_title) = draft.title {
                            let cur = feature.title.trim();
                            if cur.is_empty() || cur == placeholder {
                                feature.title = new_title;
                            }
                        }
                        let availability = self.resolve_agent_availability();
                        feature.tasks =
                            map_planned_tasks_to_feature_tasks(draft.tasks, &availability, now_ms);
                        feature.plan_error.clear();
                        feature.finished_at_ms = None;
                    }
                    Err(err_msg) => {
                        // Preserve existing Draft tasks on failed re-analyze parse.
                        feature.plan_error = err_msg;
                    }
                }
            } else {
                if is_stale_run(&feature.active_run_id, rid) {
                    return;
                }
                let mut row_changed = apply_run_sync_fields(&mut feature, run_sync.as_ref());
                if !tid.is_empty()
                    && let Some(task) = feature.tasks.iter_mut().find(|t| t.id.trim() == tid)
                {
                    task.output_summary = tail_chars(output_summary.trim(), MAX_PREV_OUTPUT_CHARS);
                    task.updated_at_ms = now_ms;
                    row_changed = true;
                }
                if !row_changed {
                    return;
                }
            }
            feature.updated_at_ms = now_ms;
            upsert_feature(&self.settings_store, &feature).is_ok()
        };

        if changed {
            self.notify_changed();
        }
    }

    fn on_step_failed(
        &self,
        feature_id: &str,
        task_id: &str,
        run_id: &str,
        is_planning: bool,
        error_message: &str,
        now_ms: i64,
    ) {
        let fid = feature_id.trim();
        let tid = task_id.trim();
        let rid = run_id.trim();
        if fid.is_empty() {
            return;
        }

        let run_sync = if !is_planning {
            self.fetch_run_sync_fields(rid)
        } else {
            None
        };
        let changed = {
            let _guard = self.lock_mu();
            let Ok(Some(mut feature)) = get_feature(&self.settings_store, fid) else {
                return;
            };
            if is_planning {
                if feature.confirmed || is_stale_run(&feature.planning_run_id, rid) {
                    return;
                }
                let trimmed = error_message.trim();
                feature.plan_error = if trimmed.is_empty() {
                    "Planning run failed".to_string()
                } else {
                    trimmed.to_string()
                };
            } else {
                if is_stale_run(&feature.active_run_id, rid) {
                    return;
                }
                let mut row_changed = apply_run_sync_fields(&mut feature, run_sync.as_ref());
                if !tid.is_empty()
                    && let Some(task) = feature.tasks.iter_mut().find(|t| t.id.trim() == tid)
                {
                    task.status = FeatureTaskStatus::Failed;
                    let trimmed = error_message.trim();
                    task.last_error = if trimmed.is_empty() {
                        "Task execution failed".to_string()
                    } else {
                        trimmed.to_string()
                    };
                    task.finished_at_ms = Some(now_ms);
                    task.updated_at_ms = now_ms;
                    feature.finished_at_ms = None;
                    row_changed = true;
                }
                if !row_changed {
                    return;
                }
            }
            feature.updated_at_ms = now_ms;
            upsert_feature(&self.settings_store, &feature).is_ok()
        };

        if changed {
            self.notify_changed();
        }
    }

    fn on_run_terminal(
        &self,
        feature_id: &str,
        run_id: &str,
        is_planning: bool,
        status: WorkflowRunStatus,
        now_ms: i64,
    ) {
        let fid = feature_id.trim();
        let rid = run_id.trim();
        let run_sync = if !is_planning && !fid.is_empty() {
            self.fetch_run_sync_fields(rid)
        } else {
            None
        };

        let changed = {
            let mut mu = self.lock_mu();
            mu.terminal_runs.insert(rid);
            if fid.is_empty() {
                false
            } else if let Ok(Some(mut feature)) = get_feature(&self.settings_store, fid) {
                let mut row_changed = false;
                if is_planning {
                    if !feature.planning_run_id.trim().is_empty()
                        && feature.planning_run_id.trim() == rid
                    {
                        feature.planning_run_id.clear();
                        row_changed = true;
                    }
                } else {
                    let run_matches_or_empty = !is_stale_run(&feature.active_run_id, rid);
                    if run_matches_or_empty
                        && apply_run_sync_fields(&mut feature, run_sync.as_ref())
                    {
                        row_changed = true;
                    }
                    if !feature.active_run_id.trim().is_empty()
                        && feature.active_run_id.trim() == rid
                    {
                        feature.active_run_id.clear();
                        row_changed = true;
                    }
                    if run_matches_or_empty {
                        match status {
                            WorkflowRunStatus::Cancelled => {
                                for task in &mut feature.tasks {
                                    if task.status == FeatureTaskStatus::Doing {
                                        task.status = FeatureTaskStatus::Todo;
                                        task.finished_at_ms = None;
                                        task.updated_at_ms = now_ms;
                                        row_changed = true;
                                    }
                                }
                            }
                            WorkflowRunStatus::Failed => {
                                for task in &mut feature.tasks {
                                    if task.status == FeatureTaskStatus::Doing {
                                        task.status = FeatureTaskStatus::Failed;
                                        if task.last_error.trim().is_empty() {
                                            task.last_error = "Task execution failed".to_string();
                                        }
                                        task.finished_at_ms = Some(now_ms);
                                        task.updated_at_ms = now_ms;
                                        row_changed = true;
                                    }
                                }
                            }
                            WorkflowRunStatus::Completed => {
                                let target = if feature.advance_mode == FeatureAdvanceMode::Confirm
                                {
                                    FeatureTaskStatus::Review
                                } else {
                                    FeatureTaskStatus::Done
                                };
                                for task in &mut feature.tasks {
                                    if task.status == FeatureTaskStatus::Doing {
                                        task.status = target;
                                        if target == FeatureTaskStatus::Done {
                                            task.finished_at_ms = Some(now_ms);
                                        }
                                        task.last_error.clear();
                                        task.updated_at_ms = now_ms;
                                        row_changed = true;
                                    }
                                }
                            }
                            WorkflowRunStatus::Running
                            | WorkflowRunStatus::WaitingCheckpoint
                            | WorkflowRunStatus::Paused => {}
                        }
                    }
                }
                if row_changed {
                    feature.updated_at_ms = now_ms;
                    refresh_feature_finished_at(&mut feature, now_ms);
                    upsert_feature(&self.settings_store, &feature).is_ok()
                } else {
                    false
                }
            } else {
                false
            }
        };

        if changed {
            self.notify_changed();
        }
    }

    fn on_spec_draft_completed(
        &self,
        feature_id: &str,
        run_id: &str,
        output_summary: &str,
        now_ms: i64,
    ) {
        let fid = feature_id.trim();
        let rid = run_id.trim();
        if fid.is_empty() {
            return;
        }

        let changed = {
            let _guard = self.lock_mu();
            let Ok(Some(mut feature)) = get_feature(&self.settings_store, fid) else {
                return;
            };
            if feature.confirmed || is_stale_run(&feature.spec_draft_run_id, rid) {
                return;
            }
            match extract_spec_markdown(output_summary) {
                Ok(spec_md) => {
                    feature.spec_markdown = spec_md;
                    feature.spec_approved = false;
                    feature.spec_approved_at_ms = None;
                    feature.spec_error.clear();
                }
                Err(err_msg) => {
                    // Preserve previous spec_markdown when draft extraction fails.
                    feature.spec_error = err_msg;
                }
            }
            feature.updated_at_ms = now_ms;
            upsert_feature(&self.settings_store, &feature).is_ok()
        };

        if changed {
            self.notify_changed();
        }
    }

    fn on_spec_draft_failed(
        &self,
        feature_id: &str,
        run_id: &str,
        error_message: &str,
        now_ms: i64,
    ) {
        let fid = feature_id.trim();
        let rid = run_id.trim();
        if fid.is_empty() {
            return;
        }

        let changed = {
            let _guard = self.lock_mu();
            let Ok(Some(mut feature)) = get_feature(&self.settings_store, fid) else {
                return;
            };
            if feature.confirmed || is_stale_run(&feature.spec_draft_run_id, rid) {
                return;
            }
            feature.spec_error = error_message.trim().to_string();
            feature.updated_at_ms = now_ms;
            upsert_feature(&self.settings_store, &feature).is_ok()
        };

        if changed {
            self.notify_changed();
        }
    }

    fn on_spec_draft_terminal(
        &self,
        feature_id: &str,
        run_id: &str,
        _status: WorkflowRunStatus,
        now_ms: i64,
    ) {
        let fid = feature_id.trim();
        let rid = run_id.trim();

        let changed = {
            let mut mu = self.lock_mu();
            mu.terminal_runs.insert(rid);
            if fid.is_empty() {
                false
            } else if let Ok(Some(mut feature)) = get_feature(&self.settings_store, fid) {
                if !feature.spec_draft_run_id.trim().is_empty()
                    && feature.spec_draft_run_id.trim() == rid
                {
                    feature.spec_draft_run_id.clear();
                    feature.updated_at_ms = now_ms;
                    upsert_feature(&self.settings_store, &feature).is_ok()
                } else {
                    false
                }
            } else {
                false
            }
        };

        if changed {
            self.notify_changed();
        }
    }
}

fn resolve_start_mode(
    explicit: Option<FeatureStartMode>,
    legacy_auto_plan: Option<bool>,
) -> FeatureStartMode {
    if let Some(mode) = explicit {
        return mode;
    }
    match legacy_auto_plan {
        Some(true) => FeatureStartMode::QuickPlan,
        Some(false) => FeatureStartMode::Manual,
        None => FeatureStartMode::Brainstorm,
    }
}

fn resolve_export_rel_path(
    canonical_specs_dir: &Path,
    title: &str,
    existing_rel_path: &str,
    now_ms: i64,
) -> Result<String, FeatureError> {
    let existing = existing_rel_path.trim();
    if !existing.is_empty() {
        let rel = Path::new(existing);
        let has_parent_dir = rel.components().any(|c| matches!(c, Component::ParentDir));
        let prefix = Path::new("docs").join("superpowers").join("specs");
        if existing.contains('\0')
            || rel.is_absolute()
            || has_parent_dir
            || rel.parent() != Some(prefix.as_path())
            || rel.extension().and_then(|e| e.to_str()) != Some("md")
        {
            return Err(FeatureError::InvalidInput {
                code: "invalid_export_path",
                message: "Existing export path escapes docs/superpowers/specs/".to_string(),
            });
        }
        return Ok(existing.to_string());
    }

    let date = format_utc_date_from_ms(now_ms);
    let slug = slugify_spec_name(title);
    for idx in 1u32..=999 {
        let fname = if idx == 1 {
            format!("{date}-{slug}-design.md")
        } else {
            format!("{date}-{slug}-{idx}-design.md")
        };
        if !canonical_specs_dir.join(&fname).exists() {
            return Ok(format!("docs/superpowers/specs/{fname}"));
        }
    }

    Err(FeatureError::Conflict {
        code: "export_failed",
        message: "Too many spec files with the same slug".to_string(),
    })
}

fn slugify_spec_name(raw: &str) -> String {
    let mut slug = String::new();
    let mut prev_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
        if slug.len() >= 48 {
            break;
        }
    }
    let trimmed = slug.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "feature".to_string()
    } else {
        trimmed
    }
}

fn format_utc_date_from_ms(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    // Howard Hinnant's civil-from-days algorithm (UTC, zero external deps).
    let z = days.saturating_add(719_468);
    let era = if z >= 0 { z } else { z.saturating_sub(146_096) } / 146_097;
    let doe = z.saturating_sub(era.saturating_mul(146_097));
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe.saturating_add(era.saturating_mul(400));
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y.saturating_add(1) } else { y };
    format!("{year:04}-{m:02}-{d:02}")
}

fn feature_busy_error() -> FeatureError {
    FeatureError::Conflict {
        code: "feature_busy",
        message: "Feature already has an active planning or execution run".to_string(),
    }
}

fn invalid_input_nul(label: &str) -> FeatureError {
    FeatureError::InvalidInput {
        code: "invalid_input",
        message: format!("{label} cannot contain NUL bytes"),
    }
}

fn contains_nul(fields: &[&str]) -> bool {
    fields.iter().any(|field| field.contains('\0'))
}

fn validate_title(
    raw: &str,
    max_chars: usize,
    code: &'static str,
    label: &str,
) -> Result<String, FeatureError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(FeatureError::InvalidInput {
            code,
            message: format!("{label} is required"),
        });
    }
    if trimmed.chars().count() > max_chars {
        return Err(FeatureError::InvalidInput {
            code,
            message: format!("{label} must be at most {max_chars} characters"),
        });
    }
    Ok(trimmed.to_string())
}

fn placeholder_title(requirement: &str) -> String {
    let first_line = requirement
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("Untitled Feature");
    let collapsed = first_line.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&collapsed, MAX_FEATURE_TITLE_CHARS)
        .trim_end()
        .to_string()
}

fn clean_acceptance_criteria(items: Vec<String>) -> Vec<String> {
    items
        .into_iter()
        .map(|item| item.trim().to_string())
        .filter(|item| !item.is_empty())
        .collect()
}

fn parse_task_status(raw: &str) -> Option<FeatureTaskStatus> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "draft" => Some(FeatureTaskStatus::Draft),
        "todo" => Some(FeatureTaskStatus::Todo),
        "reopen" => Some(FeatureTaskStatus::Reopen),
        "doing" => Some(FeatureTaskStatus::Doing),
        "review" => Some(FeatureTaskStatus::Review),
        "done" => Some(FeatureTaskStatus::Done),
        "failed" => Some(FeatureTaskStatus::Failed),
        _ => None,
    }
}

fn is_stale_run(current_run_id: &str, incoming_run_id: &str) -> bool {
    let current = current_run_id.trim();
    let incoming = incoming_run_id.trim();
    !current.is_empty() && current != incoming
}

fn refresh_feature_finished_at(feature: &mut Feature, now_ms: i64) {
    let all_done = feature.confirmed
        && !feature.tasks.is_empty()
        && feature
            .tasks
            .iter()
            .all(|task| task.status == FeatureTaskStatus::Done);
    if all_done {
        if feature.finished_at_ms.is_none() {
            feature.finished_at_ms = Some(now_ms);
        }
    } else {
        feature.finished_at_ms = None;
    }
}

fn matches_project_filter(feature: &Feature, filter: &str) -> bool {
    let trimmed = filter.trim();
    if trimmed.is_empty() {
        return true;
    }
    if feature.project_name.trim().eq_ignore_ascii_case(trimmed) {
        return true;
    }
    let clean_filter = clean_unix_path(trimmed);
    let clean_ws = clean_unix_path(feature.workspace_path.trim());
    !clean_filter.is_empty() && clean_ws.eq_ignore_ascii_case(&clean_filter)
}

fn is_view_active_for_sort(view: &FeatureView) -> bool {
    view.progress.status.is_active()
        || !view.feature.active_run_id.trim().is_empty()
        || !view.feature.planning_run_id.trim().is_empty()
}

fn map_planned_tasks_to_feature_tasks(
    draft_tasks: Vec<PlannedTaskDraft>,
    availability: &[AgentAvailability],
    now_ms: i64,
) -> Vec<FeatureTask> {
    let allocations = allocate_agents_for_tasks(&draft_tasks, availability);
    let mut ids: Vec<String> = Vec::with_capacity(draft_tasks.len());
    let mut key_to_id: HashMap<String, String> = HashMap::with_capacity(draft_tasks.len());

    for item in &draft_tasks {
        let task_id = new_task_id();
        let key = item.key.trim();
        if !key.is_empty() {
            key_to_id
                .entry(key.to_string())
                .or_insert_with(|| task_id.clone());
        }
        ids.push(task_id);
    }

    draft_tasks
        .into_iter()
        .zip(ids)
        .zip(allocations)
        .enumerate()
        .map(|(idx, ((item, task_id), (agent_type, fallback_agents)))| {
            let mut seen_deps = HashSet::new();
            let depends_on: Vec<String> = item
                .depends_on_keys
                .into_iter()
                .filter_map(|raw_key| key_to_id.get(raw_key.trim()).cloned())
                .filter(|dep_id| dep_id != &task_id && seen_deps.insert(dep_id.clone()))
                .collect();

            FeatureTask {
                id: task_id,
                title: item.title,
                description: item.description,
                acceptance_criteria: item.acceptance_criteria,
                status: FeatureTaskStatus::Draft,
                order: idx,
                agent_type,
                fallback_agents: dedupe_agents(fallback_agents),
                depends_on,
                created_at_ms: now_ms,
                updated_at_ms: now_ms,
                ..Default::default()
            }
        })
        .collect()
}

fn apply_run_sync_fields(feature: &mut Feature, sync: Option<&(String, String, String)>) -> bool {
    let Some((feature_branch, base_branch, evaluation_report)) = sync else {
        return false;
    };
    let mut changed = false;
    if !feature_branch.is_empty() && feature.feature_branch != *feature_branch {
        feature.feature_branch = feature_branch.clone();
        feature.merged_branch.clear();
        feature.merged_at_ms = None;
        changed = true;
    }
    if !base_branch.is_empty() && feature.base_branch != *base_branch {
        feature.base_branch = base_branch.clone();
        changed = true;
    }
    if !evaluation_report.trim().is_empty() && feature.evaluation_report != *evaluation_report {
        feature.evaluation_report = evaluation_report.clone();
        changed = true;
    }
    changed
}

fn clean_dag_dependencies(deps: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in deps {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
            out.push(trimmed.to_string());
        }
    }
    out
}

fn dedupe_agents(agents: Vec<AgentType>) -> Vec<AgentType> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for agent in agents {
        let key = agent.as_str().to_ascii_lowercase();
        if seen.insert(key) {
            out.push(agent);
        }
    }
    out
}

fn delete_merged_branch(repo_root: &Path, branch: &str) -> bool {
    let trimmed = branch.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') {
        return false;
    }
    Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["branch", "-d", "--", trimmed])
        .output()
        .is_ok_and(|out| out.status.success())
}

fn current_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

fn feature_err_to_workflow(err: FeatureError) -> WorkflowError {
    match err {
        FeatureError::Workflow(w) => w,
        FeatureError::Storage(s) => WorkflowError::Storage(s),
        FeatureError::NotFound { code, message } => WorkflowError::NotFound { code, message },
        FeatureError::InvalidInput { code, message } => {
            WorkflowError::InvalidInput { code, message }
        }
        FeatureError::Conflict { code, message } => WorkflowError::Conflict { code, message },
        FeatureError::InvalidTransition { code, message } => {
            WorkflowError::InvalidTransition { code, message }
        }
    }
}

/// Extracts `[FAIL]` command sections from an evaluation report before any `## AI Review`
/// section, returning an empty string when no explicit `[FAIL]` section is present.
pub fn extract_failed_evaluate_sections(report: &str) -> String {
    let mut failed_sections: Vec<String> = Vec::new();
    let mut current_failed: Option<Vec<String>> = None;

    for line in report.lines() {
        let trimmed = line.trim();
        if trimmed.eq_ignore_ascii_case("## AI Review") {
            break;
        }
        let upper = trimmed.to_ascii_uppercase();
        if upper.starts_with("[FAIL]") {
            if let Some(prev) = current_failed.take() {
                failed_sections.push(prev.join("\n").trim_end().to_string());
            }
            current_failed = Some(vec![line.to_string()]);
        } else if upper.starts_with("[PASS]") {
            if let Some(prev) = current_failed.take() {
                failed_sections.push(prev.join("\n").trim_end().to_string());
            }
        } else if let Some(ref mut buf) = current_failed {
            buf.push(line.to_string());
        }
    }
    if let Some(prev) = current_failed.take() {
        failed_sections.push(prev.join("\n").trim_end().to_string());
    }

    failed_sections.join("\n\n")
}

/// Result returned by [`FeatureManager::re_evaluate_feature`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReEvaluateOutcome {
    pub passed: bool,
    pub report: String,
    pub commands: Vec<String>,
}

/// Extracts command strings from `[PASS] \`cmd\`` / `[FAIL] \`cmd\`` marker lines
/// before any `## AI Review` section.
pub fn extract_evaluate_commands_from_report(report: &str) -> Vec<String> {
    let mut commands = Vec::new();
    for line in report.lines() {
        let trimmed = line.trim();
        if trimmed.eq_ignore_ascii_case("## AI Review") {
            break;
        }
        let upper = trimmed.to_ascii_uppercase();
        let rest = if upper.starts_with("[PASS]") || upper.starts_with("[FAIL]") {
            trimmed[6..].trim_start()
        } else {
            continue;
        };
        if let Some(after_open) = rest.strip_prefix('`')
            && let Some(end_idx) = after_open.find('`')
        {
            let cmd = after_open[..end_idx].trim();
            if !cmd.is_empty() {
                commands.push(cmd.to_string());
            }
        }
    }
    commands
}

/// Runs evaluate shell commands inside `cwd` and formats `[PASS]` / `[FAIL]` sections
/// matching the workflow engine format.
fn run_feature_evaluate_commands(cwd: &Path, commands: &[String]) -> (bool, String) {
    let mut sections = Vec::new();
    let mut all_passed = true;

    for raw in commands {
        let cmd = raw.trim();
        if cmd.is_empty() {
            continue;
        }
        match std::process::Command::new("sh")
            .arg("-c")
            .arg(cmd)
            .current_dir(cwd)
            .output()
        {
            Ok(out) => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                let stderr = String::from_utf8_lossy(&out.stderr);
                let combined = match (stdout.trim().is_empty(), stderr.trim().is_empty()) {
                    (false, false) => format!("{}\n{}", stdout.trim(), stderr.trim()),
                    (false, true) => stdout.trim().to_string(),
                    (true, false) => stderr.trim().to_string(),
                    (true, true) => String::new(),
                };
                let tail = tail_chars(&combined, 1500);
                if out.status.success() {
                    if tail.is_empty() {
                        sections.push(format!("[PASS] `{cmd}`"));
                    } else {
                        sections.push(format!("[PASS] `{cmd}`\n{tail}"));
                    }
                } else {
                    all_passed = false;
                    let code = out
                        .status
                        .code()
                        .map_or_else(|| "signal".to_string(), |c| c.to_string());
                    if tail.is_empty() {
                        sections.push(format!("[FAIL] `{cmd}` (exit {code})"));
                    } else {
                        sections.push(format!("[FAIL] `{cmd}` (exit {code})\n{tail}"));
                    }
                }
            }
            Err(err) => {
                all_passed = false;
                sections.push(format!("[FAIL] `{cmd}` (spawn error: {err})"));
            }
        }
    }

    (all_passed, sections.join("\n\n"))
}

/// Builds the kickoff prompt for an interactive agent session fixing Evaluate Result failures.
pub fn build_evaluate_fix_prompt(
    feature_title: &str,
    feature_branch: &str,
    base_branch: &str,
    evaluation_report: &str,
) -> String {
    let title = feature_title.trim();
    let feat_branch = feature_branch.trim();
    let base = base_branch.trim();
    let branch_note = match (!feat_branch.is_empty(), !base.is_empty()) {
        (true, true) => format!(" on branch `{feat_branch}` (base `{base}`)"),
        (true, false) => format!(" on branch `{feat_branch}`"),
        (false, true) => format!(" on branch `{base}`"),
        (false, false) => String::new(),
    };

    let failed_details = extract_failed_evaluate_sections(evaluation_report);
    let details = if !failed_details.is_empty() {
        failed_details
    } else {
        evaluation_report.trim().to_string()
    };

    let mut lines = vec![
        format!(
            "Help investigate and fix the failing Evaluate Result checks{}{}.",
            if title.is_empty() {
                String::new()
            } else {
                format!(" for feature \"{title}\"")
            },
            branch_note
        ),
        String::new(),
        "Please:".to_string(),
        "1. Review the failing check output below and locate the root cause.".to_string(),
        "2. Make the minimal fix needed to resolve each failure.".to_string(),
        "3. Re-run the failing command(s) to confirm they pass.".to_string(),
    ];

    if !details.is_empty() {
        lines.push(String::new());
        lines.push("Failing evaluation details:".to_string());
        lines.push(details);
    }

    lines.join("\n")
}

/// Builds the kickoff prompt for an interactive agent session resolving merge conflicts
/// between a feature branch and its base branch.
pub fn build_merge_conflict_prompt(
    feature_title: &str,
    base_branch: &str,
    feature_branch: &str,
    files: &[String],
    has_binary: bool,
    has_delete_modify: bool,
) -> String {
    let title = feature_title.trim();
    let mut lines = vec![
        format!(
            "Help resolve git merge conflicts before merging feature branch `{feature_branch}` into `{base_branch}`{}.",
            if title.is_empty() {
                String::new()
            } else {
                format!(" for feature \"{title}\"")
            }
        ),
        String::new(),
        "Please work on the feature branch (do NOT modify or leave conflicts on the base branch):"
            .to_string(),
        format!("1. Run `git status` and check out `{feature_branch}`."),
        format!(
            "2. Run `git merge {base_branch}` to reproduce the conflict locally on `{feature_branch}`."
        ),
        "3. Resolve every conflict cleanly while preserving the intent of both branches."
            .to_string(),
        "4. Run relevant tests/checks to verify the resolution.".to_string(),
        format!(
            "5. Commit the merge commit on `{feature_branch}` so the feature can be merged cleanly into `{base_branch}`."
        ),
    ];

    let cleaned_files: Vec<&str> = files
        .iter()
        .map(|f| f.trim())
        .filter(|f| !f.is_empty())
        .collect();
    if !cleaned_files.is_empty() {
        lines.push(String::new());
        lines.push("Conflicting files reported during the merge attempt:".to_string());
        for file in cleaned_files {
            lines.push(format!("- `{file}`"));
        }
    }

    if has_binary || has_delete_modify {
        lines.push(String::new());
        lines.push("Notes:".to_string());
        if has_binary {
            lines.push(
                "- Binary file conflict(s) detected; confirm which version should be kept before committing."
                    .to_string(),
            );
        }
        if has_delete_modify {
            lines.push(
                "- Delete/modify conflict(s) detected; confirm whether the affected file(s) should be kept or removed."
                    .to_string(),
            );
        }
    }

    lines.push(String::new());
    lines.push("Do not force-push or modify unrelated files.".to_string());
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::feature::models::{
        Feature, FeatureStatus, FeatureTask, MAX_FEATURE_TITLE_CHARS, MAX_TASK_TITLE_CHARS,
    };
    use crate::feature::store::{get_feature, upsert_feature};
    use crate::models::{AgentType, SessionStatus};
    use crate::workflow::{
        CancelRunInput, CheckpointDecisionAction, CheckpointDecisionInput, StartRunInput,
        WorkflowEngineConfig, WorkflowRetrySessionMode, WorkflowRun, WorkflowRunStatus,
        WorkflowSendPromptParams, WorkflowSessionMode, WorkflowSessionRef, WorkflowSessionRunner,
        WorkflowStartSessionParams, WorkflowStepKind, WorkflowStepRun, WorkflowStepSpec,
        WorkflowStepStatus, upsert_workflow_run,
    };
    use crate::workspace::WorkspacePaths;

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);
    const BASE_TS: i64 = 1_796_800_000_000;

    #[derive(Default)]
    struct FakeRunnerState {
        next_sid: u64,
        truncate_standard_output: bool,
        sessions: HashMap<String, WorkflowSessionRef>,
        outputs: HashMap<String, String>,
        started_params: Vec<WorkflowStartSessionParams>,
        stopped: Vec<String>,
    }

    #[derive(Default)]
    struct FakeRunner {
        mu: Mutex<FakeRunnerState>,
    }

    impl FakeRunner {
        fn seed_session(&self, sess: WorkflowSessionRef) {
            self.mu
                .lock()
                .unwrap()
                .sessions
                .insert(sess.id.clone(), sess);
        }

        fn set_truncate_standard_output(&self, truncate: bool) {
            self.mu.lock().unwrap().truncate_standard_output = truncate;
        }

        fn set_output(&self, session_id: &str, output: &str) {
            let mut st = self.mu.lock().unwrap();
            st.outputs
                .insert(session_id.to_string(), output.to_string());
            if let Some(sess) = st.sessions.get_mut(session_id) {
                sess.is_local_busy = false;
                sess.status = SessionStatus::Idle;
                sess.summary = output.to_string();
            }
        }

        fn last_started(&self) -> WorkflowStartSessionParams {
            self.mu
                .lock()
                .unwrap()
                .started_params
                .last()
                .unwrap()
                .clone()
        }

        fn started_count(&self) -> usize {
            self.mu.lock().unwrap().started_params.len()
        }
    }

    impl WorkflowSessionRunner for FakeRunner {
        fn validate_workspace_path(
            &self,
            raw_path: &str,
        ) -> Result<(String, String), WorkflowError> {
            let trimmed = raw_path.trim().trim_end_matches('/');
            if trimmed.is_empty() {
                return Err(WorkflowError::InvalidInput {
                    code: "invalid_workspace",
                    message: "workspace path empty".to_string(),
                });
            }
            let name = trimmed.rsplit('/').next().unwrap_or("proj").to_string();
            Ok((trimmed.to_string(), name))
        }

        fn get_session(&self, session_id: &str) -> Option<WorkflowSessionRef> {
            self.mu.lock().unwrap().sessions.get(session_id).cloned()
        }

        fn is_session_busy(&self, session_id: &str) -> bool {
            self.mu
                .lock()
                .unwrap()
                .sessions
                .get(session_id)
                .is_some_and(|s| s.is_local_busy)
        }

        fn extract_session_output(&self, session_id: &str) -> String {
            let st = self.mu.lock().unwrap();
            let raw = st.outputs.get(session_id).cloned().unwrap_or_default();
            if st.truncate_standard_output {
                tail_chars(&raw, MAX_PREV_OUTPUT_CHARS)
            } else {
                raw
            }
        }

        fn extract_session_output_raw(&self, session_id: &str) -> String {
            let st = self.mu.lock().unwrap();
            let raw = st.outputs.get(session_id).cloned().unwrap_or_default();
            tail_chars(&raw, crate::workflow::MAX_PLANNING_OUTPUT_CHARS)
        }

        fn start_new_session(
            &self,
            params: WorkflowStartSessionParams,
        ) -> Result<String, WorkflowError> {
            let mut st = self.mu.lock().unwrap();
            st.next_sid += 1;
            let sid = format!("sess-{}", st.next_sid);
            st.sessions.insert(
                sid.clone(),
                WorkflowSessionRef {
                    id: sid.clone(),
                    workspace_path: params.workspace_path.clone(),
                    project_name: "agent-desk".to_string(),
                    title: params.session_title.clone().unwrap_or_default(),
                    agent_type: params.agent_type.clone(),
                    status: SessionStatus::Running,
                    is_local_busy: true,
                    group_id: params.group_id.clone().unwrap_or_default(),
                    ..Default::default()
                },
            );
            st.started_params.push(params);
            Ok(sid)
        }

        fn send_prompt(&self, params: WorkflowSendPromptParams) -> Result<(), WorkflowError> {
            let mut st = self.mu.lock().unwrap();
            if let Some(sess) = st.sessions.get_mut(&params.session_id) {
                sess.status = SessionStatus::Running;
                sess.is_local_busy = true;
            }
            Ok(())
        }

        fn stop_session(&self, session_id: &str) -> bool {
            let mut st = self.mu.lock().unwrap();
            st.stopped.push(session_id.to_string());
            if let Some(sess) = st.sessions.get_mut(session_id) {
                sess.is_local_busy = false;
                sess.status = SessionStatus::Idle;
                return true;
            }
            false
        }
    }

    struct TestEnv {
        dir: PathBuf,
        store: Arc<SettingsStore>,
        runner: Arc<FakeRunner>,
        engine: Arc<WorkflowEngine>,
        manager: Arc<FeatureManager>,
        changes: Arc<AtomicUsize>,
    }

    impl TestEnv {
        fn new(label: &str) -> Self {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "agent-desk-feature-mgr-{label}-{}-{seq}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let ws_dir = dir.join("repo");
            std::fs::create_dir_all(&ws_dir).unwrap();

            let paths = WorkspacePaths {
                hub_db: dir.join("hub.db"),
                antigravity_summaries_db: dir.join("summaries.db"),
                antigravity_brain_dir: dir.join("brain"),
            };
            let store = Arc::new(SettingsStore::open(dir.join("state.db")).unwrap());
            let runner = Arc::new(FakeRunner::default());
            let engine = Arc::new(WorkflowEngine::new(WorkflowEngineConfig {
                paths,
                settings_store: Some(Arc::clone(&store)),
                runner: Some(runner.clone()),
                notifier: None,
                node_id: "test-node".to_string(),
            }));
            let changes = Arc::new(AtomicUsize::new(0));
            let changes_cb = Arc::clone(&changes);
            let manager = FeatureManager::new(
                Arc::clone(&store),
                Arc::clone(&engine),
                Some(Arc::new(move || {
                    changes_cb.fetch_add(1, Ordering::Relaxed);
                })),
            );
            Self {
                dir,
                store,
                runner,
                engine,
                manager,
                changes,
            }
        }

        fn workspace(&self) -> String {
            self.dir.join("repo").to_string_lossy().into_owned()
        }

        fn seed_feature(&self, feature: &Feature) {
            upsert_feature(&self.store, feature).unwrap();
        }
    }

    impl Drop for TestEnv {
        fn drop(&mut self) {
            self.engine.shutdown();
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn run_feature_rejects_unreviewed_review_task() {
        let env = TestEnv::new("review-reject");
        let feature = Feature {
            id: "feat-rev".to_string(),
            project_name: "repo".to_string(),
            workspace_path: env.workspace(),
            title: "Review Gate".to_string(),
            requirement: "Ensure review blocks run".to_string(),
            confirmed: true,
            tasks: vec![
                FeatureTask {
                    id: "t1".to_string(),
                    title: "Needs Review".to_string(),
                    status: FeatureTaskStatus::Review,
                    order: 0,
                    ..Default::default()
                },
                FeatureTask {
                    id: "t2".to_string(),
                    title: "Pending".to_string(),
                    status: FeatureTaskStatus::Todo,
                    order: 1,
                    ..Default::default()
                },
            ],
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS,
            ..Default::default()
        };
        env.seed_feature(&feature);

        let err = env
            .manager
            .run_feature(
                "feat-rev",
                Some(FeatureAdvanceMode::Auto),
                None,
                BASE_TS + 10,
            )
            .unwrap_err();
        assert!(matches!(
            err,
            FeatureError::Conflict {
                code: "task_in_review",
                ..
            }
        ));
    }

    #[test]
    fn planning_reanalyze_keeps_old_draft_on_parse_failure() {
        let env = TestEnv::new("plan-reanalyze");
        let created = env
            .manager
            .create_feature(
                CreateFeatureInput {
                    workspace_path: env.workspace(),
                    title: String::new(),
                    requirement: "Build auth flow\nWith PKCE support".to_string(),
                    auto_plan: Some(false),
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        let fid = created.feature.id.clone();
        assert_eq!(created.feature.title, "Build auth flow");

        // Seed an initial Draft task.
        let with_draft = env
            .manager
            .add_task(
                &fid,
                CreateTaskInput {
                    title: "Old draft task".to_string(),
                    description: "Keep me on parse error".to_string(),
                    ..Default::default()
                },
                BASE_TS + 1,
            )
            .unwrap();
        assert_eq!(with_draft.feature.tasks.len(), 1);

        // Trigger planning run #1 -> complete with invalid prose.
        let planning1 = env
            .manager
            .trigger_plan(&fid, Some("Try again"), BASE_TS + 2)
            .unwrap();
        assert_eq!(planning1.progress.status, FeatureStatus::Planning);
        env.engine.wait_dispatches_for_test();
        let sid1 = env.runner.last_started().workflow_run_id;
        let run1 = env.engine.get_run(&sid1).unwrap();
        env.runner
            .set_output(&run1.current_session_id, "Sorry, no JSON block here.");
        env.engine
            .handle_session_completed(&run1.current_session_id, BASE_TS + 3);

        let after_fail = env.manager.get_view(&fid).unwrap();
        assert!(after_fail.feature.planning_run_id.is_empty());
        assert!(!after_fail.feature.plan_error.is_empty());
        assert_eq!(after_fail.feature.tasks.len(), 1);
        assert_eq!(after_fail.feature.tasks[0].title, "Old draft task");
        assert_eq!(
            after_fail.feature.planning_session_id,
            run1.current_session_id
        );

        // Trigger planning run #2 -> complete with valid fenced JSON.
        let _planning2 = env.manager.trigger_plan(&fid, None, BASE_TS + 4).unwrap();
        env.engine.wait_dispatches_for_test();
        let run2 = env
            .engine
            .get_run(&env.runner.last_started().workflow_run_id)
            .unwrap();
        env.runner.set_output(
            &run2.current_session_id,
            "```json\n{\"title\": \"PKCE Auth\", \"tasks\": [{\"title\": \"Models\"}, {\"title\": \"Routes\"}]}\n```",
        );
        env.engine
            .handle_session_completed(&run2.current_session_id, BASE_TS + 5);

        let after_ok = env.manager.get_view(&fid).unwrap();
        assert!(after_ok.feature.planning_run_id.is_empty());
        assert!(after_ok.feature.plan_error.is_empty());
        assert_eq!(after_ok.feature.title, "PKCE Auth");
        assert_eq!(after_ok.feature.tasks.len(), 2);
        assert_eq!(after_ok.feature.tasks[0].title, "Models");
        assert_eq!(after_ok.feature.tasks[0].status, FeatureTaskStatus::Draft);
        assert_eq!(after_ok.feature.tasks[1].title, "Routes");
        assert_eq!(after_ok.feature.tasks[1].order, 1);

        // Custom title must be preserved on re-analyze.
        env.manager
            .update_feature(
                &fid,
                UpdateFeatureInput {
                    title: Some("Custom Auth Name".to_string()),
                    ..Default::default()
                },
                BASE_TS + 6,
            )
            .unwrap();
        let _planning3 = env.manager.trigger_plan(&fid, None, BASE_TS + 7).unwrap();
        env.engine.wait_dispatches_for_test();
        let run3 = env
            .engine
            .get_run(&env.runner.last_started().workflow_run_id)
            .unwrap();
        env.runner.set_output(
            &run3.current_session_id,
            "```json\n{\"title\": \"AI Suggested\", \"tasks\": [{\"title\": \"Task X\"}]}\n```",
        );
        env.engine
            .handle_session_completed(&run3.current_session_id, BASE_TS + 8);
        let after_custom = env.manager.get_view(&fid).unwrap();
        assert_eq!(after_custom.feature.title, "Custom Auth Name");
        assert_eq!(after_custom.feature.tasks[0].title, "Task X");
    }

    #[test]
    fn confirm_moves_draft_to_todo_and_enables_run() {
        let env = TestEnv::new("confirm-run");
        let created = env
            .manager
            .create_feature(
                CreateFeatureInput {
                    workspace_path: env.workspace(),
                    title: "Export CSV".to_string(),
                    requirement: "Export table rows to CSV".to_string(),
                    auto_plan: Some(false),
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        let fid = created.feature.id.clone();

        // Cannot confirm with zero tasks.
        assert!(matches!(
            env.manager.confirm_feature(&fid, BASE_TS + 1),
            Err(FeatureError::InvalidInput {
                code: "empty_tasks",
                ..
            })
        ));

        env.manager
            .add_task(
                &fid,
                CreateTaskInput {
                    title: "Writer".to_string(),
                    ..Default::default()
                },
                BASE_TS + 2,
            )
            .unwrap();

        let confirmed = env.manager.confirm_feature(&fid, BASE_TS + 3).unwrap();
        assert!(confirmed.feature.confirmed);
        assert_eq!(confirmed.feature.tasks[0].status, FeatureTaskStatus::Todo);
        assert_eq!(confirmed.progress.status, FeatureStatus::Ready);

        // Now run_feature succeeds and marks task Doing.
        let started = env
            .manager
            .run_feature(&fid, Some(FeatureAdvanceMode::Auto), None, BASE_TS + 4)
            .unwrap();
        assert!(!started.feature.active_run_id.is_empty());
        assert_eq!(started.feature.tasks[0].status, FeatureTaskStatus::Doing);
        assert_eq!(started.progress.status, FeatureStatus::Running);
        env.engine.wait_dispatches_for_test();
        assert_eq!(env.runner.started_count(), 1);
    }

    #[test]
    fn cancel_run_resets_doing_task_to_todo() {
        let env = TestEnv::new("cancel-run");
        let feature = Feature {
            id: "feat-cancel".to_string(),
            project_name: "repo".to_string(),
            workspace_path: env.workspace(),
            title: "Cancelable".to_string(),
            requirement: "Test cancel".to_string(),
            confirmed: true,
            tasks: vec![FeatureTask {
                id: "t1".to_string(),
                title: "In flight".to_string(),
                status: FeatureTaskStatus::Todo,
                order: 0,
                ..Default::default()
            }],
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS,
            ..Default::default()
        };
        env.seed_feature(&feature);

        let started = env
            .manager
            .run_feature(
                "feat-cancel",
                Some(FeatureAdvanceMode::Auto),
                None,
                BASE_TS + 1,
            )
            .unwrap();
        let run_id = started.feature.active_run_id.clone();
        env.engine.wait_dispatches_for_test();
        assert_eq!(started.feature.tasks[0].status, FeatureTaskStatus::Doing);

        env.engine
            .cancel_run(
                &run_id,
                CancelRunInput {
                    stop_active_session: true,
                },
                BASE_TS + 2,
            )
            .unwrap();

        let after_cancel = env.manager.get_view("feat-cancel").unwrap();
        assert!(after_cancel.feature.active_run_id.is_empty());
        assert_eq!(
            after_cancel.feature.tasks[0].status,
            FeatureTaskStatus::Todo
        );
        assert_eq!(after_cancel.progress.status, FeatureStatus::Ready);
    }

    #[test]
    fn reconcile_on_startup_handles_paused_terminal_and_planning() {
        let env = TestEnv::new("reconcile");
        let ws = env.workspace();

        // 1. Paused execution run stays attached and reports FeatureStatus::Paused with Doing task visible.
        let paused_run = WorkflowRun {
            id: "wfr-paused-exec".to_string(),
            workspace_path: ws.clone(),
            project_name: "repo".to_string(),
            feature_id: "feat-paused".to_string(),
            status: WorkflowRunStatus::Paused,
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS,
            ..Default::default()
        };
        upsert_workflow_run(&env.store, &paused_run).unwrap();
        env.seed_feature(&Feature {
            id: "feat-paused".to_string(),
            project_name: "repo".to_string(),
            workspace_path: ws.clone(),
            title: "Paused Exec".to_string(),
            confirmed: true,
            active_run_id: paused_run.id.clone(),
            tasks: vec![FeatureTask {
                id: "t1".to_string(),
                title: "Interrupted Task".to_string(),
                status: FeatureTaskStatus::Doing,
                order: 0,
                ..Default::default()
            }],
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS,
            ..Default::default()
        });

        // 2. Terminal execution run clears active_run_id and marks Doing -> Failed("Interrupted on app restart").
        let terminal_run = WorkflowRun {
            id: "wfr-term-exec".to_string(),
            workspace_path: ws.clone(),
            project_name: "repo".to_string(),
            feature_id: "feat-term".to_string(),
            status: WorkflowRunStatus::Failed,
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS,
            finished_at_ms: Some(BASE_TS),
            ..Default::default()
        };
        upsert_workflow_run(&env.store, &terminal_run).unwrap();
        env.seed_feature(&Feature {
            id: "feat-term".to_string(),
            project_name: "repo".to_string(),
            workspace_path: ws.clone(),
            title: "Terminal Exec".to_string(),
            confirmed: true,
            active_run_id: terminal_run.id.clone(),
            tasks: vec![FeatureTask {
                id: "t2".to_string(),
                title: "Stuck Task".to_string(),
                status: FeatureTaskStatus::Doing,
                order: 0,
                ..Default::default()
            }],
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS,
            ..Default::default()
        });

        // 3. Missing execution run clears active_run_id and marks Doing -> Failed.
        env.seed_feature(&Feature {
            id: "feat-missing".to_string(),
            project_name: "repo".to_string(),
            workspace_path: ws.clone(),
            title: "Missing Exec".to_string(),
            confirmed: true,
            active_run_id: "wfr-does-not-exist".to_string(),
            tasks: vec![FeatureTask {
                id: "t3".to_string(),
                title: "Orphan Task".to_string(),
                status: FeatureTaskStatus::Doing,
                order: 0,
                ..Default::default()
            }],
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS,
            ..Default::default()
        });

        // 4. Interrupted (Paused) planning run clears planning_run_id and sets plan_error.
        let paused_plan = WorkflowRun {
            id: "wfr-paused-plan".to_string(),
            workspace_path: ws.clone(),
            project_name: "repo".to_string(),
            feature_id: "feat-plan".to_string(),
            is_feature_planning: true,
            status: WorkflowRunStatus::Paused,
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS,
            ..Default::default()
        };
        upsert_workflow_run(&env.store, &paused_plan).unwrap();
        env.seed_feature(&Feature {
            id: "feat-plan".to_string(),
            project_name: "repo".to_string(),
            workspace_path: ws,
            title: "Interrupted Plan".to_string(),
            confirmed: false,
            planning_run_id: paused_plan.id.clone(),
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS,
            ..Default::default()
        });

        env.manager.reconcile_on_startup(BASE_TS + 100);

        let paused_view = env.manager.get_view("feat-paused").unwrap();
        assert_eq!(paused_view.feature.active_run_id, "wfr-paused-exec");
        assert_eq!(
            paused_view.feature.tasks[0].status,
            FeatureTaskStatus::Doing
        );
        assert_eq!(paused_view.progress.status, FeatureStatus::Paused);
        assert_eq!(paused_view.progress.current_task_id.as_deref(), Some("t1"));

        let term_view = env.manager.get_view("feat-term").unwrap();
        assert!(term_view.feature.active_run_id.is_empty());
        assert_eq!(term_view.feature.tasks[0].status, FeatureTaskStatus::Failed);
        assert_eq!(
            term_view.feature.tasks[0].last_error,
            "Interrupted on app restart"
        );

        let missing_view = env.manager.get_view("feat-missing").unwrap();
        assert!(missing_view.feature.active_run_id.is_empty());
        assert_eq!(
            missing_view.feature.tasks[0].status,
            FeatureTaskStatus::Failed
        );
        assert_eq!(
            missing_view.feature.tasks[0].last_error,
            "Interrupted on app restart"
        );

        let plan_view = env.manager.get_view("feat-plan").unwrap();
        assert!(plan_view.feature.planning_run_id.is_empty());
        assert_eq!(plan_view.feature.plan_error, "Interrupted on app restart");
        assert_eq!(plan_view.progress.status, FeatureStatus::PlanFailed);
        assert_eq!(
            env.engine.get_run("wfr-paused-plan").unwrap().status,
            WorkflowRunStatus::Cancelled
        );
    }

    #[test]
    fn delete_feature_blocks_when_busy_and_keeps_sessions_when_idle() {
        let env = TestEnv::new("delete-feature");
        let ws = env.workspace();
        let active_run = env
            .engine
            .start_run(
                StartRunInput {
                    name: "Busy run".to_string(),
                    workspace_path: ws.clone(),
                    feature_id: "feat-del".to_string(),
                    steps: vec![WorkflowStepSpec {
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "Work".to_string(),
                        session_mode: Some(WorkflowSessionMode::New),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        env.engine.wait_dispatches_for_test();
        let sid = env
            .engine
            .get_run(&active_run.id)
            .unwrap()
            .current_session_id;
        crate::metadata::set_session_title(&env.store, &sid, "Keep this session").unwrap();

        env.seed_feature(&Feature {
            id: "feat-del".to_string(),
            project_name: "repo".to_string(),
            workspace_path: ws,
            title: "Delete Me".to_string(),
            confirmed: true,
            active_run_id: active_run.id.clone(),
            tasks: vec![FeatureTask {
                id: "t1".to_string(),
                title: "Task".to_string(),
                status: FeatureTaskStatus::Doing,
                session_ids: vec![sid.clone()],
                latest_session_id: sid.clone(),
                order: 0,
                ..Default::default()
            }],
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS,
            ..Default::default()
        });

        let err = env
            .manager
            .delete_feature("feat-del", BASE_TS + 1)
            .unwrap_err();
        assert!(matches!(
            err,
            FeatureError::Conflict {
                code: "feature_busy",
                ..
            }
        ));

        env.engine
            .cancel_run(
                &active_run.id,
                CancelRunInput {
                    stop_active_session: false,
                },
                BASE_TS + 2,
            )
            .unwrap();

        env.manager.delete_feature("feat-del", BASE_TS + 3).unwrap();
        assert!(get_feature(&env.store, "feat-del").unwrap().is_none());

        // Sessions and their metadata remain intact (no deleted_session tombstone).
        let (overrides, _) = crate::metadata::read_state_overrides(&env.store).unwrap();
        assert!(!overrides.deleted_sessions.contains(&sid));
        assert!(overrides.session_titles.contains_key(&sid));
    }

    #[test]
    fn enforces_title_caps_and_task_crud_and_confirm_mode_progression() {
        let env = TestEnv::new("crud-and-confirm");
        let too_long_feat = "a".repeat(MAX_FEATURE_TITLE_CHARS + 1);
        let too_long_task = "b".repeat(MAX_TASK_TITLE_CHARS + 1);

        assert!(matches!(
            env.manager.create_feature(
                CreateFeatureInput {
                    workspace_path: env.workspace(),
                    title: too_long_feat.clone(),
                    requirement: "Req".to_string(),
                    auto_plan: Some(false),
                    ..Default::default()
                },
                BASE_TS,
            ),
            Err(FeatureError::InvalidInput {
                code: "invalid_feature_title",
                ..
            })
        ));

        let view = env
            .manager
            .create_feature(
                CreateFeatureInput {
                    workspace_path: env.workspace(),
                    title: "Valid".to_string(),
                    requirement: "Req".to_string(),
                    advance_mode: Some(FeatureAdvanceMode::Confirm),
                    auto_plan: Some(false),
                    ..Default::default()
                },
                BASE_TS + 1,
            )
            .unwrap();
        let fid = view.feature.id.clone();

        assert!(matches!(
            env.manager.update_feature(
                &fid,
                UpdateFeatureInput {
                    title: Some(too_long_feat),
                    ..Default::default()
                },
                BASE_TS + 2,
            ),
            Err(FeatureError::InvalidInput {
                code: "invalid_feature_title",
                ..
            })
        ));
        assert!(matches!(
            env.manager.add_task(
                &fid,
                CreateTaskInput {
                    title: too_long_task.clone(),
                    ..Default::default()
                },
                BASE_TS + 3,
            ),
            Err(FeatureError::InvalidInput {
                code: "invalid_task_title",
                ..
            })
        ));

        let v1 = env
            .manager
            .add_task(
                &fid,
                CreateTaskInput {
                    title: "First".to_string(),
                    agent_type: Some(AgentType::Codex),
                    ..Default::default()
                },
                BASE_TS + 4,
            )
            .unwrap();
        let t1_id = v1.feature.tasks[0].id.clone();
        let v2 = env
            .manager
            .add_task(
                &fid,
                CreateTaskInput {
                    title: "Second".to_string(),
                    ..Default::default()
                },
                BASE_TS + 5,
            )
            .unwrap();
        let t2_id = v2.feature.tasks[1].id.clone();

        assert!(matches!(
            env.manager.update_task(
                &fid,
                &t1_id,
                UpdateTaskInput {
                    title: Some(too_long_task),
                    ..Default::default()
                },
                BASE_TS + 6,
            ),
            Err(FeatureError::InvalidInput {
                code: "invalid_task_title",
                ..
            })
        ));

        // Clear agent_type override via Some(None) and reorder.
        let cleared = env
            .manager
            .update_task(
                &fid,
                &t1_id,
                UpdateTaskInput {
                    agent_type: Some(None),
                    ..Default::default()
                },
                BASE_TS + 7,
            )
            .unwrap();
        assert_eq!(cleared.feature.tasks[0].agent_type, None);

        let reordered = env
            .manager
            .reorder_tasks(&fid, &[t2_id.clone(), t1_id.clone()], BASE_TS + 8)
            .unwrap();
        assert_eq!(reordered.feature.tasks[0].id, t2_id);
        assert_eq!(reordered.feature.tasks[0].order, 0);
        assert_eq!(reordered.feature.tasks[1].id, t1_id);
        assert_eq!(reordered.feature.tasks[1].order, 1);

        // Confirm and run in Confirm mode: Doing -> Review + Checkpoint -> Approve -> Done -> next task Doing.
        env.manager.confirm_feature(&fid, BASE_TS + 9).unwrap();
        let started = env
            .manager
            .run_feature(&fid, None, None, BASE_TS + 10)
            .unwrap();
        let run_id = started.feature.active_run_id.clone();
        env.engine.wait_dispatches_for_test();
        let run = env.engine.get_run(&run_id).unwrap();
        env.runner
            .set_output(&run.current_session_id, "Task A done");
        env.engine
            .handle_session_completed(&run.current_session_id, BASE_TS + 11);

        let at_review = env.manager.get_view(&fid).unwrap();
        assert_eq!(at_review.progress.status, FeatureStatus::WaitingConfirm);
        assert_eq!(at_review.feature.tasks[0].status, FeatureTaskStatus::Review);
        assert_eq!(at_review.feature.tasks[0].output_summary, "Task A done");

        // Approve checkpoint -> marks task 0 Done and starts task 1.
        env.engine
            .decide_checkpoint(
                &run_id,
                CheckpointDecisionInput {
                    action: CheckpointDecisionAction::Continue,
                    ..Default::default()
                },
                BASE_TS + 12,
            )
            .unwrap();
        env.engine.wait_dispatches_for_test();

        let next_doing = env.manager.get_view(&fid).unwrap();
        assert_eq!(next_doing.feature.tasks[0].status, FeatureTaskStatus::Done);
        assert_eq!(next_doing.feature.tasks[1].status, FeatureTaskStatus::Doing);
        assert_eq!(next_doing.progress.done_tasks, 1);
        assert_eq!(next_doing.progress.percent, 50);

        // Manual stop transitions run to Paused while task stays Doing -> Ruling 6 surfaces Paused.
        let run_after = env.engine.get_run(&run_id).unwrap();
        env.engine
            .handle_session_stopped(&run_after.current_session_id, BASE_TS + 13);
        let paused_view = env.manager.get_view(&fid).unwrap();
        assert_eq!(paused_view.progress.status, FeatureStatus::Paused);
        assert_eq!(
            paused_view.progress.current_task_id.as_deref(),
            Some(t1_id.as_str())
        );
        assert!(env.changes.load(Ordering::Relaxed) > 0);
    }

    #[test]
    fn on_step_failed_marks_task_failed_and_list_views_filters_project() {
        let env = TestEnv::new("fail-and-filter");
        let ws = env.workspace();
        let feat = env
            .manager
            .create_feature(
                CreateFeatureInput {
                    workspace_path: ws.clone(),
                    project_name: "AlphaProj".to_string(),
                    title: "Fail Test".to_string(),
                    requirement: "Trigger failure".to_string(),
                    auto_plan: Some(false),
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        let fid = feat.feature.id.clone();
        let with_task = env
            .manager
            .add_task(
                &fid,
                CreateTaskInput {
                    title: "Boom".to_string(),
                    ..Default::default()
                },
                BASE_TS + 1,
            )
            .unwrap();
        let tid = with_task.feature.tasks[0].id.clone();
        env.manager.confirm_feature(&fid, BASE_TS + 2).unwrap();

        let started = env
            .manager
            .run_task(&fid, &tid, Some(FeatureAdvanceMode::Auto), BASE_TS + 3)
            .unwrap();
        let run_id = started.feature.active_run_id.clone();
        env.engine.wait_dispatches_for_test();
        let run = env.engine.get_run(&run_id).unwrap();
        env.engine
            .handle_session_error(&run.current_session_id, "agent crashed", BASE_TS + 4);

        let failed_view = env.manager.get_view(&fid).unwrap();
        assert!(failed_view.feature.active_run_id.is_empty());
        assert_eq!(
            failed_view.feature.tasks[0].status,
            FeatureTaskStatus::Failed
        );
        assert_eq!(failed_view.feature.tasks[0].last_error, "agent crashed");
        assert_eq!(failed_view.progress.status, FeatureStatus::Paused);

        // Cannot edit/delete a Doing task; can delete Failed task cleanly.
        env.manager.delete_task(&fid, &tid, BASE_TS + 5).unwrap();
        assert!(env.manager.get_view(&fid).unwrap().feature.tasks.is_empty());

        // Project filter matches case-insensitively on project_name and workspace_path.
        assert_eq!(env.manager.list_views(Some("alphaproj")).unwrap().len(), 1);
        assert_eq!(env.manager.list_views(Some(&ws)).unwrap().len(), 1);
        assert!(
            env.manager
                .list_views(Some("other-proj"))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn run_feature_creates_optional_group_when_project_exists() {
        let env = TestEnv::new("optional-group");
        let ws = env.workspace();
        let proj_json = serde_json::json!({
            "id": "proj-repo",
            "name": "repo",
            "path": ws,
        })
        .to_string();
        env.store
            .set_kv("project", "proj-repo", &proj_json)
            .unwrap();

        let created = env
            .manager
            .create_feature(
                CreateFeatureInput {
                    workspace_path: ws,
                    title: "Grouped Feature".to_string(),
                    requirement: "Group sessions together".to_string(),
                    auto_plan: Some(false),
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        let fid = created.feature.id.clone();
        env.manager
            .add_task(
                &fid,
                CreateTaskInput {
                    title: "Step 1".to_string(),
                    ..Default::default()
                },
                BASE_TS + 1,
            )
            .unwrap();
        env.manager.confirm_feature(&fid, BASE_TS + 2).unwrap();

        let started = env
            .manager
            .run_feature(&fid, Some(FeatureAdvanceMode::Auto), None, BASE_TS + 3)
            .unwrap();
        env.engine.wait_dispatches_for_test();

        let gid = started.feature.group_id.clone();
        assert!(!gid.is_empty());
        assert_eq!(
            env.runner.last_started().group_id.as_deref(),
            Some(gid.as_str())
        );
    }

    #[test]
    fn update_task_input_deserializes_absent_null_and_agent() {
        let absent: UpdateTaskInput = serde_json::from_str(r#"{"title":"Renamed"}"#).unwrap();
        assert_eq!(absent.agent_type, None);

        let cleared: UpdateTaskInput = serde_json::from_str(r#"{"agentType":null}"#).unwrap();
        assert_eq!(cleared.agent_type, Some(None));

        let cleared_empty: UpdateTaskInput = serde_json::from_str(r#"{"agentType":""}"#).unwrap();
        assert_eq!(cleared_empty.agent_type, Some(None));

        let set_agent: UpdateTaskInput = serde_json::from_str(r#"{"agentType":"codex"}"#).unwrap();
        assert_eq!(set_agent.agent_type, Some(Some(AgentType::Codex)));
    }

    #[test]
    fn on_change_callback_can_reenter_manager_and_engine_without_deadlock() {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "agent-desk-feature-mgr-reenter-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("repo")).unwrap();
        let ws = dir.join("repo").to_string_lossy().into_owned();

        let paths = WorkspacePaths {
            hub_db: dir.join("hub.db"),
            antigravity_summaries_db: dir.join("summaries.db"),
            antigravity_brain_dir: dir.join("brain"),
        };
        let store = Arc::new(SettingsStore::open(dir.join("state.db")).unwrap());
        let runner = Arc::new(FakeRunner::default());
        let engine = Arc::new(WorkflowEngine::new(WorkflowEngineConfig {
            paths,
            settings_store: Some(Arc::clone(&store)),
            runner: Some(runner),
            notifier: None,
            node_id: "test-node".to_string(),
        }));

        let manager_slot: Arc<Mutex<Option<Arc<FeatureManager>>>> = Arc::new(Mutex::new(None));
        let slot_cb = Arc::clone(&manager_slot);
        let engine_cb = Arc::clone(&engine);
        let seen = Arc::new(AtomicUsize::new(0));
        let seen_cb = Arc::clone(&seen);

        let manager = FeatureManager::new(
            Arc::clone(&store),
            Arc::clone(&engine),
            Some(Arc::new(move || {
                let maybe_mgr = slot_cb.lock().unwrap().clone();
                if let Some(mgr) = maybe_mgr {
                    let _ = mgr.list_views(None);
                    let _ = engine_cb.list_runs(None, None, None);
                    seen_cb.fetch_add(1, Ordering::Relaxed);
                }
            })),
        );
        *manager_slot.lock().unwrap() = Some(Arc::clone(&manager));

        // Legacy auto_plan = Some(true) keeps QuickPlan behavior.
        let created = manager
            .create_feature(
                CreateFeatureInput {
                    workspace_path: ws,
                    title: "Reenter".to_string(),
                    requirement: "Verify lock-free on_change".to_string(),
                    auto_plan: Some(true),
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        engine.wait_dispatches_for_test();
        assert_eq!(created.progress.status, FeatureStatus::Planning);
        assert!(seen.load(Ordering::Relaxed) >= 2);

        engine.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn run_feature_clears_stale_terminal_active_run_id_before_start() {
        let env = TestEnv::new("stale-active-run-id");
        let ws = env.workspace();

        // Seed a terminal run still referenced by feature.active_run_id.
        let stale_run = WorkflowRun {
            id: "wfr-stale-term".to_string(),
            workspace_path: ws.clone(),
            project_name: "repo".to_string(),
            feature_id: "feat-stale".to_string(),
            status: WorkflowRunStatus::Failed,
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS,
            finished_at_ms: Some(BASE_TS),
            ..Default::default()
        };
        upsert_workflow_run(&env.store, &stale_run).unwrap();
        env.seed_feature(&Feature {
            id: "feat-stale".to_string(),
            project_name: "repo".to_string(),
            workspace_path: ws,
            title: "Stale Run Feature".to_string(),
            requirement: "Verify stale active_run_id does not block step 0".to_string(),
            confirmed: true,
            active_run_id: stale_run.id.clone(),
            tasks: vec![FeatureTask {
                id: "t1".to_string(),
                title: "Step zero".to_string(),
                status: FeatureTaskStatus::Todo,
                order: 0,
                ..Default::default()
            }],
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS,
            ..Default::default()
        });

        let started = env
            .manager
            .run_feature(
                "feat-stale",
                Some(FeatureAdvanceMode::Auto),
                None,
                BASE_TS + 10,
            )
            .unwrap();
        env.engine.wait_dispatches_for_test();

        assert_ne!(started.feature.active_run_id, "wfr-stale-term");
        assert!(!started.feature.active_run_id.is_empty());
        assert_eq!(started.feature.tasks[0].status, FeatureTaskStatus::Doing);
        assert_eq!(started.progress.status, FeatureStatus::Running);

        let new_run = env.engine.get_run(&started.feature.active_run_id).unwrap();
        assert_eq!(
            new_run.steps[0].status,
            crate::workflow::WorkflowStepStatus::Completed
        );

        // Also confirm start_run failure restores prev_active_run_id.
        let stale_fail_run = WorkflowRun {
            id: "wfr-stale-restore".to_string(),
            workspace_path: String::new(),
            project_name: "repo".to_string(),
            feature_id: "feat-stale-restore".to_string(),
            status: WorkflowRunStatus::Cancelled,
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS,
            finished_at_ms: Some(BASE_TS),
            ..Default::default()
        };
        upsert_workflow_run(&env.store, &stale_fail_run).unwrap();
        env.seed_feature(&Feature {
            id: "feat-stale-restore".to_string(),
            project_name: "repo".to_string(),
            workspace_path: String::new(),
            title: "Restore Stale Run".to_string(),
            requirement: "Invalid workspace causes start_run error".to_string(),
            confirmed: true,
            active_run_id: stale_fail_run.id.clone(),
            tasks: vec![FeatureTask {
                id: "t2".to_string(),
                title: "Cannot start".to_string(),
                status: FeatureTaskStatus::Todo,
                order: 0,
                ..Default::default()
            }],
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS,
            ..Default::default()
        });

        assert!(
            env.manager
                .run_feature(
                    "feat-stale-restore",
                    Some(FeatureAdvanceMode::Auto),
                    None,
                    BASE_TS + 20,
                )
                .is_err()
        );
        let after_err = env.manager.get_view("feat-stale-restore").unwrap();
        assert_eq!(after_err.feature.active_run_id, "wfr-stale-restore");
    }

    #[test]
    fn ai_planning_parses_output_longer_than_4000_chars_while_capping_step_summary() {
        let env = TestEnv::new("long-plan-json");
        env.runner.set_truncate_standard_output(true);

        let created = env
            .manager
            .create_feature(
                CreateFeatureInput {
                    workspace_path: env.workspace(),
                    title: "Large Plan".to_string(),
                    requirement: "Decompose a large feature".to_string(),
                    auto_plan: Some(true),
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        let fid = created.feature.id.clone();
        let planning_run_id = created.feature.planning_run_id.clone();
        assert!(!planning_run_id.is_empty());

        env.engine.wait_dispatches_for_test();
        let run = env.engine.get_run(&planning_run_id).unwrap();
        let sid = run.current_session_id.clone();
        assert!(!sid.is_empty());

        // Build >5,000-char valid fenced JSON so tail_chars(4000) cuts off the opening fence.
        let tasks_json: Vec<String> = (1..=20)
            .map(|i| {
                let desc = format!("Detailed step {i}: {}", "a".repeat(250));
                format!(
                    r#"{{"title":"Task {i}","description":"{desc}","acceptanceCriteria":["Check {i}"]}}"#
                )
            })
            .collect();
        let long_json = format!(
            "```json\n{{\"title\":\"Large Parsed Feature\",\"tasks\":[{}]}}\n```",
            tasks_json.join(",")
        );
        assert!(long_json.chars().count() > 5_000);
        assert!(
            parse_planned_tasks(&tail_chars(&long_json, MAX_PREV_OUTPUT_CHARS)).is_err(),
            "sanity check: 4000-char tail must fail to parse"
        );

        env.runner.set_output(&sid, &long_json);
        let consumed = env.engine.handle_session_completed(&sid, BASE_TS + 10);
        assert!(consumed);

        let finished_run = env.engine.get_run(&planning_run_id).unwrap();
        assert_eq!(
            finished_run.steps[0].output_summary.chars().count(),
            MAX_PREV_OUTPUT_CHARS,
            "workflow step.output_summary must stay capped at MAX_PREV_OUTPUT_CHARS"
        );

        let after_plan = env.manager.get_view(&fid).unwrap();
        assert!(
            after_plan.feature.plan_error.is_empty(),
            "unexpected plan_error: {}",
            after_plan.feature.plan_error
        );
        assert!(after_plan.feature.planning_run_id.is_empty());
        assert_eq!(after_plan.feature.tasks.len(), 20);
        assert_eq!(after_plan.feature.tasks[0].title, "Task 1");
        assert_eq!(after_plan.feature.tasks[19].title, "Task 20");
    }

    #[test]
    fn decide_checkpoint_continue_on_single_task_run_starts_next_runnable_task_after_it() {
        let env = TestEnv::new("cp-single-task-auto-next");
        let feat = env
            .manager
            .create_feature(
                CreateFeatureInput {
                    workspace_path: env.workspace(),
                    title: "Syntax Highlight".to_string(),
                    requirement: "Add syntax highlighting step by step".to_string(),
                    advance_mode: Some(FeatureAdvanceMode::Confirm),
                    auto_plan: Some(false),
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        let fid = feat.feature.id.clone();

        let t1 = env
            .manager
            .add_task(
                &fid,
                CreateTaskInput {
                    title: "Task 1 failed earlier".to_string(),
                    ..Default::default()
                },
                BASE_TS + 1,
            )
            .unwrap()
            .feature
            .tasks[0]
            .id
            .clone();
        let t2 = env
            .manager
            .add_task(
                &fid,
                CreateTaskInput {
                    title: "Task 2 current".to_string(),
                    ..Default::default()
                },
                BASE_TS + 2,
            )
            .unwrap()
            .feature
            .tasks[1]
            .id
            .clone();
        let t3 = env
            .manager
            .add_task(
                &fid,
                CreateTaskInput {
                    title: "Task 3 next".to_string(),
                    ..Default::default()
                },
                BASE_TS + 3,
            )
            .unwrap()
            .feature
            .tasks[2]
            .id
            .clone();
        let t4 = env
            .manager
            .add_task(
                &fid,
                CreateTaskInput {
                    title: "Task 4 final".to_string(),
                    ..Default::default()
                },
                BASE_TS + 4,
            )
            .unwrap()
            .feature
            .tasks[3]
            .id
            .clone();

        env.manager.confirm_feature(&fid, BASE_TS + 5).unwrap();
        env.manager
            .update_task(
                &fid,
                &t1,
                UpdateTaskInput {
                    status: Some(FeatureTaskStatus::Failed),
                    ..Default::default()
                },
                BASE_TS + 6,
            )
            .unwrap();

        // Start a single-task run for Task 2 (Confirm mode -> stops at checkpoint).
        let started = env.manager.run_task(&fid, &t2, None, BASE_TS + 7).unwrap();
        let run1_id = started.feature.active_run_id.clone();
        env.engine.wait_dispatches_for_test();
        let run1 = env.engine.get_run(&run1_id).unwrap();
        env.runner
            .set_output(&run1.current_session_id, "Task 2 output");
        env.engine
            .handle_session_completed(&run1.current_session_id, BASE_TS + 8);

        let at_review = env.manager.get_view(&fid).unwrap();
        assert_eq!(at_review.progress.status, FeatureStatus::WaitingConfirm);
        assert_eq!(at_review.feature.tasks[1].status, FeatureTaskStatus::Review);

        // Approve & Continue via FeatureManager::decide_checkpoint -> marks T2 Done and starts T3..T4.
        let decided_run = env
            .manager
            .decide_checkpoint(
                &run1_id,
                CheckpointDecisionInput {
                    action: CheckpointDecisionAction::Continue,
                    note: "Prefer BTreeMap".to_string(),
                    ..Default::default()
                },
                BASE_TS + 9,
            )
            .unwrap();
        assert_eq!(decided_run.id, run1_id);
        assert_eq!(decided_run.status, WorkflowRunStatus::Completed);
        env.engine.wait_dispatches_for_test();

        let after_approve = env.manager.get_view(&fid).unwrap();
        assert_eq!(
            after_approve.feature.tasks[0].status,
            FeatureTaskStatus::Failed
        );
        assert_eq!(
            after_approve.feature.tasks[1].status,
            FeatureTaskStatus::Done
        );
        assert_eq!(
            after_approve.feature.tasks[2].status,
            FeatureTaskStatus::Doing
        );
        assert_eq!(
            after_approve.feature.tasks[3].status,
            FeatureTaskStatus::Todo
        );
        assert!(!after_approve.feature.active_run_id.is_empty());
        assert_ne!(after_approve.feature.active_run_id, run1_id);

        // Reviewer note was propagated into Task 3's prompt.
        let run2_id = after_approve.feature.active_run_id.clone();
        let run2 = env.engine.get_run(&run2_id).unwrap();
        let first_agent_step = run2
            .steps
            .iter()
            .find(|s| s.spec.kind == WorkflowStepKind::AgentPrompt)
            .expect("first agent step for T3");
        assert!(
            first_agent_step.rendered_prompt.contains("Prefer BTreeMap"),
            "expected reviewer note in prompt, got: {}",
            first_agent_step.rendered_prompt
        );

        // Completing T3 and approving continues directly to T4 inside run2.
        env.runner
            .set_output(&run2.current_session_id, "Task 3 output");
        env.engine
            .handle_session_completed(&run2.current_session_id, BASE_TS + 10);
        env.manager
            .decide_checkpoint(
                &run2_id,
                CheckpointDecisionInput {
                    action: CheckpointDecisionAction::Continue,
                    ..Default::default()
                },
                BASE_TS + 11,
            )
            .unwrap();
        env.engine.wait_dispatches_for_test();

        let on_t4 = env.manager.get_view(&fid).unwrap();
        assert_eq!(on_t4.feature.tasks[2].status, FeatureTaskStatus::Done);
        assert_eq!(on_t4.feature.tasks[3].status, FeatureTaskStatus::Doing);
        assert_eq!(on_t4.feature.active_run_id, run2_id);
        let _ = t3;
        let _ = t4;
    }

    #[test]
    fn decide_checkpoint_continue_on_last_task_does_not_loop_back_to_earlier_failed_task() {
        let env = TestEnv::new("cp-last-task-no-loopback");
        let feat = env
            .manager
            .create_feature(
                CreateFeatureInput {
                    workspace_path: env.workspace(),
                    title: "Last Task Check".to_string(),
                    requirement: "Verify no backward jump".to_string(),
                    advance_mode: Some(FeatureAdvanceMode::Confirm),
                    auto_plan: Some(false),
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        let fid = feat.feature.id.clone();
        let t1 = env
            .manager
            .add_task(
                &fid,
                CreateTaskInput {
                    title: "Task 1 failed".to_string(),
                    ..Default::default()
                },
                BASE_TS + 1,
            )
            .unwrap()
            .feature
            .tasks[0]
            .id
            .clone();
        let t2 = env
            .manager
            .add_task(
                &fid,
                CreateTaskInput {
                    title: "Task 2 last".to_string(),
                    ..Default::default()
                },
                BASE_TS + 2,
            )
            .unwrap()
            .feature
            .tasks[1]
            .id
            .clone();
        env.manager.confirm_feature(&fid, BASE_TS + 3).unwrap();
        env.manager
            .update_task(
                &fid,
                &t1,
                UpdateTaskInput {
                    status: Some(FeatureTaskStatus::Failed),
                    ..Default::default()
                },
                BASE_TS + 4,
            )
            .unwrap();

        let started = env.manager.run_task(&fid, &t2, None, BASE_TS + 5).unwrap();
        let run_id = started.feature.active_run_id.clone();
        env.engine.wait_dispatches_for_test();
        let run = env.engine.get_run(&run_id).unwrap();
        env.engine
            .handle_session_completed(&run.current_session_id, BASE_TS + 6);

        env.manager
            .decide_checkpoint(
                &run_id,
                CheckpointDecisionInput {
                    action: CheckpointDecisionAction::Continue,
                    ..Default::default()
                },
                BASE_TS + 7,
            )
            .unwrap();
        env.engine.wait_dispatches_for_test();

        let after = env.manager.get_view(&fid).unwrap();
        assert_eq!(after.feature.tasks[0].status, FeatureTaskStatus::Failed);
        assert_eq!(after.feature.tasks[1].status, FeatureTaskStatus::Done);
        assert!(after.feature.active_run_id.is_empty());
    }

    #[test]
    fn decide_checkpoint_cancel_on_single_task_does_not_start_next_task() {
        let env = TestEnv::new("cp-cancel-no-next");
        let feat = env
            .manager
            .create_feature(
                CreateFeatureInput {
                    workspace_path: env.workspace(),
                    title: "Cancel Check".to_string(),
                    requirement: "Verify cancel stops".to_string(),
                    advance_mode: Some(FeatureAdvanceMode::Confirm),
                    auto_plan: Some(false),
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        let fid = feat.feature.id.clone();
        let t1 = env
            .manager
            .add_task(
                &fid,
                CreateTaskInput {
                    title: "Task 1".to_string(),
                    ..Default::default()
                },
                BASE_TS + 1,
            )
            .unwrap()
            .feature
            .tasks[0]
            .id
            .clone();
        env.manager
            .add_task(
                &fid,
                CreateTaskInput {
                    title: "Task 2".to_string(),
                    ..Default::default()
                },
                BASE_TS + 2,
            )
            .unwrap();
        env.manager.confirm_feature(&fid, BASE_TS + 3).unwrap();

        let started = env.manager.run_task(&fid, &t1, None, BASE_TS + 4).unwrap();
        let run_id = started.feature.active_run_id.clone();
        env.engine.wait_dispatches_for_test();
        let run = env.engine.get_run(&run_id).unwrap();
        env.engine
            .handle_session_completed(&run.current_session_id, BASE_TS + 5);

        env.manager
            .decide_checkpoint(
                &run_id,
                CheckpointDecisionInput {
                    action: CheckpointDecisionAction::Cancel,
                    ..Default::default()
                },
                BASE_TS + 6,
            )
            .unwrap();
        env.engine.wait_dispatches_for_test();

        let after = env.manager.get_view(&fid).unwrap();
        assert_eq!(after.feature.tasks[1].status, FeatureTaskStatus::Todo);
        assert!(after.feature.active_run_id.is_empty());
    }

    struct MockBrainstormLauncher {
        result: Mutex<Result<String, String>>,
        prompts: Mutex<Vec<String>>,
    }

    impl MockBrainstormLauncher {
        fn ok(session_id: &str) -> Arc<Self> {
            Arc::new(Self {
                result: Mutex::new(Ok(session_id.to_string())),
                prompts: Mutex::new(Vec::new()),
            })
        }

        fn err(msg: &str) -> Arc<Self> {
            Arc::new(Self {
                result: Mutex::new(Err(msg.to_string())),
                prompts: Mutex::new(Vec::new()),
            })
        }

        fn prompts(&self) -> Vec<String> {
            self.prompts.lock().unwrap().clone()
        }
    }

    impl FeatureBrainstormLauncher for MockBrainstormLauncher {
        fn start_brainstorm_session(
            &self,
            _workspace_path: &str,
            _title: &str,
            _group_id: &str,
            _agent_type: AgentType,
            _model: &str,
            _auto_approve: bool,
            prompt: &str,
            _now_ms: i64,
        ) -> Result<String, String> {
            self.prompts.lock().unwrap().push(prompt.to_string());
            self.result.lock().unwrap().clone()
        }
    }

    #[test]
    fn create_feature_defaults_to_brainstorm_and_handles_launch_failure() {
        let env = TestEnv::new("brainstorm-default");
        let launcher = MockBrainstormLauncher::ok("sess-bs-1");
        env.manager.set_brainstorm_launcher(launcher.clone());

        let view = env
            .manager
            .create_feature(
                CreateFeatureInput {
                    workspace_path: env.dir.join("repo").to_string_lossy().to_string(),
                    title: "New Brainstorm".to_string(),
                    requirement: "Build interactive brainstorm".to_string(),
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        assert_eq!(view.feature.brainstorm_session_id, "sess-bs-1");
        assert!(view.feature.planning_run_id.is_empty());
        assert_eq!(view.progress.status, FeatureStatus::Brainstorming);
        assert_eq!(launcher.prompts().len(), 1);
        assert!(launcher.prompts()[0].contains("Read-only inspection ONLY"));

        // Failure case persists feature and records spec_error.
        let fail_launcher = MockBrainstormLauncher::err("agent offline");
        env.manager.set_brainstorm_launcher(fail_launcher);
        let failed = env
            .manager
            .create_feature(
                CreateFeatureInput {
                    workspace_path: env.dir.join("repo").to_string_lossy().to_string(),
                    title: "Offline Agent".to_string(),
                    requirement: "Try brainstorm".to_string(),
                    ..Default::default()
                },
                BASE_TS + 1,
            )
            .unwrap();
        assert!(failed.feature.brainstorm_session_id.is_empty());
        assert!(failed.feature.spec_error.contains("agent offline"));
    }

    #[test]
    fn brainstorm_spec_draft_approve_and_plan_gating() {
        let env = TestEnv::new("brainstorm-spec-flow");
        let launcher = MockBrainstormLauncher::ok("sess-bs-2");
        env.manager.set_brainstorm_launcher(launcher);

        let created = env
            .manager
            .create_feature(
                CreateFeatureInput {
                    workspace_path: env.dir.join("repo").to_string_lossy().to_string(),
                    title: "Spec Gated".to_string(),
                    requirement: "Add feature".to_string(),
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        let fid = created.feature.id.clone();

        // Cannot generate tasks before spec approval without skip_spec_check.
        let err = env
            .manager
            .trigger_plan(&fid, None, BASE_TS + 1)
            .unwrap_err();
        assert_eq!(err.code(), Some("spec_not_approved"));

        // Seed brainstorm session for WorkflowSessionMode::Existing.
        env.runner.seed_session(WorkflowSessionRef {
            id: "sess-bs-2".to_string(),
            workspace_path: env.dir.join("repo").to_string_lossy().to_string(),
            status: SessionStatus::Idle,
            ..Default::default()
        });

        let drafting = env
            .manager
            .draft_spec(&fid, Some("Keep it concise"), BASE_TS + 2)
            .unwrap();
        assert!(!drafting.feature.spec_draft_run_id.is_empty());
        assert_eq!(drafting.progress.status, FeatureStatus::Planning);
        env.engine.wait_dispatches_for_test();

        let spec_md = "# Spec Gated\n\n## Goal\nTest spec flow.";
        env.runner.set_output("sess-bs-2", spec_md);
        env.engine
            .handle_session_completed("sess-bs-2", BASE_TS + 3);
        env.engine.wait_dispatches_for_test();

        let review = env.manager.get_view(&fid).unwrap();
        assert_eq!(
            review.feature.spec_markdown,
            spec_md,
            "spec_error={:?}, spec_draft_run_id={:?}, run={:?}",
            review.feature.spec_error,
            review.feature.spec_draft_run_id,
            env.engine
                .get_run(&drafting.feature.spec_draft_run_id)
                .ok()
                .map(|r| (r.status, r.error_message, r.steps[0].output_summary.clone()))
        );
        assert!(review.feature.spec_draft_run_id.is_empty());
        assert!(!review.feature.spec_approved);
        assert_eq!(review.progress.status, FeatureStatus::SpecReview);

        // Approve spec.
        let approved = env.manager.approve_spec(&fid, BASE_TS + 4).unwrap();
        assert!(approved.feature.spec_approved);
        assert_eq!(approved.feature.spec_approved_at_ms, Some(BASE_TS + 4));
        assert_eq!(approved.progress.status, FeatureStatus::Draft);

        // Editing spec after approval resets spec_approved.
        let edited = env
            .manager
            .update_spec(&fid, "# Spec Gated\n\nUpdated.", BASE_TS + 5)
            .unwrap();
        assert!(!edited.feature.spec_approved);
        assert_eq!(edited.feature.spec_approved_at_ms, None);

        // Skip to Quick Plan works and ignores unapproved spec_markdown.
        let _skipped = env
            .manager
            .trigger_plan_with_options(&fid, None, true, BASE_TS + 6)
            .unwrap();
        env.engine.wait_dispatches_for_test();
        assert!(!env.runner.last_started().prompt.contains("Updated."));
    }

    #[test]
    fn start_brainstorm_preserves_existing_spec_and_resets_approval() {
        let env = TestEnv::new("restart-brainstorm");
        let created = env
            .manager
            .create_feature(
                CreateFeatureInput {
                    workspace_path: env.dir.join("repo").to_string_lossy().to_string(),
                    title: "Manual".to_string(),
                    requirement: "Req".to_string(),
                    start_mode: Some(FeatureStartMode::Manual),
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        let fid = created.feature.id.clone();
        env.manager
            .update_spec(&fid, "# Old Spec", BASE_TS + 1)
            .unwrap();
        env.manager.approve_spec(&fid, BASE_TS + 2).unwrap();

        env.manager
            .set_brainstorm_launcher(MockBrainstormLauncher::ok("sess-new-bs"));
        let restarted = env.manager.start_brainstorm(&fid, BASE_TS + 3).unwrap();
        assert_eq!(restarted.feature.brainstorm_session_id, "sess-new-bs");
        assert_eq!(restarted.feature.spec_markdown, "# Old Spec");
        assert!(!restarted.feature.spec_approved);
    }

    #[test]
    fn export_spec_to_repo_writes_safe_file_and_blocks_traversal() {
        let env = TestEnv::new("export-spec");
        let ws = env.dir.join("repo");
        let created = env
            .manager
            .create_feature(
                CreateFeatureInput {
                    workspace_path: ws.to_string_lossy().to_string(),
                    title: "My Cool Feature!".to_string(),
                    requirement: "Req".to_string(),
                    start_mode: Some(FeatureStartMode::Manual),
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        let fid = created.feature.id.clone();
        env.manager
            .update_spec(&fid, "# Exported Spec\n\nBody.", BASE_TS + 1)
            .unwrap();

        let (updated, rel_path) = env.manager.export_spec_to_repo(&fid, BASE_TS + 2).unwrap();
        assert!(rel_path.starts_with("docs/superpowers/specs/"));
        assert!(rel_path.ends_with("-my-cool-feature-design.md"));
        assert_eq!(updated.feature.spec_exported_path, rel_path);
        assert_eq!(
            std::fs::read_to_string(ws.join(&rel_path)).unwrap(),
            "# Exported Spec\n\nBody.\n"
        );

        // Tamper spec_exported_path with traversal and verify rejection.
        let mut bad = updated.feature;
        bad.spec_exported_path = "../../outside.md".to_string();
        upsert_feature(&env.store, &bad).unwrap();
        let err = env
            .manager
            .export_spec_to_repo(&fid, BASE_TS + 3)
            .unwrap_err();
        assert_eq!(err.code(), Some("invalid_export_path"));
    }

    #[cfg(unix)]
    #[test]
    fn export_spec_to_repo_rejects_symlink_target() {
        let env = TestEnv::new("export-spec-symlink");
        let ws = env.dir.join("repo");
        let specs_dir = ws.join("docs/superpowers/specs");
        std::fs::create_dir_all(&specs_dir).unwrap();
        let outside = env.dir.join("outside.md");
        std::fs::write(&outside, "untouched").unwrap();
        let link = specs_dir.join("linked-design.md");
        std::os::unix::fs::symlink(&outside, &link).unwrap();

        let created = env
            .manager
            .create_feature(
                CreateFeatureInput {
                    workspace_path: ws.to_string_lossy().to_string(),
                    title: "Symlink Test".to_string(),
                    requirement: "Req".to_string(),
                    start_mode: Some(FeatureStartMode::Manual),
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        let fid = created.feature.id.clone();
        env.manager
            .update_spec(&fid, "# Overwrite attempt", BASE_TS + 1)
            .unwrap();
        let mut tampered = env.manager.get_view(&fid).unwrap().feature;
        tampered.spec_exported_path = "docs/superpowers/specs/linked-design.md".to_string();
        upsert_feature(&env.store, &tampered).unwrap();

        let err = env
            .manager
            .export_spec_to_repo(&fid, BASE_TS + 2)
            .unwrap_err();
        assert_eq!(err.code(), Some("invalid_export_path"));
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "untouched");
    }

    #[test]
    fn reconcile_on_startup_clears_interrupted_spec_draft_run_id() {
        let env = TestEnv::new("reconcile-spec-draft");
        let created = env
            .manager
            .create_feature(
                CreateFeatureInput {
                    workspace_path: env.dir.join("repo").to_string_lossy().to_string(),
                    title: "Interrupted".to_string(),
                    requirement: "Req".to_string(),
                    start_mode: Some(FeatureStartMode::Manual),
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        let fid = created.feature.id.clone();
        let mut f = created.feature;
        f.brainstorm_session_id = "sess-bs".to_string();
        f.spec_markdown = "# Keep Me".to_string();
        f.spec_draft_run_id = "run-missing".to_string();
        upsert_feature(&env.store, &f).unwrap();

        env.manager.reconcile_on_startup(BASE_TS + 10);

        let after = env.manager.get_view(&fid).unwrap();
        assert!(after.feature.spec_draft_run_id.is_empty());
        assert_eq!(after.feature.spec_markdown, "# Keep Me");
        assert_eq!(after.feature.brainstorm_session_id, "sess-bs");
        assert_eq!(after.feature.spec_error, ERR_INTERRUPTED_ON_RESTART);
    }

    fn init_git_repo(path: &Path) {
        let run = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(path)
                .args(args)
                .output()
                .expect("run git");
            assert!(
                out.status.success(),
                "git {:?} failed: stdout={} stderr={}",
                args,
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["init", "-b", "main"]);
        run(&["config", "user.email", "test@agent-desk.local"]);
        run(&["config", "user.name", "Agent Desk Test"]);
        std::fs::write(path.join("README.md"), "initial\n").unwrap();
        run(&["add", "README.md"]);
        run(&["commit", "-m", "initial commit"]);
    }

    fn git_ok(path: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(path)
            .args(args)
            .output()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {:?} failed: stdout={} stderr={}",
            args,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[test]
    fn test_manager_maps_planned_dag_keys_to_task_ids() {
        let env = TestEnv::new("map-planned-dag");
        let created = env
            .manager
            .create_feature(
                CreateFeatureInput {
                    workspace_path: env.workspace(),
                    title: "DAG Plan".to_string(),
                    requirement: "Build DAG feature".to_string(),
                    auto_plan: Some(true),
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        let fid = created.feature.id.clone();
        env.engine.wait_dispatches_for_test();
        let run_id = created.feature.planning_run_id.clone();
        let run = env.engine.get_run(&run_id).unwrap();

        let plan_json = r#"```json
{
  "title": "DAG Feature",
  "tasks": [
    {
      "key": "core-models",
      "title": "Core Models",
      "description": "Define structs",
      "agentType": "codex",
      "fallbackAgents": ["opencode"]
    },
    {
      "key": "api-routes",
      "title": "API Routes",
      "description": "Expose routes",
      "dependsOn": ["core-models"],
      "agentType": "opencode"
    }
  ]
}
```"#;
        env.runner.set_output(&run.current_session_id, plan_json);
        env.engine
            .handle_session_completed(&run.current_session_id, BASE_TS + 10);

        let view = env.manager.get_view(&fid).unwrap();
        assert_eq!(view.feature.tasks.len(), 2);
        let t0 = &view.feature.tasks[0];
        let t1 = &view.feature.tasks[1];
        assert_eq!(t0.agent_type, Some(AgentType::Codex));
        assert_eq!(t0.fallback_agents.first(), Some(&AgentType::OpenCode));
        assert!(!t0.fallback_agents.contains(&AgentType::Codex));
        assert!(t0.depends_on.is_empty());
        assert_eq!(t1.agent_type, Some(AgentType::OpenCode));
        assert_eq!(t1.depends_on, vec![t0.id.clone()]);
    }

    #[test]
    fn test_update_feature_task_dag_rejects_cycle() {
        let env = TestEnv::new("dag-cycle-reject");
        let created = env
            .manager
            .create_feature(
                CreateFeatureInput {
                    workspace_path: env.workspace(),
                    title: "Cycle Check".to_string(),
                    requirement: "Prevent DAG cycles".to_string(),
                    start_mode: Some(FeatureStartMode::Manual),
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        let fid = created.feature.id.clone();

        let v1 = env
            .manager
            .add_task(
                &fid,
                CreateTaskInput {
                    title: "Task A".to_string(),
                    ..Default::default()
                },
                BASE_TS + 1,
            )
            .unwrap();
        let id_a = v1.feature.tasks[0].id.clone();
        let v2 = env
            .manager
            .add_task(
                &fid,
                CreateTaskInput {
                    title: "Task B".to_string(),
                    ..Default::default()
                },
                BASE_TS + 2,
            )
            .unwrap();
        let id_b = v2.feature.tasks[1].id.clone();

        let updated = env
            .manager
            .update_feature_task_dag(
                &fid,
                &id_b,
                vec![id_a.clone()],
                vec![AgentType::Codex, AgentType::Codex],
            )
            .unwrap();
        assert_eq!(updated.tasks[1].depends_on, vec![id_a.clone()]);
        assert_eq!(updated.tasks[1].fallback_agents, vec![AgentType::Codex]);

        let err = env
            .manager
            .update_feature_task_dag(&fid, &id_a, vec![id_b.clone()], vec![])
            .unwrap_err();
        assert!(matches!(
            err,
            FeatureError::InvalidInput {
                code: "dag_cycle",
                ..
            }
        ));

        // Original graph remains unchanged after rejected edit.
        let reloaded = env.manager.get_view(&fid).unwrap();
        assert!(reloaded.feature.tasks[0].depends_on.is_empty());
        assert_eq!(reloaded.feature.tasks[1].depends_on, vec![id_a]);
    }

    #[test]
    fn test_merge_feature_branch_into_base_rejects_dirty_workspace() {
        let env = TestEnv::new("merge-dirty");
        let ws = env.dir.join("repo");
        init_git_repo(&ws);
        let feature_branch = "feat/dirty-merge-test";
        crate::worktree::ensure_feature_branch(&ws, feature_branch).unwrap();

        let created = env
            .manager
            .create_feature(
                CreateFeatureInput {
                    workspace_path: ws.to_string_lossy().to_string(),
                    title: "Dirty Merge".to_string(),
                    requirement: "Reject dirty merge".to_string(),
                    start_mode: Some(FeatureStartMode::Manual),
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        let fid = created.feature.id.clone();
        let mut feature = created.feature;
        feature.base_branch = "main".to_string();
        feature.feature_branch = feature_branch.to_string();
        upsert_feature(&env.store, &feature).unwrap();

        assert!(env.manager.workspace_dirty_warning(&fid).unwrap().is_none());

        std::fs::write(ws.join("README.md"), "uncommitted change\n").unwrap();
        assert!(env.manager.workspace_dirty_warning(&fid).unwrap().is_some());

        let err = env
            .manager
            .merge_feature_branch_into_base(&fid)
            .unwrap_err();
        assert!(matches!(
            err,
            FeatureError::Conflict {
                code: "dirty_workspace",
                ..
            }
        ));
        assert_eq!(
            git_ok(&ws, &["branch", "--list", feature_branch]),
            feature_branch
        );

        std::fs::write(ws.join("scratch.tmp"), "temp untracked\n").unwrap();
        let dirty_files = env.manager.workspace_dirty_files(&fid).unwrap();
        assert!(dirty_files.iter().any(|f| f.path == "README.md"));
        assert!(
            dirty_files
                .iter()
                .any(|f| f.path == "scratch.tmp" && f.status == "??")
        );

        env.manager
            .discard_workspace_file(&fid, "scratch.tmp")
            .unwrap();
        assert!(!ws.join("scratch.tmp").exists());

        let stashed = env.manager.stash_workspace_file(&fid, "README.md").unwrap();
        assert!(stashed.is_some());
        assert!(env.manager.workspace_dirty_warning(&fid).unwrap().is_none());

        let outcome = env.manager.merge_feature_branch_into_base(&fid).unwrap();
        assert_eq!(outcome, MergeOutcome::Merged);
    }

    #[test]
    fn start_merge_conflict_resolution_launches_session_without_overwriting_brainstorm() {
        let env = TestEnv::new("merge-conflict-resolve");
        let ws = env.dir.join("repo");
        init_git_repo(&ws);
        let created = env
            .manager
            .create_feature(
                CreateFeatureInput {
                    workspace_path: ws.to_string_lossy().to_string(),
                    title: "Conflict Feature".to_string(),
                    requirement: "Resolve conflicts".to_string(),
                    start_mode: Some(FeatureStartMode::Manual),
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        let fid = created.feature.id.clone();
        let mut feature = created.feature;
        feature.base_branch = "main".to_string();
        feature.feature_branch = "feat/conflict-demo".to_string();
        feature.brainstorm_session_id = "existing-bs".to_string();
        upsert_feature(&env.store, &feature).unwrap();

        let launcher = MockBrainstormLauncher::ok("sess-resolve-1");
        env.manager.set_brainstorm_launcher(launcher.clone());

        let sid = env
            .manager
            .start_merge_conflict_resolution(
                &fid,
                &["src/main.rs".to_string(), "README.md".to_string()],
                true,
                true,
                BASE_TS + 10,
            )
            .unwrap();
        assert_eq!(sid, "sess-resolve-1");

        let prompts = launcher.prompts();
        assert_eq!(prompts.len(), 1);
        let prompt = &prompts[0];
        assert!(prompt.contains("feat/conflict-demo"));
        assert!(prompt.contains("main"));
        assert!(prompt.contains("src/main.rs"));
        assert!(prompt.contains("README.md"));
        assert!(prompt.to_ascii_lowercase().contains("binary"));
        assert!(prompt.to_ascii_lowercase().contains("delete/modify"));

        let reloaded = env.manager.get_view(&fid).unwrap();
        assert_eq!(reloaded.feature.brainstorm_session_id, "existing-bs");
    }

    #[test]
    fn start_evaluate_fix_session_launches_session_with_failed_sections() {
        let env = TestEnv::new("eval-fix-session");
        let ws = env.dir.join("repo");
        init_git_repo(&ws);
        let created = env
            .manager
            .create_feature(
                CreateFeatureInput {
                    workspace_path: ws.to_string_lossy().to_string(),
                    title: "Fix Eval Feature".to_string(),
                    requirement: "Fix failing checks".to_string(),
                    start_mode: Some(FeatureStartMode::Manual),
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        let fid = created.feature.id.clone();
        let mut feature = created.feature;
        feature.base_branch = "main".to_string();
        feature.feature_branch = "feat/eval-fix".to_string();
        upsert_feature(&env.store, &feature).unwrap();

        let launcher = MockBrainstormLauncher::ok("sess-fix-1");
        env.manager.set_brainstorm_launcher(launcher.clone());

        let report = "[PASS] `cargo fmt --check`\n\n[FAIL] `cargo test` (exit 101)\nassertion failed: expected 2 got 3\n\n## AI Review\nLooks risky.";
        let sid = env
            .manager
            .start_evaluate_fix_session(&fid, report, BASE_TS + 20)
            .unwrap();
        assert_eq!(sid, "sess-fix-1");

        let prompts = launcher.prompts();
        assert_eq!(prompts.len(), 1);
        let prompt = &prompts[0];
        assert!(prompt.contains("Fix Eval Feature"));
        assert!(prompt.contains("feat/eval-fix"));
        assert!(prompt.contains("[FAIL] `cargo test` (exit 101)"));
        assert!(prompt.contains("assertion failed: expected 2 got 3"));
        assert!(!prompt.contains("[PASS] `cargo fmt --check`"));
    }

    #[test]
    fn build_evaluate_fix_prompt_falls_back_to_report_when_no_fail_prefix() {
        let prompt = build_evaluate_fix_prompt(
            "My Feature",
            "",
            "main",
            "Custom evaluation failure details.",
        );
        assert!(prompt.contains("My Feature"));
        assert!(prompt.contains("main"));
        assert!(prompt.contains("Custom evaluation failure details."));
    }

    #[test]
    fn extract_evaluate_commands_from_report_parses_markers_and_stops_at_ai_review() {
        let report = "[PASS] `echo ok`\noutput line\n\n[FAIL] `cargo test` (exit 101)\nfailed\n\n## AI Review\n[FAIL] `should-ignore`";
        assert_eq!(
            extract_evaluate_commands_from_report(report),
            vec!["echo ok".to_string(), "cargo test".to_string()]
        );
    }

    #[test]
    fn re_evaluate_feature_runs_commands_and_persists_report() {
        let env = TestEnv::new("re-evaluate-feature");
        let ws = env.dir.join("repo");
        init_git_repo(&ws);
        let created = env
            .manager
            .create_feature(
                CreateFeatureInput {
                    workspace_path: ws.to_string_lossy().to_string(),
                    title: "Re-eval Feature".to_string(),
                    requirement: "Verify re-evaluation".to_string(),
                    start_mode: Some(FeatureStartMode::Manual),
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        let fid = created.feature.id.clone();

        // Missing commands returns InvalidInput("no_evaluate_commands").
        let err = env
            .manager
            .re_evaluate_feature(&fid, BASE_TS + 1)
            .unwrap_err();
        assert!(matches!(
            err,
            FeatureError::InvalidInput {
                code: "no_evaluate_commands",
                ..
            }
        ));

        // Passing command updates evaluation_report and returns passed=true.
        let mut feature = created.feature;
        feature.execution_policy.evaluate_commands = vec!["echo hello-eval".to_string()];
        feature.evaluation_report = "[FAIL] `old-cmd` (exit 1)".to_string();
        upsert_feature(&env.store, &feature).unwrap();

        let pass_outcome = env.manager.re_evaluate_feature(&fid, BASE_TS + 2).unwrap();
        assert!(pass_outcome.passed);
        assert!(pass_outcome.report.contains("[PASS] `echo hello-eval`"));
        assert!(pass_outcome.report.contains("hello-eval"));

        let reloaded = env.manager.get_view(&fid).unwrap();
        assert_eq!(reloaded.feature.evaluation_report, pass_outcome.report);

        // Failing command updates report and returns passed=false.
        let mut failing_feature = reloaded.feature;
        failing_feature.execution_policy.evaluate_commands =
            vec!["echo bad-out && exit 2".to_string()];
        upsert_feature(&env.store, &failing_feature).unwrap();

        let fail_outcome = env.manager.re_evaluate_feature(&fid, BASE_TS + 3).unwrap();
        assert!(!fail_outcome.passed);
        assert!(
            fail_outcome
                .report
                .contains("[FAIL] `echo bad-out && exit 2` (exit 2)")
        );
    }

    #[test]
    fn start_merge_conflict_resolution_validates_launcher_and_branches() {
        let env = TestEnv::new("merge-conflict-resolve-err");
        let ws = env.dir.join("repo");
        init_git_repo(&ws);
        let created = env
            .manager
            .create_feature(
                CreateFeatureInput {
                    workspace_path: ws.to_string_lossy().to_string(),
                    title: "Missing Branches".to_string(),
                    requirement: "Req".to_string(),
                    start_mode: Some(FeatureStartMode::Manual),
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        let fid = created.feature.id.clone();

        let err = env
            .manager
            .start_merge_conflict_resolution(&fid, &[], false, false, BASE_TS + 1)
            .unwrap_err();
        assert!(matches!(
            err,
            FeatureError::InvalidTransition {
                code: "missing_branch_info",
                ..
            }
        ));

        let mut feature = created.feature;
        feature.base_branch = "main".to_string();
        feature.feature_branch = "feat/demo".to_string();
        upsert_feature(&env.store, &feature).unwrap();

        let err = env
            .manager
            .start_merge_conflict_resolution(&fid, &[], false, false, BASE_TS + 2)
            .unwrap_err();
        assert!(matches!(
            err,
            FeatureError::Conflict {
                code: "resolver_unavailable",
                ..
            }
        ));
    }

    #[test]
    fn test_policy_template_export_hook_sync_and_clean_merge() {
        let env = TestEnv::new("policy-template-sync-merge");
        let ws = env.dir.join("repo");
        init_git_repo(&ws);

        let created = env
            .manager
            .create_feature(
                CreateFeatureInput {
                    workspace_path: ws.to_string_lossy().to_string(),
                    title: "Full Flow".to_string(),
                    requirement: "Verify policy, template export, sync, and merge".to_string(),
                    start_mode: Some(FeatureStartMode::Manual),
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        let fid = created.feature.id.clone();
        env.manager
            .add_task(
                &fid,
                CreateTaskInput {
                    title: "Implement".to_string(),
                    agent_type: Some(AgentType::Codex),
                    ..Default::default()
                },
                BASE_TS + 1,
            )
            .unwrap();

        // Policy update clamps max_concurrency into 1..=6.
        let updated = env
            .manager
            .update_feature_policy(
                &fid,
                crate::workflow::ExecutionPolicy {
                    max_concurrency: 99,
                    evaluate_commands: vec!["cargo test".to_string()],
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(updated.execution_policy.max_concurrency, 6);
        assert_eq!(
            updated.execution_policy.evaluate_commands,
            vec!["cargo test"]
        );

        // Export template persists into state.db without wrapper steps.
        let tpl = env
            .manager
            .export_feature_template(&fid, "Reusable DAG Template")
            .unwrap();
        assert_eq!(tpl.name, "Reusable DAG Template");
        assert_eq!(tpl.steps.len(), 1);
        assert_eq!(tpl.execution_policy.max_concurrency, 6);
        assert!(env.engine.get_template(&tpl.id).is_ok());

        // Hook sync copies feature_branch, base_branch, and evaluation_report from WorkflowRun.
        let run = WorkflowRun {
            id: "wfr-sync-1".to_string(),
            workspace_path: ws.to_string_lossy().to_string(),
            project_name: "repo".to_string(),
            feature_id: fid.clone(),
            base_branch: "main".to_string(),
            feature_branch: "feat/sync-merge".to_string(),
            evaluation_report: "[PASS] cargo test".to_string(),
            status: WorkflowRunStatus::Completed,
            created_at_ms: BASE_TS + 2,
            updated_at_ms: BASE_TS + 3,
            finished_at_ms: Some(BASE_TS + 3),
            ..Default::default()
        };
        upsert_workflow_run(&env.store, &run).unwrap();
        env.manager.on_run_terminal(
            &fid,
            &run.id,
            false,
            WorkflowRunStatus::Completed,
            BASE_TS + 3,
        );
        let synced = env.manager.get_view(&fid).unwrap();
        assert_eq!(synced.feature.base_branch, "main");
        assert_eq!(synced.feature.feature_branch, "feat/sync-merge");
        assert_eq!(synced.feature.evaluation_report, "[PASS] cargo test");

        // Prepare integration worktree + commit on feature_branch, then merge cleanly.
        let integration =
            crate::worktree::prepare_integration_worktree(&ws, "run-merge-1", "feat/sync-merge")
                .unwrap();
        std::fs::write(integration.path.join("feature.txt"), "done\n").unwrap();
        assert!(crate::worktree::commit_all_if_dirty(&integration.path, "feat change").unwrap());

        let outcome = env.manager.merge_feature_branch_into_base(&fid).unwrap();
        assert_eq!(outcome, crate::worktree::MergeOutcome::Merged);
        assert_eq!(
            std::fs::read_to_string(ws.join("feature.txt")).unwrap(),
            "done\n"
        );
        assert!(!integration.path.exists());
        assert!(git_ok(&ws, &["branch", "--list", "feat/sync-merge"]).is_empty());
        assert!(
            env.manager
                .get_view(&fid)
                .unwrap()
                .feature
                .feature_branch
                .is_empty()
        );
    }

    #[test]
    fn test_update_feature_task_layout_persists_even_while_running() {
        let env = TestEnv::new("layout-persist-running");
        let created = env
            .manager
            .create_feature(
                CreateFeatureInput {
                    workspace_path: env.dir.to_string_lossy().to_string(),
                    title: "Layout Running".to_string(),
                    requirement: "Persist layout while running".to_string(),
                    start_mode: Some(FeatureStartMode::Manual),
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        let fid = created.feature.id;
        let with_task = env
            .manager
            .add_task(
                &fid,
                CreateTaskInput {
                    title: "Task 1".to_string(),
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        let t1 = with_task.feature.tasks[0].id.clone();

        // Mark t1 as Doing to simulate an active task.
        {
            let mut f = get_feature(&env.store, &fid).unwrap().unwrap();
            f.tasks[0].status = FeatureTaskStatus::Doing;
            upsert_feature(&env.store, &f).unwrap();
        }

        let pos = crate::workflow::WorkflowNodeLayout { x: 320, y: 140 };
        let updated = env
            .manager
            .update_feature_task_layout(&fid, &t1, Some(pos))
            .unwrap();
        assert_eq!(updated.tasks[0].layout, Some(pos));

        let reloaded = env.manager.get_view(&fid).unwrap();
        assert_eq!(reloaded.feature.tasks[0].layout, Some(pos));
    }

    #[test]
    fn test_reset_feature_task_layouts_clears_all() {
        let env = TestEnv::new("layout-reset-all");
        let created = env
            .manager
            .create_feature(
                CreateFeatureInput {
                    workspace_path: env.dir.to_string_lossy().to_string(),
                    title: "Layout Reset".to_string(),
                    requirement: "Reset layouts".to_string(),
                    start_mode: Some(FeatureStartMode::Manual),
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        let fid = created.feature.id;
        let f1 = env
            .manager
            .add_task(
                &fid,
                CreateTaskInput {
                    title: "Task 1".to_string(),
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        let f2 = env
            .manager
            .add_task(
                &fid,
                CreateTaskInput {
                    title: "Task 2".to_string(),
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        let t1 = f1.feature.tasks[0].id.clone();
        let t2 = f2.feature.tasks[1].id.clone();

        env.manager
            .update_feature_task_layout(
                &fid,
                &t1,
                Some(crate::workflow::WorkflowNodeLayout { x: 100, y: 50 }),
            )
            .unwrap();
        env.manager
            .update_feature_task_layout(
                &fid,
                &t2,
                Some(crate::workflow::WorkflowNodeLayout { x: 400, y: 200 }),
            )
            .unwrap();

        let reset = env.manager.reset_feature_task_layouts(&fid).unwrap();
        assert!(reset.tasks.iter().all(|t| t.layout.is_none()));
        let reloaded = env.manager.get_view(&fid).unwrap();
        assert!(reloaded.feature.tasks.iter().all(|t| t.layout.is_none()));
    }

    #[test]
    fn test_create_feature_persists_template_id_and_execution_policy() {
        let env = TestEnv::new("create-template-policy");
        let policy = ExecutionPolicy {
            autonomy_level: crate::workflow::AutonomyLevel::High,
            failure_policy: crate::workflow::FailurePolicy::FailFast,
            max_concurrency: 99,
            evaluate_commands: vec!["  cargo test  ".to_string(), String::new()],
            ..Default::default()
        };
        let created = env
            .manager
            .create_feature(
                CreateFeatureInput {
                    workspace_path: env.dir.to_string_lossy().to_string(),
                    title: "Template Feature".to_string(),
                    requirement: "Persist template and policy".to_string(),
                    start_mode: Some(FeatureStartMode::Manual),
                    template_id: "  tpl-123  ".to_string(),
                    execution_policy: Some(policy),
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        assert_eq!(created.feature.template_id, "tpl-123");
        assert_eq!(
            created.feature.execution_policy.autonomy_level,
            crate::workflow::AutonomyLevel::High
        );
        assert_eq!(
            created.feature.execution_policy.failure_policy,
            crate::workflow::FailurePolicy::FailFast
        );
        assert_eq!(created.feature.execution_policy.max_concurrency, 6);
        assert_eq!(
            created.feature.execution_policy.evaluate_commands,
            vec!["cargo test".to_string()]
        );
    }

    #[test]
    fn test_feature_aggregate_diff_returns_branch_diff_and_stats() {
        let env = TestEnv::new("aggregate-diff");
        let ws = env.dir.join("repo");
        init_git_repo(&ws);
        crate::worktree::ensure_feature_branch(&ws, "feat/agg-diff").unwrap();
        let integration =
            crate::worktree::prepare_integration_worktree(&ws, "run-agg-1", "feat/agg-diff")
                .unwrap();
        std::fs::write(integration.path.join("a.txt"), "line 1\nline 2\n").unwrap();
        std::fs::write(integration.path.join("b.txt"), "hello\n").unwrap();
        assert!(crate::worktree::commit_all_if_dirty(&integration.path, "agg changes").unwrap());

        let created = env
            .manager
            .create_feature(
                CreateFeatureInput {
                    workspace_path: ws.to_string_lossy().to_string(),
                    title: "Aggregate Diff".to_string(),
                    requirement: "Diff across branches".to_string(),
                    start_mode: Some(FeatureStartMode::Manual),
                    ..Default::default()
                },
                BASE_TS,
            )
            .unwrap();
        let fid = created.feature.id.clone();

        // Without feature_branch returns Conflict(no_feature_branch).
        let err = env.manager.feature_aggregate_diff(&fid).unwrap_err();
        assert!(matches!(
            err,
            FeatureError::Conflict {
                code: "no_feature_branch",
                ..
            }
        ));

        let mut f = created.feature;
        f.base_branch = "main".to_string();
        f.feature_branch = "feat/agg-diff".to_string();
        upsert_feature(&env.store, &f).unwrap();

        let agg = env.manager.feature_aggregate_diff(&fid).unwrap();
        assert_eq!(agg.base_branch, "main");
        assert_eq!(agg.feature_branch, "feat/agg-diff");
        assert_eq!(agg.file_count, 2);
        assert_eq!(agg.additions, 3);
        assert_eq!(agg.deletions, 0);
        assert!(agg.diff.contains("a.txt"));
        assert!(agg.diff.contains("b.txt"));
    }

    #[test]
    fn test_map_planned_tasks_skips_exhausted_and_populates_fallbacks() {
        let draft_tasks = vec![
            PlannedTaskDraft {
                key: "a".to_string(),
                title: "Backend".to_string(),
                suggested_agent: Some(AgentType::Antigravity),
                ..Default::default()
            },
            PlannedTaskDraft {
                key: "b".to_string(),
                title: "Frontend".to_string(),
                suggested_agent: None,
                ..Default::default()
            },
        ];
        let availability = vec![
            AgentAvailability::from_quota(AgentType::Antigravity, Some(0.0)),
            AgentAvailability::from_quota(AgentType::Codex, Some(0.85)),
            AgentAvailability::from_quota(AgentType::OpenCode, Some(0.5)),
        ];
        let mapped = map_planned_tasks_to_feature_tasks(draft_tasks, &availability, BASE_TS);
        assert_eq!(mapped[0].agent_type, Some(AgentType::Codex));
        assert_eq!(mapped[0].fallback_agents, vec![AgentType::OpenCode]);
        assert_eq!(mapped[1].agent_type, Some(AgentType::OpenCode));
        assert_eq!(mapped[1].fallback_agents, vec![AgentType::Codex]);
    }

    #[test]
    fn update_feature_syncs_auto_approve_to_active_workflow_runs() {
        let env = TestEnv::new("sync-auto-approve");
        let fid = "feat-sync-aa".to_string();
        env.seed_feature(&Feature {
            id: fid.clone(),
            project_name: "demo".to_string(),
            workspace_path: env.workspace(),
            title: "Auto approve sync".to_string(),
            requirement: "Sync flag to active run".to_string(),
            confirmed: true,
            auto_approve: false,
            default_agent: AgentType::Antigravity,
            ..Feature::default()
        });

        let active_run = env
            .engine
            .start_run(
                StartRunInput {
                    name: "Active feature run".to_string(),
                    workspace_path: env.workspace(),
                    project_name: "demo".to_string(),
                    feature_id: fid.clone(),
                    auto_approve: Some(false),
                    steps: vec![WorkflowStepSpec {
                        title: "Step 1".to_string(),
                        kind: WorkflowStepKind::AgentPrompt,
                        prompt: "do work".to_string(),
                        session_mode: Some(WorkflowSessionMode::New),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                BASE_TS + 1_000,
            )
            .unwrap();
        let run_id = active_run.id.clone();
        assert!(!active_run.auto_approve);

        // Enabling auto_approve on the feature must propagate to its active run.
        env.manager
            .update_feature(
                &fid,
                UpdateFeatureInput {
                    auto_approve: Some(true),
                    ..Default::default()
                },
                BASE_TS + 2_000,
            )
            .unwrap();
        let updated_on = env.engine.get_run(&run_id).unwrap();
        assert!(
            updated_on.auto_approve,
            "expected active workflow run to enable auto_approve when feature enables it"
        );

        // Disabling auto_approve on the feature must also propagate to its active run.
        env.manager
            .update_feature(
                &fid,
                UpdateFeatureInput {
                    auto_approve: Some(false),
                    ..Default::default()
                },
                BASE_TS + 3_000,
            )
            .unwrap();
        let updated_off = env.engine.get_run(&run_id).unwrap();
        assert!(
            !updated_off.auto_approve,
            "expected active workflow run to disable auto_approve when feature enables/disables it"
        );
    }

    #[test]
    fn update_task_switching_agent_syncs_paused_run_and_clears_session() {
        let env = TestEnv::new("sync-paused-agent");
        let ws = env.workspace();
        let run = WorkflowRun {
            id: "wfr-paused-retry".to_string(),
            workspace_path: ws.clone(),
            project_name: "demo".to_string(),
            feature_id: "feat-paused-retry".to_string(),
            default_agent: AgentType::Antigravity,
            status: WorkflowRunStatus::Paused,
            current_step_index: 0,
            steps: vec![WorkflowStepRun {
                spec: WorkflowStepSpec {
                    id: "step-t1".to_string(),
                    title: "Old Task".to_string(),
                    kind: WorkflowStepKind::AgentPrompt,
                    prompt: "old prompt".to_string(),
                    session_mode: Some(WorkflowSessionMode::Existing),
                    target_session_id: "sess-quota-old".to_string(),
                    agent_type: Some(AgentType::Antigravity),
                    model: "gemini-old".to_string(),
                    task_id: "t1".to_string(),
                    ..Default::default()
                },
                status: WorkflowStepStatus::Failed,
                session_id: "sess-quota-old".to_string(),
                error_message: "429 quota exceeded".to_string(),
                ..Default::default()
            }],
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS,
            ..Default::default()
        };
        upsert_workflow_run(&env.store, &run).unwrap();
        env.seed_feature(&Feature {
            id: "feat-paused-retry".to_string(),
            project_name: "demo".to_string(),
            workspace_path: ws,
            title: "Retry Feature".to_string(),
            default_agent: AgentType::Antigravity,
            confirmed: true,
            active_run_id: run.id.clone(),
            tasks: vec![FeatureTask {
                id: "t1".to_string(),
                title: "Old Task".to_string(),
                description: "old desc".to_string(),
                status: FeatureTaskStatus::Failed,
                agent_type: Some(AgentType::Antigravity),
                model: "gemini-old".to_string(),
                latest_session_id: "sess-quota-old".to_string(),
                last_error: "429 quota exceeded".to_string(),
                order: 0,
                ..Default::default()
            }],
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS,
            ..Default::default()
        });

        let updated = env
            .manager
            .update_task(
                "feat-paused-retry",
                "t1",
                UpdateTaskInput {
                    title: Some("New Task".to_string()),
                    description: Some("new desc".to_string()),
                    agent_type: Some(Some(AgentType::Codex)),
                    model: Some("gpt-5".to_string()),
                    ..Default::default()
                },
                BASE_TS + 100,
            )
            .unwrap();
        assert!(
            updated.feature.tasks[0].latest_session_id.is_empty(),
            "changing agent_type must clear latest_session_id"
        );

        let synced_run = env.engine.get_run(&run.id).unwrap();
        let step = &synced_run.steps[0];
        assert_eq!(step.spec.title, "New Task");
        assert_eq!(step.spec.agent_type, Some(AgentType::Codex));
        assert_eq!(step.spec.model, "gpt-5");
        assert_eq!(step.spec.session_mode, Some(WorkflowSessionMode::New));
        assert!(step.spec.target_session_id.is_empty());
        assert!(step.session_id.is_empty());
        assert_eq!(step.pending_retry_mode, Some(WorkflowRetrySessionMode::New));
        assert!(step.spec.prompt.contains("new desc"));
    }

    #[test]
    fn on_run_terminal_clears_stuck_doing_on_failed_and_completed() {
        let env = TestEnv::new("terminal-doing");
        let ws = env.workspace();

        // Failed run leaving task in Doing -> Failed.
        env.seed_feature(&Feature {
            id: "feat-term-fail".to_string(),
            project_name: "demo".to_string(),
            workspace_path: ws.clone(),
            title: "Term Fail".to_string(),
            confirmed: true,
            active_run_id: "wfr-fail".to_string(),
            tasks: vec![FeatureTask {
                id: "t1".to_string(),
                title: "Stuck Doing Fail".to_string(),
                status: FeatureTaskStatus::Doing,
                order: 0,
                ..Default::default()
            }],
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS,
            ..Default::default()
        });
        env.manager.on_run_terminal(
            "feat-term-fail",
            "wfr-fail",
            false,
            WorkflowRunStatus::Failed,
            BASE_TS + 50,
        );
        let fail_view = env.manager.get_view("feat-term-fail").unwrap();
        assert!(fail_view.feature.active_run_id.is_empty());
        assert_eq!(fail_view.feature.tasks[0].status, FeatureTaskStatus::Failed);
        assert!(!fail_view.feature.tasks[0].last_error.is_empty());

        // Completed run leaving task in Doing -> Review (Confirm) / Done (Auto).
        env.seed_feature(&Feature {
            id: "feat-term-ok-confirm".to_string(),
            project_name: "demo".to_string(),
            workspace_path: ws.clone(),
            title: "Term Ok Confirm".to_string(),
            advance_mode: FeatureAdvanceMode::Confirm,
            confirmed: true,
            active_run_id: "wfr-ok-1".to_string(),
            tasks: vec![FeatureTask {
                id: "t1".to_string(),
                title: "Stuck Doing Ok".to_string(),
                status: FeatureTaskStatus::Doing,
                order: 0,
                ..Default::default()
            }],
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS,
            ..Default::default()
        });
        env.manager.on_run_terminal(
            "feat-term-ok-confirm",
            "wfr-ok-1",
            false,
            WorkflowRunStatus::Completed,
            BASE_TS + 60,
        );
        let ok_confirm = env.manager.get_view("feat-term-ok-confirm").unwrap();
        assert_eq!(
            ok_confirm.feature.tasks[0].status,
            FeatureTaskStatus::Review
        );

        env.seed_feature(&Feature {
            id: "feat-term-ok-auto".to_string(),
            project_name: "demo".to_string(),
            workspace_path: ws,
            title: "Term Ok Auto".to_string(),
            advance_mode: FeatureAdvanceMode::Auto,
            confirmed: true,
            active_run_id: "wfr-ok-2".to_string(),
            tasks: vec![FeatureTask {
                id: "t1".to_string(),
                title: "Stuck Doing Auto".to_string(),
                status: FeatureTaskStatus::Doing,
                order: 0,
                ..Default::default()
            }],
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS,
            ..Default::default()
        });
        env.manager.on_run_terminal(
            "feat-term-ok-auto",
            "wfr-ok-2",
            false,
            WorkflowRunStatus::Completed,
            BASE_TS + 70,
        );
        let ok_auto = env.manager.get_view("feat-term-ok-auto").unwrap();
        assert_eq!(ok_auto.feature.tasks[0].status, FeatureTaskStatus::Done);
    }

    #[test]
    fn reconcile_on_startup_recovers_orphan_doing_task_without_active_run() {
        let env = TestEnv::new("reconcile-orphan-doing");
        let ws = env.workspace();
        env.seed_feature(&Feature {
            id: "feat-orphan-doing".to_string(),
            project_name: "demo".to_string(),
            workspace_path: ws,
            title: "Orphan Doing".to_string(),
            confirmed: true,
            active_run_id: String::new(),
            tasks: vec![FeatureTask {
                id: "t1".to_string(),
                title: "Stuck Orphan".to_string(),
                status: FeatureTaskStatus::Doing,
                order: 0,
                ..Default::default()
            }],
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS,
            ..Default::default()
        });

        env.manager.reconcile_on_startup(BASE_TS + 100);

        let view = env.manager.get_view("feat-orphan-doing").unwrap();
        assert_eq!(view.feature.tasks[0].status, FeatureTaskStatus::Failed);
        assert_eq!(view.feature.tasks[0].last_error, ERR_INTERRUPTED_ON_RESTART);
    }

    #[test]
    fn update_task_allows_unblocking_doing_task_when_no_active_run() {
        let env = TestEnv::new("unblock-doing");
        let ws = env.workspace();
        env.seed_feature(&Feature {
            id: "feat-unblock".to_string(),
            project_name: "demo".to_string(),
            workspace_path: ws.clone(),
            title: "Unblock Doing".to_string(),
            confirmed: true,
            active_run_id: String::new(),
            tasks: vec![FeatureTask {
                id: "t1".to_string(),
                title: "Stuck Task".to_string(),
                status: FeatureTaskStatus::Doing,
                order: 0,
                ..Default::default()
            }],
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS,
            ..Default::default()
        });

        let updated = env
            .manager
            .update_task(
                "feat-unblock",
                "t1",
                UpdateTaskInput {
                    status: Some(FeatureTaskStatus::Review),
                    ..Default::default()
                },
                BASE_TS + 10,
            )
            .unwrap();
        assert_eq!(updated.feature.tasks[0].status, FeatureTaskStatus::Review);

        // When a run IS actively running, modifying a Doing task must still be rejected.
        let running = WorkflowRun {
            id: "wfr-active".to_string(),
            workspace_path: ws.clone(),
            project_name: "demo".to_string(),
            feature_id: "feat-running".to_string(),
            status: WorkflowRunStatus::Running,
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS,
            ..Default::default()
        };
        upsert_workflow_run(&env.store, &running).unwrap();
        env.seed_feature(&Feature {
            id: "feat-running".to_string(),
            project_name: "demo".to_string(),
            workspace_path: ws,
            title: "Still Running".to_string(),
            confirmed: true,
            active_run_id: running.id,
            tasks: vec![FeatureTask {
                id: "t1".to_string(),
                title: "Running Task".to_string(),
                status: FeatureTaskStatus::Doing,
                order: 0,
                ..Default::default()
            }],
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS,
            ..Default::default()
        });
        let err = env
            .manager
            .update_task(
                "feat-running",
                "t1",
                UpdateTaskInput {
                    status: Some(FeatureTaskStatus::Todo),
                    ..Default::default()
                },
                BASE_TS + 20,
            )
            .unwrap_err();
        assert!(matches!(
            err,
            FeatureError::Conflict {
                code: "task_running",
                ..
            }
        ));
    }
}
