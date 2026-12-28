//! Automation scheduler engine: CRUD, startup reconciliation, background ticker,
//! overlap/missed guards, asynchronous dispatch, auto-approve tracking, and session guards.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::automation::AutomationError;
use crate::automation::models::{
    AutomationAction, AutomationActionKind, AutomationJob, AutomationRun, AutomationRunStatus,
    AutomationSchedule, AutomationScheduleKind, AutomationSessionMode, AutomationTriggerKind,
    AutomationTriggerSource, MAX_AUTOMATION_RUN_MESSAGE_CHARS, format_automation_run_title,
    generate_automation_id, normalize_automation_action, normalize_automation_schedule,
};
use crate::automation::schedule::{LocalCalendar, SystemLocalCalendar, next_occurrence};
use crate::automation::store::{
    delete_automation_job, get_automation_job, list_automation_jobs, list_automation_runs,
    list_state_automation_runs, upsert_automation_job, upsert_automation_run,
};
use crate::models::{AgentType, CoreError, SessionStatus};
use crate::settings_store::SettingsStore;
use crate::workflow::{
    DEFAULT_WORKFLOW_NODE_ID, MAX_WORKFLOW_NAME_CHARS, MAX_WORKFLOW_SESSION_TITLE_CHARS,
    StartRunInput, WorkflowEngine, WorkflowError, WorkflowRun, WorkflowRunStatus,
    WorkflowSessionMode, WorkflowSessionRef, WorkflowStepKind, WorkflowStepSpec, WorkflowTemplate,
    truncate_chars,
};
use crate::workspace::WorkspacePaths;

const DEFAULT_TICK_INTERVAL: Duration = Duration::from_secs(15);
const DEFAULT_MISSED_GRACE_WINDOW: Duration = Duration::from_secs(120);
const TICKER_THREAD_NAME: &str = "agent-desk-automation-ticker";
const DISPATCH_THREAD_NAME: &str = "agent-desk-automation-dispatch";

const ERR_RESTART_INTERRUPT: &str = "Server restarted while triggering";
const ERR_MISSING_TEMPLATE: &str = "Workflow template no longer exists";
const ERR_MISSING_SESSION: &str = "Session no longer exists";
const ERR_WORKFLOW_LOCKED: &str = "Session is currently running a Workflow step";
const ERR_ONCE_MUST_BE_FUTURE: &str = "One-time run time must be in the future";
const ERR_WORKFLOW_START_FAILED: &str = "Failed to start Workflow";
const ERR_DEFAULT_DISPATCH_FAILED: &str = "Failed to trigger automation schedule";

const SKIP_PREV_WORKFLOW_BUSY: &str = "Skipped because the previous Workflow is still running";
const SKIP_IN_FLIGHT_INIT: &str = "Skipped because the previous run is still initializing";
const SKIP_SESSION_LOCKED: &str =
    "Skipped because the session is currently running a Workflow step";
const SKIP_SESSION_ACTIVE: &str = "Skipped because the previous session is still active";

const MAX_PUSH_DETAIL_CHARS: usize = 160;

/// Push notification payload emitted by the automation engine for completion and failure alerts.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AutomationPushAlert {
    pub title: String,
    pub body: String,
    pub tag: String,
    pub url: String,
    pub kind: String,
    pub session_id: String,
    pub job_id: String,
    pub run_id: String,
    pub job_name: String,
    pub project_name: String,
    pub is_error: bool,
}

/// Session operations needed by the automation engine.
pub trait AutomationSessionRunner: Send + Sync {
    fn validate_workspace_path(&self, raw_path: &str) -> Result<(String, String), AutomationError>;
    fn get_session(&self, session_id: &str) -> Option<WorkflowSessionRef>;
    fn resolve_group_for_workspace(
        &self,
        group_id: &str,
        workspace_path: &str,
        project_name: &str,
    ) -> Result<Option<String>, AutomationError>;
    fn start_new_session(
        &self,
        agent_type: AgentType,
        workspace_path: &str,
        prompt: String,
        session_title: Option<String>,
        group_id: Option<String>,
    ) -> Result<String, AutomationError>;
    fn send_prompt(
        &self,
        session_id: &str,
        workspace_path: &str,
        prompt: String,
    ) -> Result<(), AutomationError>;
}

/// Workflow operations needed by the automation engine, implemented by [`WorkflowEngine`].
pub trait AutomationWorkflowStarter: Send + Sync {
    fn get_template(&self, template_id: &str) -> Option<WorkflowTemplate>;
    fn get_run(&self, run_id: &str) -> Option<WorkflowRun>;
    fn is_session_locked_by_running_step(&self, session_id: &str) -> bool;
    fn start_run(&self, input: StartRunInput, now_ms: i64) -> Result<WorkflowRun, AutomationError>;
}

impl AutomationWorkflowStarter for WorkflowEngine {
    fn get_template(&self, template_id: &str) -> Option<WorkflowTemplate> {
        WorkflowEngine::get_template(self, template_id).ok()
    }

    fn get_run(&self, run_id: &str) -> Option<WorkflowRun> {
        WorkflowEngine::get_run(self, run_id).ok()
    }

    fn is_session_locked_by_running_step(&self, session_id: &str) -> bool {
        WorkflowEngine::is_session_locked_by_running_step(self, session_id)
    }

    fn start_run(&self, input: StartRunInput, now_ms: i64) -> Result<WorkflowRun, AutomationError> {
        WorkflowEngine::start_run(self, input, now_ms).map_err(map_workflow_error)
    }
}

fn map_workflow_error(err: WorkflowError) -> AutomationError {
    match err {
        WorkflowError::NotFound { code, message } => AutomationError::NotFound { code, message },
        WorkflowError::InvalidInput { code, message }
        | WorkflowError::InvalidTransition { code, message }
        | WorkflowError::Forbidden { code, message }
        | WorkflowError::TooLarge { code, message } => {
            AutomationError::InvalidInput { code, message }
        }
        WorkflowError::Conflict { code, message } => AutomationError::Conflict { code, message },
        WorkflowError::RunnerUnavailable(message) => AutomationError::RunnerUnavailable(message),
        WorkflowError::Storage(err) => AutomationError::Storage(err),
    }
}

/// Observer hooks for automation state changes, push alerts, and auto-approve updates.
pub trait AutomationNotifier: Send + Sync {
    fn on_state_changed(&self);
    fn on_push(&self, alert: AutomationPushAlert);
    fn on_session_auto_approve(&self, session_id: &str, enabled: bool, persist: bool);
}

/// Request payload for creating a scheduled automation job.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AutomationJobInput {
    pub name: String,
    pub enabled: bool,
    pub auto_approve: bool,
    pub title_timestamp: Option<bool>,
    pub trigger_kind: AutomationTriggerKind,
    pub schedule: AutomationSchedule,
    pub action: AutomationAction,
}

/// Partial update payload for modifying an existing automation job.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AutomationJobPatch {
    pub name: Option<String>,
    pub enabled: Option<bool>,
    pub auto_approve: Option<bool>,
    pub title_timestamp: Option<bool>,
    pub schedule: Option<AutomationSchedule>,
    pub action: Option<AutomationAction>,
}

/// Clock closure type used for deterministic engine tests.
pub type AutomationNowFn = Arc<dyn Fn() -> i64 + Send + Sync>;

/// Configuration for constructing an [`AutomationEngine`].
pub struct AutomationEngineConfig {
    pub paths: WorkspacePaths,
    pub settings_store: Option<Arc<SettingsStore>>,
    pub runner: Option<Arc<dyn AutomationSessionRunner>>,
    pub workflow: Option<Arc<dyn AutomationWorkflowStarter>>,
    pub notifier: Option<Arc<dyn AutomationNotifier>>,
    pub node_id: String,
    pub tick_interval: Duration,
    pub missed_grace_window: Duration,
    pub now_fn: Option<AutomationNowFn>,
    pub calendar: Option<Arc<dyn LocalCalendar>>,
}

impl AutomationEngineConfig {
    /// Creates a configuration for `paths` with default node ID, intervals, clock, and calendar.
    pub fn new(paths: WorkspacePaths) -> Self {
        Self {
            paths,
            settings_store: None,
            runner: None,
            workflow: None,
            notifier: None,
            node_id: DEFAULT_WORKFLOW_NODE_ID.to_string(),
            tick_interval: DEFAULT_TICK_INTERVAL,
            missed_grace_window: DEFAULT_MISSED_GRACE_WINDOW,
            now_fn: None,
            calendar: None,
        }
    }
}

#[derive(Default)]
struct EngineInner {
    in_flight: HashMap<String, String>,
    transient_auto_approve_sessions: HashMap<String, usize>,
    started: bool,
    closed: bool,
    active_dispatches: usize,
}

impl EngineInner {
    fn transient_session_ids(&self) -> HashSet<String> {
        self.transient_auto_approve_sessions
            .keys()
            .cloned()
            .collect()
    }
}

#[derive(Clone)]
struct AutomationDispatch {
    job: AutomationJob,
    run: AutomationRun,
}

#[derive(Default)]
struct DispatchOutcome {
    session_id: String,
    workflow_run_id: String,
    message: Option<String>,
    error: Option<String>,
}

impl DispatchOutcome {
    fn failure(message: impl Into<String>) -> Self {
        Self {
            error: Some(message.into()),
            ..Default::default()
        }
    }
}

struct PreparedJobSpec {
    name: String,
    enabled: bool,
    trigger_kind: AutomationTriggerKind,
    schedule: AutomationSchedule,
    action: AutomationAction,
}

struct EngineShared {
    paths: WorkspacePaths,
    store: Option<Arc<SettingsStore>>,
    runner: Option<Arc<dyn AutomationSessionRunner>>,
    workflow: Option<Arc<dyn AutomationWorkflowStarter>>,
    notifier: Option<Arc<dyn AutomationNotifier>>,
    node_id: std::sync::RwLock<String>,
    tick_interval: Duration,
    missed_grace_window_ms: i64,
    now_fn: AutomationNowFn,
    calendar: Arc<dyn LocalCalendar>,
    inner: Mutex<EngineInner>,
    cv: Condvar,
    ticker: Mutex<Option<JoinHandle<()>>>,
    self_ref: OnceLock<Weak<EngineShared>>,
}

/// Thread-safe coordinator for scheduled automation persistence, ticking, and dispatch.
pub struct AutomationEngine {
    shared: Arc<EngineShared>,
}

impl EngineShared {
    fn upgrade_self(&self) -> Option<Arc<EngineShared>> {
        self.self_ref.get().and_then(Weak::upgrade)
    }

