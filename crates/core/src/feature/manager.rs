use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

use crate::hub_reader::{clean_unix_path, path_basename};
use crate::metadata::{MAX_GROUP_NAME_CHARS, create_group};
use crate::models::{AgentType, deserialize_null_default, deserialize_opt_agent_type};
use crate::settings_store::SettingsStore;
use crate::workflow::{
    CancelRunInput, CheckpointDecisionAction, CheckpointDecisionInput, MAX_PREV_OUTPUT_CHARS,
    MAX_WORKFLOW_NAME_CHARS, StartRunInput, WorkflowEngine, WorkflowError, WorkflowRun,
    WorkflowRunStatus, WorkflowSessionMode, WorkflowStepKind, WorkflowStepSpec, WorkflowTaskHook,
    tail_chars, truncate_chars,
};
use crate::workspace::load_workspace_snapshot_with_store;

use super::FeatureError;
use super::compiler::{build_task_prompt, compile_feature_run, compile_single_task_run};
use super::models::{
    Feature, FeatureAdvanceMode, FeatureTask, FeatureTaskStatus, FeatureView,
    MAX_FEATURE_TITLE_CHARS, MAX_TASK_TITLE_CHARS, new_feature_id, new_task_id,
    normalize_task_orders,
};
use super::planner::{build_planning_prompt, parse_planned_tasks};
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