    fn lock_inner(&self) -> std::sync::MutexGuard<'_, EngineInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn now_ms(&self) -> i64 {
        (self.now_fn)()
    }

    fn current_node_id(&self) -> String {
        self.node_id
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn set_node_id(&self, node_id: String) {
        let trimmed = node_id.trim();
        let next = if trimmed.is_empty() {
            DEFAULT_WORKFLOW_NODE_ID.to_string()
        } else {
            trimmed.to_string()
        };
        let mut guard = self
            .node_id
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = next;
    }

    fn require_store(&self) -> Result<&Arc<SettingsStore>, AutomationError> {
        self.store.as_ref().ok_or_else(|| {
            AutomationError::Storage(CoreError::Parse(
                "automation engine settings store is not configured".to_string(),
            ))
        })
    }

    fn require_runner(&self) -> Result<&Arc<dyn AutomationSessionRunner>, AutomationError> {
        self.runner.as_ref().ok_or_else(|| {
            AutomationError::RunnerUnavailable("session runner unavailable".to_string())
        })
    }

    fn notify_state_changed(&self) {
        if let Some(notifier) = self.notifier.as_ref() {
            notifier.on_state_changed();
        }
    }

    fn notify_push(&self, alert: AutomationPushAlert) {
        if let Some(notifier) = self.notifier.as_ref() {
            notifier.on_push(alert);
        }
    }

    fn notify_session_auto_approve(&self, session_id: &str, enabled: bool, persist: bool) {
        if let Some(notifier) = self.notifier.as_ref() {
            notifier.on_session_auto_approve(session_id, enabled, persist);
        }
    }

    fn closed_error() -> AutomationError {
        AutomationError::Conflict {
            code: "engine_closed",
            message: "automation engine is closed".to_string(),
        }
    }

    fn from_config(cfg: AutomationEngineConfig) -> Self {
        let node_id = {
            let trimmed = cfg.node_id.trim();
            if trimmed.is_empty() {
                DEFAULT_WORKFLOW_NODE_ID.to_string()
            } else {
                trimmed.to_string()
            }
        };
        let tick_interval = if cfg.tick_interval.is_zero() {
            DEFAULT_TICK_INTERVAL
        } else {
            cfg.tick_interval
        };
        let grace = if cfg.missed_grace_window.is_zero() {
            DEFAULT_MISSED_GRACE_WINDOW
        } else {
            cfg.missed_grace_window
        };
        let missed_grace_window_ms = i64::try_from(grace.as_millis()).unwrap_or(i64::MAX);
        let now_fn: AutomationNowFn = cfg.now_fn.unwrap_or_else(|| Arc::new(system_now_ms));
        let calendar: Arc<dyn LocalCalendar> = cfg
            .calendar
            .unwrap_or_else(|| Arc::new(SystemLocalCalendar));
        Self {
            paths: cfg.paths,
            store: cfg.settings_store,
            runner: cfg.runner,
            workflow: cfg.workflow,
            notifier: cfg.notifier,
            node_id: std::sync::RwLock::new(node_id),
            tick_interval,
            missed_grace_window_ms,
            now_fn,
            calendar,
            inner: Mutex::new(EngineInner::default()),
            cv: Condvar::new(),
            ticker: Mutex::new(None),
            self_ref: OnceLock::new(),
        }
    }

    // ------------------------------------------------------------------
    // Query APIs
    // ------------------------------------------------------------------

    /// Lists all effective automation jobs ordered for UI display.
    pub fn list_jobs(&self) -> Result<Vec<AutomationJob>, AutomationError> {
        let store = self.require_store()?;
        list_automation_jobs(&self.paths, store)
    }

    /// Fetches a single automation job by ID.
    pub fn get_job(&self, id: &str) -> Result<Option<AutomationJob>, AutomationError> {
        let store = self.require_store()?;
        get_automation_job(&self.paths, store, id)
    }

    /// Lists automation runs newest-first, optionally filtered by job ID and capped by `limit`.
    pub fn list_runs(
        &self,
        job_id: Option<&str>,
        limit: Option<usize>,
    ) -> Result<Vec<AutomationRun>, AutomationError> {
        let store = self.require_store()?;
        list_automation_runs(&self.paths, store, job_id, limit)
    }

    // ------------------------------------------------------------------
    // CRUD
    // ------------------------------------------------------------------

    /// Validates, normalizes, schedules, and persists a new automation job.
    pub fn create_job(&self, input: AutomationJobInput) -> Result<AutomationJob, AutomationError> {
        let store = self.require_store()?;
        if self.lock_inner().closed {
            return Err(Self::closed_error());
        }
        let now = self.now_ms();
        let spec = self.prepare_job_spec(&input, now, true, true, true, true)?;
        let next_run_at_ms = if spec.enabled {
            let next = next_occurrence(&spec.schedule, now, self.calendar.as_ref())?;
            if next.is_none() {
                return Err(invalid_input("invalid_schedule", ERR_ONCE_MUST_BE_FUTURE));
            }
            next
        } else {
            None
        };
        let job = AutomationJob {
            id: generate_automation_id("aut", now),
            name: spec.name,
            enabled: spec.enabled,
            auto_approve: input.auto_approve,
            title_timestamp: input.title_timestamp,
            trigger_kind: spec.trigger_kind,
            schedule: spec.schedule,
            action: spec.action,
            next_run_at_ms,
            created_at_ms: now,
            updated_at_ms: now,
            imported_from_hub: false,
            ..Default::default()
        };
        upsert_automation_job(store, &job)?;
        self.notify_state_changed();
        Ok(job)
    }

    /// Applies a partial patch to an existing job and recalculates its schedule when needed.
    pub fn update_job(
        &self,
        id: &str,
        patch: AutomationJobPatch,
    ) -> Result<AutomationJob, AutomationError> {
        let store = self.require_store()?;
        let job_id = id.trim();
        if job_id.is_empty() {
            return Err(invalid_input("invalid_job_id", "job id is required"));
        }
        if self.lock_inner().closed {
            return Err(Self::closed_error());
        }
        let existing = get_automation_job(&self.paths, store, job_id)?.ok_or_else(|| {
            AutomationError::NotFound {
                code: "automation_not_found",
                message: format!("automation job {job_id} not found"),
            }
        })?;

        let mut candidate = AutomationJobInput {
            name: existing.name.clone(),
            enabled: existing.enabled,
            auto_approve: existing.auto_approve,
            title_timestamp: existing.title_timestamp,
            trigger_kind: existing.trigger_kind,
            schedule: existing.schedule.clone(),
            action: existing.action.clone(),
        };
        if let Some(name) = patch.name.as_ref() {
            candidate.name = name.clone();
        }
        if let Some(enabled) = patch.enabled {
            candidate.enabled = enabled;
        }
        if let Some(auto_approve) = patch.auto_approve {
            candidate.auto_approve = auto_approve;
        }
        if let Some(title_timestamp) = patch.title_timestamp {
            candidate.title_timestamp = Some(title_timestamp);
        }
        if let Some(schedule) = patch.schedule.as_ref() {
            candidate.schedule = schedule.clone();
        }
        if let Some(action) = patch.action.as_ref() {
            candidate.action = action.clone();
        } else if candidate.action.kind == AutomationActionKind::Session
            && candidate.action.session_mode == Some(AutomationSessionMode::Existing)
        {
            // Preserve the stored workspace path of existing-session jobs without re-validating it.
            candidate.action.workspace_path.clear();
        }

        let now = self.now_ms();
        let validate_targets = patch.action.is_some() || candidate.enabled;
        let check_once_future = patch.schedule.is_some() || patch.enabled == Some(true);
        let validate_group = patch.action.is_some()
            && candidate.action.group_id.trim() != existing.action.group_id.trim();
        let enforce_antigravity =
            patch.action.is_some() || (patch.enabled == Some(true) && !existing.enabled);
        let spec = self.prepare_job_spec(
            &candidate,
            now,
            validate_targets,
            check_once_future,
            validate_group,
            enforce_antigravity,
        )?;

        let guard = self.lock_inner();
        if guard.closed {
            return Err(Self::closed_error());
        }
        let mut fresh = get_automation_job(&self.paths, store, job_id)?.ok_or_else(|| {
            AutomationError::NotFound {
                code: "automation_not_found",
                message: format!("automation job {job_id} not found"),
            }
        })?;
        let was_enabled = fresh.enabled;
        if patch.name.is_some() {
            fresh.name = spec.name;
        }
        if patch.enabled.is_some() {
            fresh.enabled = spec.enabled;
        }
        if let Some(auto_approve) = patch.auto_approve {
            fresh.auto_approve = auto_approve;
        }
        if let Some(title_timestamp) = patch.title_timestamp {
            fresh.title_timestamp = Some(title_timestamp);
        }
        if patch.schedule.is_some() {
            fresh.schedule = spec.schedule;
        }
        if patch.action.is_some() {
            let prev = fresh.action.clone();
            fresh.action = spec.action;
            let session_target_changed = prev.kind != fresh.action.kind
                || prev.session_mode != fresh.action.session_mode
                || prev.session_id != fresh.action.session_id
                || prev.template_id != fresh.action.template_id
                || prev.workspace_path != fresh.action.workspace_path
                || prev.agent_type != fresh.action.agent_type;
            if session_target_changed {
                fresh.last_session_id.clear();
            }
            let workflow_target_changed = prev.kind != fresh.action.kind
                || prev.follow_up_template_ids != fresh.action.follow_up_template_ids
                || prev.follow_up_steps != fresh.action.follow_up_steps
                || (fresh.action.kind == AutomationActionKind::Workflow
                    && (prev.template_id != fresh.action.template_id
                        || prev.workspace_path != fresh.action.workspace_path
                        || prev.agent_type != fresh.action.agent_type))
                || (fresh.action.kind == AutomationActionKind::Session
                    && (prev.session_mode != fresh.action.session_mode
                        || prev.session_id != fresh.action.session_id
                        || prev.workspace_path != fresh.action.workspace_path
                        || prev.agent_type != fresh.action.agent_type));
            if workflow_target_changed {
                fresh.last_workflow_run_id.clear();
            }
        }

        if !fresh.enabled {
            fresh.next_run_at_ms = None;
        } else {
            let next_is_future = fresh.next_run_at_ms.is_some_and(|next| next > now);
            let needs_recompute = !was_enabled
                || patch.schedule.is_some()
                || fresh.next_run_at_ms.is_none()
                || !next_is_future;
            let preserve_grace_once = patch.schedule.is_none()
                && patch.enabled.is_none()
                && was_enabled
                && fresh.schedule.kind == AutomationScheduleKind::Once
                && fresh
                    .next_run_at_ms
                    .is_some_and(|next| now.saturating_sub(next) <= self.missed_grace_window_ms);
            if needs_recompute && !preserve_grace_once {
                match next_occurrence(&fresh.schedule, now, self.calendar.as_ref()) {
                    Ok(Some(next)) => fresh.next_run_at_ms = Some(next),
                    Ok(None) => {
                        if patch.enabled.is_some() || patch.schedule.is_some() {
                            return Err(invalid_input("invalid_schedule", ERR_ONCE_MUST_BE_FUTURE));
                        }
                        fresh.enabled = false;
                        fresh.next_run_at_ms = None;
                    }
                    Err(err) => return Err(err),
                }
            }
        }
        fresh.updated_at_ms = now;
        fresh.imported_from_hub = false;
        upsert_automation_job(store, &fresh)?;
        drop(guard);
        self.notify_state_changed();
        Ok(fresh)
    }

    /// Deletes a job and its runs; in-flight dispatches observe the deletion and never resurrect it.
    pub fn delete_job(&self, id: &str) -> Result<bool, AutomationError> {
        let store = self.require_store()?;
        let job_id = id.trim();
        if job_id.is_empty() {
            return Ok(false);
        }
        let now = self.now_ms();
        let deleted = {
            let mut guard = self.lock_inner();
            let deleted = delete_automation_job(&self.paths, store, job_id, now)?;
            if deleted {
                guard.in_flight.remove(job_id);
            }
            deleted
        };
        if deleted {
            self.notify_state_changed();
        }
        Ok(deleted)
    }

    // ------------------------------------------------------------------
    // Lifecycle
    // ------------------------------------------------------------------

    /// Recovers stuck `Dispatching` runs in `state.db`, populates missing `next_run_at_ms`,
    /// and records missed skips for overdue enabled jobs without dispatching.
    pub fn reconcile_on_startup(&self) {
        let Some(store) = self.store.as_ref() else {
            return;
        };
        if self.lock_inner().closed {
            return;
        }
        let now = self.now_ms();
        let mut changed = false;

        let in_flight_runs: HashSet<String> =
            self.lock_inner().in_flight.values().cloned().collect();
        if let Ok(runs) = list_state_automation_runs(store) {
            for mut run in runs {
                if run.status != AutomationRunStatus::Dispatching {
                    continue;
                }
                if in_flight_runs.contains(&run.id) {
                    continue;
                }
                run.status = AutomationRunStatus::Failed;
                run.message = ERR_RESTART_INTERRUPT.to_string();
                run.finished_at_ms = Some(now);
                if upsert_automation_run(store, &run).is_ok() {
                    changed = true;
                    if let Ok(Some(mut job)) =
                        get_automation_job(&self.paths, store, run.job_id.trim())
                        && job.last_run_id == run.id
                    {
                        job.last_run_status = Some(AutomationRunStatus::Failed);
                        job.last_run_message = ERR_RESTART_INTERRUPT.to_string();
                        job.updated_at_ms = now;
                        if upsert_automation_job(store, &job).is_ok() {
                            changed = true;
                        }
                    }
                }
            }
        }

        if let Ok(jobs) = list_automation_jobs(&self.paths, store) {
            for mut job in jobs {
                if !job.enabled {
                    continue;
                }
                let Some(scheduled_for) = job.next_run_at_ms else {
                    match next_occurrence(&job.schedule, now, self.calendar.as_ref()) {
                        Ok(Some(next)) => job.next_run_at_ms = Some(next),
                        Ok(None) => {
                            job.enabled = false;
                            job.next_run_at_ms = None;
                        }
                        Err(_) => continue,
                    }
                    job.updated_at_ms = now;
                    if upsert_automation_job(store, &job).is_ok() {
                        changed = true;
                    }
                    continue;
                };
                if now.saturating_sub(scheduled_for) > self.missed_grace_window_ms {
                    let message = self.missed_run_message(scheduled_for);
                    if self.record_skipped_run(job.id.trim(), now, "missed", &message) {
                        changed = true;
                    }
                }
            }
        }

        if changed {
            self.notify_state_changed();
        }
    }

    /// Launches the single background ticker thread once; subsequent calls are no-ops.
    pub fn start(self: &Arc<Self>) {
        let mut guard = self.lock_inner();
        if guard.closed || guard.started {
            return;
        }
        guard.started = true;
        drop(guard);
        let shared = Arc::clone(self);
        let handle = thread::Builder::new()
            .name(TICKER_THREAD_NAME.to_string())
            .spawn(move || shared.run_ticker());
        match handle {
            Ok(handle) => {
                *self
                    .ticker
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(handle);
            }
            Err(_) => {
                self.lock_inner().started = false;
            }
        }
    }

    /// Stops the ticker, joins its thread, and waits until all in-flight dispatches complete.
    pub fn close(&self) {
        {
            let mut guard = self.lock_inner();
            guard.closed = true;
            self.cv.notify_all();
        }
        let handle = self
            .ticker
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(handle) = handle
            && handle.thread().id() != thread::current().id()
        {
            let _ = handle.join();
        }
        let mut guard = self.lock_inner();
        while guard.active_dispatches > 0 {
            guard = self
                .cv
                .wait(guard)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    // ------------------------------------------------------------------
    // Scheduling & dispatch
    // ------------------------------------------------------------------

    /// Evaluates due enabled jobs at `now_ms`, recording missed/overlap skips and dispatching due work.
    pub fn tick(&self, now_ms: i64) {
        self.tick_impl(now_ms);
    }

    /// Triggers an immediate manual dispatch of an automation job even when disabled,
    /// leaving `enabled` and `next_run_at_ms` untouched.
    pub fn run_now(&self, id: &str) -> Result<AutomationRun, AutomationError> {
        let store = self.require_store()?.clone();
        let job_id = id.trim();
        if job_id.is_empty() {
            return Err(invalid_input("invalid_job_id", "job id is required"));
        }
        let job = {
            let guard = self.lock_inner();
            if guard.closed {
                return Err(Self::closed_error());
            }
            let job = get_automation_job(&self.paths, &store, job_id)?.ok_or_else(|| {
                AutomationError::NotFound {
                    code: "automation_not_found",
                    message: format!("automation job {job_id} not found"),
                }
            })?;
            if guard.in_flight.contains_key(job_id) {
                return Err(AutomationError::Conflict {
                    code: "automation_in_flight",
                    message: format!("automation job {job_id} is already dispatching"),
                });
            }
            job
        };

        if job.action.kind == AutomationActionKind::Session
            && job.action.session_mode == Some(AutomationSessionMode::Existing)
            && let Some(workflow) = self.workflow.as_ref()
            && workflow.is_session_locked_by_running_step(job.action.session_id.trim())
        {
            return Err(AutomationError::Conflict {
                code: "session_in_workflow",
                message: ERR_WORKFLOW_LOCKED.to_string(),
            });
        }

        self.validate_run_now_agents(&job)?;

        let now = self.now_ms();
        let dispatch = self
            .prepare_dispatch(
                &store,
                job_id,
                AutomationTriggerSource::Manual,
                None,
                false,
                now,
            )?
            .ok_or_else(|| AutomationError::Conflict {
                code: "automation_in_flight",
                message: format!("automation job {job_id} is not available for dispatch"),
            })?;
        let run = dispatch.run.clone();
        self.notify_state_changed();
        self.spawn_dispatch(dispatch);
        Ok(run)
    }

    // ------------------------------------------------------------------
    // Session integration
    // ------------------------------------------------------------------

    /// Returns session IDs currently granted transient automation auto-approve.
    pub fn transient_auto_approve_sessions(&self) -> HashSet<String> {
        self.lock_inner().transient_session_ids()
    }

    /// Clears transient auto-approve for `session_id` when its ACP turn finishes or stops.
    pub fn handle_session_turn_finished(&self, session_id: &str) {
        let sid = session_id.trim();
        if sid.is_empty() {
            return;
        }
        let removed = {
            let mut guard = self.lock_inner();
            guard.transient_auto_approve_sessions.remove(sid).is_some()
        };
        if removed {
            self.notify_session_auto_approve(sid, false, false);
        }
    }

    /// Reports whether `session_id` is targeted by an enabled automation job or an active
    /// `Dispatching` run, returning matching job names.
    pub fn has_active_automation_for_session(&self, session_id: &str) -> (bool, Vec<String>) {
        let sid = session_id.trim();
        if sid.is_empty() {
            return (false, Vec::new());
        }
        let Some(store) = self.store.as_ref() else {
            return (false, Vec::new());
        };
        let _guard = self.lock_inner();
        let Ok(jobs) = list_automation_jobs(&self.paths, store) else {
            return (false, Vec::new());
        };
        let mut names: Vec<String> = Vec::new();
        let mut seen_names: HashSet<String> = HashSet::new();
        let mut matching_job_ids: HashSet<String> = HashSet::new();
        let mut jobs_by_id: HashMap<String, AutomationJob> = HashMap::new();
        for job in jobs {
            let job_id = job.id.trim().to_string();
            if automation_job_targets_session(&job, sid) {
                matching_job_ids.insert(job_id);
                if job.enabled {
                    push_job_name(&mut names, &mut seen_names, &job.name, &job.id);
                }
            }
            jobs_by_id.insert(job.id.trim().to_string(), job);
        }
        if let Ok(runs) = list_automation_runs(&self.paths, store, None, None) {
            for run in runs {
                if run.status != AutomationRunStatus::Dispatching {
                    continue;
                }
                let run_job_id = run.job_id.trim();
                if run.session_id.trim() == sid || matching_job_ids.contains(run_job_id) {
                    let job_name = if !run.job_name.trim().is_empty() {
                        run.job_name.as_str()
                    } else {
                        jobs_by_id
                            .get(run_job_id)
                            .map(|job| job.name.as_str())
                            .unwrap_or("")
                    };
                    push_job_name(&mut names, &mut seen_names, job_name, run_job_id);
                }
            }
        }
        if names.is_empty() {
            (false, Vec::new())
        } else {
            (true, names)
        }
    }
}

impl AutomationEngine {
    /// Updates the default `node_id` stamped onto newly created automation jobs and runs.
    ///
    /// Falls back to [`DEFAULT_WORKFLOW_NODE_ID`] when `node_id` is blank.
    pub fn set_node_id(&self, node_id: String) {
        self.shared.set_node_id(node_id);
    }

    /// Creates a new engine from `cfg`, filling defaults for node ID, intervals, clock, and calendar.
    pub fn new(cfg: AutomationEngineConfig) -> Self {
        let shared = Arc::new(EngineShared::from_config(cfg));
        let _ = shared.self_ref.set(Arc::downgrade(&shared));
        Self { shared }
    }

    /// Lists all effective automation jobs ordered for UI display.
    pub fn list_jobs(&self) -> Result<Vec<AutomationJob>, AutomationError> {
        self.shared.list_jobs()
    }

    /// Fetches a single automation job by ID.
    pub fn get_job(&self, id: &str) -> Result<Option<AutomationJob>, AutomationError> {
        self.shared.get_job(id)
    }

    /// Lists automation runs newest-first, optionally filtered by job ID and capped by `limit`.
    pub fn list_runs(
        &self,
        job_id: Option<&str>,
        limit: Option<usize>,
    ) -> Result<Vec<AutomationRun>, AutomationError> {
        self.shared.list_runs(job_id, limit)
    }

    /// Validates, normalizes, schedules, and persists a new automation job.
    pub fn create_job(&self, input: AutomationJobInput) -> Result<AutomationJob, AutomationError> {
        self.shared.create_job(input)
    }

    /// Applies a partial patch to an existing job and recalculates its schedule when needed.
    pub fn update_job(
        &self,
        id: &str,
        patch: AutomationJobPatch,
    ) -> Result<AutomationJob, AutomationError> {
        self.shared.update_job(id, patch)
    }

    /// Deletes a job and its runs; in-flight dispatches observe the deletion and never resurrect it.
    pub fn delete_job(&self, id: &str) -> Result<bool, AutomationError> {
        self.shared.delete_job(id)
    }

    /// Recovers stuck `Dispatching` runs in `state.db`, populates missing `next_run_at_ms`,
    /// and records missed skips for overdue enabled jobs without dispatching.
    pub fn reconcile_on_startup(&self) {
        self.shared.reconcile_on_startup();
    }

    /// Launches the single background ticker thread once; subsequent calls are no-ops.
    pub fn start(self: &Arc<Self>) {
        EngineShared::start(&self.shared);
    }

    /// Stops the ticker, joins its thread, and waits until all in-flight dispatches complete.
    pub fn close(&self) {
        self.shared.close();
    }

    /// Evaluates due enabled jobs at `now_ms`, recording missed/overlap skips and dispatching due work.
    pub fn tick(&self, now_ms: i64) {
        self.shared.tick(now_ms);
    }

    /// Triggers an immediate manual dispatch of an automation job even when disabled,
    /// leaving `enabled` and `next_run_at_ms` untouched.
    pub fn run_now(&self, id: &str) -> Result<AutomationRun, AutomationError> {
        self.shared.run_now(id)
    }

    /// Returns session IDs currently granted transient automation auto-approve.
    pub fn transient_auto_approve_sessions(&self) -> HashSet<String> {
        self.shared.transient_auto_approve_sessions()
    }

    /// Clears transient auto-approve for `session_id` when its ACP turn finishes or stops.
    pub fn handle_session_turn_finished(&self, session_id: &str) {
        self.shared.handle_session_turn_finished(session_id);
    }

    /// Reports whether `session_id` is targeted by an enabled automation job or an active
    /// `Dispatching` run, returning matching job names.
    pub fn has_active_automation_for_session(&self, session_id: &str) -> (bool, Vec<String>) {
        self.shared.has_active_automation_for_session(session_id)
    }

    #[cfg(test)]
    fn lock_inner(&self) -> std::sync::MutexGuard<'_, EngineInner> {
        self.shared.lock_inner()
    }
}

impl EngineShared {
    fn prepare_job_spec(
        &self,
        input: &AutomationJobInput,
        now_ms: i64,
        validate_targets: bool,
        check_once_future: bool,
        validate_group: bool,
        enforce_antigravity_only: bool,
    ) -> Result<PreparedJobSpec, AutomationError> {
        let name = input.name.trim();
        if name.is_empty() {
            return Err(invalid_input("invalid_name", "job name is required"));
        }

        let schedule = normalize_automation_schedule(input.schedule.clone())?;
        if schedule.kind == AutomationScheduleKind::Once
            && check_once_future
            && input.enabled
            && !schedule.run_ats_ms.iter().any(|ts| *ts > now_ms)
        {
            return Err(invalid_input("invalid_schedule", ERR_ONCE_MUST_BE_FUTURE));
        }

        let mut action =
            normalize_automation_action(input.action.clone(), enforce_antigravity_only)?;

        match action.kind {
            AutomationActionKind::Session => {
                let mode = action.session_mode.unwrap_or(AutomationSessionMode::New);
                match mode {
                    AutomationSessionMode::New => {
                        if action.workspace_path.is_empty() {
                            return Err(invalid_input(
                                "invalid_action",
                                "workspacePath is required",
                            ));
                        }
                        if validate_targets {
                            let runner = self.require_runner()?;
                            let clean_ws =
                                validate_workspace(runner.as_ref(), &action.workspace_path)?;
                            action.workspace_path = clean_ws;
                        }
                        if action.project_name.is_empty() && !action.workspace_path.is_empty() {
                            action.project_name = derive_project_name(&action.workspace_path);
                        }
                        if action.node_id.is_empty() {
                            action.node_id = self.current_node_id();
                        }
                        if action.agent_type.is_none() {
                            action.agent_type = Some(AgentType::Antigravity);
                        }
                    }
                    AutomationSessionMode::Existing => {
                        let explicit_ws = !action.workspace_path.is_empty();
                        let session = if let Some(runner) = self.runner.as_ref() {
                            runner.get_session(&action.session_id)
                        } else {
                            if validate_targets {
                                return Err(AutomationError::RunnerUnavailable(
                                    "session runner unavailable".to_string(),
                                ));
                            }
                            None
                        };
                        if validate_targets && session.is_none() {
                            return Err(AutomationError::NotFound {
                                code: "session_not_found",
                                message: format!("Session '{}' not found", action.session_id),
                            });
                        }
                        if let Some(sess) = session.as_ref() {
                            if enforce_antigravity_only && sess.agent_type != AgentType::Antigravity
                            {
                                return Err(unsupported_agent("session", &sess.agent_type));
                            }
                            if action.workspace_path.is_empty() {
                                action.workspace_path = sess.workspace_path.trim().to_string();
                            }
                            if action.project_name.is_empty() {
                                action.project_name = sess.project_name.trim().to_string();
                            }
                            action.agent_type = Some(sess.agent_type.clone());
                        }
                        if explicit_ws && validate_targets {
                            let runner = self.require_runner()?;
                            let clean_ws =
                                validate_workspace(runner.as_ref(), &action.workspace_path)?;
                            action.workspace_path = clean_ws;
                        }
                        if action.project_name.is_empty() && !action.workspace_path.is_empty() {
                            action.project_name = derive_project_name(&action.workspace_path);
                        }
                        if action.node_id.is_empty() {
                            action.node_id = self.current_node_id();
                        }
                    }
                }
            }
            AutomationActionKind::Workflow => {
                if action.workspace_path.is_empty() {
                    return Err(invalid_input("invalid_action", "workspacePath is required"));
                }
                if validate_targets {
                    let runner = self.require_runner()?;
                    let clean_ws = validate_workspace(runner.as_ref(), &action.workspace_path)?;
                    action.workspace_path = clean_ws;
                }
                let template = self
                    .workflow
                    .as_ref()
                    .and_then(|wf| wf.get_template(&action.template_id));
                if validate_targets && template.is_none() {
                    return Err(AutomationError::NotFound {
                        code: "workflow_template_not_found",
                        message: format!("Workflow template '{}' not found", action.template_id),
                    });
                }
                if let Some(tpl) = template.as_ref() {
                    if enforce_antigravity_only {
                        check_template_agents(tpl, "workflow template")?;
                    }
                    action.template_name = tpl.name.clone();
                }
                if action.project_name.is_empty() && !action.workspace_path.is_empty() {
                    action.project_name = derive_project_name(&action.workspace_path);
                }
                if action.node_id.is_empty() {
                    action.node_id = self.current_node_id();
                }
            }
            AutomationActionKind::Script => {
                if action.workspace_path.is_empty() {
                    return Err(invalid_input("invalid_action", "workspacePath is required"));
                }
                if action.project_name.is_empty() {
                    action.project_name = derive_project_name(&action.workspace_path);
                }
                if action.node_id.is_empty() {
                    action.node_id = self.current_node_id();
                }
            }
        }

        if !action.group_id.is_empty() {
            if let Some(runner) = self.runner.as_ref() {
                match runner.resolve_group_for_workspace(
                    &action.group_id,
                    &action.workspace_path,
                    &action.project_name,
                ) {
                    Ok(Some(group_name)) => {
                        action.group_name = group_name;
                    }
                    Ok(None) => {
                        if validate_group {
                            return Err(invalid_input(
                                "invalid_group",
                                format!("session group {} not found", action.group_id),
                            ));
                        }
                    }
                    Err(err) if validate_targets || validate_group => return Err(err),
                    Err(_) => {}
                }
            } else if validate_group {
                return Err(AutomationError::RunnerUnavailable(
                    "session runner unavailable".to_string(),
                ));
            }
        }

        if !action.follow_up_template_ids.is_empty() {
            let mut resolved_names = vec![String::new(); action.follow_up_template_ids.len()];
            for (i, follow_id) in action.follow_up_template_ids.iter().enumerate() {
                let tpl = self
                    .workflow
                    .as_ref()
                    .and_then(|wf| wf.get_template(follow_id));
                if validate_targets && tpl.is_none() {
                    return Err(AutomationError::NotFound {
                        code: "workflow_template_not_found",
                        message: format!("Workflow template '{follow_id}' not found"),
                    });
                }
                if let Some(tpl) = tpl.as_ref() {
                    if enforce_antigravity_only {
                        check_template_agents(tpl, "follow-up workflow template")?;
                    }
                    resolved_names[i] = tpl.name.clone();
                } else if let Some(name) = action.follow_up_template_names.get(i) {
                    resolved_names[i] = name.trim().to_string();
                }
            }
            action.follow_up_template_names = resolved_names;
        }

        Ok(PreparedJobSpec {
            name: name.to_string(),
            enabled: input.enabled,
            trigger_kind: input.trigger_kind,
            schedule,
            action,
        })
    }

    fn validate_run_now_agents(&self, job: &AutomationJob) -> Result<(), AutomationError> {
        let action = &job.action;
        check_agent_option(&action.agent_type, "action")?;
        for (i, step) in action.follow_up_steps.iter().enumerate() {
            let context = format!("followUpSteps[{i}]");
            check_agent_option(&step.agent_type, &context)?;
        }
        if action.kind == AutomationActionKind::Session
            && action.session_mode == Some(AutomationSessionMode::Existing)
        {
            let sid = action.session_id.trim();
            if !sid.is_empty()
                && let Some(sess) = self.runner.as_ref().and_then(|r| r.get_session(sid))
            {
                check_agent(&sess.agent_type, "session")?;
            }
        }
        let workflow = self.workflow.as_ref();
        let mut template_ids: Vec<&str> = action
            .follow_up_template_ids
            .iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty())
            .collect();
        if action.kind == AutomationActionKind::Workflow {
            let tid = action.template_id.trim();
            if !tid.is_empty() {
                template_ids.insert(0, tid);
            }
        }
        for template_id in template_ids {
            if let Some(tpl) = workflow.and_then(|wf| wf.get_template(template_id)) {
                check_template_agents(&tpl, "workflow template")?;
            }
        }
        Ok(())
    }

    fn missed_run_message(&self, scheduled_for_ms: i64) -> String {
        let local = self.calendar.utc_ms_to_local(scheduled_for_ms);
        format!(
            "Skipped run at {:02}:{:02} because the system was offline at the scheduled time",
            local.hour, local.minute
        )
    }

    fn advance_job_schedule(&self, job: &mut AutomationJob, now_ms: i64) {
        match next_occurrence(&job.schedule, now_ms, self.calendar.as_ref()) {
            Ok(Some(next)) => job.next_run_at_ms = Some(next),
            _ => {
                job.enabled = false;
                job.next_run_at_ms = None;
            }
        }
    }

    fn detect_overlap(&self, job: &AutomationJob) -> Option<&'static str> {
        if self.lock_inner().in_flight.contains_key(job.id.trim()) {
            return Some(SKIP_IN_FLIGHT_INIT);
        }
        if let Some(workflow) = self.workflow.as_ref() {
            let wf_id = job.last_workflow_run_id.trim();
            if !wf_id.is_empty()
                && workflow
                    .get_run(wf_id)
                    .is_some_and(|run| run.status.is_active())
            {
                return Some(SKIP_PREV_WORKFLOW_BUSY);
            }
        }
        if job.action.kind == AutomationActionKind::Session {
            let existing = job.action.session_mode == Some(AutomationSessionMode::Existing);
            let target_sid = if existing {
                let sid = job.action.session_id.trim();
                if !sid.is_empty()
                    && self
                        .workflow
                        .as_ref()
                        .is_some_and(|wf| wf.is_session_locked_by_running_step(sid))
                {
                    return Some(SKIP_SESSION_LOCKED);
                }
                sid
            } else {
                job.last_session_id.trim()
            };
            if !target_sid.is_empty()
                && let Some(runner) = self.runner.as_ref()
                && let Some(sess) = runner.get_session(target_sid)
                && (sess.is_local_busy
                    || sess.is_external_busy
                    || matches!(
                        sess.status,
                        SessionStatus::Running | SessionStatus::WaitingPermission
                    ))
            {
                return Some(SKIP_SESSION_ACTIVE);
            }
        }
        None
    }

    fn record_skipped_run(
        &self,
        job_id: &str,
        now_ms: i64,
        reason_code: &str,
        message: &str,
    ) -> bool {
        let Some(store) = self.store.as_ref() else {
            return false;
        };
        let guard = self.lock_inner();
        if guard.closed {
            return false;
        }
        let Ok(Some(mut job)) = get_automation_job(&self.paths, store, job_id) else {
            return false;
        };
        if !job.enabled {
            return false;
        }
        let Some(scheduled_for) = job.next_run_at_ms else {
            return false;
        };
        self.advance_job_schedule(&mut job, now_ms);
        let run_id = generate_automation_id("aur", now_ms);
        job.last_run_at_ms = Some(now_ms);
        job.last_run_id = run_id.clone();
        job.last_run_status = Some(AutomationRunStatus::Skipped);
        job.last_run_message = message.to_string();
        job.updated_at_ms = now_ms;
        if upsert_automation_job(store, &job).is_err() {
            return false;
        }
        let run = AutomationRun {
            id: run_id,
            job_id: job.id.clone(),
            job_name: job.name.clone(),
            trigger_source: AutomationTriggerSource::Schedule,
            scheduled_for_ms: Some(scheduled_for),
            status: AutomationRunStatus::Skipped,
            skip_reason: reason_code.to_string(),
            message: message.to_string(),
            action_kind: job.action.kind,
            project_name: job.action.project_name.clone(),
            started_at_ms: now_ms,
            finished_at_ms: Some(now_ms),
            ..Default::default()
        };
        upsert_automation_run(store, &run).is_ok()
    }

    fn tick_impl(&self, now_ms: i64) {
        let Some(store) = self.store.as_ref() else {
            return;
        };
        if self.lock_inner().closed {
            return;
        }
        let Ok(jobs) = list_automation_jobs(&self.paths, store) else {
            return;
        };
        let mut dispatches: Vec<AutomationDispatch> = Vec::new();
        let mut changed = false;

        for job in jobs {
            if !job.enabled {
                continue;
            }
            let Some(scheduled_for) = job.next_run_at_ms else {
                continue;
            };
            if scheduled_for > now_ms {
                continue;
            }
            if now_ms.saturating_sub(scheduled_for) > self.missed_grace_window_ms {
                let message = self.missed_run_message(scheduled_for);
                if self.record_skipped_run(job.id.trim(), now_ms, "missed", &message) {
                    changed = true;
                }
                continue;
            }
            if let Some(reason) = self.detect_overlap(&job) {
                if self.record_skipped_run(job.id.trim(), now_ms, "overlap", reason) {
                    changed = true;
                }
                continue;
            }
            if let Ok(Some(dispatch)) = self.prepare_dispatch(
                store,
                job.id.trim(),
                AutomationTriggerSource::Schedule,
                Some(scheduled_for),
                true,
                now_ms,
            ) {
                changed = true;
                dispatches.push(dispatch);
            }
        }

        if changed {
            self.notify_state_changed();
        }
        for dispatch in dispatches {
            self.spawn_dispatch(dispatch);
        }
    }

    fn prepare_dispatch(
        &self,
        store: &Arc<SettingsStore>,
        job_id: &str,
        source: AutomationTriggerSource,
        scheduled_for_ms: Option<i64>,
        advance_schedule: bool,
        now_ms: i64,
    ) -> Result<Option<AutomationDispatch>, AutomationError> {
        let mut guard = self.lock_inner();
        if guard.closed {
            return Ok(None);
        }
        let Some(mut job) = get_automation_job(&self.paths, store, job_id)? else {
            return Ok(None);
        };
        if source == AutomationTriggerSource::Schedule {
            if !job.enabled || job.next_run_at_ms != scheduled_for_ms {
                return Ok(None);
            }
            if guard.in_flight.contains_key(job.id.trim()) {
                return Ok(None);
            }
        } else if guard.in_flight.contains_key(job.id.trim()) {
            return Err(AutomationError::Conflict {
                code: "automation_in_flight",
                message: format!("automation job {job_id} is already dispatching"),
            });
        }
        if advance_schedule {
            self.advance_job_schedule(&mut job, now_ms);
        }
        let run_id = generate_automation_id("aur", now_ms);
        job.last_run_id = run_id.clone();
        job.last_run_at_ms = Some(now_ms);
        job.last_run_status = Some(AutomationRunStatus::Dispatching);
        job.last_run_message.clear();
        job.updated_at_ms = now_ms;
        // Persist the updated job before recording the Dispatching run.
        upsert_automation_job(store, &job)?;
        let run = AutomationRun {
            id: run_id.clone(),
            job_id: job.id.clone(),
            job_name: job.name.clone(),
            trigger_source: source,
            scheduled_for_ms,
            status: AutomationRunStatus::Dispatching,
            action_kind: job.action.kind,
            project_name: job.action.project_name.clone(),
            started_at_ms: now_ms,
            ..Default::default()
        };
        upsert_automation_run(store, &run)?;
        guard.in_flight.insert(job.id.trim().to_string(), run_id);
        guard.active_dispatches = guard.active_dispatches.saturating_add(1);
        Ok(Some(AutomationDispatch { job, run }))
    }

    fn spawn_dispatch(&self, dispatch: AutomationDispatch) {
        let Some(shared) = self.upgrade_self() else {
            self.execute_dispatch(dispatch);
            return;
        };
        let slot = Arc::new(Mutex::new(Some(dispatch)));
        let slot_thread = Arc::clone(&slot);
        let spawned = thread::Builder::new()
            .name(DISPATCH_THREAD_NAME.to_string())
            .spawn(move || {
                let dispatch = slot_thread
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take();
                if let Some(dispatch) = dispatch {
                    shared.execute_dispatch(dispatch);
                }
            });
        if spawned.is_err()
            && let Some(dispatch) = slot
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
        {
            self.execute_dispatch(dispatch);
        }
    }

    fn run_ticker(&self) {
        let mut guard = self.lock_inner();
        while !guard.closed {
            drop(guard);
            let now = self.now_ms();
            self.tick_impl(now);
            guard = self.lock_inner();
            if guard.closed {
                break;
            }
            let wait = self.tick_interval;
            let (next_guard, _) = self
                .cv
                .wait_timeout(guard, wait)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard = next_guard;
        }
    }

    fn execute_dispatch(&self, dispatch: AutomationDispatch) {
        let started_at_ms = dispatch.run.started_at_ms;
        let outcome = self.run_dispatch_action(&dispatch.job, started_at_ms);
        self.finish_dispatch(dispatch, outcome);
    }

    fn run_dispatch_action(&self, job: &AutomationJob, started_at_ms: i64) -> DispatchOutcome {
        let action = &job.action;
        match action.kind {
            AutomationActionKind::Workflow => self.dispatch_workflow(job, started_at_ms),
            AutomationActionKind::Script => self.dispatch_script(job),
            AutomationActionKind::Session => {
                if has_follow_ups(action) {
                    self.dispatch_session_followups(job, started_at_ms)
                } else if action.session_mode == Some(AutomationSessionMode::Existing) {
                    self.dispatch_session_existing(job)
                } else {
                    self.dispatch_session_new(job, started_at_ms)
                }
            }
        }
    }

    fn dispatch_script(&self, job: &AutomationJob) -> DispatchOutcome {
        let Some(ref store) = self.store else {
            return DispatchOutcome::failure("Automation settings store unavailable");
        };
        let action = &job.action;
        let cwd = std::path::PathBuf::from(action.workspace_path.trim());
        let (req, _name) = match crate::scripts::resolve_script_request(
            store,
            &action.script_id,
            &action.script_command,
            &cwd,
            action.script_timeout_secs,
        ) {
            Ok(pair) => pair,
            Err(err) => return DispatchOutcome::failure(err.to_string()),
        };
        let result = crate::scripts::run_script(&req);
        let summary = result.format_summary();
        if result.is_success() {
            DispatchOutcome {
                session_id: String::new(),
                workflow_run_id: String::new(),
                message: Some(summary),
                error: None,
            }
        } else {
            DispatchOutcome {
                session_id: String::new(),
                workflow_run_id: String::new(),
                message: Some(summary.clone()),
                error: Some(summary),
            }
        }
    }

    fn run_titles(&self, job: &AutomationJob, started_at_ms: i64) -> (String, String) {
        let local = self.calendar.utc_ms_to_local(started_at_ms);
        let session_title = format_automation_run_title(
            job,
            local.month,
            local.day,
            local.hour,
            local.minute,
            MAX_WORKFLOW_SESSION_TITLE_CHARS,
        );
        let workflow_title = format_automation_run_title(
            job,
            local.month,
            local.day,
            local.hour,
            local.minute,
            MAX_WORKFLOW_NAME_CHARS,
        );
        let workflow_name = if workflow_title.is_empty() {
            let trimmed = job.name.trim();
            if trimmed.is_empty() {
                String::new()
            } else {
                truncate_chars(trimmed, MAX_WORKFLOW_NAME_CHARS)
            }
        } else {
            workflow_title
        };
        (session_title, workflow_name)
    }

    fn resolve_follow_up_steps(
        &self,
        action: &AutomationAction,
    ) -> Result<Vec<WorkflowStepSpec>, String> {
        let mut out = Vec::new();
        for (i, template_id) in action.follow_up_template_ids.iter().enumerate() {
            let template = self
                .workflow
                .as_ref()
                .and_then(|workflow| workflow.get_template(template_id));
            let Some(template) = template else {
                let label = action
                    .follow_up_template_names
                    .get(i)
                    .map(|name| name.trim())
                    .filter(|name| !name.is_empty())
                    .unwrap_or(template_id.as_str());
                return Err(format!(
                    "Follow-up Workflow template \"{label}\" was deleted or no longer exists"
                ));
            };
            for step in &template.steps {
                let mut copy = step.clone();
                copy.id.clear();
                if action.agent_type.is_none()
                    && copy.kind == WorkflowStepKind::AgentPrompt
                    && copy.agent_type.is_none()
                    && let Some(agent) = template.default_agent.clone()
                {
                    copy.agent_type = Some(agent);
                }
                out.push(copy);
            }
        }
        for step in &action.follow_up_steps {
            let mut copy = step.clone();
            copy.id.clear();
            out.push(copy);
        }
        Ok(out)
    }

    fn start_workflow_run(
        &self,
        workflow: &dyn AutomationWorkflowStarter,
        input: StartRunInput,
        now_ms: i64,
    ) -> DispatchOutcome {
        match workflow.start_run(input, now_ms) {
            Ok(run) => {
                if run.status == WorkflowRunStatus::Failed {
                    let raw = run.error_message.trim();
                    let message = if raw.is_empty() {
                        ERR_WORKFLOW_START_FAILED.to_string()
                    } else {
                        raw.to_string()
                    };
                    DispatchOutcome {
                        session_id: run.current_session_id.clone(),
                        workflow_run_id: run.id.clone(),
                        message: None,
                        error: Some(message),
                    }
                } else {
                    DispatchOutcome {
                        session_id: run.current_session_id.clone(),
                        workflow_run_id: run.id.clone(),
                        message: None,
                        error: None,
                    }
                }
            }
            Err(err) => DispatchOutcome::failure(err.to_string()),
        }
    }

    fn dispatch_workflow(&self, job: &AutomationJob, started_at_ms: i64) -> DispatchOutcome {
        let Some(workflow) = self.workflow.as_ref() else {
            return DispatchOutcome::failure("workflow starter unavailable");
        };
        let action = &job.action;
        let Some(template) = workflow.get_template(action.template_id.trim()) else {
            return DispatchOutcome::failure(ERR_MISSING_TEMPLATE);
        };
        let (run_title, workflow_name) = self.run_titles(job, started_at_ms);
        let mut steps: Vec<WorkflowStepSpec> = Vec::new();
        if has_follow_ups(action) {
            let follow_ups = match self.resolve_follow_up_steps(action) {
                Ok(steps) => steps,
                Err(message) => return DispatchOutcome::failure(message),
            };
            for step in &template.steps {
                let mut copy = step.clone();
                copy.id.clear();
                steps.push(copy);
            }
            steps.extend(follow_ups);
        }
        let auto_approve = job.auto_approve || template.auto_approve;
        let node_id = if action.node_id.trim().is_empty() {
            self.current_node_id()
        } else {
            action.node_id.trim().to_string()
        };
        let input = StartRunInput {
            name: workflow_name,
            template_id: template.id.clone(),
            node_id,
            workspace_path: action.workspace_path.clone(),
            project_name: action.project_name.clone(),
            group_id: action.group_id.trim().to_string(),
            session_title: run_title,
            default_agent: action.agent_type.clone(),
            auto_approve: Some(auto_approve),
            input_title: action.input_title.clone(),
            input_description: action.input_description.clone(),
            steps,
            ..Default::default()
        };
        self.start_workflow_run(workflow.as_ref(), input, started_at_ms)
    }

    fn dispatch_session_followups(
        &self,
        job: &AutomationJob,
        started_at_ms: i64,
    ) -> DispatchOutcome {
        let Some(workflow) = self.workflow.as_ref() else {
            return DispatchOutcome::failure("workflow starter unavailable");
        };
        let action = &job.action;
        let follow_ups = match self.resolve_follow_up_steps(action) {
            Ok(steps) => steps,
            Err(message) => return DispatchOutcome::failure(message),
        };
        let mut node_id = action.node_id.trim().to_string();
        let mut workspace_path = action.workspace_path.trim().to_string();
        let mut project_name = action.project_name.trim().to_string();
        let existing = action.session_mode == Some(AutomationSessionMode::Existing);
        let attach_session_id = if existing {
            let sid = action.session_id.trim().to_string();
            let Some(session) = self
                .runner
                .as_ref()
                .and_then(|runner| runner.get_session(&sid))
            else {
                return DispatchOutcome::failure(ERR_MISSING_SESSION);
            };
            if workflow.is_session_locked_by_running_step(&sid) {
                return DispatchOutcome::failure(ERR_WORKFLOW_LOCKED);
            }
            if workspace_path.is_empty() {
                workspace_path = session.workspace_path.trim().to_string();
            }
            if project_name.is_empty() {
                project_name = session.project_name.trim().to_string();
            }
            sid
        } else {
            String::new()
        };
        if node_id.is_empty() {
            node_id = self.current_node_id();
        }
        let default_agent = if existing {
            self.runner
                .as_ref()
                .and_then(|runner| runner.get_session(action.session_id.trim()))
                .map(|session| session.agent_type)
                .or(Some(AgentType::Antigravity))
        } else {
            action.agent_type.clone().or(Some(AgentType::Antigravity))
        };
        let step1 = WorkflowStepSpec {
            title: first_non_empty_prompt_line(&action.prompt, &job.name),
            kind: WorkflowStepKind::AgentPrompt,
            prompt: action.prompt.clone(),
            session_mode: Some(if attach_session_id.is_empty() {
                WorkflowSessionMode::New
            } else {
                WorkflowSessionMode::Continue
            }),
            agent_type: default_agent.clone(),
            ..Default::default()
        };
        let mut steps = Vec::with_capacity(1 + follow_ups.len());
        steps.push(step1);
        steps.extend(follow_ups);
        let (run_title, workflow_name) = self.run_titles(job, started_at_ms);
        let (group_id, session_title) = if attach_session_id.is_empty() {
            (action.group_id.trim().to_string(), run_title)
        } else {
            (String::new(), String::new())
        };
        let input = StartRunInput {
            name: workflow_name,
            template_id: String::new(),
            node_id,
            workspace_path,
            project_name,
            attach_session_id,
            group_id,
            session_title,
            default_agent,
            auto_approve: Some(job.auto_approve),
            input_title: job.name.clone(),
            input_description: action.prompt.clone(),
            steps,
            ..Default::default()
        };
        self.start_workflow_run(workflow.as_ref(), input, started_at_ms)
    }

    fn dispatch_session_existing(&self, job: &AutomationJob) -> DispatchOutcome {
        let Some(runner) = self.runner.as_ref() else {
            return DispatchOutcome::failure("session runner unavailable");
        };
        let action = &job.action;
        let sid = action.session_id.trim().to_string();
        let Some(session) = runner.get_session(&sid) else {
            return DispatchOutcome::failure(ERR_MISSING_SESSION);
        };
        if self
            .workflow
            .as_ref()
            .is_some_and(|workflow| workflow.is_session_locked_by_running_step(&sid))
        {
            return DispatchOutcome::failure(ERR_WORKFLOW_LOCKED);
        }
        let workspace_path = if action.workspace_path.trim().is_empty() {
            session.workspace_path.trim().to_string()
        } else {
            action.workspace_path.trim().to_string()
        };
        let auto_approve = job.auto_approve;
        if auto_approve {
            {
                let mut guard = self.lock_inner();
                let count = guard
                    .transient_auto_approve_sessions
                    .entry(sid.clone())
                    .or_insert(0);
                *count = count.saturating_add(1);
            }
            self.notify_session_auto_approve(&sid, true, false);
        }
        if let Err(err) = runner.send_prompt(&sid, &workspace_path, action.prompt.clone()) {
            if auto_approve {
                let removed = {
                    let mut guard = self.lock_inner();
                    let mut disable = false;
                    if let Some(count) = guard.transient_auto_approve_sessions.get_mut(&sid) {
                        *count = count.saturating_sub(1);
                        disable = *count == 0;
                    }
                    if disable {
                        guard.transient_auto_approve_sessions.remove(&sid);
                    }
                    disable
                };
                if removed {
                    self.notify_session_auto_approve(&sid, false, false);
                }
            }
            return DispatchOutcome::failure(err.to_string());
        }
        DispatchOutcome {
            session_id: sid,
            ..Default::default()
        }
    }

    fn dispatch_session_new(&self, job: &AutomationJob, started_at_ms: i64) -> DispatchOutcome {
        let Some(runner) = self.runner.as_ref() else {
            return DispatchOutcome::failure("session runner unavailable");
        };
        let action = &job.action;
        let agent = action.agent_type.clone().unwrap_or(AgentType::Antigravity);
        if agent != AgentType::Antigravity {
            return DispatchOutcome::failure(format!(
                "Chặng 4D-1 hiện chỉ hỗ trợ agent Antigravity (action chọn {})",
                agent.display_name()
            ));
        }
        let (session_title, _) = self.run_titles(job, started_at_ms);
        let session_title = if session_title.trim().is_empty() {
            None
        } else {
            Some(session_title)
        };
        let group_id = {
            let trimmed = action.group_id.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        };
        let sid = match runner.start_new_session(
            agent,
            action.workspace_path.trim(),
            action.prompt.clone(),
            session_title,
            group_id,
        ) {
            Ok(sid) => sid.trim().to_string(),
            Err(err) => return DispatchOutcome::failure(err.to_string()),
        };
        if !sid.is_empty() && job.auto_approve {
            self.notify_session_auto_approve(&sid, true, true);
        }
        if !sid.is_empty()
            && let Some(session) = runner.get_session(&sid)
            && session.status == SessionStatus::Error
        {
            let message = if session.summary.trim().is_empty() {
                "Session ended with error".to_string()
            } else {
                session.summary.trim().to_string()
            };
            return DispatchOutcome {
                session_id: sid,
                error: Some(message),
                ..Default::default()
            };
        }
        DispatchOutcome {
            session_id: sid,
            ..Default::default()
        }
    }

    fn finish_dispatch(&self, dispatch: AutomationDispatch, outcome: DispatchOutcome) {
        let Some(store) = self.store.as_ref() else {
            let mut guard = self.lock_inner();
            if guard
                .in_flight
                .get(dispatch.job.id.trim())
                .is_some_and(|run_id| run_id == &dispatch.run.id)
            {
                guard.in_flight.remove(dispatch.job.id.trim());
            }
            guard.active_dispatches = guard.active_dispatches.saturating_sub(1);
            self.cv.notify_all();
            return;
        };
        let finished_at = self.now_ms();
        let mut guard = self.lock_inner();
        if guard
            .in_flight
            .get(dispatch.job.id.trim())
            .is_some_and(|run_id| run_id == &dispatch.run.id)
        {
            guard.in_flight.remove(dispatch.job.id.trim());
        }
        guard.active_dispatches = guard.active_dispatches.saturating_sub(1);
        self.cv.notify_all();

        // Never resurrect a job (or recreate its runs) if it was deleted while dispatch ran.
        let fresh_job = match get_automation_job(&self.paths, store, dispatch.job.id.trim()) {
            Ok(Some(job)) => job,
            _ => {
                drop(guard);
                return;
            }
        };
        let mut fresh_job = fresh_job;
        let mut run = dispatch.run.clone();
        run.finished_at_ms = Some(finished_at);
        if !outcome.session_id.is_empty() {
            run.session_id = outcome.session_id.clone();
        }
        if !outcome.workflow_run_id.is_empty() {
            run.workflow_run_id = outcome.workflow_run_id.clone();
        }
        let push_alert = if let Some(err_msg) = outcome.error.as_ref() {
            let trimmed = err_msg.trim();
            let truncated = truncate_ellipsis(trimmed, MAX_AUTOMATION_RUN_MESSAGE_CHARS);
            let message = if truncated.is_empty() {
                ERR_DEFAULT_DISPATCH_FAILED.to_string()
            } else {
                truncated
            };
            run.status = AutomationRunStatus::Failed;
            run.message = message.clone();
            if fresh_job.last_run_id == dispatch.run.id {
                fresh_job.last_run_status = Some(AutomationRunStatus::Failed);
                fresh_job.last_run_message = message.clone();
            }
            if !outcome.session_id.is_empty() {
                fresh_job.last_session_id = outcome.session_id.clone();
            }
            if !outcome.workflow_run_id.is_empty() {
                fresh_job.last_workflow_run_id = outcome.workflow_run_id.clone();
            }
            fresh_job.updated_at_ms = finished_at;

            let project_label = {
                let trimmed = fresh_job.action.project_name.trim();
                if trimmed.is_empty() {
                    "Workspace".to_string()
                } else {
                    trimmed.to_string()
                }
            };
            let detail = truncate_ellipsis(message.trim(), MAX_PUSH_DETAIL_CHARS);
            let body = if detail.is_empty() {
                fresh_job.name.clone()
            } else {
                format!("{} — {}", fresh_job.name, detail)
            };
            AutomationPushAlert {
                title: format!("❌ Automation failed • 📁 {project_label}"),
                body,
                tag: format!("aut-err-{}", run.id),
                url: "/#/workflows?tab=schedules".to_string(),
                kind: "error".to_string(),
                session_id: run.session_id.clone(),
                job_id: fresh_job.id.clone(),
                run_id: run.id.clone(),
                job_name: fresh_job.name.clone(),
                project_name: fresh_job.action.project_name.clone(),
                is_error: true,
            }
        } else {
            run.status = AutomationRunStatus::Triggered;
            let msg = outcome.message.unwrap_or_default();
            run.message = msg.clone();
            if fresh_job.last_run_id == dispatch.run.id {
                fresh_job.last_run_status = Some(AutomationRunStatus::Triggered);
                fresh_job.last_run_message = msg;
            }
            if dispatch.job.action.kind == AutomationActionKind::Workflow
                || !outcome.workflow_run_id.is_empty()
            {
                fresh_job.last_workflow_run_id = outcome.workflow_run_id.clone();
                fresh_job.last_session_id = outcome.session_id.clone();
            } else if !outcome.session_id.is_empty() {
                fresh_job.last_session_id = outcome.session_id.clone();
            }
            fresh_job.updated_at_ms = finished_at;

            let project_label = {
                let trimmed = fresh_job.action.project_name.trim();
                if trimmed.is_empty() {
                    "Workspace".to_string()
                } else {
                    trimmed.to_string()
                }
            };
            let detail = truncate_ellipsis(run.message.trim(), MAX_PUSH_DETAIL_CHARS);
            let body = if detail.is_empty() {
                fresh_job.name.clone()
            } else {
                format!("{} — {}", fresh_job.name, detail)
            };
            AutomationPushAlert {
                title: format!("✅ Automation completed • 📁 {project_label}"),
                body,
                tag: format!("aut-done-{}", run.id),
                url: "/#/workflows?tab=schedules".to_string(),
                kind: "done".to_string(),
                session_id: run.session_id.clone(),
                job_id: fresh_job.id.clone(),
                run_id: run.id.clone(),
                job_name: fresh_job.name.clone(),
                project_name: fresh_job.action.project_name.clone(),
                is_error: false,
            }
        };

        let _ = upsert_automation_job(store, &fresh_job);
        let _ = upsert_automation_run(store, &run);
        drop(guard);

        self.notify_state_changed();
        self.notify_push(push_alert);
    }
}

fn system_now_ms() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(duration) => i64::try_from(duration.as_millis()).unwrap_or(i64::MAX),
        Err(err) => i64::try_from(err.duration().as_millis())
            .map(|ms| -ms)
            .unwrap_or(0),
    }
}

fn invalid_input(code: &'static str, message: impl Into<String>) -> AutomationError {
    AutomationError::InvalidInput {
        code,
        message: message.into(),
    }
}

fn unsupported_agent(context: &str, agent: &AgentType) -> AutomationError {
    invalid_input(
        "unsupported_agent",
        format!(
            "Chặng 4D-1 hiện chỉ hỗ trợ agent Antigravity ({context} chọn {})",
            agent.display_name()
        ),
    )
}

fn check_agent(agent: &AgentType, context: &str) -> Result<(), AutomationError> {
    if *agent != AgentType::Antigravity {
        return Err(unsupported_agent(context, agent));
    }
    Ok(())
}

fn check_agent_option(agent: &Option<AgentType>, context: &str) -> Result<(), AutomationError> {
    if let Some(agent) = agent {
        check_agent(agent, context)?;
    }
    Ok(())
}

fn check_template_agents(
    template: &WorkflowTemplate,
    context: &str,
) -> Result<(), AutomationError> {
    check_agent_option(&template.default_agent, &format!("{context} default agent"))?;
    for (i, step) in template.steps.iter().enumerate() {
        check_agent_option(&step.agent_type, &format!("{context} step {i}"))?;
    }
    Ok(())
}