/// Coordinates Feature/Task persistence in `state.db`, AI planning, run compilation,
/// [`WorkflowTaskHook`] sync, and startup reconciliation.
///
/// Lock discipline: `mu` is held strictly for short `state.db` read-modify-write transactions
/// and in-memory guard checks. It is never held while calling `workflow_engine`, loading
/// workspace snapshots, creating session groups, or invoking `on_change`.
pub struct FeatureManager {
    settings_store: Arc<SettingsStore>,
    workflow_engine: Arc<WorkflowEngine>,
    on_change: Option<Arc<dyn Fn() + Send + Sync>>,
    mu: Mutex<ManagerState>,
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
            on_change,
            mu: Mutex::new(ManagerState::default()),
        });
        workflow_engine.set_task_hook(manager.clone());
        manager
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

        let mut guard = self.lock_mu();
        if guard.starting_features.contains(&fid) {
            return Err(feature_busy_error());
        }
        let feature = self.load_feature_or_err(&fid)?;
        if feature.planning_run_id.trim() != plan_id || feature.active_run_id.trim() != active_id {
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

        if input.auto_plan.unwrap_or(true) {
            match self.trigger_plan(&fid, None, now_ms) {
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
            }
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

        self.notify_changed();
        Ok(self.build_view(feature))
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
    pub fn trigger_plan(
        &self,
        id: &str,
        note: Option<&str>,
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

        let prev_plan_error = feature.plan_error.clone();
        let prev_planning_run_id = feature.planning_run_id.clone();
        {
            let _mu = self.lock_mu();
            feature.plan_error.clear();
            feature.planning_run_id.clear();
            feature.updated_at_ms = now_ms;
            upsert_feature(&self.settings_store, &feature)?;
        }

        let prompt = build_planning_prompt(&feature.requirement, &feature.title, note_str);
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
        let feature = {
            let _guard = self.lock_mu();
            let mut feature = self.load_feature_or_err(feature_id)?;
            let confirmed = feature.confirmed;
            let task = feature
                .tasks
                .iter_mut()
                .find(|t| t.id.trim() == tid)
                .ok_or_else(|| FeatureError::NotFound {
                    code: "task_not_found",
                    message: format!("Task '{tid}' not found"),
                })?;

            if task.status == FeatureTaskStatus::Doing {
                return Err(FeatureError::Conflict {
                    code: "task_running",
                    message: "Cannot modify a task while it is running".to_string(),
                });
            }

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
            feature.updated_at_ms = now_ms;
            refresh_feature_finished_at(&mut feature, now_ms);
            upsert_feature(&self.settings_store, &feature)?;
            feature
        };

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

        {
            let mu = self.lock_mu();
            if run.status.is_active()
                && !mu.terminal_runs.contains(&run.id)
                && let Ok(mut current) = self.load_feature_or_err(&fid)
            {
                current.active_run_id = run.id.clone();
                current.updated_at_ms = now_ms;
                upsert_feature(&self.settings_store, &current)?;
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

            let active_id = feature.active_run_id.trim().to_string();
            if !active_id.is_empty() {
                let still_active = self
                    .workflow_engine
                    .get_run(&active_id)
                    .is_ok_and(|run| run.status.is_active());
                if !still_active {
                    exec_clears.push((feature.id.clone(), active_id));
                }
            }
        }

        // Cancel paused planning runs outside `self.mu`.
        for (_, _, action) in &plan_actions {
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
        if fid.is_empty() || tid.is_empty() {
            return;
        }

        let changed = {
            let _guard = self.lock_mu();
            let Ok(Some(mut feature)) = get_feature(&self.settings_store, fid) else {
                return;
            };
            if is_stale_run(&feature.active_run_id, rid) {
                return;
            }
            let Some(task) = feature.tasks.iter_mut().find(|t| t.id.trim() == tid) else {
                return;
            };
            task.status = FeatureTaskStatus::Doing;
            task.started_at_ms = Some(now_ms);
            task.finished_at_ms = None;
            task.last_error.clear();
            task.updated_at_ms = now_ms;
            feature.updated_at_ms = now_ms;
            feature.finished_at_ms = None;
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
                        feature.tasks = draft
                            .tasks
                            .into_iter()
                            .enumerate()
                            .map(|(idx, item)| FeatureTask {
                                id: new_task_id(),
                                title: item.title,
                                description: item.description,
                                acceptance_criteria: item.acceptance_criteria,
                                status: FeatureTaskStatus::Draft,
                                order: idx,
                                created_at_ms: now_ms,
                                updated_at_ms: now_ms,
                                ..Default::default()
                            })
                            .collect();
                        feature.plan_error.clear();
                        feature.finished_at_ms = None;
                    }
                    Err(err_msg) => {
                        // Preserve existing Draft tasks on failed re-analyze parse.
                        feature.plan_error = err_msg;
                    }
                }
            } else {
                if is_stale_run(&feature.active_run_id, rid) || tid.is_empty() {
                    return;
                }
                let Some(task) = feature.tasks.iter_mut().find(|t| t.id.trim() == tid) else {
                    return;
                };
                task.output_summary = tail_chars(output_summary.trim(), MAX_PREV_OUTPUT_CHARS);
                task.updated_at_ms = now_ms;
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
                if is_stale_run(&feature.active_run_id, rid) || tid.is_empty() {
                    return;
                }
                let Some(task) = feature.tasks.iter_mut().find(|t| t.id.trim() == tid) else {
                    return;
                };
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
                    if !feature.active_run_id.trim().is_empty()
                        && feature.active_run_id.trim() == rid
                    {
                        feature.active_run_id.clear();
                        row_changed = true;
                    }
                    if status == WorkflowRunStatus::Cancelled && run_matches_or_empty {
                        for task in &mut feature.tasks {
                            if task.status == FeatureTaskStatus::Doing {
                                task.status = FeatureTaskStatus::Todo;
                                task.finished_at_ms = None;
                                task.updated_at_ms = now_ms;
                                row_changed = true;
                            }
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
        WorkflowEngineConfig, WorkflowRun, WorkflowRunStatus, WorkflowSendPromptParams,
        WorkflowSessionMode, WorkflowSessionRef, WorkflowSessionRunner, WorkflowStartSessionParams,
        WorkflowStepKind, WorkflowStepSpec, upsert_workflow_run,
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

        fn send_prompt(&self, _params: WorkflowSendPromptParams) -> Result<(), WorkflowError> {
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

        // auto_plan defaults to true when omitted (None).
        let created = manager
            .create_feature(
                CreateFeatureInput {
                    workspace_path: ws,
                    title: "Reenter".to_string(),
                    requirement: "Verify lock-free on_change".to_string(),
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
}