fn validate_workspace(
    runner: &dyn AutomationSessionRunner,
    raw_path: &str,
) -> Result<String, AutomationError> {
    match runner.validate_workspace_path(raw_path) {
        Ok((clean_path, _project_name)) => Ok(clean_path),
        Err(err @ AutomationError::InvalidInput { .. }) => Err(err),
        Err(err) => Err(invalid_input("invalid_workspace", err.to_string())),
    }
}

fn derive_project_name(workspace_path: &str) -> String {
    let trimmed = workspace_path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    std::path::Path::new(trimmed)
        .file_name()
        .and_then(|name| name.to_str())
        .map(|name| name.to_string())
        .unwrap_or_else(|| trimmed.to_string())
}

fn has_follow_ups(action: &AutomationAction) -> bool {
    !action.follow_up_template_ids.is_empty() || !action.follow_up_steps.is_empty()
}

fn first_non_empty_prompt_line(prompt: &str, fallback: &str) -> String {
    for line in prompt.split('\n') {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            return truncate_chars(trimmed, 60);
        }
    }
    let fallback = fallback.trim();
    if !fallback.is_empty() {
        return truncate_chars(fallback, 60);
    }
    "Automated request".to_string()
}

fn truncate_ellipsis(text: &str, max_chars: usize) -> String {
    if max_chars == 0 || text.is_empty() {
        return String::new();
    }
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    if max_chars <= 3 {
        return text.chars().take(max_chars).collect();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(3)).collect();
    out.push_str("...");
    out
}

fn automation_job_targets_session(job: &AutomationJob, session_id: &str) -> bool {
    if job.action.session_mode == Some(AutomationSessionMode::Existing)
        && job.action.session_id.trim() == session_id
    {
        return true;
    }
    job.action.follow_up_steps.iter().any(|step| {
        step.session_mode == Some(WorkflowSessionMode::Existing)
            && step.target_session_id.trim() == session_id
    })
}

fn push_job_name(
    names: &mut Vec<String>,
    seen: &mut HashSet<String>,
    name: &str,
    fallback_id: &str,
) {
    let label = {
        let trimmed = name.trim();
        if !trimmed.is_empty() {
            trimmed.to_string()
        } else {
            fallback_id.trim().to_string()
        }
    };
    if label.is_empty() || !seen.insert(label.clone()) {
        return;
    }
    names.push(label);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::automation::{
        AutomationAction, AutomationActionKind, AutomationJob, AutomationJobInput,
        AutomationJobPatch, AutomationRun, AutomationRunStatus, AutomationSchedule,
        AutomationScheduleKind, AutomationSessionMode, AutomationTriggerKind,
        AutomationTriggerSource, BUCKET_AUTOMATION_JOB, BUCKET_AUTOMATION_RUN, FixedOffsetCalendar,
        MAX_AUTOMATION_RUN_MESSAGE_CHARS, get_automation_run, upsert_automation_job,
        upsert_automation_run,
    };
    use crate::models::{AgentType, SessionStatus};
    use crate::settings_store::SettingsStore;
    use crate::workflow::{
        MAX_WORKFLOW_NAME_CHARS, MAX_WORKFLOW_SESSION_TITLE_CHARS, StartRunInput, WorkflowRun,
        WorkflowRunStatus, WorkflowSessionMode, WorkflowSessionRef, WorkflowStepKind,
        WorkflowStepSpec, WorkflowTemplate,
    };
    use crate::workspace::WorkspacePaths;
    use rusqlite::{Connection, params};
    use std::collections::{HashMap, HashSet};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicI64, AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::time::{Duration, Instant};

    const NOW: i64 = 1_800_000_000_000;
    const BASE_TS: i64 = NOW;

    type StartCall = (AgentType, String, String, Option<String>, Option<String>);

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    // ------------------------------------------------------------------
    // Temp state.db / hub.db fixture
    // ------------------------------------------------------------------

    struct TempEnv {
        dir: PathBuf,
        paths: WorkspacePaths,
        store: Arc<SettingsStore>,
    }

    impl TempEnv {
        fn new(label: &str) -> Self {
            let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "agent-desk-aut-engine-{label}-{}-{seq}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("create temp dir");
            let state_db = dir.join("state.db");
            let store = Arc::new(SettingsStore::open(state_db).expect("open state.db"));
            let paths = WorkspacePaths {
                hub_db: dir.join("hub.db"),
                antigravity_summaries_db: dir.join("summaries.db"),
                antigravity_brain_dir: dir.join("brain"),
            };
            Self { dir, paths, store }
        }
    }

    impl Drop for TempEnv {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn open_hub(env: &TempEnv) -> Connection {
        let conn = Connection::open(&env.paths.hub_db).expect("open hub.db");
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS kv_records (
                bucket TEXT NOT NULL,
                id TEXT NOT NULL,
                payload TEXT NOT NULL,
                updated_at TEXT NOT NULL DEFAULT '',
                PRIMARY KEY (bucket, id)
            );",
        )
        .expect("create hub kv table");
        conn
    }

    fn insert_hub_job(env: &TempEnv, job: &AutomationJob) {
        let conn = open_hub(env);
        conn.execute(
            "INSERT OR REPLACE INTO kv_records (bucket, id, payload) VALUES (?1, ?2, ?3)",
            params![
                BUCKET_AUTOMATION_JOB,
                job.id,
                serde_json::to_string(job).expect("serialize hub job")
            ],
        )
        .expect("insert hub job");
    }

    fn insert_hub_run(env: &TempEnv, run: &AutomationRun) {
        let conn = open_hub(env);
        conn.execute(
            "INSERT OR REPLACE INTO kv_records (bucket, id, payload) VALUES (?1, ?2, ?3)",
            params![
                BUCKET_AUTOMATION_RUN,
                run.id,
                serde_json::to_string(run).expect("serialize hub run")
            ],
        )
        .expect("insert hub run");
    }

    // ------------------------------------------------------------------
    // Deterministic gates and mocks
    // ------------------------------------------------------------------

    #[derive(Default)]
    struct Gate {
        open: Mutex<bool>,
        cv: Condvar,
    }

    impl Gate {
        fn new() -> Arc<Self> {
            Arc::new(Self::default())
        }

        fn wait(&self) {
            let mut guard = self.open.lock().expect("gate lock");
            while !*guard {
                guard = self.cv.wait(guard).expect("gate wait");
            }
        }

        fn open(&self) {
            *self.open.lock().expect("gate lock") = true;
            self.cv.notify_all();
        }
    }

    #[derive(Default)]
    struct RunnerState {
        sessions: Mutex<HashMap<String, WorkflowSessionRef>>,
        fail_send: Mutex<HashSet<String>>,
        start_new_result: Mutex<Option<Result<String, String>>>,
        validate_calls: Mutex<Vec<String>>,
        send_calls: Mutex<Vec<(String, String)>>,
        start_calls: Mutex<Vec<StartCall>>,
        entered: Mutex<Option<Arc<Gate>>>,
        release: Mutex<Option<Arc<Gate>>>,
        done: Mutex<Option<Arc<Gate>>>,
        next_session_seq: AtomicUsize,
    }

    #[derive(Clone, Default)]
    struct MockRunner {
        state: Arc<RunnerState>,
    }

    impl MockRunner {
        fn new() -> Self {
            Self::default()
        }

        fn add_session(&self, id: &str, status: SessionStatus, agent: AgentType) {
            self.state
                .sessions
                .lock()
                .expect("sessions")
                .insert(id.to_string(), session_ref(id, status, agent));
        }

        fn fail_send_for(&self, session_id: &str) {
            self.state
                .fail_send
                .lock()
                .expect("fail send")
                .insert(session_id.to_string());
        }

        fn set_start_new_result(&self, result: Result<String, String>) {
            *self.state.start_new_result.lock().expect("start result") = Some(result);
        }

        fn use_gates(&self, entered: Arc<Gate>, release: Arc<Gate>, done: Arc<Gate>) {
            *self.state.entered.lock().expect("entered") = Some(entered);
            *self.state.release.lock().expect("release") = Some(release);
            *self.state.done.lock().expect("done") = Some(done);
        }

        fn send_calls(&self) -> Vec<(String, String)> {
            self.state.send_calls.lock().expect("send calls").clone()
        }

        fn start_calls(&self) -> Vec<StartCall> {
            self.state.start_calls.lock().expect("start calls").clone()
        }
    }

    impl AutomationSessionRunner for MockRunner {
        fn validate_workspace_path(
            &self,
            raw_path: &str,
        ) -> Result<(String, String), AutomationError> {
            let trimmed = raw_path.trim();
            if trimmed.is_empty() {
                return Err(AutomationError::InvalidInput {
                    code: "invalid_workspace",
                    message: "workspacePath is required".to_string(),
                });
            }
            self.state
                .validate_calls
                .lock()
                .expect("validate calls")
                .push(trimmed.to_string());
            let project = std::path::Path::new(trimmed)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(trimmed)
                .to_string();
            Ok((trimmed.to_string(), project))
        }

        fn get_session(&self, session_id: &str) -> Option<WorkflowSessionRef> {
            self.state
                .sessions
                .lock()
                .expect("sessions")
                .get(session_id)
                .cloned()
        }

        fn resolve_group_for_workspace(
            &self,
            group_id: &str,
            _workspace_path: &str,
            _project_name: &str,
        ) -> Result<Option<String>, AutomationError> {
            if group_id.trim().is_empty() {
                return Ok(None);
            }
            Ok(Some(format!("Group {group_id}")))
        }

        fn start_new_session(
            &self,
            agent_type: AgentType,
            workspace_path: &str,
            prompt: String,
            session_title: Option<String>,
            group_id: Option<String>,
        ) -> Result<String, AutomationError> {
            self.state.start_calls.lock().expect("start calls").push((
                agent_type,
                workspace_path.to_string(),
                prompt,
                session_title,
                group_id,
            ));
            if let Some(gate) = self.state.entered.lock().expect("entered").clone() {
                gate.open();
            }
            if let Some(gate) = self.state.release.lock().expect("release").clone() {
                gate.wait();
            }
            if let Some(gate) = self.state.done.lock().expect("done").clone() {
                gate.open();
            }
            let configured = self
                .state
                .start_new_result
                .lock()
                .expect("start result")
                .clone();
            match configured {
                Some(Ok(session_id)) => Ok(session_id),
                Some(Err(message)) => Err(AutomationError::RunnerUnavailable(message)),
                None => {
                    let seq = self.state.next_session_seq.fetch_add(1, Ordering::SeqCst);
                    Ok(format!("sess-new-{seq}"))
                }
            }
        }

        fn send_prompt(
            &self,
            session_id: &str,
            _workspace_path: &str,
            prompt: String,
        ) -> Result<(), AutomationError> {
            self.state
                .send_calls
                .lock()
                .expect("send calls")
                .push((session_id.to_string(), prompt));
            if let Some(gate) = self.state.entered.lock().expect("entered").clone() {
                gate.open();
            }
            if let Some(gate) = self.state.release.lock().expect("release").clone() {
                gate.wait();
            }
            let failed = self
                .state
                .fail_send
                .lock()
                .expect("fail send")
                .contains(session_id);
            if let Some(gate) = self.state.done.lock().expect("done").clone() {
                gate.open();
            }
            if failed {
                Err(AutomationError::RunnerUnavailable(format!(
                    "send failed for {session_id}"
                )))
            } else {
                Ok(())
            }
        }
    }

    #[derive(Default)]
    struct WorkflowState {
        templates: Mutex<HashMap<String, WorkflowTemplate>>,
        runs: Mutex<HashMap<String, WorkflowRun>>,
        locked: Mutex<HashSet<String>>,
        start_inputs: Mutex<Vec<StartRunInput>>,
        next_result: Mutex<Option<Result<WorkflowRun, String>>>,
    }

    #[derive(Clone, Default)]
    struct MockWorkflowStarter {
        state: Arc<WorkflowState>,
    }

    impl MockWorkflowStarter {
        fn new() -> Self {
            Self::default()
        }

        fn add_template(&self, template: WorkflowTemplate) {
            self.state
                .templates
                .lock()
                .expect("templates")
                .insert(template.id.clone(), template);
        }

        fn add_run(&self, run: WorkflowRun) {
            self.state
                .runs
                .lock()
                .expect("runs")
                .insert(run.id.clone(), run);
        }

        fn lock_session(&self, session_id: &str) {
            self.state
                .locked
                .lock()
                .expect("locked")
                .insert(session_id.to_string());
        }

        fn set_start_result(&self, result: Result<WorkflowRun, String>) {
            *self.state.next_result.lock().expect("next result") = Some(result);
        }

        fn start_inputs(&self) -> Vec<StartRunInput> {
            self.state
                .start_inputs
                .lock()
                .expect("start inputs")
                .clone()
        }
    }

    impl AutomationWorkflowStarter for MockWorkflowStarter {
        fn get_template(&self, template_id: &str) -> Option<WorkflowTemplate> {
            self.state
                .templates
                .lock()
                .expect("templates")
                .get(template_id)
                .cloned()
        }

        fn get_run(&self, run_id: &str) -> Option<WorkflowRun> {
            self.state.runs.lock().expect("runs").get(run_id).cloned()
        }

        fn is_session_locked_by_running_step(&self, session_id: &str) -> bool {
            self.state
                .locked
                .lock()
                .expect("locked")
                .contains(session_id)
        }

        fn start_run(
            &self,
            input: StartRunInput,
            _now_ms: i64,
        ) -> Result<WorkflowRun, AutomationError> {
            self.state
                .start_inputs
                .lock()
                .expect("start inputs")
                .push(input);
            let configured = self.state.next_result.lock().expect("next result").clone();
            match configured {
                Some(Ok(run)) => Ok(run),
                Some(Err(message)) => Err(AutomationError::RunnerUnavailable(message)),
                None => Ok(WorkflowRun {
                    id: "wfr-mock".to_string(),
                    status: WorkflowRunStatus::Running,
                    current_session_id: "sess-wf".to_string(),
                    ..Default::default()
                }),
            }
        }
    }

    #[derive(Default)]
    struct NotifierState {
        state_changes: AtomicUsize,
        pushes: Mutex<Vec<AutomationPushAlert>>,
        auto_approve: Mutex<Vec<(String, bool, bool)>>,
    }

    #[derive(Clone, Default)]
    struct MockNotifier {
        state: Arc<NotifierState>,
    }

    impl MockNotifier {
        fn new() -> Self {
            Self::default()
        }

        fn pushes(&self) -> Vec<AutomationPushAlert> {
            self.state.pushes.lock().expect("pushes").clone()
        }

        fn auto_approve_calls(&self) -> Vec<(String, bool, bool)> {
            self.state
                .auto_approve
                .lock()
                .expect("auto approve")
                .clone()
        }

        fn state_change_count(&self) -> usize {
            self.state.state_changes.load(Ordering::SeqCst)
        }
    }

    impl AutomationNotifier for MockNotifier {
        fn on_state_changed(&self) {
            self.state.state_changes.fetch_add(1, Ordering::SeqCst);
        }

        fn on_push(&self, alert: AutomationPushAlert) {
            self.state.pushes.lock().expect("pushes").push(alert);
        }

        fn on_session_auto_approve(&self, session_id: &str, enabled: bool, persist: bool) {
            self.state.auto_approve.lock().expect("auto approve").push((
                session_id.to_string(),
                enabled,
                persist,
            ));
        }
    }

    // ------------------------------------------------------------------
    // Harness + builders
    // ------------------------------------------------------------------

    struct Harness {
        env: TempEnv,
        engine: Arc<AutomationEngine>,
        runner: MockRunner,
        workflow: MockWorkflowStarter,
        notifier: MockNotifier,
    }

    fn harness(label: &str) -> Harness {
        let env = TempEnv::new(label);
        let runner = MockRunner::new();
        let workflow = MockWorkflowStarter::new();
        let notifier = MockNotifier::new();
        let now = Arc::new(AtomicI64::new(NOW));
        let now_clone = Arc::clone(&now);
        let cfg = AutomationEngineConfig {
            paths: env.paths.clone(),
            settings_store: Some(Arc::clone(&env.store)),
            runner: Some(Arc::new(runner.clone())),
            workflow: Some(Arc::new(workflow.clone())),
            notifier: Some(Arc::new(notifier.clone())),
            node_id: String::new(),
            tick_interval: Duration::from_secs(15),
            missed_grace_window: Duration::from_secs(120),
            now_fn: Some(Arc::new(move || now_clone.load(Ordering::SeqCst))),
            calendar: Some(Arc::new(FixedOffsetCalendar::new(0))),
        };
        let engine = Arc::new(AutomationEngine::new(cfg));
        Harness {
            env,
            engine,
            runner,
            workflow,
            notifier,
        }
    }

    fn wait_for_dispatches(engine: &Arc<AutomationEngine>) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let active = engine.lock_inner().active_dispatches;
            if active == 0 {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "automation dispatch did not finish in time"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn wait_for_in_flight_empty(engine: &Arc<AutomationEngine>) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if engine.lock_inner().in_flight.is_empty() {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "automation in-flight map did not clear in time"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn session_ref(id: &str, status: SessionStatus, agent: AgentType) -> WorkflowSessionRef {
        WorkflowSessionRef {
            id: id.to_string(),
            workspace_path: "/tmp/ws".to_string(),
            project_name: "ws".to_string(),
            title: format!("Session {id}"),
            summary: String::new(),
            agent_type: agent,
            status,
            is_local_busy: false,
            is_external_busy: false,
            has_queued_prompts: false,
            parent_session_id: String::new(),
            group_id: String::new(),
        }
    }

    fn interval_schedule(minutes: u32) -> AutomationSchedule {
        AutomationSchedule {
            kind: AutomationScheduleKind::Interval,
            interval_minutes: minutes,
            ..Default::default()
        }
    }

    fn daily_schedule(time_of_day: &str) -> AutomationSchedule {
        AutomationSchedule {
            kind: AutomationScheduleKind::Daily,
            time_of_day: time_of_day.to_string(),
            times_of_day: vec![time_of_day.to_string()],
            ..Default::default()
        }
    }

    fn once_schedule(run_at_ms: i64) -> AutomationSchedule {
        AutomationSchedule {
            kind: AutomationScheduleKind::Once,
            run_at_ms: Some(run_at_ms),
            run_ats_ms: vec![run_at_ms],
            ..Default::default()
        }
    }

    fn session_new_action(prompt: &str) -> AutomationAction {
        AutomationAction {
            kind: AutomationActionKind::Session,
            workspace_path: "/tmp/ws".to_string(),
            project_name: "ws".to_string(),
            session_mode: Some(AutomationSessionMode::New),
            prompt: prompt.to_string(),
            ..Default::default()
        }
    }

    fn session_existing_action(session_id: &str, prompt: &str) -> AutomationAction {
        AutomationAction {
            kind: AutomationActionKind::Session,
            workspace_path: "/tmp/ws".to_string(),
            project_name: "ws".to_string(),
            session_mode: Some(AutomationSessionMode::Existing),
            session_id: session_id.to_string(),
            prompt: prompt.to_string(),
            ..Default::default()
        }
    }

    fn workflow_action(template_id: &str) -> AutomationAction {
        AutomationAction {
            kind: AutomationActionKind::Workflow,
            workspace_path: "/tmp/ws".to_string(),
            project_name: "ws".to_string(),
            template_id: template_id.to_string(),
            ..Default::default()
        }
    }

    fn base_job(id: &str, name: &str, enabled: bool, next_run_at_ms: Option<i64>) -> AutomationJob {
        AutomationJob {
            id: id.to_string(),
            name: name.to_string(),
            enabled,
            next_run_at_ms,
            trigger_kind: AutomationTriggerKind::Schedule,
            schedule: interval_schedule(60),
            action: session_new_action("Check the repo"),
            created_at_ms: BASE_TS,
            updated_at_ms: BASE_TS,
            ..Default::default()
        }
    }

    fn template(id: &str, name: &str, steps: Vec<WorkflowStepSpec>) -> WorkflowTemplate {
        WorkflowTemplate {
            id: id.to_string(),
            name: name.to_string(),
            steps,
            ..Default::default()
        }
    }

    fn prompt_step(prompt: &str, mode: WorkflowSessionMode) -> WorkflowStepSpec {
        WorkflowStepSpec {
            kind: WorkflowStepKind::AgentPrompt,
            prompt: prompt.to_string(),
            session_mode: Some(mode),
            ..Default::default()
        }
    }

    #[test]
    fn create_update_delete_job_and_preserve_countdown_on_non_schedule_patch() {
        let h = harness("crud");
        let input = AutomationJobInput {
            name: "Morning review".to_string(),
            enabled: true,
            auto_approve: false,
            title_timestamp: None,
            trigger_kind: AutomationTriggerKind::Schedule,
            schedule: daily_schedule("09:00"),
            action: session_new_action("Check the repo"),
        };
        let created = h.engine.create_job(input.clone()).expect("create job");
        assert!(created.enabled);
        assert!(!created.imported_from_hub);
        let first_next = created.next_run_at_ms.expect("next run computed");
        assert!(first_next > NOW);

        // `once` must be future when enabled.
        let mut once_input = input.clone();
        once_input.schedule = once_schedule(NOW - 60_000);
        assert!(matches!(
            h.engine.create_job(once_input.clone()),
            Err(AutomationError::InvalidInput {
                code: "invalid_schedule",
                ..
            })
        ));
        once_input.schedule = once_schedule(NOW + 3_600_000);
        let once = h.engine.create_job(once_input).expect("future once");
        assert_eq!(once.next_run_at_ms, Some(NOW + 3_600_000));

        // Non-schedule patch preserves the active countdown.
        let patched = h
            .engine
            .update_job(
                &created.id,
                AutomationJobPatch {
                    name: Some("Renamed".to_string()),
                    ..Default::default()
                },
            )
            .expect("patch name");
        assert_eq!(patched.name, "Renamed");
        assert_eq!(patched.next_run_at_ms, Some(first_next));

        // Changing the action target clears stale last_session_id / last_workflow_run_id.
        h.workflow.add_template(template("wft-1", "One", vec![]));
        h.workflow.add_template(template("wft-2", "Two", vec![]));
        let wf_job = h
            .engine
            .create_job(AutomationJobInput {
                name: "WF".to_string(),
                enabled: false,
                schedule: interval_schedule(60),
                action: workflow_action("wft-1"),
                ..Default::default()
            })
            .expect("create wf job");
        let mut seeded = wf_job.clone();
        seeded.last_session_id = "sess-old".to_string();
        seeded.last_workflow_run_id = "wfr-old".to_string();
        upsert_automation_job(&h.env.store, &seeded).expect("seed last ids");
        let updated = h
            .engine
            .update_job(
                &wf_job.id,
                AutomationJobPatch {
                    action: Some(workflow_action("wft-2")),
                    ..Default::default()
                },
            )
            .expect("patch action");
        assert_eq!(updated.last_session_id, "");
        assert_eq!(updated.last_workflow_run_id, "");
        assert_eq!(updated.action.template_id, "wft-2");

        // Enabling a hub.db job computes next_run_at_ms and clears imported_from_hub.
        let hub_job = base_job("aut-hub-enable", "Hub job", true, None);
        insert_hub_job(&h.env, &hub_job);
        let before = h
            .engine
            .get_job("aut-hub-enable")
            .expect("get hub job")
            .expect("hub job visible");
        assert!(before.imported_from_hub);
        assert!(!before.enabled);
        assert_eq!(before.next_run_at_ms, None);
        let enabled = h
            .engine
            .update_job(
                "aut-hub-enable",
                AutomationJobPatch {
                    enabled: Some(true),
                    ..Default::default()
                },
            )
            .expect("enable hub job");
        assert!(enabled.enabled);
        assert!(!enabled.imported_from_hub);
        assert!(enabled.next_run_at_ms.expect("next computed") > NOW);

        // Delete cascades runs.
        assert!(h.engine.delete_job(&created.id).expect("delete job"));
        assert!(
            h.engine
                .get_job(&created.id)
                .expect("get deleted")
                .is_none()
        );
        assert!(
            h.engine
                .list_runs(Some(&created.id), None)
                .expect("runs after delete")
                .is_empty()
        );
        assert!(!h.engine.delete_job(&created.id).expect("second delete"));
    }

    #[test]
    fn reconcile_on_startup_fails_stuck_dispatching_and_records_missed_runs() {
        let h = harness("reconcile");

        // Stuck dispatching run in state.db with matching job.last_run_id.
        let mut stuck_job = base_job("aut-stuck", "Stuck", true, Some(NOW + 3_600_000));
        stuck_job.last_run_id = "aur-stuck".to_string();
        stuck_job.last_run_status = Some(AutomationRunStatus::Dispatching);
        upsert_automation_job(&h.env.store, &stuck_job).expect("seed stuck job");
        let stuck_run = AutomationRun {
            id: "aur-stuck".to_string(),
            job_id: "aut-stuck".to_string(),
            job_name: "Stuck".to_string(),
            trigger_source: AutomationTriggerSource::Schedule,
            status: AutomationRunStatus::Dispatching,
            action_kind: AutomationActionKind::Session,
            project_name: "ws".to_string(),
            started_at_ms: NOW - 1_000,
            ..Default::default()
        };
        upsert_automation_run(&h.env.store, &stuck_run).expect("seed stuck run");

        // Stuck hub.db run must never be touched by reconcile.
        insert_hub_run(
            &h.env,
            &AutomationRun {
                id: "aur-hub-stuck".to_string(),
                job_id: "aut-hub-stuck".to_string(),
                job_name: "Hub stuck".to_string(),
                status: AutomationRunStatus::Dispatching,
                started_at_ms: NOW - 500,
                ..Default::default()
            },
        );

        // Enabled job missing next_run_at_ms gets populated.
        let missing = base_job("aut-missing", "Missing next", true, None);
        upsert_automation_job(&h.env.store, &missing).expect("seed missing job");

        // Enabled job overdue beyond the 2-minute grace window gets a missed skip run.
        let mut overdue = base_job("aut-overdue", "Overdue", true, Some(NOW - 180_000));
        overdue.schedule = daily_schedule("09:00");
        upsert_automation_job(&h.env.store, &overdue).expect("seed overdue job");

        h.engine.reconcile_on_startup();

        let failed = get_automation_run(&h.env.paths, &h.env.store, "aur-stuck")
            .expect("read stuck run")
            .expect("stuck run exists");
        assert_eq!(failed.status, AutomationRunStatus::Failed);
        assert_eq!(failed.message, "Server restarted while triggering");
        assert_eq!(failed.finished_at_ms, Some(NOW));

        let stuck_after = h
            .engine
            .get_job("aut-stuck")
            .expect("get stuck job")
            .expect("stuck job exists");
        assert_eq!(
            stuck_after.last_run_status,
            Some(AutomationRunStatus::Failed)
        );
        assert_eq!(
            stuck_after.last_run_message,
            "Server restarted while triggering"
        );

        let missing_after = h
            .engine
            .get_job("aut-missing")
            .expect("get missing job")
            .expect("missing job exists");
        assert!(missing_after.next_run_at_ms.expect("populated next") > NOW);

        let overdue_after = h
            .engine
            .get_job("aut-overdue")
            .expect("get overdue job")
            .expect("overdue job exists");
        assert!(overdue_after.next_run_at_ms.expect("advanced next") > NOW);
        assert!(overdue_after.enabled);
        let runs = h
            .engine
            .list_runs(Some("aut-overdue"), None)
            .expect("overdue runs");
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, AutomationRunStatus::Skipped);
        assert_eq!(runs[0].skip_reason, "missed");
        let local = FixedOffsetCalendar::new(0).utc_ms_to_local(NOW - 180_000);
        let expected_message = format!(
            "Skipped run at {:02}:{:02} because the system was offline at the scheduled time",
            local.hour, local.minute
        );
        assert_eq!(runs[0].message, expected_message);

        // Hub run untouched in state.db, no dispatch happened.
        assert!(
            h.env
                .store
                .get_kv(BUCKET_AUTOMATION_RUN, "aur-hub-stuck")
                .expect("read state run")
                .is_none()
        );
        assert!(h.runner.start_calls().is_empty());
        assert!(h.runner.send_calls().is_empty());
    }

    #[test]
    fn tick_dispatches_due_job_skips_missed_and_skips_overlap_cases() {
        let h = harness("tick");
        upsert_automation_job(
            &h.env.store,
            &base_job("aut-due", "Due", true, Some(NOW - 10_000)),
        )
        .expect("seed due");
        upsert_automation_job(
            &h.env.store,
            &base_job("aut-missed-tick", "Missed", true, Some(NOW - 180_000)),
        )
        .expect("seed missed");

        // (c) in-flight job.
        upsert_automation_job(
            &h.env.store,
            &base_job("aut-inflight", "In flight", true, Some(NOW - 5_000)),
        )
        .expect("seed inflight");
        h.engine
            .lock_inner()
            .in_flight
            .insert("aut-inflight".to_string(), "aur-active".to_string());

        // (d) previous workflow still active.
        let mut wf_active = base_job("aut-wf-active", "WF active", true, Some(NOW - 5_000));
        wf_active.action = workflow_action("wft-live");
        wf_active.last_workflow_run_id = "wfr-live".to_string();
        upsert_automation_job(&h.env.store, &wf_active).expect("seed wf active");
        h.workflow
            .add_template(template("wft-live", "Live", vec![]));
        h.workflow.add_run(WorkflowRun {
            id: "wfr-live".to_string(),
            status: WorkflowRunStatus::Running,
            ..Default::default()
        });

        // (e) target session busy.
        let mut busy = base_job("aut-sess-busy", "Sess busy", true, Some(NOW - 5_000));
        busy.action = session_existing_action("sess-busy", "Ping");
        upsert_automation_job(&h.env.store, &busy).expect("seed busy");
        h.runner
            .add_session("sess-busy", SessionStatus::Running, AgentType::Antigravity);

        // (f) target session locked by running workflow step.
        let mut locked = base_job("aut-sess-locked", "Sess locked", true, Some(NOW - 5_000));
        locked.action = session_existing_action("sess-locked", "Ping");
        upsert_automation_job(&h.env.store, &locked).expect("seed locked");
        h.runner
            .add_session("sess-locked", SessionStatus::Idle, AgentType::Antigravity);
        h.workflow.lock_session("sess-locked");

        h.engine.tick(NOW);
        wait_for_dispatches(&h.engine);
        h.engine.lock_inner().in_flight.remove("aut-inflight");

        // (a) due job dispatched and schedule advanced.
        let due_runs = h.engine.list_runs(Some("aut-due"), None).expect("due runs");
        assert_eq!(due_runs.len(), 1);
        assert_eq!(due_runs[0].status, AutomationRunStatus::Triggered);
        assert_eq!(due_runs[0].session_id, "sess-new-0");
        let due_job = h
            .engine
            .get_job("aut-due")
            .expect("get due")
            .expect("due exists");
        assert!(due_job.next_run_at_ms.expect("advanced next") > NOW);
        let start_calls = h.runner.start_calls();
        assert_eq!(start_calls.len(), 1);
        assert_eq!(start_calls[0].2, "Check the repo");

        // (b) overdue beyond grace recorded missed without dispatch.
        let missed_runs = h
            .engine
            .list_runs(Some("aut-missed-tick"), None)
            .expect("missed runs");
        assert_eq!(missed_runs.len(), 1);
        assert_eq!(missed_runs[0].status, AutomationRunStatus::Skipped);
        assert_eq!(missed_runs[0].skip_reason, "missed");

        for (job_id, reason_fragment) in [
            ("aut-inflight", "still initializing"),
            ("aut-wf-active", "Workflow is still running"),
            ("aut-sess-busy", "previous session is still active"),
            ("aut-sess-locked", "running a Workflow step"),
        ] {
            let runs = h
                .engine
                .list_runs(Some(job_id), None)
                .expect("overlap runs");
            assert_eq!(runs.len(), 1, "job {job_id} should record one skip run");
            assert_eq!(runs[0].status, AutomationRunStatus::Skipped);
            assert_eq!(runs[0].skip_reason, "overlap");
            assert!(
                runs[0].message.contains(reason_fragment),
                "job {job_id} message {:?} should contain {reason_fragment:?}",
                runs[0].message
            );
        }
        // Only the due job dispatched.
        assert_eq!(h.runner.start_calls().len(), 1);
        assert!(h.runner.send_calls().is_empty());
    }

    #[test]
    fn run_now_triggers_disabled_job_without_changing_schedule_and_rejects_legacy_non_antigravity_sync()
     {
        let h = harness("run-now");
        upsert_automation_job(
            &h.env.store,
            &base_job("aut-disabled", "Disabled", false, None),
        )
        .expect("seed disabled job");

        let run = h.engine.run_now("aut-disabled").expect("run now disabled");
        assert_eq!(run.trigger_source, AutomationTriggerSource::Manual);
        assert_eq!(run.status, AutomationRunStatus::Dispatching);
        wait_for_dispatches(&h.engine);

        let after = h
            .engine
            .get_job("aut-disabled")
            .expect("get disabled")
            .expect("disabled exists");
        assert!(!after.enabled);
        assert_eq!(after.next_run_at_ms, None);
        let runs = h
            .engine
            .list_runs(Some("aut-disabled"), None)
            .expect("disabled runs");
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, AutomationRunStatus::Triggered);
        assert_eq!(runs[0].trigger_source, AutomationTriggerSource::Manual);

        // Legacy hub.db OpenCode job is rejected synchronously with zero runs / pushes / writes.
        let mut hub_job = base_job("aut-hub-legacy", "Legacy", true, None);
        hub_job.action.agent_type = Some(AgentType::OpenCode);
        insert_hub_job(&h.env, &hub_job);

        let err = h
            .engine
            .run_now("aut-hub-legacy")
            .expect_err("legacy OpenCode job must be rejected");
        assert!(
            matches!(
                err,
                AutomationError::InvalidInput {
                    code: "unsupported_agent",
                    ..
                }
            ),
            "unexpected error: {err:?}"
        );
        assert!(
            h.engine
                .list_runs(Some("aut-hub-legacy"), None)
                .expect("legacy runs")
                .is_empty()
        );
        let pushes_after_legacy = h.notifier.pushes();
        assert_eq!(pushes_after_legacy.len(), 1);
        assert!(!pushes_after_legacy[0].is_error);
        assert_eq!(pushes_after_legacy[0].job_id, "aut-disabled");
        assert!(
            h.env
                .store
                .get_kv(BUCKET_AUTOMATION_JOB, "aut-hub-legacy")
                .expect("read state job")
                .is_none(),
            "hub job must not be written into state.db"
        );
        let still_hub = h
            .engine
            .get_job("aut-hub-legacy")
            .expect("get legacy")
            .expect("legacy visible");
        assert!(still_hub.imported_from_hub);
        assert!(!still_hub.enabled);
        assert_eq!(h.notifier.state_change_count(), 2); // create-less: run_now disabled + finish
    }

    #[test]
    fn dispatch_session_with_followups_wraps_into_workflow_and_caps_workflow_name_at_120_chars() {
        let h = harness("wrap");
        let long_name = "A".repeat(120);
        let mut action = session_new_action("Primary prompt");
        action.follow_up_template_ids = vec!["wft-follow".to_string()];
        action.follow_up_template_names = vec!["Follow".to_string()];
        action.follow_up_steps = vec![prompt_step(
            "Custom follow-up",
            WorkflowSessionMode::Continue,
        )];
        let mut job = base_job("aut-wrap", &long_name, true, Some(NOW + 3_600_000));
        job.action = action;
        job.schedule = interval_schedule(60);
        upsert_automation_job(&h.env.store, &job).expect("seed wrap job");
        h.workflow.add_template(template(
            "wft-follow",
            "Follow",
            vec![prompt_step(
                "Template follow-up",
                WorkflowSessionMode::Continue,
            )],
        ));
        h.workflow.set_start_result(Ok(WorkflowRun {
            id: "wfr-wrap".to_string(),
            status: WorkflowRunStatus::Running,
            current_session_id: "sess-wrap".to_string(),
            ..Default::default()
        }));

        let run = h.engine.run_now("aut-wrap").expect("run wrap");
        assert_eq!(run.trigger_source, AutomationTriggerSource::Manual);
        wait_for_dispatches(&h.engine);

        let inputs = h.workflow.start_inputs();
        assert_eq!(inputs.len(), 1);
        let input = &inputs[0];
        assert!(
            input.name.chars().count() <= MAX_WORKFLOW_NAME_CHARS,
            "workflow name length {} exceeds 120",
            input.name.chars().count()
        );
        assert_eq!(input.name.chars().count(), MAX_WORKFLOW_NAME_CHARS);
        assert!(
            input.session_title.chars().count() <= MAX_WORKFLOW_SESSION_TITLE_CHARS,
            "session_title length {} exceeds 200",
            input.session_title.chars().count()
        );
        assert_eq!(input.session_title.chars().count(), 134);
        assert_eq!(input.steps.len(), 3);
        assert_eq!(input.steps[0].prompt, "Primary prompt");
        assert_eq!(input.steps[0].kind, WorkflowStepKind::AgentPrompt);
        assert_eq!(input.steps[0].session_mode, Some(WorkflowSessionMode::New));
        assert_eq!(input.steps[1].prompt, "Template follow-up");
        assert_eq!(input.steps[2].prompt, "Custom follow-up");
        assert_eq!(input.attach_session_id, "");
        assert_eq!(input.group_id, "");
        assert_eq!(input.auto_approve, Some(false));
        assert_eq!(input.workspace_path, "/tmp/ws");
        assert_eq!(input.project_name, "ws");
        assert_eq!(input.input_title, long_name);

        let runs = h
            .engine
            .list_runs(Some("aut-wrap"), None)
            .expect("wrap runs");
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, AutomationRunStatus::Triggered);
        assert_eq!(runs[0].workflow_run_id, "wfr-wrap");
        assert_eq!(runs[0].session_id, "sess-wrap");
        let after = h
            .engine
            .get_job("aut-wrap")
            .expect("get wrap")
            .expect("wrap exists");
        assert_eq!(after.last_workflow_run_id, "wfr-wrap");
        assert_eq!(after.last_session_id, "sess-wrap");
    }

    #[test]
    fn dispatch_existing_session_transient_auto_approve_rolls_back_on_error_and_clears_on_turn_finish()
     {
        let h = harness("transient");
        h.runner
            .add_session("sess-live", SessionStatus::Idle, AgentType::Antigravity);
        let entered = Gate::new();
        let release = Gate::new();
        let done = Gate::new();
        h.runner
            .use_gates(entered.clone(), release.clone(), done.clone());

        let mut job = base_job("aut-existing", "Existing", false, None);
        job.action = session_existing_action("sess-live", "Ping");
        job.auto_approve = true;
        upsert_automation_job(&h.env.store, &job).expect("seed existing job");

        let run = h.engine.run_now("aut-existing").expect("run existing");
        assert_eq!(run.status, AutomationRunStatus::Dispatching);
        entered.wait();

        assert!(
            h.engine
                .transient_auto_approve_sessions()
                .contains("sess-live")
        );
        assert!(
            h.notifier
                .auto_approve_calls()
                .contains(&("sess-live".to_string(), true, false)),
            "expected transient auto-approve with persist=false"
        );
        assert!(
            !h.notifier
                .auto_approve_calls()
                .iter()
                .any(|(sid, _, persist)| sid == "sess-live" && *persist),
            "existing-session automation must never persist auto-approve"
        );

        release.open();
        done.wait();
        wait_for_dispatches(&h.engine);

        // Still active after successful send until the ACP turn finishes.
        assert!(
            h.engine
                .transient_auto_approve_sessions()
                .contains("sess-live")
        );
        let ok_runs = h
            .engine
            .list_runs(Some("aut-existing"), None)
            .expect("existing runs");
        assert_eq!(ok_runs[0].status, AutomationRunStatus::Triggered);

        h.engine.handle_session_turn_finished("sess-live");
        assert!(
            !h.engine
                .transient_auto_approve_sessions()
                .contains("sess-live")
        );
        assert!(
            h.notifier
                .auto_approve_calls()
                .contains(&("sess-live".to_string(), false, false))
        );

        // send_prompt error rolls back transient auto-approve immediately.
        h.runner
            .add_session("sess-err", SessionStatus::Idle, AgentType::Antigravity);
        h.runner.fail_send_for("sess-err");
        let mut failing = base_job("aut-send-err", "Send error", false, None);
        failing.action = session_existing_action("sess-err", "Ping");
        failing.auto_approve = true;
        upsert_automation_job(&h.env.store, &failing).expect("seed failing job");

        h.engine.run_now("aut-send-err").expect("run failing");
        wait_for_dispatches(&h.engine);

        assert!(
            !h.engine
                .transient_auto_approve_sessions()
                .contains("sess-err")
        );
        let calls = h.notifier.auto_approve_calls();
        assert!(calls.contains(&("sess-err".to_string(), true, false)));
        assert!(calls.contains(&("sess-err".to_string(), false, false)));
        let failed_runs = h
            .engine
            .list_runs(Some("aut-send-err"), None)
            .expect("failed runs");
        assert_eq!(failed_runs.len(), 1);
        assert_eq!(failed_runs[0].status, AutomationRunStatus::Failed);
        assert!(h.notifier.pushes().iter().any(|p| p.kind == "error"));
    }

    #[test]
    fn dispatch_new_session_persists_auto_approve_and_failure_sends_error_push() {
        let h = harness("new-session");
        h.runner.set_start_new_result(Ok("sess-new".to_string()));

        let mut job = base_job("aut-new", "New session job", false, None);
        job.auto_approve = true;
        job.action.project_name = "agent-desk".to_string();
        upsert_automation_job(&h.env.store, &job).expect("seed new job");

        h.engine.run_now("aut-new").expect("run new");
        wait_for_dispatches(&h.engine);

        assert!(
            h.notifier
                .auto_approve_calls()
                .contains(&("sess-new".to_string(), true, true))
        );
        let runs = h.engine.list_runs(Some("aut-new"), None).expect("new runs");
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].status, AutomationRunStatus::Triggered);
        assert_eq!(runs[0].session_id, "sess-new");
        let success_pushes = h.notifier.pushes();
        assert_eq!(success_pushes.len(), 1);
        assert!(!success_pushes[0].is_error);
        assert_eq!(success_pushes[0].job_id, "aut-new");
        assert_eq!(success_pushes[0].run_id, runs[0].id);
        assert_eq!(success_pushes[0].job_name, "New session job");
        assert_eq!(success_pushes[0].project_name, "agent-desk");
        let after = h
            .engine
            .get_job("aut-new")
            .expect("get new")
            .expect("new exists");
        assert_eq!(after.last_session_id, "sess-new");

        // Failure dispatch emits an error push alert with capped message.
        h.runner
            .set_start_new_result(Err("boom failure detail".to_string()));
        let mut failing = base_job("aut-fail", "Failing job", false, None);
        failing.action.project_name = "agent-desk".to_string();
        upsert_automation_job(&h.env.store, &failing).expect("seed failing new job");

        h.engine.run_now("aut-fail").expect("run failing");
        wait_for_dispatches(&h.engine);

        let failed_runs = h
            .engine
            .list_runs(Some("aut-fail"), None)
            .expect("fail runs");
        assert_eq!(failed_runs.len(), 1);
        assert_eq!(failed_runs[0].status, AutomationRunStatus::Failed);
        assert!(failed_runs[0].message.contains("boom failure detail"));
        assert!(failed_runs[0].message.chars().count() <= MAX_AUTOMATION_RUN_MESSAGE_CHARS);
        let pushes = h.notifier.pushes();
        assert_eq!(pushes.len(), 2);
        let fail_push = pushes.iter().find(|p| p.is_error).expect("failure push");
        assert_eq!(fail_push.job_id, "aut-fail");
        assert_eq!(fail_push.run_id, failed_runs[0].id);
        assert_eq!(fail_push.job_name, "Failing job");
        assert_eq!(fail_push.project_name, "agent-desk");
        assert_eq!(fail_push.kind, "error");
        assert!(fail_push.tag.starts_with("aut-err-"));
        assert_eq!(fail_push.url, "/#/workflows?tab=schedules");
        assert_eq!(fail_push.title, "❌ Automation failed • 📁 agent-desk");
        assert!(fail_push.body.contains("Failing job"));
        let fail_after = h
            .engine
            .get_job("aut-fail")
            .expect("get fail")
            .expect("fail exists");
        assert_eq!(
            fail_after.last_run_status,
            Some(AutomationRunStatus::Failed)
        );
        assert_eq!(fail_after.last_run_message, failed_runs[0].message);
    }

    #[test]
    fn automation_push_alerts_carry_typed_targets_for_success_and_failure() {
        let h = harness("typed-alerts");
        h.runner.set_start_new_result(Ok("sess-ok".to_string()));

        let mut ok_job = base_job("aut-ok", "Nightly check", false, None);
        ok_job.action.project_name = "agent-desk".to_string();
        upsert_automation_job(&h.env.store, &ok_job).expect("seed ok job");
        h.engine.run_now("aut-ok").expect("run ok");
        wait_for_dispatches(&h.engine);

        let ok_runs = h.engine.list_runs(Some("aut-ok"), None).expect("ok runs");
        assert_eq!(ok_runs.len(), 1);
        assert_eq!(ok_runs[0].status, AutomationRunStatus::Triggered);
        let ok_push = h.notifier.pushes().into_iter().next().expect("ok push");
        assert!(!ok_push.is_error);
        assert_eq!(ok_push.job_id, "aut-ok");
        assert_eq!(ok_push.run_id, ok_runs[0].id);
        assert_eq!(ok_push.job_name, "Nightly check");
        assert_eq!(ok_push.project_name, "agent-desk");
        assert_eq!(ok_push.kind, "done");
        assert!(ok_push.tag.starts_with("aut-done-"));
        assert_eq!(ok_push.url, "/#/workflows?tab=schedules");
        assert_eq!(ok_push.session_id, "sess-ok");

        h.runner
            .set_start_new_result(Err("boom failure detail".to_string()));
        let mut fail_job = base_job("aut-bad", "Nightly broken", false, None);
        fail_job.action.project_name = "agent-desk".to_string();
        upsert_automation_job(&h.env.store, &fail_job).expect("seed fail job");
        h.engine.run_now("aut-bad").expect("run fail");
        wait_for_dispatches(&h.engine);

        let fail_runs = h
            .engine
            .list_runs(Some("aut-bad"), None)
            .expect("fail runs");
        assert_eq!(fail_runs.len(), 1);
        assert_eq!(fail_runs[0].status, AutomationRunStatus::Failed);
        let fail_push = h
            .notifier
            .pushes()
            .into_iter()
            .find(|p| p.is_error)
            .expect("failure push");
        assert_eq!(fail_push.job_id, "aut-bad");
        assert_eq!(fail_push.run_id, fail_runs[0].id);
        assert_eq!(fail_push.job_name, "Nightly broken");
        assert_eq!(fail_push.project_name, "agent-desk");
        assert_eq!(fail_push.kind, "error");
        assert!(fail_push.tag.starts_with("aut-err-"));
    }

    #[test]
    fn delete_job_while_dispatch_in_flight_does_not_resurrect_job() {
        let h = harness("delete-inflight");
        let entered = Gate::new();
        let release = Gate::new();
        let done = Gate::new();
        h.runner
            .use_gates(entered.clone(), release.clone(), done.clone());

        let mut job = base_job("aut-delete", "Delete me", false, None);
        job.action.project_name = "ws".to_string();
        upsert_automation_job(&h.env.store, &job).expect("seed delete job");

        let run = h.engine.run_now("aut-delete").expect("run delete");
        entered.wait();
        assert!(h.engine.lock_inner().in_flight.contains_key("aut-delete"));

        assert!(h.engine.delete_job("aut-delete").expect("delete in flight"));
        assert!(
            h.engine
                .get_job("aut-delete")
                .expect("get deleted")
                .is_none()
        );
        assert!(h.engine.list_runs(None, None).expect("runs").is_empty());

        release.open();
        done.wait();
        wait_for_in_flight_empty(&h.engine);
        wait_for_dispatches(&h.engine);

        assert!(
            h.engine
                .get_job("aut-delete")
                .expect("get after dispatch")
                .is_none()
        );
        assert!(
            h.engine
                .list_runs(None, None)
                .expect("runs after")
                .is_empty()
        );
        assert!(
            h.env
                .store
                .list_bucket(BUCKET_AUTOMATION_JOB)
                .expect("job bucket")
                .is_empty()
        );
        assert!(
            h.env
                .store
                .list_bucket(BUCKET_AUTOMATION_RUN)
                .expect("run bucket")
                .is_empty()
        );
        assert_eq!(run.job_id, "aut-delete");
    }

    #[test]
    fn has_active_automation_for_session_checks_enabled_jobs_and_active_dispatching_runs() {
        let h = harness("has-active");
        let mut enabled_job = base_job("aut-active", "Active job", true, Some(NOW + 3_600_000));
        enabled_job.action = session_existing_action("sess-target", "Ping");
        upsert_automation_job(&h.env.store, &enabled_job).expect("seed active job");

        let mut follow_job = base_job("aut-follow", "Follow job", true, Some(NOW + 3_600_000));
        follow_job.action = session_new_action("Ping");
        follow_job.action.follow_up_steps = vec![WorkflowStepSpec {
            kind: WorkflowStepKind::AgentPrompt,
            prompt: "Later".to_string(),
            session_mode: Some(WorkflowSessionMode::Existing),
            target_session_id: "sess-target".to_string(),
            ..Default::default()
        }];
        upsert_automation_job(&h.env.store, &follow_job).expect("seed follow job");

        let mut disabled = base_job("aut-off", "Disabled job", false, None);
        disabled.action = session_existing_action("sess-off", "Ping");
        upsert_automation_job(&h.env.store, &disabled).expect("seed disabled job");

        let (active, names) = h.engine.has_active_automation_for_session("sess-target");
        assert!(active);
        assert_eq!(
            names,
            vec!["Active job".to_string(), "Follow job".to_string()]
        );

        let (active_off, names_off) = h.engine.has_active_automation_for_session("sess-off");
        assert!(!active_off);
        assert!(names_off.is_empty());

        // Dispatching run linked by session_id.
        upsert_automation_run(
            &h.env.store,
            &AutomationRun {
                id: "aur-live".to_string(),
                job_id: "aut-other".to_string(),
                job_name: "Other job".to_string(),
                status: AutomationRunStatus::Dispatching,
                session_id: "sess-dispatching".to_string(),
                action_kind: AutomationActionKind::Session,
                project_name: "ws".to_string(),
                started_at_ms: NOW,
                ..Default::default()
            },
        )
        .expect("seed dispatching run");
        let (active_run, names_run) = h
            .engine
            .has_active_automation_for_session("sess-dispatching");
        assert!(active_run);
        assert_eq!(names_run, vec!["Other job".to_string()]);

        // Stale Dispatching run in read-only hub.db is coerced Failed and does not trigger.
        insert_hub_run(
            &h.env,
            &AutomationRun {
                id: "aur-hub-stale".to_string(),
                job_id: "aut-hub-stale".to_string(),
                job_name: "Hub stale".to_string(),
                status: AutomationRunStatus::Dispatching,
                session_id: "sess-hub".to_string(),
                action_kind: AutomationActionKind::Session,
                project_name: "ws".to_string(),
                started_at_ms: NOW,
                ..Default::default()
            },
        );
        let (active_hub, names_hub) = h.engine.has_active_automation_for_session("sess-hub");
        assert!(!active_hub);
        assert!(names_hub.is_empty());

        let (active_blank, names_blank) = h.engine.has_active_automation_for_session("  ");
        assert!(!active_blank);
        assert!(names_blank.is_empty());
    }

    #[test]
    fn set_node_id_updates_newly_created_jobs_and_falls_back_on_blank() {
        let h = harness("aut-set-node-id");
        let ws = h.env.dir.join("repo");
        std::fs::create_dir_all(&ws).unwrap();
        let ws_str = ws.to_string_lossy().into_owned();

        h.engine.set_node_id("  studio-mac  ".to_string());
        let job1 = h
            .engine
            .create_job(AutomationJobInput {
                name: "Job 1".to_string(),
                enabled: false,
                schedule: once_schedule(NOW + 3_600_000),
                action: AutomationAction {
                    kind: AutomationActionKind::Session,
                    session_mode: Some(AutomationSessionMode::New),
                    workspace_path: ws_str.clone(),
                    prompt: "Hello".to_string(),
                    ..Default::default()
                },
                ..Default::default()
            })
            .unwrap();
        assert_eq!(job1.action.node_id, "studio-mac");

        h.engine.set_node_id("   ".to_string());
        let job2 = h
            .engine
            .create_job(AutomationJobInput {
                name: "Job 2".to_string(),
                enabled: false,
                schedule: once_schedule(NOW + 7_200_000),
                action: AutomationAction {
                    kind: AutomationActionKind::Session,
                    session_mode: Some(AutomationSessionMode::New),
                    workspace_path: ws_str,
                    prompt: "Hello again".to_string(),
                    ..Default::default()
                },
                ..Default::default()
            })
            .unwrap();
        assert_eq!(job2.action.node_id, DEFAULT_WORKFLOW_NODE_ID);
    }

    // __TESTS_CONTINUE__
}
